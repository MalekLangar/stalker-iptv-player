use crate::channel_normalizer::normalize_channel;
use crate::failover_ranker::{rank_candidates, FailoverCandidate};
use crate::models::{ChannelFeedDto, ChannelItem, ProviderType};
use crate::smart_collections::seed_builtin_collections;
use chrono::Utc;
use rusqlite::{params, params_from_iter, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

pub const CATALOG_DB_FILENAME: &str = "catalog.db";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ChannelTelemetry {
    pub provider_channel_id: String,
    pub provider_id: String,
    pub remote_id: String,
    pub status: String,
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub fps: Option<f64>,
    pub video_codec: Option<String>,
    pub audio_codec: Option<String>,
    pub bitrate_bps: Option<i64>,
    pub source: String,
    pub last_probed_at: Option<i64>,
    pub last_alive_at: Option<i64>,
    pub consecutive_failures: i64,
    pub cooldown_until: i64,
    pub last_error: Option<String>,
    pub advertised_res: Option<i64>,
    pub is_fake_4k: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PassiveProbeSnapshot {
    pub provider_id: String,
    pub remote_id: String,
    pub width: i64,
    pub height: Option<i64>,
    pub fps: Option<f64>,
    pub video_codec: Option<String>,
    pub audio_codec: Option<String>,
    pub bitrate_bps: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct CatalogDb {
    path: PathBuf,
    conn: Arc<Mutex<Connection>>,
}

impl CatalogDb {
    pub fn open_in_app_data_dir(app_data_dir: &Path) -> Result<Self, String> {
        std::fs::create_dir_all(app_data_dir)
            .map_err(|e| format!("Failed to create app_data_dir for catalog DB: {e}"))?;
        Self::open(app_data_dir.join(CATALOG_DB_FILENAME))
    }

    pub fn open(path: impl Into<PathBuf>) -> Result<Self, String> {
        let path = path.into();
        let conn = Connection::open(&path)
            .map_err(|e| format!("Failed to open catalog DB at {}: {e}", path.display()))?;
        init_connection(&conn, true)?;
        init_schema(&conn)?;
        migrate_phase2_schema(&conn)?;
        seed_builtin_collections(&conn)?;
        Ok(Self {
            path,
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    #[cfg(test)]
    pub fn open_in_memory() -> Result<Self, String> {
        let conn = Connection::open_in_memory()
            .map_err(|e| format!("Failed to open in-memory catalog DB: {e}"))?;
        init_connection(&conn, false)?;
        init_schema(&conn)?;
        migrate_phase2_schema(&conn)?;
        seed_builtin_collections(&conn)?;
        Ok(Self {
            path: PathBuf::from(":memory:"),
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub async fn with_conn<T, F>(&self, f: F) -> Result<T, String>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> Result<T, String> + Send + 'static,
    {
        let conn = Arc::clone(&self.conn);
        tauri::async_runtime::spawn_blocking(move || {
            let mut guard = conn
                .lock()
                .map_err(|_| "Catalog DB mutex poisoned".to_string())?;
            f(&mut guard)
        })
        .await
        .map_err(|e| format!("Catalog DB blocking task failed: {e}"))?
    }

    pub async fn upsert_provider(
        &self,
        id: String,
        name: String,
        provider_type: ProviderType,
        account_ref: String,
    ) -> Result<(), String> {
        let ptype_str = provider_type_str(provider_type).to_string();
        self.with_conn(move |conn| upsert_provider_sync(conn, &id, &name, &ptype_str, &account_ref))
            .await
    }

    pub async fn upsert_live_channels(
        &self,
        provider_id: String,
        channels: Vec<(ChannelItem, String)>,
    ) -> Result<usize, String> {
        self.with_conn(move |conn| upsert_live_channels_sync(conn, &provider_id, &channels))
            .await
    }

    pub async fn record_mpv_passive_telemetry(
        &self,
        probe: PassiveProbeSnapshot,
    ) -> Result<Option<ChannelTelemetry>, String> {
        self.with_conn(move |conn| record_mpv_passive_telemetry_sync(conn, &probe))
            .await
    }

    pub async fn get_channel_telemetry(
        &self,
        provider_id: String,
        remote_ids: Vec<String>,
    ) -> Result<Vec<ChannelTelemetry>, String> {
        self.with_conn(move |conn| get_channel_telemetry_sync(conn, &provider_id, &remote_ids))
            .await
    }
}

pub fn provider_type_str(provider_type: ProviderType) -> &'static str {
    match provider_type {
        ProviderType::Stalker => "stalker",
        ProviderType::Xtream => "xtream",
        ProviderType::M3u => "m3u",
    }
}

pub fn provider_channel_id_for(provider_id: &str, remote_id: &str) -> String {
    format!("{provider_id}::{remote_id}")
}

pub fn canonical_channel_id_for(provider_id: &str, remote_id: &str) -> String {
    format!("canon::{provider_id}::{remote_id}")
}

pub fn normalize_channel_name(raw_name: &str) -> String {
    raw_name
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// Best-effort advertised resolution parsed from a raw channel name (e.g. "4K", "FHD", "HD").
pub fn infer_advertised_res(raw_name: &str) -> Option<i64> {
    let lower = raw_name.to_lowercase();
    let mut best: Option<i64> = None;

    for token in lower.split(|c: char| !c.is_alphanumeric()) {
        if token.is_empty() {
            continue;
        }
        let detected = if token == "4k"
            || token == "uhd"
            || token == "2160"
            || token.starts_with("2160p")
        {
            Some(2160)
        } else if token == "fhd"
            || token == "fullhd"
            || token == "1080"
            || token.starts_with("1080p")
            || token.starts_with("1080i")
        {
            Some(1080)
        } else if token == "hd" || token == "720" || token.starts_with("720p") {
            Some(720)
        } else if token == "sd"
            || token == "480"
            || token == "576"
            || token.starts_with("480p")
            || token.starts_with("576p")
        {
            Some(480)
        } else {
            None
        };
        if let Some(res) = detected {
            best = Some(best.map_or(res, |cur| cur.max(res)));
        }
    }

    best
}

pub fn compute_is_fake_4k(
    advertised_res: Option<i64>,
    status: &str,
    height: Option<i64>,
) -> bool {
    matches!((advertised_res, height), (Some(adv), Some(h)) if adv >= 2160 && status == "alive" && h < 1080)
}

fn init_connection(conn: &Connection, expect_wal: bool) -> Result<(), String> {
    conn.execute_batch(
        "PRAGMA foreign_keys = ON;
         PRAGMA busy_timeout = 5000;
         PRAGMA synchronous = NORMAL;",
    )
    .map_err(|e| format!("Failed to configure SQLite pragmas: {e}"))?;

    let journal_mode: String = conn
        .query_row("PRAGMA journal_mode = WAL;", [], |row| row.get(0))
        .map_err(|e| format!("Failed to set SQLite journal_mode=WAL: {e}"))?;

    if expect_wal && !journal_mode.eq_ignore_ascii_case("wal") {
        eprintln!(
            "WARNING: SQLite journal_mode returned '{journal_mode}' instead of 'wal'"
        );
    }

    Ok(())
}

fn init_schema(conn: &Connection) -> Result<(), String> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS providers (
            id TEXT PRIMARY KEY,
            name TEXT NOT NULL,
            provider_type TEXT NOT NULL,
            account_ref TEXT NOT NULL,
            created_at INTEGER NOT NULL,
            updated_at INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS canonical_channels (
            id TEXT PRIMARY KEY,
            display_name TEXT NOT NULL,
            normalized_name TEXT NOT NULL,
            group_name TEXT,
            logo_url TEXT,
            pinned_source_id TEXT NULL,
            created_at INTEGER NOT NULL,
            updated_at INTEGER NOT NULL,
            FOREIGN KEY (pinned_source_id) REFERENCES provider_channels(id) ON DELETE SET NULL
        );

        CREATE TABLE IF NOT EXISTS provider_channels (
            id TEXT PRIMARY KEY,
            provider_id TEXT NOT NULL,
            remote_id TEXT NOT NULL,
            canonical_channel_id TEXT NOT NULL,
            raw_name TEXT NOT NULL,
            group_name TEXT NOT NULL DEFAULT '',
            logo_url TEXT,
            cmd TEXT NOT NULL DEFAULT '',
            advertised_res INTEGER,
            has_catchup INTEGER NOT NULL DEFAULT 0,
            archive_duration_hours INTEGER,
            is_active INTEGER NOT NULL DEFAULT 1,
            created_at INTEGER NOT NULL,
            updated_at INTEGER NOT NULL,
            UNIQUE(provider_id, remote_id),
            FOREIGN KEY (provider_id) REFERENCES providers(id) ON DELETE CASCADE,
            FOREIGN KEY (canonical_channel_id) REFERENCES canonical_channels(id) ON DELETE CASCADE
        );

        CREATE TABLE IF NOT EXISTS match_candidates (
            id TEXT PRIMARY KEY,
            provider_channel_id TEXT NOT NULL,
            canonical_channel_id TEXT NOT NULL,
            score REAL NOT NULL,
            reason TEXT,
            status TEXT NOT NULL DEFAULT 'pending',
            created_at INTEGER NOT NULL,
            UNIQUE(provider_channel_id, canonical_channel_id),
            FOREIGN KEY (provider_channel_id) REFERENCES provider_channels(id) ON DELETE CASCADE,
            FOREIGN KEY (canonical_channel_id) REFERENCES canonical_channels(id) ON DELETE CASCADE
        );

        CREATE TABLE IF NOT EXISTS probe_telemetry (
            provider_channel_id TEXT PRIMARY KEY,
            status TEXT NOT NULL DEFAULT 'unknown',
            width INTEGER,
            height INTEGER,
            fps REAL,
            video_codec TEXT,
            audio_codec TEXT,
            bitrate_bps INTEGER,
            source TEXT NOT NULL DEFAULT 'unknown',
            last_probed_at INTEGER,
            last_alive_at INTEGER,
            consecutive_failures INTEGER NOT NULL DEFAULT 0,
            cooldown_until INTEGER NOT NULL DEFAULT 0,
            last_error TEXT,
            FOREIGN KEY (provider_channel_id) REFERENCES provider_channels(id) ON DELETE CASCADE
        );

        CREATE TABLE IF NOT EXISTS smart_collections (
            id TEXT PRIMARY KEY,
            name TEXT NOT NULL,
            rules_json TEXT NOT NULL,
            is_builtin INTEGER NOT NULL DEFAULT 0,
            sort_order INTEGER NOT NULL DEFAULT 0,
            created_at INTEGER NOT NULL,
            updated_at INTEGER NOT NULL
        );

        CREATE INDEX IF NOT EXISTS idx_canonical_channels_pinned_source_id
            ON canonical_channels(pinned_source_id);
        CREATE INDEX IF NOT EXISTS idx_canonical_channels_normalized_name
            ON canonical_channels(normalized_name);
        CREATE INDEX IF NOT EXISTS idx_provider_channels_provider_id
            ON provider_channels(provider_id);
        CREATE INDEX IF NOT EXISTS idx_provider_channels_canonical_channel_id
            ON provider_channels(canonical_channel_id);
        CREATE INDEX IF NOT EXISTS idx_match_candidates_provider_channel_id
            ON match_candidates(provider_channel_id);
        CREATE INDEX IF NOT EXISTS idx_match_candidates_canonical_channel_id
            ON match_candidates(canonical_channel_id);
        CREATE INDEX IF NOT EXISTS idx_match_candidates_status
            ON match_candidates(status);",
    )
    .map_err(|e| format!("Failed to initialize catalog DB schema: {e}"))
}

fn ensure_column(conn: &Connection, table: &str, column: &str, definition: &str) -> Result<(), String> {
    let mut stmt = conn
        .prepare(&format!("PRAGMA table_info({table})"))
        .map_err(|e| format!("Failed to inspect table '{table}': {e}"))?;
    let existing: Vec<String> = stmt
        .query_map([], |row| row.get(1))
        .map_err(|e| format!("Failed to read columns for '{table}': {e}"))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("Failed to map column names for '{table}': {e}"))?;

    if !existing.iter().any(|c| c.eq_ignore_ascii_case(column)) {
        conn.execute(
            &format!("ALTER TABLE {table} ADD COLUMN {column} {definition}"),
            [],
        )
        .map_err(|e| format!("Failed to add column '{table}.{column}': {e}"))?;
    }
    Ok(())
}

/// Idempotent Phase 2 schema migration adding bucket columns, priority, backup tags, latency,
/// and composite bucket indexes, then backfilling any existing unnormalized rows.
pub fn migrate_phase2_schema(conn: &Connection) -> Result<(), String> {
    ensure_column(conn, "providers", "priority", "INTEGER NOT NULL DEFAULT 100")?;

    ensure_column(
        conn,
        "canonical_channels",
        "digits_sig",
        "TEXT NOT NULL DEFAULT ''",
    )?;
    ensure_column(
        conn,
        "canonical_channels",
        "timeshift",
        "INTEGER NOT NULL DEFAULT 0",
    )?;
    ensure_column(
        conn,
        "canonical_channels",
        "lang_family",
        "TEXT NOT NULL DEFAULT ''",
    )?;
    ensure_column(conn, "canonical_channels", "region_tag", "TEXT NULL")?;

    ensure_column(
        conn,
        "provider_channels",
        "normalized_name",
        "TEXT NOT NULL DEFAULT ''",
    )?;
    ensure_column(
        conn,
        "provider_channels",
        "tokens_json",
        "TEXT NOT NULL DEFAULT '[]'",
    )?;
    ensure_column(
        conn,
        "provider_channels",
        "digits_sig",
        "TEXT NOT NULL DEFAULT ''",
    )?;
    ensure_column(
        conn,
        "provider_channels",
        "timeshift",
        "INTEGER NOT NULL DEFAULT 0",
    )?;
    ensure_column(
        conn,
        "provider_channels",
        "lang_family",
        "TEXT NOT NULL DEFAULT ''",
    )?;
    ensure_column(conn, "provider_channels", "region_tag", "TEXT NULL")?;
    ensure_column(
        conn,
        "provider_channels",
        "is_backup_tag",
        "INTEGER NOT NULL DEFAULT 0",
    )?;
    ensure_column(
        conn,
        "provider_channels",
        "display_number",
        "TEXT NOT NULL DEFAULT ''",
    )?;
    ensure_column(
        conn,
        "provider_channels",
        "epg_id",
        "TEXT NULL",
    )?;

    ensure_column(conn, "probe_telemetry", "latency_ms", "INTEGER NULL")?;

    conn.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_canonical_channels_bucket
            ON canonical_channels(digits_sig, timeshift, lang_family);
         CREATE INDEX IF NOT EXISTS idx_provider_channels_bucket
            ON provider_channels(digits_sig, timeshift, lang_family);
         CREATE INDEX IF NOT EXISTS idx_provider_channels_normalized_name
            ON provider_channels(normalized_name);",
    )
    .map_err(|e| format!("Failed to create Phase 2 bucket indexes: {e}"))?;

    // Backfill any pre-Phase-2 provider_channels rows that have empty normalized_name.
    let pending_pcs: Vec<(String, String, String)> = {
        let mut stmt = conn
            .prepare(
                "SELECT id, raw_name, group_name FROM provider_channels WHERE normalized_name = ''",
            )
            .map_err(|e| format!("Failed to prepare pc backfill query: {e}"))?;
        let rows = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .map_err(|e| format!("Failed to query pc backfill rows: {e}"))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("Failed to map pc backfill rows: {e}"))?;
        rows
    };
    if !pending_pcs.is_empty() {
        let mut upd = conn
            .prepare(
                "UPDATE provider_channels
                 SET normalized_name = ?1, tokens_json = ?2, digits_sig = ?3,
                     timeshift = ?4, lang_family = ?5, region_tag = ?6,
                     advertised_res = COALESCE(advertised_res, ?7), is_backup_tag = ?8
                 WHERE id = ?9",
            )
            .map_err(|e| format!("Failed to prepare pc backfill update: {e}"))?;
        for (id, raw_name, group_name) in pending_pcs {
            let norm = normalize_channel(&raw_name, &group_name);
            let tokens_json =
                serde_json::to_string(&norm.tokens).unwrap_or_else(|_| "[]".to_string());
            upd.execute(params![
                norm.normalized_name,
                tokens_json,
                norm.digits_sig,
                norm.timeshift,
                norm.lang_family,
                norm.region_tag,
                norm.advertised_res,
                if norm.is_backup_tag { 1i64 } else { 0i64 },
                id
            ])
            .map_err(|e| format!("Failed to backfill provider_channel '{id}': {e}"))?;
        }
    }

    // Backfill any pre-Phase-2 canonical_channels rows with missing bucket fields.
    let pending_canons: Vec<(String, String, String)> = {
        let mut stmt = conn
            .prepare(
                "SELECT id, display_name, COALESCE(group_name, '') FROM canonical_channels
                 WHERE digits_sig = '' AND lang_family = '' AND timeshift = 0 AND region_tag IS NULL",
            )
            .map_err(|e| format!("Failed to prepare canonical backfill query: {e}"))?;
        let rows = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .map_err(|e| format!("Failed to query canonical backfill rows: {e}"))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("Failed to map canonical backfill rows: {e}"))?;
        rows
    };
    if !pending_canons.is_empty() {
        let mut upd = conn
            .prepare(
                "UPDATE canonical_channels
                 SET normalized_name = ?1, digits_sig = ?2, timeshift = ?3,
                     lang_family = ?4, region_tag = ?5
                 WHERE id = ?6",
            )
            .map_err(|e| format!("Failed to prepare canonical backfill update: {e}"))?;
        for (id, display_name, group_name) in pending_canons {
            let norm = normalize_channel(&display_name, &group_name);
            upd.execute(params![
                norm.normalized_name,
                norm.digits_sig,
                norm.timeshift,
                norm.lang_family,
                norm.region_tag,
                id
            ])
            .map_err(|e| format!("Failed to backfill canonical_channel '{id}': {e}"))?;
        }
    }

    Ok(())
}

pub fn upsert_provider_sync(
    conn: &Connection,
    id: &str,
    name: &str,
    provider_type: &str,
    account_ref: &str,
) -> Result<(), String> {
    let now = Utc::now().timestamp();
    conn.execute(
        "INSERT INTO providers (id, name, provider_type, account_ref, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?5)
         ON CONFLICT(id) DO UPDATE SET
            name = excluded.name,
            provider_type = excluded.provider_type,
            account_ref = excluded.account_ref,
            updated_at = excluded.updated_at",
        params![id, name, provider_type, account_ref, now],
    )
    .map_err(|e| format!("Failed to upsert provider '{id}': {e}"))?;
    Ok(())
}

/// Inserts canonical parents with `pinned_source_id = NULL` before linking `provider_channels`.
pub fn upsert_live_channels_sync(
    conn: &mut Connection,
    provider_id: &str,
    channels: &[(ChannelItem, String)],
) -> Result<usize, String> {
    if channels.is_empty() {
        return Ok(0);
    }
    let now = Utc::now().timestamp();
    let tx = conn
        .transaction()
        .map_err(|e| format!("Failed to start channel upsert transaction: {e}"))?;

    let mut count = 0usize;
    {
        let mut insert_canon = tx
            .prepare_cached(
                "INSERT INTO canonical_channels
                    (id, display_name, normalized_name, group_name, logo_url, pinned_source_id,
                     digits_sig, timeshift, lang_family, region_tag, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, NULL, ?6, ?7, ?8, ?9, ?10, ?10)
                 ON CONFLICT(id) DO UPDATE SET
                    display_name = excluded.display_name,
                    normalized_name = excluded.normalized_name,
                    group_name = excluded.group_name,
                    logo_url = excluded.logo_url,
                    digits_sig = excluded.digits_sig,
                    timeshift = excluded.timeshift,
                    lang_family = excluded.lang_family,
                    region_tag = excluded.region_tag,
                    updated_at = excluded.updated_at",
            )
            .map_err(|e| format!("Failed to prepare canonical insert: {e}"))?;

        let mut insert_pc = tx
            .prepare_cached(
                "INSERT INTO provider_channels
                    (id, provider_id, remote_id, canonical_channel_id, raw_name, group_name, logo_url, cmd,
                     advertised_res, has_catchup, archive_duration_hours, is_active,
                     normalized_name, tokens_json, digits_sig, timeshift, lang_family, region_tag,
                     is_backup_tag, display_number, epg_id, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 1, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?21)
                 ON CONFLICT(provider_id, remote_id) DO UPDATE SET
                    raw_name = excluded.raw_name,
                    group_name = excluded.group_name,
                    logo_url = excluded.logo_url,
                    cmd = excluded.cmd,
                    advertised_res = excluded.advertised_res,
                    has_catchup = excluded.has_catchup,
                    archive_duration_hours = excluded.archive_duration_hours,
                    is_active = 1,
                    normalized_name = excluded.normalized_name,
                    tokens_json = excluded.tokens_json,
                    digits_sig = excluded.digits_sig,
                    timeshift = excluded.timeshift,
                    lang_family = excluded.lang_family,
                    region_tag = excluded.region_tag,
                    is_backup_tag = excluded.is_backup_tag,
                    display_number = excluded.display_number,
                    epg_id = COALESCE(excluded.epg_id, provider_channels.epg_id),
                    updated_at = excluded.updated_at",
            )
            .map_err(|e| format!("Failed to prepare provider_channel insert: {e}"))?;

        let mut find_exact_canon = tx
            .prepare_cached(
                "SELECT cc.id
                 FROM canonical_channels cc
                 WHERE cc.normalized_name = ?1
                   AND cc.digits_sig = ?2
                   AND cc.timeshift = ?3
                   AND cc.lang_family = ?4
                   AND ((?5 IS NULL AND cc.region_tag IS NULL) OR cc.region_tag = ?5)
                   AND NOT EXISTS (
                       SELECT 1 FROM match_candidates mc
                       WHERE mc.provider_channel_id = ?6
                         AND mc.canonical_channel_id = cc.id
                         AND mc.status = 'rejected'
                   )
                 ORDER BY cc.created_at ASC, cc.id ASC
                 LIMIT 1",
            )
            .map_err(|e| format!("Failed to prepare exact canonical lookup: {e}"))?;

        for (ch, group_name) in channels {
            if ch.id.trim().is_empty() {
                continue;
            }
            let pc_id = provider_channel_id_for(provider_id, &ch.id);
            let canon_id = canonical_channel_id_for(provider_id, &ch.id);
            let norm = normalize_channel(&ch.name, group_name);
            let tokens_json =
                serde_json::to_string(&norm.tokens).unwrap_or_else(|_| "[]".to_string());
            let adv_res = norm.advertised_res.or_else(|| infer_advertised_res(&ch.name));
            let has_catchup = if ch.has_archive { 1i64 } else { 0i64 };
            let is_backup = if norm.is_backup_tag { 1i64 } else { 0i64 };
            let clean_number = ch.number.trim().to_string();
            let clean_epg_id = ch
                .epg_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);

            let existing_canon: Option<String> = tx
                .query_row(
                    "SELECT canonical_channel_id FROM provider_channels WHERE provider_id = ?1 AND remote_id = ?2",
                    params![provider_id, ch.id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(|e| format!("Failed to look up existing provider channel: {e}"))?;

            let target_canon = if let Some(existing) = existing_canon {
                existing
            } else {
                let matched_exact = if !norm.lang_family.is_empty()
                    && !norm.normalized_name.is_empty()
                {
                    find_exact_canon
                        .query_row(
                            params![
                                norm.normalized_name,
                                norm.digits_sig,
                                norm.timeshift,
                                norm.lang_family,
                                norm.region_tag,
                                pc_id
                            ],
                            |row| row.get::<_, String>(0),
                        )
                        .optional()
                        .map_err(|e| format!("Failed to query exact canonical match: {e}"))?
                } else {
                    None
                };

                if let Some(matched_id) = matched_exact {
                    if let Some(ref logo) = ch.logo {
                        if !logo.trim().is_empty() {
                            let _ = tx.execute(
                                "UPDATE canonical_channels
                                 SET logo_url = ?1, updated_at = ?2
                                 WHERE id = ?3 AND (logo_url IS NULL OR TRIM(logo_url) = '')",
                                params![logo, now, matched_id],
                            );
                        }
                    }
                    matched_id
                } else {
                    insert_canon
                        .execute(params![
                            canon_id,
                            ch.name,
                            norm.normalized_name,
                            group_name,
                            ch.logo,
                            norm.digits_sig,
                            norm.timeshift,
                            norm.lang_family,
                            norm.region_tag,
                            now
                        ])
                        .map_err(|e| format!("Failed to insert canonical channel: {e}"))?;
                    canon_id
                }
            };

            insert_pc
                .execute(params![
                    pc_id,
                    provider_id,
                    ch.id,
                    target_canon,
                    ch.name,
                    group_name,
                    ch.logo,
                    ch.cmd,
                    adv_res,
                    has_catchup,
                    ch.archive_duration_hours,
                    norm.normalized_name,
                    tokens_json,
                    norm.digits_sig,
                    norm.timeshift,
                    norm.lang_family,
                    norm.region_tag,
                    is_backup,
                    clean_number,
                    clean_epg_id,
                    now
                ])
                .map_err(|e| format!("Failed to upsert provider channel: {e}"))?;
            count += 1;
        }
    }

    tx.commit()
        .map_err(|e| format!("Failed to commit channel upsert transaction: {e}"))?;
    Ok(count)
}

pub fn pin_canonical_source_sync(
    conn: &Connection,
    canonical_channel_id: &str,
    provider_channel_id: Option<&str>,
) -> Result<(), String> {
    let now = Utc::now().timestamp();
    conn.execute(
        "UPDATE canonical_channels SET pinned_source_id = ?1, updated_at = ?2 WHERE id = ?3",
        params![provider_channel_id, now, canonical_channel_id],
    )
    .map_err(|e| format!("Failed to update pinned_source_id: {e}"))?;
    Ok(())
}

pub fn record_mpv_passive_telemetry_sync(
    conn: &Connection,
    probe: &PassiveProbeSnapshot,
) -> Result<Option<ChannelTelemetry>, String> {
    if probe.width <= 0 {
        return Ok(None);
    }
    let row: Option<(String, Option<i64>)> = conn
        .query_row(
            "SELECT id, advertised_res FROM provider_channels WHERE provider_id = ?1 AND remote_id = ?2",
            params![probe.provider_id, probe.remote_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(|e| format!("Failed to resolve provider_channel for telemetry: {e}"))?;

    let Some((pc_id, advertised_res)) = row else {
        return Ok(None);
    };

    let now = Utc::now().timestamp();
    conn.execute(
        "INSERT INTO probe_telemetry
            (provider_channel_id, status, width, height, fps, video_codec, audio_codec, bitrate_bps,
             source, last_probed_at, last_alive_at, consecutive_failures, cooldown_until, last_error)
         VALUES (?1, 'alive', ?2, ?3, ?4, ?5, ?6, ?7, 'mpv_passive', ?8, ?8, 0, 0, NULL)
         ON CONFLICT(provider_channel_id) DO UPDATE SET
            status = 'alive',
            width = excluded.width,
            height = excluded.height,
            fps = excluded.fps,
            video_codec = excluded.video_codec,
            audio_codec = excluded.audio_codec,
            bitrate_bps = excluded.bitrate_bps,
            source = 'mpv_passive',
            last_probed_at = excluded.last_probed_at,
            last_alive_at = excluded.last_alive_at,
            consecutive_failures = 0,
            cooldown_until = 0,
            last_error = NULL",
        params![
            pc_id,
            probe.width,
            probe.height,
            probe.fps,
            probe.video_codec,
            probe.audio_codec,
            probe.bitrate_bps,
            now
        ],
    )
    .map_err(|e| format!("Failed to write mpv_passive telemetry: {e}"))?;

    let is_fake_4k = compute_is_fake_4k(advertised_res, "alive", probe.height);
    Ok(Some(ChannelTelemetry {
        provider_channel_id: pc_id,
        provider_id: probe.provider_id.clone(),
        remote_id: probe.remote_id.clone(),
        status: "alive".to_string(),
        width: Some(probe.width),
        height: probe.height,
        fps: probe.fps,
        video_codec: probe.video_codec.clone(),
        audio_codec: probe.audio_codec.clone(),
        bitrate_bps: probe.bitrate_bps,
        source: "mpv_passive".to_string(),
        last_probed_at: Some(now),
        last_alive_at: Some(now),
        consecutive_failures: 0,
        cooldown_until: 0,
        last_error: None,
        advertised_res,
        is_fake_4k,
    }))
}

pub fn get_channel_telemetry_sync(
    conn: &Connection,
    provider_id: &str,
    remote_ids: &[String],
) -> Result<Vec<ChannelTelemetry>, String> {
    if remote_ids.is_empty() {
        return Ok(Vec::new());
    }

    let placeholders = std::iter::repeat("?")
        .take(remote_ids.len())
        .collect::<Vec<_>>()
        .join(", ");
    let sql = format!(
        "SELECT pc.id, pc.provider_id, pc.remote_id, pt.status, pt.width, pt.height, pt.fps,
                pt.video_codec, pt.audio_codec, pt.bitrate_bps, pt.source, pt.last_probed_at,
                pt.last_alive_at, pt.consecutive_failures, pt.cooldown_until, pt.last_error,
                pc.advertised_res
         FROM provider_channels pc
         INNER JOIN probe_telemetry pt ON pt.provider_channel_id = pc.id
         WHERE pc.provider_id = ? AND pc.remote_id IN ({placeholders})"
    );

    let mut bind_values: Vec<rusqlite::types::Value> = Vec::with_capacity(remote_ids.len() + 1);
    bind_values.push(rusqlite::types::Value::Text(provider_id.to_string()));
    for rid in remote_ids {
        bind_values.push(rusqlite::types::Value::Text(rid.clone()));
    }

    let mut stmt = conn
        .prepare(&sql)
        .map_err(|e| format!("Failed to prepare telemetry query: {e}"))?;
    let rows = stmt
        .query_map(rusqlite::params_from_iter(bind_values), |row| {
            let status: String = row.get(3)?;
            let height: Option<i64> = row.get(5)?;
            let advertised_res: Option<i64> = row.get(16)?;
            Ok(ChannelTelemetry {
                provider_channel_id: row.get(0)?,
                provider_id: row.get(1)?,
                remote_id: row.get(2)?,
                is_fake_4k: compute_is_fake_4k(advertised_res, &status, height),
                status,
                width: row.get(4)?,
                height,
                fps: row.get(6)?,
                video_codec: row.get(7)?,
                audio_codec: row.get(8)?,
                bitrate_bps: row.get(9)?,
                source: row.get(10)?,
                last_probed_at: row.get(11)?,
                last_alive_at: row.get(12)?,
                consecutive_failures: row.get(13)?,
                cooldown_until: row.get(14)?,
                last_error: row.get(15)?,
                advertised_res,
            })
        })
        .map_err(|e| format!("Failed to query telemetry rows: {e}"))?;

    let mut out = Vec::new();
    for item in rows {
        out.push(item.map_err(|e| format!("Failed to read telemetry row: {e}"))?);
    }
    Ok(out)
}

pub fn format_probed_resolution_label(
    status: &str,
    height: Option<i64>,
    fps: Option<f64>,
    is_fake_4k: bool,
) -> Option<String> {
    if !status.eq_ignore_ascii_case("alive") {
        return None;
    }
    let h = height.filter(|&v| v > 0)?;
    if is_fake_4k {
        return Some("Fake 4K".to_string());
    }
    let base = if h >= 2100 {
        "2160P"
    } else if h >= 1060 {
        "1080P"
    } else if h >= 700 {
        "720P"
    } else if h >= 540 {
        "576P"
    } else {
        return Some(format!("{h}P"));
    };
    if let Some(f) = fps.filter(|f| f.is_finite() && *f >= 45.0) {
        Some(format!("{base}{}", f.round() as i64))
    } else {
        Some(base.to_string())
    }
}

fn pick_clean_canonical_display_name(
    stored_display_name: &str,
    feeds: &[ChannelFeedDto],
) -> String {
    // Prefer a feed whose raw_name has no advertised resolution token (e.g. "UK: SKY CINEMA GREATS"
    // over "UK: SKY CINEMA GREATS 4K") when multiple linked feeds exist.
    if feeds.len() > 1 {
        if let Some(clean) = feeds
            .iter()
            .filter(|f| f.advertised_res.is_none() && !f.is_backup_tag && !f.raw_name.trim().is_empty())
            .min_by_key(|f| f.raw_name.len())
        {
            return clean.raw_name.trim().to_string();
        }
    }
    let trimmed = stored_display_name.trim();
    if !trimmed.is_empty() {
        return trimmed.to_string();
    }
    feeds
        .first()
        .map(|f| f.raw_name.trim().to_string())
        .unwrap_or_default()
}

fn select_best_probed_feed(feeds: &[ChannelFeedDto]) -> Option<&ChannelFeedDto> {
    feeds
        .iter()
        .filter(|f| f.status.eq_ignore_ascii_case("alive") && f.probed_height.unwrap_or(0) > 0)
        .max_by(|a, b| {
            let ha = a.probed_height.unwrap_or(0);
            let hb = b.probed_height.unwrap_or(0);
            ha.cmp(&hb)
                .then_with(|| {
                    let fa = a.fps.unwrap_or(0.0);
                    let fb = b.fps.unwrap_or(0.0);
                    fa.partial_cmp(&fb).unwrap_or(std::cmp::Ordering::Equal)
                })
                .then_with(|| a.is_pinned.cmp(&b.is_pinned))
        })
}

/// Loads and ranks all active linked `provider_channels` for the given `canonical_channel_id`s
/// using `failover_ranker::rank_candidates`.
pub fn load_canonical_feeds_map_sync(
    conn: &Connection,
    canonical_ids: &[String],
    now_ts: i64,
) -> Result<HashMap<String, (String, Option<String>, Vec<ChannelFeedDto>)>, String> {
    if canonical_ids.is_empty() {
        return Ok(HashMap::new());
    }

    let mut out: HashMap<String, (String, Option<String>, Vec<ChannelFeedDto>)> = HashMap::new();
    let mut rank_entries: HashMap<String, Vec<(FailoverCandidate, ChannelFeedDto)>> = HashMap::new();

    for chunk in canonical_ids.chunks(200) {
        let placeholders = std::iter::repeat("?")
            .take(chunk.len())
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            "SELECT
                cc.id,
                cc.display_name,
                cc.logo_url,
                pc.id,
                pc.provider_id,
                COALESCE(p.name, pc.provider_id),
                COALESCE(p.priority, 100),
                pc.remote_id,
                pc.display_number,
                pc.raw_name,
                pc.group_name,
                pc.cmd,
                pc.logo_url,
                pc.epg_id,
                pc.has_catchup,
                pc.archive_duration_hours,
                CASE WHEN cc.pinned_source_id = pc.id THEN 1 ELSE 0 END,
                pc.is_backup_tag,
                COALESCE(pt.status, 'unknown'),
                pc.advertised_res,
                pt.width,
                pt.height,
                pt.fps,
                pt.latency_ms,
                COALESCE(pt.consecutive_failures, 0),
                COALESCE(pt.cooldown_until, 0)
             FROM canonical_channels cc
             INNER JOIN provider_channels pc ON pc.canonical_channel_id = cc.id AND pc.is_active = 1
             LEFT JOIN providers p ON p.id = pc.provider_id
             LEFT JOIN probe_telemetry pt ON pt.provider_channel_id = pc.id
             WHERE cc.id IN ({placeholders})"
        );
        let bind: Vec<rusqlite::types::Value> = chunk
            .iter()
            .cloned()
            .map(rusqlite::types::Value::Text)
            .collect();
        let mut stmt = conn
            .prepare(&sql)
            .map_err(|e| format!("Failed to prepare canonical feeds query: {e}"))?;
        let rows = stmt
            .query_map(params_from_iter(bind), |r| {
                let canon_id: String = r.get(0)?;
                let canon_name: String = r.get(1)?;
                let canon_logo: Option<String> = r.get(2)?;
                let pc_id: String = r.get(3)?;
                let provider_id: String = r.get(4)?;
                let provider_name: String = r.get(5)?;
                let provider_priority: i64 = r.get(6)?;
                let remote_id: String = r.get(7)?;
                let raw_display_number: String = r.get(8)?;
                let display_number = if raw_display_number.trim().is_empty() {
                    remote_id.clone()
                } else {
                    raw_display_number
                };
                let raw_name: String = r.get(9)?;
                let group_name: String = r.get(10)?;
                let cmd: String = r.get(11)?;
                let logo_url: Option<String> = r.get(12)?;
                let epg_id: Option<String> = r.get(13)?;
                let has_catchup = r.get::<_, i64>(14)? != 0;
                let archive_duration_hours: Option<i64> = r.get(15)?;
                let is_pinned = r.get::<_, i64>(16)? != 0;
                let is_backup_tag = r.get::<_, i64>(17)? != 0;
                let status: String = r.get(18)?;
                let advertised_res: Option<i64> = r.get(19)?;
                let probed_width: Option<i64> = r.get(20)?;
                let probed_height: Option<i64> = r.get(21)?;
                let fps: Option<f64> = r.get(22)?;
                let latency_ms: Option<i64> = r.get(23)?;
                let consecutive_failures: i64 = r.get(24)?;
                let cooldown_until: i64 = r.get(25)?;
                let is_fake_4k = compute_is_fake_4k(advertised_res, &status, probed_height);

                let candidate = FailoverCandidate {
                    id: pc_id.clone(),
                    canonical_channel_id: canon_id.clone(),
                    provider_id: provider_id.clone(),
                    provider_name: provider_name.clone(),
                    provider_priority,
                    remote_id: remote_id.clone(),
                    raw_name: raw_name.clone(),
                    cmd: cmd.clone(),
                    is_pinned,
                    is_backup_tag,
                    status: status.clone(),
                    consecutive_failures,
                    cooldown_until,
                    probed_height,
                    fps,
                    latency_ms,
                };
                let feed = ChannelFeedDto {
                    provider_channel_id: pc_id,
                    provider_id,
                    provider_name,
                    remote_id,
                    display_number,
                    raw_name,
                    group_name,
                    cmd,
                    logo_url,
                    epg_id,
                    has_catchup,
                    archive_duration_hours,
                    is_pinned,
                    is_backup_tag,
                    status,
                    advertised_res,
                    probed_width,
                    probed_height,
                    fps,
                    latency_ms,
                    consecutive_failures,
                    cooldown_until,
                    is_fake_4k,
                };
                Ok((canon_id, canon_name, canon_logo, candidate, feed))
            })
            .map_err(|e| format!("Failed to execute canonical feeds query: {e}"))?;

        for row in rows {
            let (canon_id, canon_name, canon_logo, candidate, feed) =
                row.map_err(|e| format!("Failed to read canonical feed row: {e}"))?;
            out.entry(canon_id.clone())
                .or_insert_with(|| (canon_name, canon_logo, Vec::new()));
            rank_entries
                .entry(canon_id)
                .or_default()
                .push((candidate, feed));
        }
    }

    for (canon_id, pairs) in rank_entries {
        let mut cands: Vec<FailoverCandidate> = pairs.iter().map(|(c, _)| c.clone()).collect();
        rank_candidates(&mut cands, now_ts, None);
        let mut feed_by_id: HashMap<String, ChannelFeedDto> = pairs
            .into_iter()
            .map(|(_, f)| (f.provider_channel_id.clone(), f))
            .collect();
        let ordered_feeds: Vec<ChannelFeedDto> = cands
            .into_iter()
            .filter_map(|c| feed_by_id.remove(&c.id))
            .collect();
        if let Some(entry) = out.get_mut(&canon_id) {
            entry.2 = ordered_feeds;
        }
    }

    Ok(out)
}

pub fn build_canonical_channel_item(
    canon_id: String,
    canon_display_name: &str,
    canon_logo: Option<&str>,
    category_id: String,
    feeds: Vec<ChannelFeedDto>,
) -> Option<ChannelItem> {
    let primary = feeds.first()?;
    let display_name = pick_clean_canonical_display_name(canon_display_name, &feeds);
    let has_archive = feeds.iter().any(|f| f.has_catchup);
    let archive_duration_hours = feeds.iter().filter_map(|f| f.archive_duration_hours).max();
    let preferred_logo = feeds
        .iter()
        .find_map(|f| f.logo_url.as_deref().map(str::trim).filter(|s| !s.is_empty()))
        .or_else(|| canon_logo.map(str::trim).filter(|s| !s.is_empty()))
        .map(ToOwned::to_owned);
    let preferred_epg_id = feeds
        .iter()
        .find_map(|f| f.epg_id.as_deref().map(str::trim).filter(|s| !s.is_empty()))
        .map(ToOwned::to_owned);
    let best_probed = select_best_probed_feed(&feeds);
    let best_is_fake_4k = best_probed.map(|f| f.is_fake_4k).unwrap_or(false);
    let best_resolution_label = best_probed
        .and_then(|f| format_probed_resolution_label(&f.status, f.probed_height, f.fps, f.is_fake_4k));
    let feed_count = feeds.len();

    Some(ChannelItem {
        id: primary.remote_id.clone(),
        number: primary.display_number.clone(),
        name: display_name,
        logo: preferred_logo,
        category_id,
        cmd: primary.cmd.clone(),
        has_archive,
        archive_duration_hours,
        canonical_id: Some(canon_id),
        epg_id: preferred_epg_id,
        feed_count,
        feeds,
        best_resolution_label,
        best_is_fake_4k,
    })
}

/// Resolves a list of `ChannelItem`s for `provider_id` against `catalog_db`, deduplicating any
/// rows that share a `canonical_channel_id` and enriching each collapsed item with its ordered
/// `feeds` array (ranked via `failover_ranker`), aggregated `has_archive`, preferred `logo` &
/// `epg_id`, and best probed resolution badge.
pub fn collapse_channels_to_canonical_sync(
    conn: &Connection,
    provider_id: &str,
    items: &[ChannelItem],
) -> Result<Vec<ChannelItem>, String> {
    if items.is_empty() {
        return Ok(Vec::new());
    }

    let remote_ids: Vec<String> = items.iter().map(|c| c.id.clone()).collect();
    let mut remote_to_canon: HashMap<String, String> = HashMap::new();
    for chunk in remote_ids.chunks(200) {
        let placeholders = std::iter::repeat("?")
            .take(chunk.len())
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            "SELECT remote_id, canonical_channel_id
             FROM provider_channels
             WHERE provider_id = ? AND remote_id IN ({placeholders})"
        );
        let mut bind = Vec::with_capacity(chunk.len() + 1);
        bind.push(rusqlite::types::Value::Text(provider_id.to_string()));
        for rid in chunk {
            bind.push(rusqlite::types::Value::Text(rid.clone()));
        }
        let mut stmt = conn
            .prepare(&sql)
            .map_err(|e| format!("Failed to resolve remote_id->canonical map: {e}"))?;
        let rows = stmt
            .query_map(params_from_iter(bind), |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })
            .map_err(|e| format!("Failed to execute remote_id->canonical map: {e}"))?;
        for row in rows {
            let (rid, cid) = row.map_err(|e| format!("Failed to read canonical map row: {e}"))?;
            remote_to_canon.insert(rid, cid);
        }
    }

    let mut unique_canon_ids: Vec<String> = Vec::new();
    let mut seen_canon: HashSet<String> = HashSet::new();
    for item in items {
        if let Some(cid) = remote_to_canon.get(&item.id) {
            if seen_canon.insert(cid.clone()) {
                unique_canon_ids.push(cid.clone());
            }
        }
    }

    let now_ts = Utc::now().timestamp();
    let feeds_map = load_canonical_feeds_map_sync(conn, &unique_canon_ids, now_ts)?;

    let mut emitted_canon: HashSet<String> = HashSet::new();
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        if let Some(cid) = remote_to_canon.get(&item.id) {
            if !emitted_canon.insert(cid.clone()) {
                continue;
            }
            if let Some((canon_name, canon_logo, feeds)) = feeds_map.get(cid) {
                if let Some(collapsed) = build_canonical_channel_item(
                    cid.clone(),
                    canon_name,
                    canon_logo.as_deref(),
                    item.category_id.clone(),
                    feeds.clone(),
                ) {
                    out.push(collapsed);
                    continue;
                }
            }
        }
        let mut fallback = item.clone();
        if fallback.canonical_id.is_none() {
            fallback.canonical_id = Some(canonical_channel_id_for(provider_id, &fallback.id));
        }
        if fallback.feed_count == 0 {
            fallback.feed_count = 1;
        }
        out.push(fallback);
    }

    Ok(out)
}

pub fn get_canonical_channel_for_remote_sync(
    conn: &Connection,
    provider_id: &str,
    remote_id: &str,
) -> Result<Option<ChannelItem>, String> {
    let canon_id: Option<String> = conn
        .query_row(
            "SELECT canonical_channel_id FROM provider_channels WHERE provider_id = ?1 AND remote_id = ?2",
            params![provider_id, remote_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| format!("Failed to resolve canonical channel for remote_id: {e}"))?;
    let Some(canon_id) = canon_id else {
        return Ok(None);
    };
    let now_ts = Utc::now().timestamp();
    let map = load_canonical_feeds_map_sync(conn, &[canon_id.clone()], now_ts)?;
    let Some((canon_name, canon_logo, feeds)) = map.get(&canon_id) else {
        return Ok(None);
    };
    Ok(build_canonical_channel_item(
        canon_id,
        canon_name,
        canon_logo.as_deref(),
        "*".to_string(),
        feeds.clone(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_channel(id: &str, name: &str) -> ChannelItem {
        ChannelItem {
            id: id.to_string(),
            number: "1".to_string(),
            name: name.to_string(),
            logo: None,
            category_id: "10".to_string(),
            cmd: "ffmpeg http://example.com/live/1.ts".to_string(),
            has_archive: true,
            archive_duration_hours: Some(72),
            canonical_id: None,
            epg_id: None,
            feed_count: 1,
            feeds: Vec::new(),
            best_resolution_label: None,
            best_is_fake_4k: false,
        }
    }

    #[test]
    fn enforces_foreign_keys_and_circular_pin_order() {
        let db = CatalogDb::open_in_memory().expect("open in-memory db");
        let mut conn = db.conn.lock().unwrap();

        upsert_provider_sync(&conn, "p1", "Provider One", "stalker", "acct-ref-1").unwrap();

        // Inserting provider_channel referencing a missing canonical_channel must fail.
        let orphan = conn.execute(
            "INSERT INTO provider_channels
                (id, provider_id, remote_id, canonical_channel_id, raw_name, created_at, updated_at)
             VALUES ('pc1', 'p1', 'r1', 'missing-canon', 'Test', 1, 1)",
            [],
        );
        assert!(orphan.is_err(), "FK constraint must reject missing canonical_channel_id");

        // Inserting canonical_channel with a non-NULL missing pinned_source_id must fail.
        let bad_pin = conn.execute(
            "INSERT INTO canonical_channels
                (id, display_name, normalized_name, pinned_source_id, created_at, updated_at)
             VALUES ('c1', 'Test', 'test', 'nonexistent-pc', 1, 1)",
            [],
        );
        assert!(bad_pin.is_err(), "FK constraint must reject missing pinned_source_id");

        // Correct order: insert canonical with pinned_source_id = NULL, insert child, then pin.
        let inserted = upsert_live_channels_sync(
            &mut conn,
            "p1",
            &[(sample_channel("100", "beIN Sports 4K"), "Sports".to_string())],
        )
        .unwrap();
        assert_eq!(inserted, 1);

        let pc_id = provider_channel_id_for("p1", "100");
        let canon_id = canonical_channel_id_for("p1", "100");

        let pinned_before: Option<String> = conn
            .query_row(
                "SELECT pinned_source_id FROM canonical_channels WHERE id = ?1",
                params![canon_id],
                |r| r.get(0),
            )
            .unwrap();
        assert!(pinned_before.is_none());

        pin_canonical_source_sync(&conn, &canon_id, Some(&pc_id)).unwrap();
        let pinned_after: Option<String> = conn
            .query_row(
                "SELECT pinned_source_id FROM canonical_channels WHERE id = ?1",
                params![canon_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(pinned_after.as_deref(), Some(pc_id.as_str()));

        // Deleting the pinned provider_channel must ON DELETE SET NULL on canonical_channels.
        conn.execute("DELETE FROM provider_channels WHERE id = ?1", params![pc_id])
            .unwrap();
        let pinned_deleted: Option<String> = conn
            .query_row(
                "SELECT pinned_source_id FROM canonical_channels WHERE id = ?1",
                params![canon_id],
                |r| r.get(0),
            )
            .unwrap();
        assert!(pinned_deleted.is_none());
    }

    #[test]
    fn enforces_unique_provider_remote_id_and_no_secret_columns() {
        let db = CatalogDb::open_in_memory().expect("open in-memory db");
        let conn = db.conn.lock().unwrap();

        let mut stmt = conn.prepare("PRAGMA table_info(providers)").unwrap();
        let cols: Vec<String> = stmt
            .query_map([], |row| row.get(1))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        for forbidden in ["password", "token", "mac_address", "mac", "secret", "signature"] {
            assert!(!cols.iter().any(|c| c.eq_ignore_ascii_case(forbidden)));
        }
        assert!(cols.iter().any(|c| c == "account_ref"));

        upsert_provider_sync(&conn, "p1", "Provider One", "xtream", "acct-1").unwrap();
        conn.execute(
            "INSERT INTO canonical_channels (id, display_name, normalized_name, pinned_source_id, created_at, updated_at)
             VALUES ('c1', 'Ch', 'ch', NULL, 1, 1)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO provider_channels (id, provider_id, remote_id, canonical_channel_id, raw_name, created_at, updated_at)
             VALUES ('pc1', 'p1', 'remote-1', 'c1', 'Ch', 1, 1)",
            [],
        )
        .unwrap();
        let dup = conn.execute(
            "INSERT INTO provider_channels (id, provider_id, remote_id, canonical_channel_id, raw_name, created_at, updated_at)
             VALUES ('pc2', 'p1', 'remote-1', 'c1', 'Ch Dup', 1, 1)",
            [],
        );
        assert!(dup.is_err(), "UNIQUE(provider_id, remote_id) must reject duplicates");
    }

    #[test]
    fn mpv_passive_telemetry_resets_failures_and_detects_fake_4k() {
        let db = CatalogDb::open_in_memory().expect("open in-memory db");
        let mut conn = db.conn.lock().unwrap();
        upsert_provider_sync(&conn, "p1", "P1", "stalker", "acct-1").unwrap();
        upsert_live_channels_sync(
            &mut conn,
            "p1",
            &[(sample_channel("42", "Cinema UHD 4K"), "Movies".to_string())],
        )
        .unwrap();
        let pc_id = provider_channel_id_for("p1", "42");

        // Pre-seed failure state.
        conn.execute(
            "INSERT INTO probe_telemetry
                (provider_channel_id, status, source, consecutive_failures, cooldown_until, last_error)
             VALUES (?1, 'dead', 'unknown', 4, 9999999999, 'timeout')",
            params![pc_id],
        )
        .unwrap();

        let written = record_mpv_passive_telemetry_sync(
            &conn,
            &PassiveProbeSnapshot {
                provider_id: "p1".to_string(),
                remote_id: "42".to_string(),
                width: 1280,
                height: Some(720),
                fps: Some(50.0),
                video_codec: Some("h264".to_string()),
                audio_codec: Some("aac".to_string()),
                bitrate_bps: Some(3_500_000),
            },
        )
        .unwrap()
        .expect("telemetry written");

        assert_eq!(written.status, "alive");
        assert_eq!(written.source, "mpv_passive");
        assert_eq!(written.consecutive_failures, 0);
        assert_eq!(written.cooldown_until, 0);
        assert_eq!(written.advertised_res, Some(2160));
        assert!(written.is_fake_4k);
    }

    #[test]
    fn infers_advertised_resolution_tokens() {
        assert_eq!(infer_advertised_res("beIN Sports 4K"), Some(2160));
        assert_eq!(infer_advertised_res("Sky Main Event UHD"), Some(2160));
        assert_eq!(infer_advertised_res("HBO FHD"), Some(1080));
        assert_eq!(infer_advertised_res("ESPN 1080p50"), Some(1080));
        assert_eq!(infer_advertised_res("BBC One HD"), Some(720));
        assert_eq!(infer_advertised_res("Local News SD"), Some(480));
        assert_eq!(infer_advertised_res("Cartoon Network"), None);
    }

    #[test]
    fn collapses_sky_cinema_greats_variants_into_single_canonical_row() {
        let db = CatalogDb::open_in_memory().expect("open in-memory db");
        let mut conn = db.conn.lock().unwrap();
        upsert_provider_sync(&conn, "p1", "Provider One", "stalker", "acct-1").unwrap();

        let ch509 = ChannelItem {
            id: "509".into(),
            number: "509".into(),
            name: "UK: SKY CINEMA GREATS 4K".into(),
            logo: None,
            category_id: "movies".into(),
            cmd: "ffmpeg http://example.com/509.ts".into(),
            has_archive: false,
            archive_duration_hours: None,
            canonical_id: None,
            epg_id: None,
            feed_count: 1,
            feeds: Vec::new(),
            best_resolution_label: None,
            best_is_fake_4k: false,
        };
        let ch510 = ChannelItem {
            id: "510".into(),
            number: "510".into(),
            name: "UK: SKY CINEMA GREATS 4K".into(),
            logo: Some("https://img.example.com/greats.png".into()),
            category_id: "movies".into(),
            cmd: "ffmpeg http://example.com/510.ts".into(),
            has_archive: true,
            archive_duration_hours: Some(72),
            canonical_id: None,
            epg_id: Some("SkyCinemaGreats.uk".into()),
            feed_count: 1,
            feeds: Vec::new(),
            best_resolution_label: None,
            best_is_fake_4k: false,
        };
        let ch525 = ChannelItem {
            id: "525".into(),
            number: "525".into(),
            name: "UK: SKY CINEMA GREATS".into(),
            logo: None,
            category_id: "movies".into(),
            cmd: "ffmpeg http://example.com/525.ts".into(),
            has_archive: false,
            archive_duration_hours: None,
            canonical_id: None,
            epg_id: None,
            feed_count: 1,
            feeds: Vec::new(),
            best_resolution_label: None,
            best_is_fake_4k: false,
        };

        let raw_items = vec![
            (ch509.clone(), "UK Movies".into()),
            (ch510.clone(), "UK Movies".into()),
            (ch525.clone(), "UK Movies".into()),
        ];
        upsert_live_channels_sync(&mut conn, "p1", &raw_items).unwrap();

        // Give 525 alive 1080p50 telemetry so failover ranker puts it first.
        record_mpv_passive_telemetry_sync(
            &conn,
            &PassiveProbeSnapshot {
                provider_id: "p1".into(),
                remote_id: "525".into(),
                width: 1920,
                height: Some(1080),
                fps: Some(50.0),
                video_codec: Some("h264".into()),
                audio_codec: Some("aac".into()),
                bitrate_bps: Some(6_000_000),
            },
        )
        .unwrap();

        let collapsed =
            collapse_channels_to_canonical_sync(&conn, "p1", &[ch509, ch510, ch525]).unwrap();
        assert_eq!(collapsed.len(), 1, "3 linked feeds must collapse to 1 canonical row");

        let row = &collapsed[0];
        assert_eq!(row.feed_count, 3);
        assert_eq!(row.feeds.len(), 3);
        assert!(row.has_archive, "has_archive must be aggregated across linked feeds");
        assert_eq!(row.archive_duration_hours, Some(72));
        assert_eq!(row.logo.as_deref(), Some("https://img.example.com/greats.png"));
        assert_eq!(row.epg_id.as_deref(), Some("SkyCinemaGreats.uk"));
        assert_eq!(row.name, "UK: SKY CINEMA GREATS");
        assert_eq!(row.best_resolution_label.as_deref(), Some("1080P50"));
        // Alive 1080p50 feed #525 must be ranked first ahead of unknown 509/510.
        assert_eq!(row.feeds[0].remote_id, "525");
        assert_eq!(row.id, "525");
        assert_eq!(row.number, "525");
        let rest_ids: Vec<&str> = row.feeds[1..].iter().map(|f| f.remote_id.as_str()).collect();
        assert!(rest_ids.contains(&"509"));
        assert!(rest_ids.contains(&"510"));
    }
}
