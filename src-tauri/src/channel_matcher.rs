use crate::catalog_db::{CatalogDb, UnmergeSummary};
use crate::channel_normalizer::{normalize_channel, NormalizedChannel};
use chrono::Utc;
use rapidfuzz::distance::jaro_winkler;
use rapidfuzz::fuzz;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap, HashSet};
use uuid::Uuid;

pub const MIN_LENGTH_RATIO: f64 = 0.65;
pub const AUTO_FUZZY_THRESHOLD: f64 = 0.94;
pub const CANDIDATE_THRESHOLD: f64 = 0.82;

const PROTECTED_TOKENS: &[&str] = &[
    "sport", "max", "extra", "xtra", "cinema", "movie", "film", "news", "kids", "music", "plus",
    "prime", "gold", "silver", "bronze", "action", "drama", "comedy", "family", "junior", "club",
    "box", "arena", "select", "ultra", "event", "events", "doc", "documentary", "discovery",
    "natgeo", "wild", "history", "science", "classic", "retro", "mix",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MatcherConfig {
    pub allow_untagged_auto_exact: bool,
}

impl Default for MatcherConfig {
    fn default() -> Self {
        Self {
            allow_untagged_auto_exact: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum MatchDecision {
    AutoExact { score: f64, reason: &'static str },
    AutoFuzzy { score: f64, reason: &'static str },
    Candidate { score: f64, reason: &'static str },
    Reject(&'static str),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MatchRunSummary {
    pub buckets_scanned: usize,
    pub pairs_compared: usize,
    pub auto_exact: usize,
    pub auto_fuzzy: usize,
    pub candidates_added: usize,
    pub skipped_rejected: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MatchCandidateDto {
    pub id: String,
    pub provider_channel_id: String,
    pub canonical_channel_id: String,
    pub score: f64,
    pub reason: Option<String>,
    pub status: String,
    pub created_at: i64,
    pub source_raw_name: String,
    pub source_group_name: String,
    pub source_provider_id: String,
    pub source_provider_name: String,
    pub source_current_canonical_id: String,
    pub target_display_name: String,
    pub target_group_name: String,
    pub target_pinned_source_id: Option<String>,
    pub target_linked_count: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CanonicalSourceDto {
    pub provider_channel_id: String,
    pub provider_id: String,
    pub provider_name: String,
    pub provider_priority: i64,
    pub remote_id: String,
    pub canonical_channel_id: String,
    pub canonical_display_name: String,
    pub raw_name: String,
    pub group_name: String,
    pub cmd: String,
    pub advertised_res: Option<i64>,
    pub is_backup_tag: bool,
    pub is_pinned: bool,
    pub status: String,
    pub height: Option<i64>,
    pub fps: Option<f64>,
    pub latency_ms: Option<i64>,
    pub consecutive_failures: i64,
    pub cooldown_until: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LinkedGroupDto {
    pub canonical_channel_id: String,
    pub display_name: String,
    pub group_name: String,
    pub pinned_source_id: Option<String>,
    pub sources: Vec<CanonicalSourceDto>,
}

#[derive(Debug, Clone, Hash, PartialEq, Eq)]
struct BucketKey {
    provider_id: String,
    digits_sig: String,
    timeshift: i32,
    lang_family: String,
}

#[derive(Debug, Clone)]
struct ChannelEntry {
    id: String,
    provider_id: String,
    canonical_channel_id: String,
    norm: NormalizedChannel,
}

#[derive(Debug, Clone)]
struct CanonicalEntry {
    id: String,
    provider_id: String,
    norm: NormalizedChannel,
}

fn genre_group_for_token(token: &str) -> Option<&'static str> {
    match token {
        "sport" | "football" | "soccer" | "basket" | "tennis" | "golf" | "racing" | "f1"
        | "fight" | "ufc" | "boxing" => Some("sport"),
        "cinema" | "movie" | "film" | "cine" => Some("cinema"),
        "news" | "info" | "infos" => Some("news"),
        "kids" | "kid" | "cartoon" | "junior" | "disney" | "nick" | "nickelodeon" | "boing"
        | "gulli" => Some("kids"),
        "music" | "mtv" | "hits" | "melody" => Some("music"),
        _ => None,
    }
}

fn genre_set(tokens: &[String]) -> HashSet<&'static str> {
    tokens
        .iter()
        .filter_map(|t| genre_group_for_token(t))
        .collect()
}

fn has_conflicting_genre(a: &[String], b: &[String]) -> bool {
    let ga = genre_set(a);
    let gb = genre_set(b);
    !ga.is_empty() && !gb.is_empty() && ga.is_disjoint(&gb)
}

fn has_unmatched_protected_token(a: &[String], b: &[String]) -> bool {
    let set_a: BTreeSet<&str> = a.iter().map(String::as_str).collect();
    let set_b: BTreeSet<&str> = b.iter().map(String::as_str).collect();
    set_a
        .symmetric_difference(&set_b)
        .any(|tok| PROTECTED_TOKENS.contains(tok))
}

fn length_ratio(a: &str, b: &str) -> f64 {
    let la = a.chars().count();
    let lb = b.chars().count();
    let max_l = la.max(lb);
    if max_l == 0 {
        return 0.0;
    }
    la.min(lb) as f64 / max_l as f64
}

fn jaccard_similarity(a: &[String], b: &[String]) -> f64 {
    let set_a: BTreeSet<&str> = a.iter().map(String::as_str).collect();
    let set_b: BTreeSet<&str> = b.iter().map(String::as_str).collect();
    let union = set_a.union(&set_b).count();
    if union == 0 {
        return 0.0;
    }
    let inter = set_a.intersection(&set_b).count();
    inter as f64 / union as f64
}

/// Evaluates a single pair of normalized channels.
///
/// Uses `rapidfuzz::fuzz::ratio` directly (instead of `RatioBatchComparator::similarity`)
/// because `rapidfuzz 0.5.0`'s batch comparator returned `0.7500` instead of `0.8571` on
/// `"1 bein sport"` vs `"1 bein max sport"`, which under-scores candidates.
fn evaluate_pair_internal(
    provider_a: &str,
    a: &NormalizedChannel,
    provider_b: &str,
    b: &NormalizedChannel,
    config: MatcherConfig,
) -> MatchDecision {
    // Hard rejects
    if provider_a != provider_b {
        return MatchDecision::Reject("cross_provider");
    }
    if a.sorted_tokens.is_empty() || b.sorted_tokens.is_empty() {
        return MatchDecision::Reject("empty_tokens");
    }
    if a.digits_sig != b.digits_sig {
        return MatchDecision::Reject("digits_sig_mismatch");
    }
    if a.timeshift != b.timeshift {
        return MatchDecision::Reject("timeshift_mismatch");
    }
    if a.lang_family != b.lang_family {
        return MatchDecision::Reject("lang_family_mismatch");
    }
    if let (Some(ra), Some(rb)) = (&a.region_tag, &b.region_tag) {
        if ra != rb {
            return MatchDecision::Reject("region_tag_mismatch");
        }
    }
    if has_conflicting_genre(&a.sorted_tokens, &b.sorted_tokens) {
        return MatchDecision::Reject("genre_conflict");
    }

    let region_asymmetric = a.region_tag.is_some() != b.region_tag.is_some();
    let lang_verified = !a.lang_family.is_empty() && !b.lang_family.is_empty();

    // Exact normalized key
    if a.normalized_name == b.normalized_name {
        if region_asymmetric {
            return MatchDecision::Candidate {
                score: 1.0,
                reason: "exact_region_asymmetric",
            };
        }
        if lang_verified {
            return MatchDecision::AutoExact {
                score: 1.0,
                reason: "exact_verified_lang",
            };
        }
        if config.allow_untagged_auto_exact {
            return MatchDecision::AutoExact {
                score: 1.0,
                reason: "exact_untagged",
            };
        }
        return MatchDecision::Candidate {
            score: 1.0,
            reason: "exact_lang_unverified",
        };
    }

    // Length ratio prefilter
    if length_ratio(&a.sorted_key, &b.sorted_key) < MIN_LENGTH_RATIO {
        return MatchDecision::Reject("length_ratio_prefilter");
    }

    let token_sort_ratio = fuzz::ratio(a.sorted_key.chars(), b.sorted_key.chars());
    let jaro_compact = jaro_winkler::normalized_similarity(a.compact.chars(), b.compact.chars());
    let jaccard = jaccard_similarity(&a.sorted_tokens, &b.sorted_tokens);
    let score = 0.55 * token_sort_ratio + 0.25 * jaro_compact + 0.20 * jaccard;

    if score < CANDIDATE_THRESHOLD {
        return MatchDecision::Reject("below_threshold");
    }

    let protected_diff = has_unmatched_protected_token(&a.sorted_tokens, &b.sorted_tokens);
    let enough_tokens = a.sorted_tokens.len() >= 2 && b.sorted_tokens.len() >= 2;

    if score >= AUTO_FUZZY_THRESHOLD
        && !protected_diff
        && lang_verified
        && enough_tokens
        && !region_asymmetric
    {
        return MatchDecision::AutoFuzzy {
            score,
            reason: "fuzzy_auto_verified",
        };
    }

    let reason = if protected_diff {
        "fuzzy_protected_token"
    } else if region_asymmetric {
        "fuzzy_region_asymmetric"
    } else if !lang_verified {
        "fuzzy_unverified_lang"
    } else if !enough_tokens {
        "fuzzy_short_name"
    } else {
        "fuzzy_candidate"
    };

    MatchDecision::Candidate { score, reason }
}

/// Public pair-evaluation helper (same-provider convenience for pure normalization tests).
pub fn evaluate_channel_pair(
    a: &NormalizedChannel,
    b: &NormalizedChannel,
    config: MatcherConfig,
) -> MatchDecision {
    evaluate_pair_internal("", a, "", b, config)
}

/// Public pair-evaluation helper enforcing strict single-provider matching.
pub fn evaluate_channel_pair_for_providers(
    provider_a: &str,
    a: &NormalizedChannel,
    provider_b: &str,
    b: &NormalizedChannel,
    config: MatcherConfig,
) -> MatchDecision {
    evaluate_pair_internal(provider_a, a, provider_b, b, config)
}

#[derive(Debug, Clone)]
struct PlannedAction {
    provider_channel_id: String,
    target_canonical_id: String,
    decision: MatchDecision,
}

fn load_normalized_from_row(
    raw_name: String,
    group_name: String,
    normalized_name: String,
    tokens_json: String,
    digits_sig: String,
    timeshift: i32,
    lang_family: String,
    region_tag: Option<String>,
    advertised_res: Option<i64>,
    is_backup_tag: i64,
    reuse_stored: bool,
) -> NormalizedChannel {
    if reuse_stored && !normalized_name.is_empty() {
        let tokens: Vec<String> = serde_json::from_str(&tokens_json).unwrap_or_default();
        if !tokens.is_empty() {
            let compact = tokens.join("");
            let mut dedup_sorted: BTreeSet<String> = BTreeSet::new();
            for t in &tokens {
                dedup_sorted.insert(t.clone());
            }
            let sorted_tokens: Vec<String> = dedup_sorted.into_iter().collect();
            let sorted_key = sorted_tokens.join(" ");
            return NormalizedChannel {
                raw_name,
                normalized_name,
                tokens,
                sorted_tokens,
                sorted_key,
                compact,
                digits_sig,
                timeshift,
                lang_family,
                region_tag,
                advertised_res,
                is_backup_tag: is_backup_tag != 0,
            };
        }
    }
    normalize_channel(&raw_name, &group_name)
}

/// Runs bucketed matching inside `spawn_blocking` and applies auto-merges and candidate inserts.
pub async fn run_channel_matching(
    db: &CatalogDb,
    config: MatcherConfig,
) -> Result<MatchRunSummary, String> {
    // Stage 1: Snapshot data from SQLite.
    let (pc_rows, canon_rows, existing_statuses, sym_rejected) = db
        .with_conn(|conn| {
            let stored_ver: Option<i64> = conn
                .query_row(
                    "SELECT value FROM catalog_meta WHERE key = 'normalizer_version'",
                    [],
                    |r| r.get::<_, String>(0),
                )
                .optional()
                .unwrap_or(None)
                .and_then(|s| s.parse::<i64>().ok());
            let reuse_stored = stored_ver == Some(crate::catalog_db::NORMALIZER_VERSION)
                || stored_ver.is_none();

            let mut pc_stmt = conn
                .prepare(
                    "SELECT id, provider_id, canonical_channel_id, raw_name, group_name, normalized_name,
                            tokens_json, digits_sig, timeshift, lang_family, region_tag,
                            advertised_res, is_backup_tag
                     FROM provider_channels
                     WHERE is_active = 1
                     ORDER BY provider_id, digits_sig, timeshift, lang_family, id",
                )
                .map_err(|e| format!("Failed to prepare provider_channels snapshot: {e}"))?;
            let pcs: Vec<ChannelEntry> = pc_stmt
                .query_map([], |r| {
                    let norm = load_normalized_from_row(
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                        r.get(7)?,
                        r.get(8)?,
                        r.get(9)?,
                        r.get(10)?,
                        r.get(11)?,
                        r.get(12)?,
                        reuse_stored,
                    );
                    Ok(ChannelEntry {
                        id: r.get(0)?,
                        provider_id: r.get(1)?,
                        canonical_channel_id: r.get(2)?,
                        norm,
                    })
                })
                .map_err(|e| format!("Failed to read provider_channels snapshot: {e}"))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| format!("Failed to map provider_channel row: {e}"))?;

            let mut c_stmt = conn
                .prepare(
                    "SELECT id, provider_id, display_name, group_name, normalized_name,
                            digits_sig, timeshift, lang_family, region_tag
                     FROM canonical_channels
                     ORDER BY provider_id, digits_sig, timeshift, lang_family, id",
                )
                .map_err(|e| format!("Failed to prepare canonical_channels snapshot: {e}"))?;
            let canons: Vec<CanonicalEntry> = c_stmt
                .query_map([], |r| {
                    let display_name: String = r.get(2)?;
                    let group_name: String = r.get::<_, Option<String>>(3)?.unwrap_or_default();
                    let normalized_name: String = r.get(4)?;
                    let digits_sig: String = r.get(5)?;
                    let timeshift: i32 = r.get(6)?;
                    let lang_family: String = r.get(7)?;
                    let region_tag: Option<String> = r.get(8)?;
                    let norm = if reuse_stored && !normalized_name.is_empty() {
                        let tokens: Vec<String> = normalized_name
                            .split_whitespace()
                            .map(ToOwned::to_owned)
                            .collect();
                        let compact = tokens.join("");
                        let mut dedup_sorted: BTreeSet<String> = BTreeSet::new();
                        for t in &tokens {
                            dedup_sorted.insert(t.clone());
                        }
                        let sorted_tokens: Vec<String> = dedup_sorted.into_iter().collect();
                        let sorted_key = sorted_tokens.join(" ");
                        NormalizedChannel {
                            raw_name: display_name,
                            normalized_name,
                            tokens,
                            sorted_tokens,
                            sorted_key,
                            compact,
                            digits_sig,
                            timeshift,
                            lang_family,
                            region_tag,
                            advertised_res: None,
                            is_backup_tag: false,
                        }
                    } else {
                        normalize_channel(&display_name, &group_name)
                    };
                    Ok(CanonicalEntry {
                        id: r.get(0)?,
                        provider_id: r.get(1)?,
                        norm,
                    })
                })
                .map_err(|e| format!("Failed to read canonical_channels snapshot: {e}"))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| format!("Failed to map canonical_channel row: {e}"))?;

            let mut m_stmt = conn
                .prepare(
                    "SELECT mc.provider_channel_id, mc.canonical_channel_id, mc.status, pc.canonical_channel_id
                     FROM match_candidates mc
                     INNER JOIN provider_channels pc ON pc.id = mc.provider_channel_id",
                )
                .map_err(|e| format!("Failed to prepare match_candidates snapshot: {e}"))?;
            let mut status_map: HashMap<(String, String), String> = HashMap::new();
            let mut sym_rejected: HashSet<(String, String)> = HashSet::new();
            let rows = m_stmt
                .query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                    ))
                })
                .map_err(|e| format!("Failed to query match_candidates snapshot: {e}"))?;
            for item in rows {
                let (pc_id, canon_id, st, pc_canon_id) =
                    item.map_err(|e| format!("Failed to read match_candidate row: {e}"))?;
                if st == "rejected" {
                    let sym = if pc_canon_id <= canon_id {
                        (pc_canon_id, canon_id.clone())
                    } else {
                        (canon_id.clone(), pc_canon_id)
                    };
                    sym_rejected.insert(sym);
                }
                status_map.insert((pc_id, canon_id), st);
            }

            Ok((pcs, canons, status_map, sym_rejected))
        })
        .await?;

    // Stage 2: Bucketed fuzzy matching in spawn_blocking.
    let (actions, summary) = tokio::task::spawn_blocking(move || {
        let mut canon_buckets: HashMap<BucketKey, Vec<CanonicalEntry>> = HashMap::new();
        for c in canon_rows {
            if c.norm.sorted_tokens.is_empty() {
                continue;
            }
            let key = BucketKey {
                provider_id: c.provider_id.clone(),
                digits_sig: c.norm.digits_sig.clone(),
                timeshift: c.norm.timeshift,
                lang_family: c.norm.lang_family.clone(),
            };
            canon_buckets.entry(key).or_default().push(c);
        }

        let mut pc_buckets: HashMap<BucketKey, Vec<ChannelEntry>> = HashMap::new();
        for pc in pc_rows {
            if pc.norm.sorted_tokens.is_empty() {
                continue;
            }
            let key = BucketKey {
                provider_id: pc.provider_id.clone(),
                digits_sig: pc.norm.digits_sig.clone(),
                timeshift: pc.norm.timeshift,
                lang_family: pc.norm.lang_family.clone(),
            };
            pc_buckets.entry(key).or_default().push(pc);
        }

        let mut actions: Vec<PlannedAction> = Vec::new();
        let mut pairs_compared = 0usize;
        let mut skipped_rejected = 0usize;
        let mut auto_exact = 0usize;
        let mut auto_fuzzy = 0usize;
        let mut candidates_added = 0usize;
        let mut auto_merged_pc: HashSet<String> = HashSet::new();
        let mut seen_sym_pairs: HashSet<(String, String)> = HashSet::new();
        // Track canonical IDs that absorbed another to avoid circular A->B and B->A merges.
        let mut absorbed_canon_ids: HashSet<String> = HashSet::new();

        let buckets_scanned = pc_buckets.len();
        for (key, pcs) in &pc_buckets {
            let Some(canons) = canon_buckets.get(key) else {
                continue;
            };
            if canons.is_empty() {
                continue;
            }

            for pc in pcs {
                if auto_merged_pc.contains(&pc.id) {
                    continue;
                }
                let mut best_auto: Option<(String, MatchDecision, f64)> = None;
                let mut pending_for_pc: Vec<(String, MatchDecision)> = Vec::new();

                for canon in canons {
                    if canon.id == pc.canonical_channel_id {
                        continue;
                    }
                    if pc.provider_id != canon.provider_id {
                        continue;
                    }
                    if absorbed_canon_ids.contains(&canon.id) {
                        continue;
                    }
                    // Symmetric dedup so we don't propose both (A->canonB) and (B->canonA)
                    let sym_key = if pc.canonical_channel_id <= canon.id {
                        (pc.canonical_channel_id.clone(), canon.id.clone())
                    } else {
                        (canon.id.clone(), pc.canonical_channel_id.clone())
                    };
                    if sym_rejected.contains(&sym_key) {
                        skipped_rejected += 1;
                        continue;
                    }
                    if let Some(prev_status) = existing_statuses.get(&(pc.id.clone(), canon.id.clone())) {
                        if prev_status == "rejected" {
                            skipped_rejected += 1;
                            continue;
                        }
                        if prev_status == "accepted" || prev_status == "auto_exact" || prev_status == "auto_fuzzy" {
                            continue;
                        }
                    }

                    pairs_compared += 1;
                    let decision = evaluate_pair_internal(
                        &pc.provider_id,
                        &pc.norm,
                        &canon.provider_id,
                        &canon.norm,
                        config,
                    );
                    match &decision {
                        MatchDecision::AutoExact { score, .. }
                        | MatchDecision::AutoFuzzy { score, .. } => {
                            let s = *score;
                            let is_better = best_auto
                                .as_ref()
                                .map(|(_, _, best_s)| s > *best_s)
                                .unwrap_or(true);
                            if is_better {
                                best_auto = Some((canon.id.clone(), decision, s));
                            }
                        }
                        MatchDecision::Candidate { .. } => {
                            if seen_sym_pairs.insert(sym_key) {
                                pending_for_pc.push((canon.id.clone(), decision));
                            }
                        }
                        MatchDecision::Reject(_) => {}
                    }
                }

                if let Some((target_canon, decision, _)) = best_auto {
                    if target_canon != pc.canonical_channel_id {
                        match decision {
                            MatchDecision::AutoExact { .. } => auto_exact += 1,
                            MatchDecision::AutoFuzzy { .. } => auto_fuzzy += 1,
                            _ => {}
                        }
                        absorbed_canon_ids.insert(pc.canonical_channel_id.clone());
                        auto_merged_pc.insert(pc.id.clone());
                        actions.push(PlannedAction {
                            provider_channel_id: pc.id.clone(),
                            target_canonical_id: target_canon,
                            decision,
                        });
                        continue;
                    }
                }

                for (target_canon, decision) in pending_for_pc {
                    candidates_added += 1;
                    actions.push(PlannedAction {
                        provider_channel_id: pc.id.clone(),
                        target_canonical_id: target_canon,
                        decision,
                    });
                }
            }
        }

        let summary = MatchRunSummary {
            buckets_scanned,
            pairs_compared,
            auto_exact,
            auto_fuzzy,
            candidates_added,
            skipped_rejected,
        };
        (actions, summary)
    })
    .await
    .map_err(|e| format!("Channel matcher blocking task failed: {e}"))?;

    if actions.is_empty() {
        return Ok(summary);
    }

    // Stage 3: Persist auto-merges and pending candidates transactionally.
    db.with_conn(move |conn| apply_planned_actions_sync(conn, &actions))
        .await?;

    Ok(summary)
}

fn apply_planned_actions_sync(
    conn: &mut Connection,
    actions: &[PlannedAction],
) -> Result<(), String> {
    let now = Utc::now().timestamp();
    let tx = conn
        .transaction()
        .map_err(|e| format!("Failed to start matcher write transaction: {e}"))?;

    // Track canonical ID redirects so transitive auto-merges (e.g. 509 -> 510, 510 -> 525)
    // ALWAYS collapse into a single surviving canonical_channel_id instead of splitting.
    let mut canon_redirects: HashMap<String, String> = HashMap::new();
    let resolve_canon = |redirects: &HashMap<String, String>, id: &str| -> String {
        let mut cur = id.to_string();
        let mut hops = 0;
        while let Some(next) = redirects.get(&cur) {
            if next == &cur || hops >= 16 {
                break;
            }
            cur = next.clone();
            hops += 1;
        }
        cur
    };

    for act in actions {
        let target_canon = resolve_canon(&canon_redirects, &act.target_canonical_id);

        // Re-check rejected status inside transaction (both directions) so we NEVER re-suggest rejected pairs.
        let existing_status: Option<String> = tx
            .query_row(
                "SELECT status FROM match_candidates
                 WHERE provider_channel_id = ?1 AND canonical_channel_id = ?2",
                params![act.provider_channel_id, target_canon],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| format!("Failed to check existing match_candidate: {e}"))?;

        if existing_status.as_deref() == Some("rejected") {
            continue;
        }

        let reverse_rejected: Option<i64> = tx
            .query_row(
                "SELECT 1
                 FROM match_candidates mc
                 INNER JOIN provider_channels pc_rej ON pc_rej.id = mc.provider_channel_id
                 INNER JOIN provider_channels pc_src ON pc_src.id = ?1
                 WHERE mc.status = 'rejected'
                   AND mc.canonical_channel_id = pc_src.canonical_channel_id
                   AND pc_rej.canonical_channel_id = ?2
                 LIMIT 1",
                params![act.provider_channel_id, target_canon],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| format!("Failed to check reverse rejected match_candidate: {e}"))?;

        if reverse_rejected.is_some() {
            continue;
        }

        match &act.decision {
            MatchDecision::AutoExact { score, reason } => {
                let old_canon: Option<String> = tx
                    .query_row(
                        "SELECT canonical_channel_id FROM provider_channels WHERE id = ?1",
                        params![act.provider_channel_id],
                        |r| r.get(0),
                    )
                    .optional()
                    .map_err(|e| format!("Failed to look up source canonical: {e}"))?;
                if let Some(old_c) = old_canon {
                    if old_c != target_canon {
                        merge_entire_canonical_into_tx(&tx, &old_c, &target_canon, now)?;
                        canon_redirects.insert(old_c, target_canon.clone());
                    }
                }
                upsert_match_candidate_tx(
                    &tx,
                    &act.provider_channel_id,
                    &target_canon,
                    *score,
                    reason,
                    "auto_exact",
                    now,
                )?;
            }
            MatchDecision::AutoFuzzy { score, reason } => {
                let old_canon: Option<String> = tx
                    .query_row(
                        "SELECT canonical_channel_id FROM provider_channels WHERE id = ?1",
                        params![act.provider_channel_id],
                        |r| r.get(0),
                    )
                    .optional()
                    .map_err(|e| format!("Failed to look up source canonical: {e}"))?;
                if let Some(old_c) = old_canon {
                    if old_c != target_canon {
                        merge_entire_canonical_into_tx(&tx, &old_c, &target_canon, now)?;
                        canon_redirects.insert(old_c, target_canon.clone());
                    }
                }
                upsert_match_candidate_tx(
                    &tx,
                    &act.provider_channel_id,
                    &target_canon,
                    *score,
                    reason,
                    "auto_fuzzy",
                    now,
                )?;
            }
            MatchDecision::Candidate { score, reason } => {
                if existing_status.is_none() {
                    upsert_match_candidate_tx(
                        &tx,
                        &act.provider_channel_id,
                        &target_canon,
                        *score,
                        reason,
                        "pending",
                        now,
                    )?;
                }
            }
            MatchDecision::Reject(_) => {}
        }
    }

    tx.commit()
        .map_err(|e| format!("Failed to commit matcher write transaction: {e}"))?;
    Ok(())
}

fn upsert_match_candidate_tx(
    tx: &rusqlite::Transaction<'_>,
    provider_channel_id: &str,
    canonical_channel_id: &str,
    score: f64,
    reason: &str,
    status: &str,
    now: i64,
) -> Result<(), String> {
    let id = format!("mc-{}", Uuid::new_v4());
    tx.execute(
        "INSERT INTO match_candidates
            (id, provider_channel_id, canonical_channel_id, score, reason, status, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT(provider_channel_id, canonical_channel_id) DO UPDATE SET
            score = excluded.score,
            reason = excluded.reason,
            status = CASE
                WHEN match_candidates.status = 'rejected' THEN 'rejected'
                ELSE excluded.status
            END",
        params![
            id,
            provider_channel_id,
            canonical_channel_id,
            score,
            reason,
            status,
            now
        ],
    )
    .map_err(|e| format!("Failed to upsert match_candidate: {e}"))?;
    Ok(())
}

fn merge_entire_canonical_into_tx(
    tx: &rusqlite::Transaction<'_>,
    old_canonical_id: &str,
    target_canonical_id: &str,
    now: i64,
) -> Result<(), String> {
    if old_canonical_id == target_canonical_id {
        return Ok(());
    }
    let (old_provider_id, old_pin): (String, Option<String>) = tx
        .query_row(
            "SELECT provider_id, pinned_source_id FROM canonical_channels WHERE id = ?1",
            params![old_canonical_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(|e| format!("Failed to inspect old canonical channel: {e}"))?
        .ok_or_else(|| format!("Source canonical channel '{old_canonical_id}' not found"))?;

    let target_provider_id: String = tx
        .query_row(
            "SELECT provider_id FROM canonical_channels WHERE id = ?1",
            params![target_canonical_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| format!("Failed to verify target canonical channel: {e}"))?
        .ok_or_else(|| format!("Target canonical channel '{target_canonical_id}' not found"))?;

    if old_provider_id != target_provider_id {
        return Err(format!(
            "Provider mismatch: cannot merge canonical channel '{old_canonical_id}' (provider '{old_provider_id}') into '{target_canonical_id}' (provider '{target_provider_id}')"
        ));
    }

    tx.execute(
        "UPDATE canonical_channels SET pinned_source_id = NULL, updated_at = ?1 WHERE id = ?2",
        params![now, old_canonical_id],
    )
    .map_err(|e| format!("Failed to clear old canonical pin: {e}"))?;

    tx.execute(
        "UPDATE provider_channels SET canonical_channel_id = ?1, updated_at = ?2 WHERE canonical_channel_id = ?3",
        params![target_canonical_id, now, old_canonical_id],
    )
    .map_err(|e| format!("Failed to reparent canonical group children: {e}"))?;

    if let Some(pin) = old_pin {
        tx.execute(
            "UPDATE canonical_channels SET pinned_source_id = ?1, updated_at = ?2
             WHERE id = ?3 AND pinned_source_id IS NULL",
            params![pin, now, target_canonical_id],
        )
        .map_err(|e| format!("Failed to transfer pin to target canonical: {e}"))?;
    }

    tx.execute(
        "DELETE FROM canonical_channels WHERE id = ?1",
        params![old_canonical_id],
    )
    .map_err(|e| format!("Failed to delete absorbed canonical channel: {e}"))?;

    Ok(())
}

fn merge_provider_channel_into_tx(
    tx: &rusqlite::Transaction<'_>,
    provider_channel_id: &str,
    target_canonical_id: &str,
    now: i64,
) -> Result<(), String> {
    let source_row: Option<(String, String)> = tx
        .query_row(
            "SELECT canonical_channel_id, provider_id FROM provider_channels WHERE id = ?1",
            params![provider_channel_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(|e| format!("Failed to look up source provider_channel: {e}"))?;

    let Some((old_canon, src_provider_id)) = source_row else {
        return Err(format!("Provider channel '{provider_channel_id}' not found"));
    };
    if old_canon == target_canonical_id {
        return Ok(());
    }

    let target_provider_id: String = tx
        .query_row(
            "SELECT provider_id FROM canonical_channels WHERE id = ?1",
            params![target_canonical_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| format!("Failed to verify target canonical channel: {e}"))?
        .ok_or_else(|| format!("Target canonical channel '{target_canonical_id}' not found"))?;

    if src_provider_id != target_provider_id {
        return Err(format!(
            "Provider mismatch: cannot merge channel '{provider_channel_id}' (provider '{src_provider_id}') into canonical channel '{target_canonical_id}' (provider '{target_provider_id}')"
        ));
    }

    // Clear pin if old canonical was pinned to this channel.
    tx.execute(
        "UPDATE canonical_channels SET pinned_source_id = NULL, updated_at = ?1
         WHERE id = ?2 AND pinned_source_id = ?3",
        params![now, old_canon, provider_channel_id],
    )
    .map_err(|e| format!("Failed to clear old pinned_source_id: {e}"))?;

    tx.execute(
        "UPDATE provider_channels SET canonical_channel_id = ?1, updated_at = ?2 WHERE id = ?3",
        params![target_canonical_id, now, provider_channel_id],
    )
    .map_err(|e| format!("Failed to reparent provider_channel: {e}"))?;

    // Clean up orphaned old canonical row if no provider_channels remain attached.
    let remaining: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM provider_channels WHERE canonical_channel_id = ?1",
            params![old_canon],
            |r| r.get(0),
        )
        .map_err(|e| format!("Failed to count remaining children: {e}"))?;
    if remaining == 0 {
        tx.execute(
            "DELETE FROM canonical_channels WHERE id = ?1",
            params![old_canon],
        )
        .map_err(|e| format!("Failed to delete orphaned canonical channel: {e}"))?;
    }

    Ok(())
}

pub fn list_match_candidates_sync(
    conn: &Connection,
    status_filter: Option<&str>,
    limit: usize,
) -> Result<Vec<MatchCandidateDto>, String> {
    let clamped = limit.clamp(1, 500) as i64;
    let status = status_filter.unwrap_or("pending").trim().to_ascii_lowercase();

    let mut stmt = conn
        .prepare(
            "SELECT
                mc.id,
                mc.provider_channel_id,
                mc.canonical_channel_id,
                mc.score,
                mc.reason,
                mc.status,
                mc.created_at,
                pc.raw_name,
                pc.group_name,
                pc.provider_id,
                COALESCE(p.name, pc.provider_id),
                pc.canonical_channel_id,
                cc.display_name,
                COALESCE(cc.group_name, ''),
                cc.pinned_source_id,
                (SELECT COUNT(*) FROM provider_channels x WHERE x.canonical_channel_id = cc.id AND x.is_active = 1)
             FROM match_candidates mc
             INNER JOIN provider_channels pc ON pc.id = mc.provider_channel_id
             INNER JOIN canonical_channels cc ON cc.id = mc.canonical_channel_id
             LEFT JOIN providers p ON p.id = pc.provider_id
             WHERE pc.provider_id = cc.provider_id
               AND (?1 = 'all' OR mc.status = ?1)
             ORDER BY mc.score DESC, mc.created_at DESC
             LIMIT ?2",
        )
        .map_err(|e| format!("Failed to prepare list_match_candidates query: {e}"))?;

    let rows = stmt
        .query_map(params![status, clamped], |r| {
            Ok(MatchCandidateDto {
                id: r.get(0)?,
                provider_channel_id: r.get(1)?,
                canonical_channel_id: r.get(2)?,
                score: r.get(3)?,
                reason: r.get(4)?,
                status: r.get(5)?,
                created_at: r.get(6)?,
                source_raw_name: r.get(7)?,
                source_group_name: r.get(8)?,
                source_provider_id: r.get(9)?,
                source_provider_name: r.get(10)?,
                source_current_canonical_id: r.get(11)?,
                target_display_name: r.get(12)?,
                target_group_name: r.get(13)?,
                target_pinned_source_id: r.get(14)?,
                target_linked_count: r.get(15)?,
            })
        })
        .map_err(|e| format!("Failed to execute list_match_candidates query: {e}"))?;

    let mut out = Vec::new();
    for item in rows {
        out.push(item.map_err(|e| format!("Failed to read match candidate row: {e}"))?);
    }
    Ok(out)
}

pub fn resolve_match_candidate_sync(
    conn: &mut Connection,
    candidate_id: &str,
    action: &str,
) -> Result<MatchCandidateDto, String> {
    let normalized_action = action.trim().to_ascii_lowercase();
    if normalized_action != "accept" && normalized_action != "reject" {
        return Err("Action must be 'accept' or 'reject'".to_string());
    }

    let now = Utc::now().timestamp();
    let tx = conn
        .transaction()
        .map_err(|e| format!("Failed to start resolve candidate tx: {e}"))?;

    let row: Option<(String, String)> = tx
        .query_row(
            "SELECT provider_channel_id, canonical_channel_id FROM match_candidates WHERE id = ?1",
            params![candidate_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(|e| format!("Failed to look up match_candidate '{candidate_id}': {e}"))?;

    let Some((pc_id, canon_id)) = row else {
        return Err(format!("Match candidate '{candidate_id}' not found"));
    };

    let next_status = if normalized_action == "accept" {
        merge_provider_channel_into_tx(&tx, &pc_id, &canon_id, now)?;
        "accepted"
    } else {
        "rejected"
    };

    tx.execute(
        "UPDATE match_candidates SET status = ?1 WHERE id = ?2",
        params![next_status, candidate_id],
    )
    .map_err(|e| format!("Failed to update match_candidate status: {e}"))?;

    tx.commit()
        .map_err(|e| format!("Failed to commit resolve candidate tx: {e}"))?;

    let mut list = list_match_candidates_sync(conn, Some("all"), 500)?;
    list.retain(|c| c.id == candidate_id);
    list.into_iter()
        .next()
        .ok_or_else(|| "Resolved candidate could not be reloaded".to_string())
}

pub fn merge_channels_sync(
    conn: &mut Connection,
    source_provider_channel_id: &str,
    target_canonical_channel_id: &str,
) -> Result<String, String> {
    let now = Utc::now().timestamp();
    let tx = conn
        .transaction()
        .map_err(|e| format!("Failed to start manual merge tx: {e}"))?;
    merge_provider_channel_into_tx(
        &tx,
        source_provider_channel_id,
        target_canonical_channel_id,
        now,
    )?;
    upsert_match_candidate_tx(
        &tx,
        source_provider_channel_id,
        target_canonical_channel_id,
        1.0,
        "manual_merge",
        "accepted",
        now,
    )?;
    tx.commit()
        .map_err(|e| format!("Failed to commit manual merge tx: {e}"))?;
    Ok(target_canonical_channel_id.to_string())
}

/// Detaches `provider_channel_id` into its own fresh canonical channel and marks
/// the previous canonical link as `rejected` so it is never re-suggested.
pub fn unmerge_channel_sync(
    conn: &mut Connection,
    provider_channel_id: &str,
) -> Result<String, String> {
    let now = Utc::now().timestamp();
    let tx = conn
        .transaction()
        .map_err(|e| format!("Failed to start unmerge tx: {e}"))?;

    let row: Option<(String, String, String)> = tx
        .query_row(
            "SELECT canonical_channel_id, raw_name, group_name FROM provider_channels WHERE id = ?1",
            params![provider_channel_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .map_err(|e| format!("Failed to look up provider_channel for unmerge: {e}"))?;

    let Some((old_canon_id, raw_name, group_name)) = row else {
        return Err(format!("Provider channel '{provider_channel_id}' not found"));
    };

    let norm = normalize_channel(&raw_name, &group_name);
    let new_canon_id = format!("canon::unmerged::{}", Uuid::new_v4());

    tx.execute(
        "INSERT INTO canonical_channels
            (id, provider_id, display_name, normalized_name, group_name, logo_url, pinned_source_id,
             digits_sig, timeshift, lang_family, region_tag, created_at, updated_at)
         SELECT ?1, pc.provider_id, pc.raw_name, ?2, pc.group_name, pc.logo_url, NULL,
                ?3, ?4, ?5, ?6, ?7, ?7
         FROM provider_channels pc
         WHERE pc.id = ?8",
        params![
            new_canon_id,
            norm.normalized_name,
            norm.digits_sig,
            norm.timeshift,
            norm.lang_family,
            norm.region_tag,
            now,
            provider_channel_id
        ],
    )
    .map_err(|e| format!("Failed to create new canonical channel on unmerge: {e}"))?;

    // Clear pin if old canonical was pinned to this detached source.
    tx.execute(
        "UPDATE canonical_channels SET pinned_source_id = NULL, updated_at = ?1
         WHERE id = ?2 AND pinned_source_id = ?3",
        params![now, old_canon_id, provider_channel_id],
    )
    .map_err(|e| format!("Failed to clear pin on unmerge: {e}"))?;

    tx.execute(
        "UPDATE provider_channels SET canonical_channel_id = ?1, updated_at = ?2 WHERE id = ?3",
        params![new_canon_id, now, provider_channel_id],
    )
    .map_err(|e| format!("Failed to detach provider_channel: {e}"))?;

    // Mark old pair as rejected so the matcher never re-suggests it.
    let mc_id = format!("mc-{}", Uuid::new_v4());
    tx.execute(
        "INSERT INTO match_candidates
            (id, provider_channel_id, canonical_channel_id, score, reason, status, created_at)
         VALUES (?1, ?2, ?3, 0.0, 'user_unmerged', 'rejected', ?4)
         ON CONFLICT(provider_channel_id, canonical_channel_id) DO UPDATE SET
            status = 'rejected',
            reason = 'user_unmerged'",
        params![mc_id, provider_channel_id, old_canon_id, now],
    )
    .map_err(|e| format!("Failed to record rejected pair on unmerge: {e}"))?;

    tx.commit()
        .map_err(|e| format!("Failed to commit unmerge tx: {e}"))?;
    Ok(new_canon_id)
}

/// Transactionally splits every merged `canonical_channels` row (`feed_count > 1`) scoped
/// to `provider_id` (or all providers when `None`) so every `provider_channel` has its own
/// standalone 1-feed `canonical_channels` row (`pinned_source_id = NULL`).
///
/// Preserves ALL `provider_channels`, `probe_telemetry`, `raw_name`, `has_catchup`, `epg_id`,
/// `logo_url`, and ALL `rejected` `match_candidates` rows (by keeping the first feed on the
/// original `canonical_channel_id` so FK cascades never remove rejected pairs).
/// Deletes non-rejected (`pending`, `accepted`, `auto_exact`, `auto_fuzzy`) `match_candidates`
/// rows for the affected provider(s).
pub fn unmerge_all_channels_sync(
    conn: &mut Connection,
    provider_id: Option<&str>,
) -> Result<UnmergeSummary, String> {
    let valid_pid = provider_id.map(str::trim).filter(|s| !s.is_empty());
    let now = Utc::now().timestamp();
    let tx = conn
        .transaction()
        .map_err(|e| format!("Failed to start unmerge_all_channels tx: {e}"))?;

    let merged_canons: Vec<(String, String)> = {
        let mut stmt = tx
            .prepare(
                "SELECT cc.id, cc.provider_id
                 FROM canonical_channels cc
                 INNER JOIN provider_channels pc ON pc.canonical_channel_id = cc.id
                 WHERE (?1 IS NULL OR cc.provider_id = ?1)
                 GROUP BY cc.id, cc.provider_id
                 HAVING COUNT(pc.id) > 1
                 ORDER BY cc.provider_id ASC, cc.id ASC",
            )
            .map_err(|e| format!("Failed to prepare merged groups lookup: {e}"))?;
        let rows = stmt
            .query_map(params![valid_pid], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })
            .map_err(|e| format!("Failed to execute merged groups lookup: {e}"))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("Failed to collect merged groups: {e}"))?;
        rows
    };

    let affected_groups = merged_canons.len();
    let mut affected_feeds = 0usize;

    // Bulk-fetch all provider_channels belonging to merged groups in one query
    // and reuse stored normalization columns when present.
    let mut pcs_by_canon: HashMap<
        String,
        Vec<(String, String, String, String, Option<String>, String, String, i32, String, Option<String>)>,
    > = HashMap::new();
    {
        let mut all_pcs_stmt = tx
            .prepare_cached(
                "SELECT pc.canonical_channel_id, pc.id, pc.provider_id, pc.raw_name, pc.group_name,
                        pc.logo_url, pc.normalized_name, pc.digits_sig, pc.timeshift,
                        pc.lang_family, pc.region_tag
                 FROM provider_channels pc
                 WHERE (?1 IS NULL OR pc.provider_id = ?1)
                 ORDER BY pc.canonical_channel_id ASC, pc.id ASC",
            )
            .map_err(|e| format!("Failed to prepare bulk provider_channels select: {e}"))?;
        let merged_set: HashSet<&str> = merged_canons.iter().map(|(cid, _)| cid.as_str()).collect();
        let rows = all_pcs_stmt
            .query_map(params![valid_pid], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, Option<String>>(5)?,
                    r.get::<_, String>(6)?,
                    r.get::<_, String>(7)?,
                    r.get::<_, i32>(8)?,
                    r.get::<_, String>(9)?,
                    r.get::<_, Option<String>>(10)?,
                ))
            })
            .map_err(|e| format!("Failed to execute bulk provider_channels select: {e}"))?;
        for row in rows {
            let (canon_id, pc_id, pc_pid, raw_name, group_name, logo_url, norm_name, digits_sig, timeshift, lang_family, region_tag) =
                row.map_err(|e| format!("Failed to read bulk provider_channel row: {e}"))?;
            if merged_set.contains(canon_id.as_str()) {
                pcs_by_canon.entry(canon_id).or_default().push((
                    pc_id,
                    pc_pid,
                    raw_name,
                    group_name,
                    logo_url,
                    norm_name,
                    digits_sig,
                    timeshift,
                    lang_family,
                    region_tag,
                ));
            }
        }
    }

    {
        let mut update_existing_canon = tx
            .prepare_cached(
                "UPDATE canonical_channels
                 SET provider_id = ?1,
                     display_name = ?2,
                     normalized_name = ?3,
                     group_name = ?4,
                     logo_url = ?5,
                     pinned_source_id = NULL,
                     digits_sig = ?6,
                     timeshift = ?7,
                     lang_family = ?8,
                     region_tag = ?9,
                     updated_at = ?10
                 WHERE id = ?11",
            )
            .map_err(|e| format!("Failed to prepare canonical reset update: {e}"))?;
        let mut insert_standalone_canon = tx
            .prepare_cached(
                "INSERT INTO canonical_channels
                    (id, provider_id, display_name, normalized_name, group_name, logo_url,
                     pinned_source_id, digits_sig, timeshift, lang_family, region_tag,
                     search_text, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL, ?7, ?8, ?9, ?10, ?11, ?12, ?12)",
            )
            .map_err(|e| format!("Failed to prepare standalone canonical insert: {e}"))?;
        let mut reparent_pc = tx
            .prepare_cached(
                "UPDATE provider_channels
                 SET canonical_channel_id = ?1,
                     updated_at = ?2
                 WHERE id = ?3",
            )
            .map_err(|e| format!("Failed to prepare provider_channel detach update: {e}"))?;

        for (canon_id, _canon_pid) in merged_canons {
            let Some(pcs) = pcs_by_canon.remove(&canon_id) else {
                continue;
            };
            for (idx, (pc_id, pc_pid, raw_name, group_name, logo_url, stored_norm, stored_digits, stored_ts, stored_lang, stored_region)) in
                pcs.into_iter().enumerate()
            {
                affected_feeds += 1;
                let (norm_name, digits_sig, timeshift, lang_family, region_tag) =
                    if !stored_norm.is_empty() {
                        (stored_norm, stored_digits, stored_ts, stored_lang, stored_region)
                    } else {
                        let norm = normalize_channel(&raw_name, &group_name);
                        (
                            norm.normalized_name,
                            norm.digits_sig,
                            norm.timeshift,
                            norm.lang_family,
                            norm.region_tag,
                        )
                    };
                if idx == 0 {
                    // Reuse original canonical_channel_id so FK cascades preserve rejected match_candidates.
                    update_existing_canon
                        .execute(params![
                            pc_pid,
                            raw_name,
                            norm_name,
                            group_name,
                            logo_url,
                            digits_sig,
                            timeshift,
                            lang_family,
                            region_tag,
                            now,
                            canon_id
                        ])
                        .map_err(|e| format!("Failed to reset canonical channel '{canon_id}': {e}"))?;
                } else {
                    let new_canon_id = format!("canon::unmerged::{}", Uuid::new_v4());
                    let cc_search_text = crate::catalog_db::normalize_search_text(&raw_name);
                    insert_standalone_canon
                        .execute(params![
                            new_canon_id,
                            pc_pid,
                            raw_name,
                            norm_name,
                            group_name,
                            logo_url,
                            digits_sig,
                            timeshift,
                            lang_family,
                            region_tag,
                            cc_search_text,
                            now
                        ])
                        .map_err(|e| format!("Failed to insert standalone canonical channel: {e}"))?;
                    reparent_pc
                        .execute(params![new_canon_id, now, pc_id])
                        .map_err(|e| format!("Failed to detach provider_channel '{pc_id}': {e}"))?;
                }
            }
        }
    }

    // Delete pending / accepted (and auto_exact / auto_fuzzy) match_candidates for affected provider(s),
    // preserving all 'rejected' rows.
    tx.execute(
        "DELETE FROM match_candidates
         WHERE status != 'rejected'
           AND (
               ?1 IS NULL
               OR EXISTS (
                   SELECT 1 FROM provider_channels pc
                   WHERE pc.id = match_candidates.provider_channel_id
                     AND pc.provider_id = ?1
               )
           )",
        params![valid_pid],
    )
    .map_err(|e| format!("Failed to clear non-rejected match_candidates: {e}"))?;

    tx.commit()
        .map_err(|e| format!("Failed to commit unmerge_all_channels tx: {e}"))?;

    Ok(UnmergeSummary {
        affected_groups,
        affected_feeds,
        setting_enabled: false,
    })
}

pub fn list_linked_groups_sync(conn: &Connection, limit: usize) -> Result<Vec<LinkedGroupDto>, String> {
    let clamped = limit.clamp(1, 300) as i64;
    let mut group_stmt = conn
        .prepare(
            "SELECT cc.id, cc.display_name, COALESCE(cc.group_name, ''), cc.pinned_source_id
             FROM canonical_channels cc
             INNER JOIN provider_channels pc ON pc.canonical_channel_id = cc.id AND pc.is_active = 1
             GROUP BY cc.id
             HAVING COUNT(pc.id) >= 2
             ORDER BY COUNT(pc.id) DESC, cc.display_name ASC
             LIMIT ?1",
        )
        .map_err(|e| format!("Failed to prepare linked groups query: {e}"))?;

    let groups: Vec<(String, String, String, Option<String>)> = group_stmt
        .query_map(params![clamped], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })
        .map_err(|e| format!("Failed to query linked groups: {e}"))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("Failed to read linked group row: {e}"))?;

    let mut out = Vec::with_capacity(groups.len());
    for (cid, display_name, group_name, pinned_source_id) in groups {
        let sources = get_canonical_sources_sync(conn, &cid)?;
        out.push(LinkedGroupDto {
            canonical_channel_id: cid,
            display_name,
            group_name,
            pinned_source_id,
            sources,
        });
    }
    Ok(out)
}

pub fn get_canonical_sources_sync(
    conn: &Connection,
    canonical_channel_id: &str,
) -> Result<Vec<CanonicalSourceDto>, String> {
    let mut stmt = conn
        .prepare(
            "SELECT
                pc.id,
                pc.provider_id,
                COALESCE(p.name, pc.provider_id),
                COALESCE(p.priority, 100),
                pc.remote_id,
                pc.canonical_channel_id,
                cc.display_name,
                pc.raw_name,
                pc.group_name,
                pc.cmd,
                pc.advertised_res,
                pc.is_backup_tag,
                CASE WHEN cc.pinned_source_id = pc.id THEN 1 ELSE 0 END,
                COALESCE(pt.status, 'unknown'),
                pt.height,
                pt.fps,
                pt.latency_ms,
                COALESCE(pt.consecutive_failures, 0),
                COALESCE(pt.cooldown_until, 0)
             FROM provider_channels pc
             INNER JOIN canonical_channels cc ON cc.id = pc.canonical_channel_id
             LEFT JOIN providers p ON p.id = pc.provider_id
             LEFT JOIN probe_telemetry pt ON pt.provider_channel_id = pc.id
             WHERE pc.canonical_channel_id = ?1 AND pc.is_active = 1
             ORDER BY is_backup_tag ASC, COALESCE(pt.height, 0) DESC, pc.id ASC",
        )
        .map_err(|e| format!("Failed to prepare canonical sources query: {e}"))?;

    let rows = stmt
        .query_map(params![canonical_channel_id], |r| {
            Ok(CanonicalSourceDto {
                provider_channel_id: r.get(0)?,
                provider_id: r.get(1)?,
                provider_name: r.get(2)?,
                provider_priority: r.get(3)?,
                remote_id: r.get(4)?,
                canonical_channel_id: r.get(5)?,
                canonical_display_name: r.get(6)?,
                raw_name: r.get(7)?,
                group_name: r.get(8)?,
                cmd: r.get(9)?,
                advertised_res: r.get(10)?,
                is_backup_tag: r.get::<_, i64>(11)? != 0,
                is_pinned: r.get::<_, i64>(12)? != 0,
                status: r.get(13)?,
                height: r.get(14)?,
                fps: r.get(15)?,
                latency_ms: r.get(16)?,
                consecutive_failures: r.get(17)?,
                cooldown_until: r.get(18)?,
            })
        })
        .map_err(|e| format!("Failed to execute canonical sources query: {e}"))?;

    let mut out = Vec::new();
    for item in rows {
        out.push(item.map_err(|e| format!("Failed to read canonical source row: {e}"))?);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog_db::{
        collapse_channels_to_canonical_sync, provider_channel_id_for, upsert_live_channels_sync,
        upsert_live_channels_with_options_sync, upsert_provider_sync,
    };
    use crate::models::ChannelItem;

    fn norm(name: &str, group: &str) -> NormalizedChannel {
        normalize_channel(name, group)
    }

    #[test]
    fn bein_4k_h265_50fps_matches_bein_01_fhd() {
        let a = norm("beIN Sports 1 4K H265 50FPS", "AR Sports");
        let b = norm("beIN Sport 01 FHD", "AR Sports");
        let decision = evaluate_channel_pair(&a, &b, MatcherConfig::default());
        assert!(
            matches!(decision, MatchDecision::AutoExact { .. }),
            "expected AutoExact, got {decision:?}"
        );
    }

    #[test]
    fn rejects_canal_sport_vs_cinema() {
        let a = norm("FR | Canal+ Sport", "");
        let b = norm("FR | Canal+ Cinema", "");
        let decision = evaluate_channel_pair(&a, &b, MatcherConfig::default());
        assert!(
            matches!(decision, MatchDecision::Reject("genre_conflict")),
            "expected genre_conflict reject, got {decision:?}"
        );
    }

    #[test]
    fn rejects_sports_1_vs_sports_2() {
        let a = norm("UK | Sports 1", "");
        let b = norm("UK | Sports 2", "");
        let decision = evaluate_channel_pair(&a, &b, MatcherConfig::default());
        assert!(
            matches!(decision, MatchDecision::Reject("digits_sig_mismatch")),
            "expected digits_sig_mismatch reject, got {decision:?}"
        );
    }

    #[test]
    fn rejects_bbc_one_vs_bbc_one_plus_1() {
        let a = norm("UK | BBC One", "");
        let b = norm("UK | BBC One +1", "");
        let decision = evaluate_channel_pair(&a, &b, MatcherConfig::default());
        assert!(
            matches!(decision, MatchDecision::Reject("timeshift_mismatch")),
            "expected timeshift_mismatch reject, got {decision:?}"
        );
    }

    #[test]
    fn rejects_tn_watania_vs_ma_watania() {
        let a = norm("TN | Watania 1", "");
        let b = norm("MA | Watania 1", "");
        let decision = evaluate_channel_pair(&a, &b, MatcherConfig::default());
        assert!(
            matches!(decision, MatchDecision::Reject("region_tag_mismatch")),
            "expected region_tag_mismatch reject, got {decision:?}"
        );
    }

    #[test]
    fn rejects_fr_eurosport_vs_uk_eurosport() {
        let a = norm("FR | Eurosport 1", "");
        let b = norm("UK | Eurosport 1", "");
        let decision = evaluate_channel_pair(&a, &b, MatcherConfig::default());
        assert!(
            matches!(decision, MatchDecision::Reject("lang_family_mismatch")),
            "expected lang_family_mismatch reject, got {decision:?}"
        );
    }

    #[test]
    fn bein_sports_1_vs_max_is_candidate() {
        let a = norm("beIN Sports 1", "AR Sports");
        let b = norm("beIN Sports 1 Max", "AR Sports");
        let decision = evaluate_channel_pair(&a, &b, MatcherConfig::default());
        assert!(
            matches!(decision, MatchDecision::Candidate { score, .. } if (0.82..0.94).contains(&score)),
            "expected Candidate in [0.82, 0.94), got {decision:?}"
        );
    }

    #[test]
    fn generic_ar_vs_tn_is_candidate_not_auto_merged_or_rejected() {
        let ar = norm("AR | Watania 1", "");
        let tn = norm("TN | Watania 1", "");
        assert_eq!(ar.lang_family, "ar");
        assert_eq!(tn.lang_family, "ar");
        assert_eq!(ar.region_tag, None);
        assert_eq!(tn.region_tag.as_deref(), Some("tn"));
        let decision = evaluate_channel_pair(&ar, &tn, MatcherConfig::default());
        assert!(
            matches!(decision, MatchDecision::Candidate { reason: "exact_region_asymmetric", .. }),
            "generic AR | vs TN | must be Candidate (not auto-merged or rejected), got {decision:?}"
        );
    }

    #[test]
    fn rejected_pairs_stay_rejected_across_rematches() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let db = CatalogDb::open_in_memory().expect("open in-memory db");
            db.with_conn(|conn| {
                upsert_provider_sync(conn, "p1", "Provider 1", "stalker", "a1")?;
                upsert_live_channels_sync(
                    conn,
                    "p1",
                    &[
                        (
                            ChannelItem {
                                id: "1".into(),
                                number: "1".into(),
                                name: "AR | beIN Sports 1".into(),
                                logo: None,
                                category_id: "1".into(),
                                cmd: "http://p1/1.ts".into(),
                                has_archive: false,
                                archive_duration_hours: None,
                                canonical_id: None,
                                epg_id: None,
                                feed_count: 1,
                                feeds: Vec::new(),
                                best_resolution_label: None,
                                best_is_fake_4k: false,
                            },
                            "AR Sports".into(),
                        ),
                        (
                            ChannelItem {
                                id: "2".into(),
                                number: "2".into(),
                                name: "AR | beIN Sports 1 Max".into(),
                                logo: None,
                                category_id: "1".into(),
                                cmd: "http://p1/2.ts".into(),
                                has_archive: false,
                                archive_duration_hours: None,
                                canonical_id: None,
                                epg_id: None,
                                feed_count: 1,
                                feeds: Vec::new(),
                                best_resolution_label: None,
                                best_is_fake_4k: false,
                            },
                            "AR Sports".into(),
                        ),
                    ],
                )?;
                Ok(())
            })
            .await
            .unwrap();

            let first = run_channel_matching(&db, MatcherConfig::default())
                .await
                .unwrap();
            assert_eq!(first.candidates_added, 1);

            let pending = db
                .with_conn(|conn| list_match_candidates_sync(conn, Some("pending"), 50))
                .await
                .unwrap();
            assert_eq!(pending.len(), 1);
            let mc_id = pending[0].id.clone();

            let rejected = db
                .with_conn(move |conn| resolve_match_candidate_sync(conn, &mc_id, "reject"))
                .await
                .unwrap();
            assert_eq!(rejected.status, "rejected");

            // Re-run matcher: rejected pair MUST NOT reappear as pending.
            let second = run_channel_matching(&db, MatcherConfig::default())
                .await
                .unwrap();
            assert_eq!(second.candidates_added, 0);
            assert!(second.skipped_rejected >= 1);

            let pending_after = db
                .with_conn(|conn| list_match_candidates_sync(conn, Some("pending"), 50))
                .await
                .unwrap();
            assert!(pending_after.is_empty());

            // Verify unmerge marks previous link as rejected and clears pin.
            let p1_pc = provider_channel_id_for("p1", "1");
            let p2_pc = provider_channel_id_for("p1", "2");
            let canon_p1 = format!("canon::p1::1");
            db.with_conn(move |conn| {
                merge_channels_sync(conn, &p2_pc, &canon_p1)?;
                crate::catalog_db::pin_canonical_source_sync(conn, &canon_p1, Some(&p2_pc))?;
                let unmerged_canon = unmerge_channel_sync(conn, &p2_pc)?;
                assert_ne!(unmerged_canon, canon_p1);
                let pin_after: Option<String> = conn
                    .query_row(
                        "SELECT pinned_source_id FROM canonical_channels WHERE id = ?1",
                        params![canon_p1],
                        |r| r.get(0),
                    )
                    .map_err(|e| e.to_string())?;
                assert!(pin_after.is_none());
                let status_after: String = conn
                    .query_row(
                        "SELECT status FROM match_candidates WHERE provider_channel_id = ?1 AND canonical_channel_id = ?2",
                        params![p2_pc, canon_p1],
                        |r| r.get(0),
                    )
                    .map_err(|e| e.to_string())?;
                assert_eq!(status_after, "rejected");
                let _ = p1_pc;
                Ok(())
            })
            .await
            .unwrap();
        });
    }

    #[test]
    fn rejects_cross_provider_matching_and_manual_merge() {
        let a = norm("AR | beIN Sports 1 4K", "AR Sports");
        let b = norm("AR | beIN Sports 1 FHD", "AR Sports");
        let cross = evaluate_channel_pair_for_providers("p1", &a, "p2", &b, MatcherConfig::default());
        assert_eq!(cross, MatchDecision::Reject("cross_provider"));

        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let db = CatalogDb::open_in_memory().expect("open in-memory db");
            db.with_conn(|conn| {
                upsert_provider_sync(conn, "p1", "Provider 1", "stalker", "a1")?;
                upsert_provider_sync(conn, "p2", "Provider 2", "xtream", "a2")?;
                let mk_ch = |id: &str| ChannelItem {
                    id: id.into(),
                    number: id.into(),
                    name: "AR | beIN Sports 1".into(),
                    logo: None,
                    category_id: "1".into(),
                    cmd: "http://example.com/1.ts".into(),
                    has_archive: false,
                    archive_duration_hours: None,
                    canonical_id: None,
                    epg_id: None,
                    feed_count: 1,
                    feeds: Vec::new(),
                    best_resolution_label: None,
                    best_is_fake_4k: false,
                };
                upsert_live_channels_sync(conn, "p1", &[(mk_ch("1"), "AR Sports".into())])?;
                upsert_live_channels_sync(conn, "p2", &[(mk_ch("1"), "AR Sports".into())])?;
                Ok(())
            })
            .await
            .unwrap();

            let summary = run_channel_matching(&db, MatcherConfig::default()).await.unwrap();
            assert_eq!(summary.pairs_compared, 0);
            assert_eq!(summary.auto_exact, 0);
            assert_eq!(summary.candidates_added, 0);

            db.with_conn(|conn| {
                let pc_p2 = provider_channel_id_for("p2", "1");
                let err = merge_channels_sync(conn, &pc_p2, "canon::p1::1")
                    .expect_err("cross-provider merge_channels must fail");
                assert!(err.to_lowercase().contains("provider mismatch"));
                Ok(())
            })
            .await
            .unwrap();
        });
    }

    #[test]
    fn merges_be_la_une_fhd_hd_sd_with_mixed_metadata() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let db = CatalogDb::open_in_memory().expect("open in-memory db");
            let items: Vec<(ChannelItem, String)> = vec![
                (
                    ChannelItem {
                        id: "3".into(),
                        number: "3".into(),
                        name: "BE| LA UNE FHD".into(),
                        logo: None,
                        category_id: "cat-be".into(),
                        cmd: "http://p1/3.ts".into(),
                        has_archive: false,
                        archive_duration_hours: None,
                        canonical_id: None,
                        epg_id: Some("laune.be".into()),
                        feed_count: 1,
                        feeds: Vec::new(),
                        best_resolution_label: None,
                        best_is_fake_4k: false,
                    },
                    "BELGIUM".into(),
                ),
                (
                    ChannelItem {
                        id: "4".into(),
                        number: "4".into(),
                        name: "BE| LA UNE HD".into(),
                        logo: Some("https://img.example.com/la-une.png".into()),
                        category_id: "cat-fr".into(),
                        cmd: "http://p1/4.ts".into(),
                        has_archive: true,
                        archive_duration_hours: Some(48),
                        canonical_id: None,
                        epg_id: None,
                        feed_count: 1,
                        feeds: Vec::new(),
                        best_resolution_label: None,
                        best_is_fake_4k: false,
                    },
                    "BE| GENERAL".into(),
                ),
                (
                    ChannelItem {
                        id: "5".into(),
                        number: "5".into(),
                        name: "BE| LA UNE SD".into(),
                        logo: Some("".into()),
                        category_id: "cat-sd".into(),
                        cmd: "http://p1/5.ts".into(),
                        has_archive: false,
                        archive_duration_hours: None,
                        canonical_id: None,
                        epg_id: None,
                        feed_count: 1,
                        feeds: Vec::new(),
                        best_resolution_label: None,
                        best_is_fake_4k: false,
                    },
                    "FRANCOPHONE".into(),
                ),
            ];

            db.with_conn(move |conn| {
                upsert_provider_sync(conn, "p1", "Provider 1", "stalker", "a1")?;
                // Insert with auto_merge=false to simulate pre-existing split rows in SQLite.
                upsert_live_channels_with_options_sync(conn, "p1", &items, false, false)?;
                // Corrupt normalized_name on row 3 to simulate stale pre-fix DB rows.
                conn.execute(
                    "UPDATE provider_channels
                     SET normalized_name = 'be la une fhd', lang_family = '', region_tag = NULL
                     WHERE provider_id = 'p1' AND remote_id = '3'",
                    [],
                )
                .map_err(|e| e.to_string())?;
                // Attach probe telemetry to feed 4 to verify telemetry is preserved.
                conn.execute(
                    "INSERT INTO probe_telemetry
                        (provider_channel_id, status, width, height, fps, source, last_probed_at, last_alive_at)
                     VALUES (?1, 'alive', 1280, 720, 50.0, 'mpv_passive', 100, 100)",
                    params![provider_channel_id_for("p1", "4")],
                )
                .map_err(|e| e.to_string())?;
                Ok(())
            })
            .await
            .unwrap();

            let renorm = db.renormalize_catalog_if_needed().await.unwrap();
            assert!(renorm, "expected initial normalizer version migration to run");

            let summary = run_channel_matching(&db, MatcherConfig::default())
                .await
                .unwrap();
            assert!(summary.auto_exact >= 2, "expected exact auto-merges, got {summary:?}");

            let collapsed = db
                .with_conn(|conn| {
                    let probe_count: i64 = conn
                        .query_row("SELECT COUNT(*) FROM probe_telemetry WHERE status = 'alive'", [], |r| r.get(0))
                        .map_err(|e| e.to_string())?;
                    assert_eq!(probe_count, 1, "probe_telemetry must be preserved");
                    let raw = vec![
                        ChannelItem {
                            id: "3".into(),
                            number: "3".into(),
                            name: "BE| LA UNE FHD".into(),
                            logo: None,
                            category_id: "cat-be".into(),
                            cmd: "http://p1/3.ts".into(),
                            has_archive: false,
                            archive_duration_hours: None,
                            canonical_id: None,
                            epg_id: Some("laune.be".into()),
                            feed_count: 1,
                            feeds: Vec::new(),
                            best_resolution_label: None,
                            best_is_fake_4k: false,
                        },
                        ChannelItem {
                            id: "4".into(),
                            number: "4".into(),
                            name: "BE| LA UNE HD".into(),
                            logo: Some("https://img.example.com/la-une.png".into()),
                            category_id: "cat-fr".into(),
                            cmd: "http://p1/4.ts".into(),
                            has_archive: true,
                            archive_duration_hours: Some(48),
                            canonical_id: None,
                            epg_id: None,
                            feed_count: 1,
                            feeds: Vec::new(),
                            best_resolution_label: None,
                            best_is_fake_4k: false,
                        },
                        ChannelItem {
                            id: "5".into(),
                            number: "5".into(),
                            name: "BE| LA UNE SD".into(),
                            logo: None,
                            category_id: "cat-sd".into(),
                            cmd: "http://p1/5.ts".into(),
                            has_archive: false,
                            archive_duration_hours: None,
                            canonical_id: None,
                            epg_id: None,
                            feed_count: 1,
                            feeds: Vec::new(),
                            best_resolution_label: None,
                            best_is_fake_4k: false,
                        },
                    ];
                    collapse_channels_to_canonical_sync(conn, "p1", &raw)
                })
                .await
                .unwrap();

            assert_eq!(collapsed.len(), 1, "expected 1 collapsed row, got {collapsed:?}");
            let row = &collapsed[0];
            assert_eq!(row.feed_count, 3);
            assert!(row.has_archive, "expected aggregated has_archive = true");
            assert_eq!(
                row.logo.as_deref(),
                Some("https://img.example.com/la-une.png"),
                "expected non-empty aggregated logo_url"
            );
        });
    }

    #[test]
    fn merges_three_split_sky_cinema_greats_into_single_canonical_id() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let db = CatalogDb::open_in_memory().expect("open in-memory db");
            db.with_conn(|conn| {
                upsert_provider_sync(conn, "p1", "Provider 1", "stalker", "a1")?;
                // Simulate pre-existing split rows in catalog.db
                for (id, name) in [
                    ("509", "UK: SKY CINEMA GREATS 4K"),
                    ("510", "UK: SKY CINEMA GREATS 4K"),
                    ("525", "UK: SKY CINEMA GREATS"),
                ] {
                    let norm = normalize_channel(name, "UK Movies");
                    let tokens_json = serde_json::to_string(&norm.tokens).unwrap();
                    let cid = format!("canon::p1::{id}");
                    let pcid = provider_channel_id_for("p1", id);
                    conn.execute(
                        "INSERT INTO canonical_channels
                            (id, provider_id, display_name, normalized_name, group_name, digits_sig, timeshift, lang_family, region_tag, created_at, updated_at)
                         VALUES (?1, 'p1', ?2, ?3, 'UK Movies', ?4, ?5, ?6, ?7, 1, 1)",
                        params![cid, name, norm.normalized_name, norm.digits_sig, norm.timeshift, norm.lang_family, norm.region_tag],
                    )
                    .map_err(|e| e.to_string())?;
                    conn.execute(
                        "INSERT INTO provider_channels
                            (id, provider_id, remote_id, canonical_channel_id, raw_name, group_name, cmd, is_active,
                             normalized_name, tokens_json, digits_sig, timeshift, lang_family, region_tag, display_number, created_at, updated_at)
                         VALUES (?1, 'p1', ?2, ?3, ?4, 'UK Movies', 'http://p1/x.ts', 1, ?5, ?6, ?7, ?8, ?9, ?10, ?2, 1, 1)",
                        params![pcid, id, cid, name, norm.normalized_name, tokens_json, norm.digits_sig, norm.timeshift, norm.lang_family, norm.region_tag],
                    )
                    .map_err(|e| e.to_string())?;
                }
                Ok(())
            })
            .await
            .unwrap();

            let summary = run_channel_matching(&db, MatcherConfig::default())
                .await
                .unwrap();
            assert!(summary.auto_exact >= 2, "expected exact auto-merges, got {summary:?}");

            let (canon_count, unique_pc_canons): (i64, i64) = db
                .with_conn(|conn| {
                    let c: i64 = conn
                        .query_row("SELECT COUNT(*) FROM canonical_channels", [], |r| r.get(0))
                        .map_err(|e| e.to_string())?;
                    let u: i64 = conn
                        .query_row(
                            "SELECT COUNT(DISTINCT canonical_channel_id) FROM provider_channels WHERE is_active = 1",
                            [],
                            |r| r.get(0),
                        )
                        .map_err(|e| e.to_string())?;
                    Ok((c, u))
                })
                .await
                .unwrap();
            assert_eq!(canon_count, 1, "all 3 feeds must collapse to 1 canonical_channel");
            assert_eq!(unique_pc_canons, 1, "all 3 provider_channels must share 1 canonical_channel_id");
        });
    }

    #[test]
    fn unmerge_all_channels_splits_three_feeds_and_preserves_telemetry_and_rejected() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let db = CatalogDb::open_in_memory().expect("open in-memory db");
            db.with_conn(|conn| {
                upsert_provider_sync(conn, "p1", "Provider 1", "stalker", "a1")?;

                let mk_ch = |id: &str, name: &str| ChannelItem {
                    id: id.into(),
                    number: id.into(),
                    name: name.into(),
                    logo: Some(format!("https://img.example.com/{id}.png")),
                    category_id: "1".into(),
                    cmd: format!("http://p1/{id}.ts"),
                    has_archive: true,
                    archive_duration_hours: Some(24),
                    canonical_id: None,
                    epg_id: Some(format!("epg-{id}")),
                    feed_count: 1,
                    feeds: Vec::new(),
                    best_resolution_label: None,
                    best_is_fake_4k: false,
                };
                upsert_live_channels_sync(
                    conn,
                    "p1",
                    &[
                        (mk_ch("509", "UK: SKY CINEMA GREATS 4K"), "UK Movies".into()),
                        (mk_ch("510", "UK: SKY CINEMA GREATS 4K"), "UK Movies".into()),
                        (mk_ch("525", "UK: SKY CINEMA GREATS"), "UK Movies".into()),
                    ],
                )?;

                // Seed telemetry for all 3 feeds.
                for id in ["509", "510", "525"] {
                    crate::catalog_db::record_mpv_passive_telemetry_sync(
                        conn,
                        &crate::catalog_db::PassiveProbeSnapshot {
                            provider_id: "p1".into(),
                            remote_id: id.into(),
                            width: 1920,
                            height: Some(1080),
                            fps: Some(50.0),
                            video_codec: Some("h264".into()),
                            audio_codec: Some("aac".into()),
                            bitrate_bps: None,
                        },
                    )?;
                }

                // Pin #525 and record rejected, accepted, and pending candidates.
                let shared_canon: String = conn
                    .query_row(
                        "SELECT canonical_channel_id FROM provider_channels WHERE id = 'p1::509'",
                        [],
                        |r| r.get(0),
                    )
                    .map_err(|e| e.to_string())?;
                crate::catalog_db::pin_canonical_source_sync(conn, &shared_canon, Some("p1::525"))?;
                conn.execute(
                    "INSERT INTO match_candidates (id, provider_channel_id, canonical_channel_id, score, reason, status, created_at)
                     VALUES ('mc-rej', 'p1::509', ?1, 0.5, 'user_unmerged', 'rejected', 1),
                            ('mc-acc', 'p1::510', ?1, 1.0, 'manual_merge', 'accepted', 1),
                            ('mc-pen', 'p1::525', ?1, 0.9, 'fuzzy_candidate', 'pending', 1)",
                    params![shared_canon],
                )
                .map_err(|e| e.to_string())?;

                let summary = unmerge_all_channels_sync(conn, Some("p1"))?;
                assert_eq!(summary.affected_groups, 1);
                assert_eq!(summary.affected_feeds, 3);
                assert!(!summary.setting_enabled);

                let distinct_canons: i64 = conn
                    .query_row(
                        "SELECT COUNT(DISTINCT canonical_channel_id) FROM provider_channels WHERE provider_id = 'p1'",
                        [],
                        |r| r.get(0),
                    )
                    .map_err(|e| e.to_string())?;
                assert_eq!(distinct_canons, 3, "all 3 feeds must have standalone canonical rows");

                let pins_left: i64 = conn
                    .query_row(
                        "SELECT COUNT(*) FROM canonical_channels WHERE pinned_source_id IS NOT NULL",
                        [],
                        |r| r.get(0),
                    )
                    .map_err(|e| e.to_string())?;
                assert_eq!(pins_left, 0);

                let tel_left: i64 = conn
                    .query_row("SELECT COUNT(*) FROM probe_telemetry", [], |r| r.get(0))
                    .map_err(|e| e.to_string())?;
                assert_eq!(tel_left, 3, "all probe_telemetry rows must be preserved");

                let rej_left: i64 = conn
                    .query_row(
                        "SELECT COUNT(*) FROM match_candidates WHERE status = 'rejected'",
                        [],
                        |r| r.get(0),
                    )
                    .map_err(|e| e.to_string())?;
                assert_eq!(rej_left, 1, "rejected match_candidates must be preserved");

                let non_rej_left: i64 = conn
                    .query_row(
                        "SELECT COUNT(*) FROM match_candidates WHERE status != 'rejected'",
                        [],
                        |r| r.get(0),
                    )
                    .map_err(|e| e.to_string())?;
                assert_eq!(non_rej_left, 0, "pending/accepted match_candidates must be deleted");
                Ok(())
            })
            .await
            .unwrap();
        });
    }
}
