use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::cmp::Reverse;

pub const MAX_FAILOVER_ATTEMPTS_CAP: usize = 4;
pub const SAME_PROVIDER_SWITCH_DELAY_MS: u64 = 400;
pub const FAILOVER_SWITCHED_EVENT: &str = "channel://failover-switched";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HealthTier {
    Alive = 0,
    Unknown = 1,
    Degraded = 2,
    Dead = 3,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FailoverCandidate {
    pub id: String,
    pub canonical_channel_id: String,
    pub provider_id: String,
    pub provider_name: String,
    pub provider_priority: i64,
    pub remote_id: String,
    pub raw_name: String,
    pub cmd: String,
    pub is_pinned: bool,
    pub is_backup_tag: bool,
    pub status: String,
    pub consecutive_failures: i64,
    pub cooldown_until: i64,
    /// Actual probed height from telemetry; NEVER populate with `advertised_res`.
    pub probed_height: Option<i64>,
    pub fps: Option<f64>,
    pub latency_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct FailoverSortKey {
    pub in_cooldown: bool,
    pub not_active_pinned: bool,
    pub health: HealthTier,
    pub same_provider_during_failover: bool,
    pub height_bucket: Reverse<u8>,
    pub not_high_fps: bool,
    pub is_backup_tag: bool,
    pub latency_bucket: u64,
    pub provider_priority: i64,
    pub id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FailoverBackoff {
    pub consecutive_failures: i64,
    pub status: String,
    pub delay_secs: i64,
    pub cooldown_until: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FailoverSwitchedPayload {
    pub canonical_channel_id: String,
    pub from_provider_channel_id: String,
    pub from_provider_id: String,
    pub to_provider_channel_id: String,
    pub to_provider_id: String,
    pub to_provider_name: String,
    pub to_remote_id: String,
    pub to_raw_name: String,
    pub to_cmd: String,
    pub to_proxy_url: String,
    pub to_direct_url: String,
    pub attempt: usize,
    pub max_attempts: usize,
    pub same_provider: bool,
    pub delay_applied_ms: u64,
    pub reason: String,
}

pub fn health_tier(status: &str, consecutive_failures: i64) -> HealthTier {
    if consecutive_failures >= 3 || status.eq_ignore_ascii_case("dead") {
        HealthTier::Dead
    } else if consecutive_failures >= 1 || status.eq_ignore_ascii_case("degraded") {
        HealthTier::Degraded
    } else if status.eq_ignore_ascii_case("alive") {
        HealthTier::Alive
    } else {
        HealthTier::Unknown
    }
}

pub fn probed_height_bucket(probed_height: Option<i64>) -> u8 {
    match probed_height.unwrap_or(0) {
        h if h >= 2100 => 4,
        h if h >= 1060 => 3,
        h if h >= 700 => 2,
        h if h >= 480 => 1,
        _ => 0,
    }
}

pub fn build_sort_key(
    candidate: &FailoverCandidate,
    now_ts: i64,
    failing_provider_id: Option<&str>,
) -> FailoverSortKey {
    let tier = health_tier(&candidate.status, candidate.consecutive_failures);
    let in_cooldown = candidate.cooldown_until > now_ts;
    let is_active_pinned = candidate.is_pinned && tier != HealthTier::Dead;
    let same_provider_during_failover = match failing_provider_id {
        Some(failing_pid) if !failing_pid.is_empty() => candidate.provider_id == failing_pid,
        _ => false,
    };
    let is_high_fps = candidate.fps.map(|f| f >= 48.0).unwrap_or(false);
    let latency_bucket = match candidate.latency_ms {
        Some(ms) if ms >= 0 => (ms as u64) / 250,
        _ => u64::MAX,
    };

    FailoverSortKey {
        in_cooldown,
        not_active_pinned: !is_active_pinned,
        health: tier,
        same_provider_during_failover,
        height_bucket: Reverse(probed_height_bucket(candidate.probed_height)),
        not_high_fps: !is_high_fps,
        is_backup_tag: candidate.is_backup_tag,
        latency_bucket,
        provider_priority: candidate.provider_priority,
        id: candidate.id.clone(),
    }
}

pub fn rank_candidates(
    candidates: &mut [FailoverCandidate],
    now_ts: i64,
    failing_provider_id: Option<&str>,
) {
    candidates.sort_by_cached_key(|c| build_sort_key(c, now_ts, failing_provider_id));
}

pub fn max_failover_attempts(total_candidates: usize) -> usize {
    total_candidates.min(MAX_FAILOVER_ATTEMPTS_CAP)
}

pub fn required_switch_delay_ms(from_provider_id: &str, to_provider_id: &str) -> u64 {
    if !from_provider_id.is_empty() && from_provider_id == to_provider_id {
        SAME_PROVIDER_SWITCH_DELAY_MS
    } else {
        0
    }
}

/// Computes backoff progression:
/// #1: +30s (degraded)
/// #2: +2m / 120s (degraded)
/// #3: +15m / 900s (dead)
/// #4: +1h / 3600s (dead)
/// #5+: +6h / 21600s (dead)
pub fn compute_backoff(next_consecutive_failures: i64, now_ts: i64) -> FailoverBackoff {
    let failures = next_consecutive_failures.max(1);
    let (status, delay_secs) = match failures {
        1 => ("degraded", 30),
        2 => ("degraded", 120),
        3 => ("dead", 900),
        4 => ("dead", 3600),
        _ => ("dead", 21_600),
    };
    FailoverBackoff {
        consecutive_failures: failures,
        status: status.to_string(),
        delay_secs,
        cooldown_until: now_ts + delay_secs,
    }
}

pub fn record_channel_failure_sync(
    conn: &Connection,
    provider_channel_id: &str,
    error_msg: Option<&str>,
) -> Result<FailoverBackoff, String> {
    let now = Utc::now().timestamp();
    let current_failures: i64 = conn
        .query_row(
            "SELECT consecutive_failures FROM probe_telemetry WHERE provider_channel_id = ?1",
            params![provider_channel_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| format!("Failed to read consecutive_failures: {e}"))?
        .unwrap_or(0);

    let backoff = compute_backoff(current_failures + 1, now);
    conn.execute(
        "INSERT INTO probe_telemetry
            (provider_channel_id, status, source, last_probed_at, consecutive_failures, cooldown_until, last_error)
         VALUES (?1, ?2, 'failover_watchdog', ?3, ?4, ?5, ?6)
         ON CONFLICT(provider_channel_id) DO UPDATE SET
            status = excluded.status,
            last_probed_at = excluded.last_probed_at,
            consecutive_failures = excluded.consecutive_failures,
            cooldown_until = excluded.cooldown_until,
            last_error = excluded.last_error",
        params![
            provider_channel_id,
            backoff.status,
            now,
            backoff.consecutive_failures,
            backoff.cooldown_until,
            error_msg
        ],
    )
    .map_err(|e| format!("Failed to persist failover backoff telemetry: {e}"))?;
    Ok(backoff)
}

pub fn load_failover_candidates_for_channel_sync(
    conn: &Connection,
    provider_channel_id: &str,
) -> Result<Option<(String, Vec<FailoverCandidate>)>, String> {
    let canon_id: Option<String> = conn
        .query_row(
            "SELECT canonical_channel_id FROM provider_channels WHERE id = ?1",
            params![provider_channel_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| format!("Failed to resolve canonical_channel_id: {e}"))?;

    let Some(canon_id) = canon_id else {
        return Ok(None);
    };

    let mut stmt = conn
        .prepare(
            "SELECT
                pc.id,
                pc.canonical_channel_id,
                pc.provider_id,
                COALESCE(p.name, pc.provider_id),
                COALESCE(p.priority, 100),
                pc.remote_id,
                pc.raw_name,
                pc.cmd,
                CASE WHEN cc.pinned_source_id = pc.id THEN 1 ELSE 0 END,
                pc.is_backup_tag,
                COALESCE(pt.status, 'unknown'),
                COALESCE(pt.consecutive_failures, 0),
                COALESCE(pt.cooldown_until, 0),
                pt.height,
                pt.fps,
                pt.latency_ms
             FROM provider_channels pc
             INNER JOIN canonical_channels cc ON cc.id = pc.canonical_channel_id
             LEFT JOIN providers p ON p.id = pc.provider_id
             LEFT JOIN probe_telemetry pt ON pt.provider_channel_id = pc.id
             WHERE pc.canonical_channel_id = ?1
               AND pc.provider_id = cc.provider_id
               AND pc.is_active = 1",
        )
        .map_err(|e| format!("Failed to prepare failover candidates query: {e}"))?;

    let rows = stmt
        .query_map(params![canon_id], |r| {
            Ok(FailoverCandidate {
                id: r.get(0)?,
                canonical_channel_id: r.get(1)?,
                provider_id: r.get(2)?,
                provider_name: r.get(3)?,
                provider_priority: r.get(4)?,
                remote_id: r.get(5)?,
                raw_name: r.get(6)?,
                cmd: r.get(7)?,
                is_pinned: r.get::<_, i64>(8)? != 0,
                is_backup_tag: r.get::<_, i64>(9)? != 0,
                status: r.get(10)?,
                consecutive_failures: r.get(11)?,
                cooldown_until: r.get(12)?,
                // IMPORTANT: reads pt.height (probed), NEVER pc.advertised_res
                probed_height: r.get(13)?,
                fps: r.get(14)?,
                latency_ms: r.get(15)?,
            })
        })
        .map_err(|e| format!("Failed to execute failover candidates query: {e}"))?;

    let mut out = Vec::new();
    for item in rows {
        out.push(item.map_err(|e| format!("Failed to read failover candidate row: {e}"))?);
    }
    Ok(Some((canon_id, out)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk(id: &str, provider: &str) -> FailoverCandidate {
        FailoverCandidate {
            id: id.to_string(),
            canonical_channel_id: "canon-1".to_string(),
            provider_id: provider.to_string(),
            provider_name: provider.to_string(),
            provider_priority: 100,
            remote_id: id.to_string(),
            raw_name: id.to_string(),
            cmd: format!("http://{provider}/{id}.ts"),
            is_pinned: false,
            is_backup_tag: false,
            status: "alive".to_string(),
            consecutive_failures: 0,
            cooldown_until: 0,
            probed_height: Some(1080),
            fps: Some(50.0),
            latency_ms: Some(100),
        }
    }

    #[test]
    fn backoff_progression_matches_spec() {
        let now = 1_000_000;
        let b1 = compute_backoff(1, now);
        assert_eq!(b1.delay_secs, 30);
        assert_eq!(b1.status, "degraded");
        assert_eq!(b1.cooldown_until, now + 30);

        let b2 = compute_backoff(2, now);
        assert_eq!(b2.delay_secs, 120);
        assert_eq!(b2.status, "degraded");
        assert_eq!(b2.cooldown_until, now + 120);

        let b3 = compute_backoff(3, now);
        assert_eq!(b3.delay_secs, 900);
        assert_eq!(b3.status, "dead");
        assert_eq!(b3.cooldown_until, now + 900);

        let b4 = compute_backoff(4, now);
        assert_eq!(b4.delay_secs, 3600);
        assert_eq!(b4.status, "dead");

        let b5 = compute_backoff(5, now);
        assert_eq!(b5.delay_secs, 21_600);
        assert_eq!(b5.status, "dead");

        let b9 = compute_backoff(9, now);
        assert_eq!(b9.delay_secs, 21_600);
        assert_eq!(b9.status, "dead");
    }

    #[test]
    fn failover_ranker_enforces_full_lexicographic_order() {
        let now = 10_000;

        let mut cooling = mk("a-cooling", "p2");
        cooling.is_pinned = true;
        cooling.cooldown_until = now + 60;

        let mut pinned_alive = mk("b-pinned-alive", "p1");
        pinned_alive.is_pinned = true;

        let mut pinned_dead = mk("c-pinned-dead", "p2");
        pinned_dead.is_pinned = true;
        pinned_dead.status = "dead".to_string();
        pinned_dead.consecutive_failures = 3;

        let mut alive_diff_4k = mk("d-alive-diff-4k", "p2");
        alive_diff_4k.probed_height = Some(2160);

        let mut alive_same_4k = mk("e-alive-same-4k", "p1");
        alive_same_4k.probed_height = Some(2160);

        let mut alive_diff_720 = mk("f-alive-diff-720", "p2");
        alive_diff_720.probed_height = Some(720);

        let mut alive_diff_1080_25fps = mk("g-alive-diff-1080-25fps", "p2");
        alive_diff_1080_25fps.fps = Some(25.0);

        let mut alive_diff_1080_50_backup = mk("h-alive-diff-1080-50-backup", "p2");
        alive_diff_1080_50_backup.is_backup_tag = true;

        let mut unknown = mk("i-unknown", "p2");
        unknown.status = "unknown".to_string();
        unknown.probed_height = None;

        let mut degraded = mk("j-degraded", "p2");
        degraded.status = "degraded".to_string();
        degraded.consecutive_failures = 1;

        let mut list = vec![
            cooling,
            pinned_dead,
            degraded,
            unknown,
            alive_diff_1080_50_backup,
            alive_diff_1080_25fps,
            alive_diff_720,
            alive_same_4k,
            alive_diff_4k,
            pinned_alive,
        ];

        rank_candidates(&mut list, now, Some("p1"));
        let order: Vec<&str> = list.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(
            order,
            vec![
                "b-pinned-alive",
                "d-alive-diff-4k",
                "h-alive-diff-1080-50-backup",
                "g-alive-diff-1080-25fps",
                "f-alive-diff-720",
                "e-alive-same-4k",
                "i-unknown",
                "j-degraded",
                "c-pinned-dead",
                "a-cooling",
            ]
        );
    }

    #[test]
    fn attempts_cap_and_same_provider_delay() {
        assert_eq!(max_failover_attempts(0), 0);
        assert_eq!(max_failover_attempts(2), 2);
        assert_eq!(max_failover_attempts(4), 4);
        assert_eq!(max_failover_attempts(10), 4);

        assert_eq!(required_switch_delay_ms("p1", "p1"), 400);
        assert_eq!(required_switch_delay_ms("p1", "p2"), 0);
    }
}
