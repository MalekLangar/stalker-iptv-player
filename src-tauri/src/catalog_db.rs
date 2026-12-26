use crate::category_normalizer::{normalize_category, LINK_ORIGIN_AUTO_EXACT};
use crate::channel_normalizer::{fold_nfd, normalize_channel};
use crate::failover_ranker::{rank_candidates, FailoverCandidate};
use crate::models::{ChannelAudioPrefs, ChannelFeedDto, ChannelItem, PagedChannelResponse, ProviderType};
use crate::smart_collections::seed_builtin_collections;
use chrono::Utc;
use rusqlite::{params, params_from_iter, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

pub const CATALOG_DB_FILENAME: &str = "catalog.db";
pub const NORMALIZER_VERSION: i64 = 2;
pub const SCHEMA_PERF_VERSION: &str = "5";
const SCHEMA_PERF_VERSION_KEY: &str = "schema_perf_version";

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

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UnifiedCategorySummary {
    pub id: i64,
    pub provider_id: String,
    pub scope: String,
    pub display_name: String,
    pub normalized_key: String,
    pub region_tag: Option<String>,
    pub genre_key: Option<String>,
    pub sort_order: i64,
    pub hidden: bool,
    pub is_custom: bool,
    pub canonical_channel_count: usize,
    pub raw_group_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UnmergeSummary {
    pub affected_groups: usize,
    pub affected_feeds: usize,
    pub setting_enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProviderCategoryRow {
    pub id: i64,
    pub provider_id: String,
    pub scope: String,
    pub raw_group: String,
    pub normalized_key: String,
    pub region_tag: Option<String>,
    pub genre_key: Option<String>,
    pub canonical_category_id: Option<i64>,
    pub canonical_display_name: Option<String>,
    pub link_origin: String,
    pub hidden: bool,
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
        let current_ver: Option<String> = conn
            .query_row(
                "SELECT value FROM catalog_meta WHERE key = ?1",
                params![SCHEMA_PERF_VERSION_KEY],
                |r| r.get(0),
            )
            .optional()
            .unwrap_or(None);
        if current_ver.as_deref() != Some(SCHEMA_PERF_VERSION) {
            migrate_phase2_schema(&conn)?;
            migrate_channel_provider_scope_schema(&conn)?;
            migrate_category_unifier_schema(&conn)?;
            migrate_audio_prefs_schema(&conn)?;
            migrate_search_and_perf_schema(&conn)?;
            crate::custom_epg::migrate_custom_epg_schema(&conn)?;
            seed_builtin_collections(&conn)?;
            let _ = conn.execute(
                "INSERT INTO catalog_meta (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![SCHEMA_PERF_VERSION_KEY, SCHEMA_PERF_VERSION],
            );
        }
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
        migrate_channel_provider_scope_schema(&conn)?;
        migrate_category_unifier_schema(&conn)?;
        migrate_audio_prefs_schema(&conn)?;
        migrate_search_and_perf_schema(&conn)?;
        crate::custom_epg::migrate_custom_epg_schema(&conn)?;
        seed_builtin_collections(&conn)?;
        let _ = conn.execute(
            "INSERT INTO catalog_meta (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![SCHEMA_PERF_VERSION_KEY, SCHEMA_PERF_VERSION],
        );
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
        self.upsert_live_channels_with_options(provider_id, channels, true, true)
            .await
    }

    pub async fn upsert_live_channels_with_options(
        &self,
        provider_id: String,
        channels: Vec<(ChannelItem, String)>,
        auto_merge_channels: bool,
        auto_unify_categories: bool,
    ) -> Result<usize, String> {
        self.with_conn(move |conn| {
            upsert_live_channels_with_options_sync(
                conn,
                &provider_id,
                &channels,
                auto_merge_channels,
                auto_unify_categories,
            )
        })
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

    pub async fn sync_provider_categories(
        &self,
        provider_id: String,
        scope: String,
        raw_groups: Vec<String>,
    ) -> Result<usize, String> {
        self.with_conn(move |conn| {
            sync_provider_categories_sync(conn, &provider_id, &scope, &raw_groups)
        })
        .await
    }

    pub async fn backfill_categories_from_provider_channels(&self) -> Result<usize, String> {
        self.with_conn(backfill_categories_from_provider_channels_sync)
            .await
    }

    pub async fn get_unified_categories(
        &self,
        provider_id: String,
        scope: String,
        include_hidden: bool,
    ) -> Result<Vec<UnifiedCategorySummary>, String> {
        self.with_conn(move |conn| {
            get_unified_categories_sync(conn, &provider_id, &scope, include_hidden)
        })
        .await
    }

    pub async fn get_provider_categories(
        &self,
        provider_id: String,
        scope: String,
    ) -> Result<Vec<ProviderCategoryRow>, String> {
        self.with_conn(move |conn| get_provider_categories_sync(conn, &provider_id, &scope))
            .await
    }

    pub async fn get_channels_for_canonical_category(
        &self,
        canonical_category_id: i64,
    ) -> Result<Vec<ChannelItem>, String> {
        self.get_channels_for_canonical_category_with_mode(canonical_category_id, true)
            .await
    }

    pub async fn get_channels_for_canonical_category_with_mode(
        &self,
        canonical_category_id: i64,
        channel_merging_enabled: bool,
    ) -> Result<Vec<ChannelItem>, String> {
        self.with_conn(move |conn| {
            get_channels_for_canonical_category_with_mode_sync(
                conn,
                canonical_category_id,
                channel_merging_enabled,
            )
        })
        .await
    }

    pub async fn merge_categories(
        &self,
        source_ids: Vec<i64>,
        target_canonical_category_id: i64,
    ) -> Result<usize, String> {
        self.with_conn(move |conn| {
            merge_categories_sync(conn, &source_ids, target_canonical_category_id)
        })
        .await
    }

    pub async fn rename_canonical_category(
        &self,
        id: i64,
        display_name: String,
    ) -> Result<(), String> {
        self.with_conn(move |conn| rename_canonical_category_sync(conn, id, &display_name))
            .await
    }

    pub async fn set_category_hidden(
        &self,
        id: i64,
        is_canonical: bool,
        hidden: bool,
    ) -> Result<(), String> {
        self.with_conn(move |conn| set_category_hidden_sync(conn, id, is_canonical, hidden))
            .await
    }

    pub async fn create_custom_category(
        &self,
        provider_id: String,
        scope: String,
        display_name: String,
    ) -> Result<UnifiedCategorySummary, String> {
        self.with_conn(move |conn| {
            create_custom_category_sync(conn, &provider_id, &scope, &display_name)
        })
        .await
    }

    pub async fn assign_channel_category(
        &self,
        canonical_id: String,
        canonical_category_id: Option<i64>,
    ) -> Result<(), String> {
        self.with_conn(move |conn| {
            assign_channel_category_sync(conn, &canonical_id, canonical_category_id)
        })
        .await
    }

    pub async fn resync_auto_categories(
        &self,
        provider_id: String,
        scope: String,
    ) -> Result<usize, String> {
        self.with_conn(move |conn| resync_auto_categories_sync(conn, &provider_id, &scope))
            .await
    }

    pub async fn unmerge_all_categories(
        &self,
        provider_id: Option<String>,
        scope: Option<String>,
    ) -> Result<UnmergeSummary, String> {
        self.with_conn(move |conn| {
            unmerge_all_categories_sync(conn, provider_id.as_deref(), scope.as_deref())
        })
        .await
    }

    pub async fn renormalize_catalog_if_needed(&self) -> Result<bool, String> {
        self.with_conn(renormalize_catalog_if_needed_sync).await
    }

    pub async fn get_channel_audio_prefs(
        &self,
        canonical_id: String,
    ) -> Result<ChannelAudioPrefs, String> {
        self.with_conn(move |conn| get_channel_audio_prefs_sync(conn, &canonical_id))
            .await
    }

    pub async fn set_channel_audio_prefs(
        &self,
        canonical_id: String,
        volume_offset: i32,
        norm_override: Option<String>,
    ) -> Result<ChannelAudioPrefs, String> {
        self.with_conn(move |conn| {
            set_channel_audio_prefs_sync(conn, &canonical_id, volume_offset, norm_override.as_deref())
        })
        .await
    }

    pub async fn count_active_live_channels(&self, provider_id: String) -> Result<usize, String> {
        self.with_conn(move |conn| count_active_live_channels_sync(conn, &provider_id))
            .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn search_live_channels(
        &self,
        provider_id: String,
        query: String,
        category_filter: LiveCategoryFilter,
        channel_merging_enabled: bool,
        page: usize,
        page_size: usize,
    ) -> Result<PagedChannelResponse, String> {
        self.with_conn(move |conn| {
            search_live_channels_sync(
                conn,
                &provider_id,
                &query,
                &category_filter,
                channel_merging_enabled,
                page,
                page_size,
            )
        })
        .await
    }
}

/// Scope filter for live channel catalog queries and searches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiveCategoryFilter {
    All,
    Unified(i64),
    ProviderGroup(String),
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
        "CREATE TABLE IF NOT EXISTS catalog_meta (
            key TEXT PRIMARY KEY,
            value TEXT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS providers (
            id TEXT PRIMARY KEY,
            name TEXT NOT NULL,
            provider_type TEXT NOT NULL,
            account_ref TEXT NOT NULL,
            created_at INTEGER NOT NULL,
            updated_at INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS canonical_channels (
            id TEXT PRIMARY KEY,
            provider_id TEXT NOT NULL,
            display_name TEXT NOT NULL,
            normalized_name TEXT NOT NULL,
            group_name TEXT,
            logo_url TEXT,
            pinned_source_id TEXT NULL,
            created_at INTEGER NOT NULL,
            updated_at INTEGER NOT NULL,
            FOREIGN KEY (provider_id) REFERENCES providers(id) ON DELETE CASCADE,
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

fn table_column_info(conn: &Connection, table: &str) -> Result<Vec<(String, bool)>, String> {
    let mut stmt = conn
        .prepare(&format!("PRAGMA table_info({table})"))
        .map_err(|e| format!("Failed to inspect table '{table}': {e}"))?;
    let cols = stmt
        .query_map([], |row| {
            let name: String = row.get(1)?;
            let notnull: i64 = row.get(3)?;
            Ok((name, notnull != 0))
        })
        .map_err(|e| format!("Failed to read columns for '{table}': {e}"))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("Failed to map column names for '{table}': {e}"))?;
    Ok(cols)
}

fn table_has_column(conn: &Connection, table: &str, column: &str) -> Result<bool, String> {
    Ok(table_column_info(conn, table)?
        .iter()
        .any(|(c, _)| c.eq_ignore_ascii_case(column)))
}

fn has_exact_unique_index(
    conn: &Connection,
    table: &str,
    expected_cols: &[&str],
) -> Result<bool, String> {
    let mut idx_stmt = conn
        .prepare(&format!("PRAGMA index_list({table})"))
        .map_err(|e| format!("Failed to inspect indexes for '{table}': {e}"))?;
    let indexes: Vec<(String, i64)> = idx_stmt
        .query_map([], |r| Ok((r.get::<_, String>(1)?, r.get::<_, i64>(2)?)))
        .map_err(|e| format!("Failed to read index_list for '{table}': {e}"))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("Failed to map index_list for '{table}': {e}"))?;

    for (idx_name, is_unique) in indexes {
        if is_unique == 0 {
            continue;
        }
        let mut info_stmt = conn
            .prepare(&format!("PRAGMA index_info(\"{}\")", idx_name.replace('"', "\"\"")))
            .map_err(|e| format!("Failed to inspect index '{idx_name}': {e}"))?;
        let mut cols: Vec<(i64, String)> = info_stmt
            .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(2)?)))
            .map_err(|e| format!("Failed to read index_info for '{idx_name}': {e}"))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("Failed to map index_info for '{idx_name}': {e}"))?;
        cols.sort_by_key(|(seq, _)| *seq);
        let col_names: Vec<String> = cols.into_iter().map(|(_, n)| n.to_lowercase()).collect();
        if col_names.len() == expected_cols.len()
            && col_names
                .iter()
                .zip(expected_cols.iter())
                .all(|(a, b)| a == &b.to_lowercase())
        {
            return Ok(true);
        }
    }
    Ok(false)
}

pub fn verify_foreign_keys(conn: &Connection) -> Result<(), String> {
    let mut stmt = conn
        .prepare("PRAGMA foreign_key_check")
        .map_err(|e| format!("Failed to run PRAGMA foreign_key_check: {e}"))?;
    let violations: Vec<String> = stmt
        .query_map([], |r| {
            let table: String = r.get(0)?;
            let rowid: i64 = r.get(1)?;
            let parent: String = r.get(2)?;
            let fkid: i64 = r.get(3)?;
            Ok(format!("{table}(rowid={rowid}) -> {parent} (fkid={fkid})"))
        })
        .map_err(|e| format!("Failed to read foreign_key_check rows: {e}"))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("Failed to map foreign_key_check rows: {e}"))?;

    if !violations.is_empty() {
        return Err(format!(
            "SQLite foreign_key_check failed with {} violation(s): {}",
            violations.len(),
            violations.join("; ")
        ));
    }
    Ok(())
}

fn ensure_column(conn: &Connection, table: &str, column: &str, definition: &str) -> Result<(), String> {
    if !table_has_column(conn, table, column)? {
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
        "CREATE INDEX IF NOT EXISTS idx_provider_channels_normalized_name
            ON provider_channels(normalized_name);",
    )
    .map_err(|e| format!("Failed to create Phase 2 normalized_name index: {e}"))?;

    if table_has_column(conn, "canonical_channels", "provider_id")? {
        conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_canonical_channels_bucket
                ON canonical_channels(provider_id, digits_sig, timeshift, lang_family);
             CREATE INDEX IF NOT EXISTS idx_provider_channels_bucket
                ON provider_channels(provider_id, digits_sig, timeshift, lang_family);",
        )
        .map_err(|e| format!("Failed to create Phase 2 bucket indexes: {e}"))?;
    }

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

/// Idempotent migration enforcing single-provider scoping on `canonical_channels`:
/// - Rebuilds `canonical_channels` if `provider_id` is missing or nullable so it is
///   `TEXT NOT NULL REFERENCES providers(id) ON DELETE CASCADE`.
/// - Splits any existing `canonical_channels` row that mixes `provider_channels` from multiple
///   providers into separate per-provider rows while keeping every `provider_channels` row and
///   its `probe_telemetry` completely intact.
/// - Preserves `pinned_source_id` only when the pinned feed belongs to that same `provider_id`.
/// - Deletes cross-provider rows from `match_candidates`.
/// - Updates composite bucket indexes to lead with `provider_id`.
pub fn migrate_channel_provider_scope_schema(conn: &Connection) -> Result<(), String> {
    let cols = table_column_info(conn, "canonical_channels")?;
    let provider_col = cols
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("provider_id"));
    let needs_rebuild = match provider_col {
        None => true,
        Some((_, notnull)) => !*notnull,
    };
    let has_override_col = cols
        .iter()
        .any(|(name, _)| name.eq_ignore_ascii_case("override_category_id"));

    if needs_rebuild {
        conn.execute_batch("PRAGMA foreign_keys = OFF;")
            .map_err(|e| format!("Failed to disable foreign_keys for canonical_channels rebuild: {e}"))?;
        let rebuild_res = (|| -> Result<(), String> {
            conn.execute_batch("BEGIN IMMEDIATE;")
                .map_err(|e| format!("Failed to begin canonical_channels rebuild tx: {e}"))?;

            let override_def = if has_override_col {
                ",\n    override_category_id INTEGER REFERENCES canonical_categories(id) ON DELETE SET NULL"
            } else {
                ""
            };
            let create_sql = format!(
                "CREATE TABLE canonical_channels_new (
                    id TEXT PRIMARY KEY,
                    provider_id TEXT NOT NULL REFERENCES providers(id) ON DELETE CASCADE,
                    display_name TEXT NOT NULL,
                    normalized_name TEXT NOT NULL,
                    group_name TEXT,
                    logo_url TEXT,
                    pinned_source_id TEXT NULL REFERENCES provider_channels(id) ON DELETE SET NULL,
                    digits_sig TEXT NOT NULL DEFAULT '',
                    timeshift INTEGER NOT NULL DEFAULT 0,
                    lang_family TEXT NOT NULL DEFAULT '',
                    region_tag TEXT NULL,
                    created_at INTEGER NOT NULL,
                    updated_at INTEGER NOT NULL{override_def}
                );"
            );
            conn.execute_batch(&create_sql)
                .map_err(|e| format!("Failed to create canonical_channels_new: {e}"))?;

            let select_override = if has_override_col {
                ", override_category_id"
            } else {
                ", NULL"
            };
            let select_existing_pid = if provider_col.is_some() {
                ", provider_id"
            } else {
                ", NULL"
            };
            let existing_rows: Vec<(
                String,
                Option<String>,
                String,
                String,
                Option<String>,
                Option<String>,
                Option<String>,
                String,
                i32,
                String,
                Option<String>,
                i64,
                i64,
                Option<i64>,
            )> = {
                let sql = format!(
                    "SELECT id{select_existing_pid}, display_name, normalized_name, group_name,
                            logo_url, pinned_source_id, digits_sig, timeshift, lang_family,
                            region_tag, created_at, updated_at{select_override}
                     FROM canonical_channels
                     ORDER BY created_at ASC, id ASC"
                );
                let mut stmt = conn
                    .prepare(&sql)
                    .map_err(|e| format!("Failed to read existing canonical_channels: {e}"))?;
                let mapped = stmt
                    .query_map([], |r| {
                        Ok((
                            r.get(0)?,
                            r.get(1)?,
                            r.get(2)?,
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
                            r.get(13)?,
                        ))
                    })
                    .map_err(|e| format!("Failed to query existing canonical_channels: {e}"))?;
                mapped
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|e| format!("Failed to map existing canonical_channels: {e}"))?
            };

            let valid_providers: HashSet<String> = {
                let mut stmt = conn
                    .prepare("SELECT id FROM providers")
                    .map_err(|e| format!("Failed to query providers during migration: {e}"))?;
                let rows = stmt
                    .query_map([], |r| r.get::<_, String>(0))
                    .map_err(|e| format!("Failed to map providers during migration: {e}"))?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|e| format!("Failed to collect providers during migration: {e}"))?;
                rows.into_iter().collect()
            };

            // Group provider_channels by canonical_channel_id -> ordered distinct provider_ids.
            let mut pc_providers_by_canon: HashMap<String, Vec<String>> = HashMap::new();
            let mut pc_provider_by_id: HashMap<String, String> = HashMap::new();
            {
                let mut stmt = conn
                    .prepare(
                        "SELECT id, canonical_channel_id, provider_id
                         FROM provider_channels
                         ORDER BY provider_id ASC, id ASC",
                    )
                    .map_err(|e| format!("Failed to query provider_channels during migration: {e}"))?;
                let rows = stmt
                    .query_map([], |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                        ))
                    })
                    .map_err(|e| format!("Failed to map provider_channels during migration: {e}"))?;
                for item in rows {
                    let (pc_id, canon_id, pid) = item
                        .map_err(|e| format!("Failed to read provider_channel during migration: {e}"))?;
                    pc_provider_by_id.insert(pc_id, pid.clone());
                    let entry = pc_providers_by_canon.entry(canon_id).or_default();
                    if !entry.iter().any(|p| p == &pid) {
                        entry.push(pid);
                    }
                }
            }

            let mut used_canon_ids: HashSet<String> = existing_rows
                .iter()
                .map(|r| r.0.clone())
                .collect();

            let insert_sql = if has_override_col {
                "INSERT INTO canonical_channels_new
                    (id, provider_id, display_name, normalized_name, group_name, logo_url,
                     pinned_source_id, digits_sig, timeshift, lang_family, region_tag,
                     created_at, updated_at, override_category_id)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)"
            } else {
                "INSERT INTO canonical_channels_new
                    (id, provider_id, display_name, normalized_name, group_name, logo_url,
                     pinned_source_id, digits_sig, timeshift, lang_family, region_tag,
                     created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)"
            };
            let mut insert_stmt = conn
                .prepare(insert_sql)
                .map_err(|e| format!("Failed to prepare canonical_channels_new insert: {e}"))?;
            let mut reparent_stmt = conn
                .prepare(
                    "UPDATE provider_channels
                     SET canonical_channel_id = ?1
                     WHERE canonical_channel_id = ?2 AND provider_id = ?3",
                )
                .map_err(|e| format!("Failed to prepare provider_channels reparent update: {e}"))?;

            for (
                id,
                existing_pid,
                display_name,
                normalized_name,
                group_name,
                logo_url,
                pinned_source_id,
                digits_sig,
                timeshift,
                lang_family,
                region_tag,
                created_at,
                updated_at,
                override_cat_id,
            ) in existing_rows
            {
                let providers = match pc_providers_by_canon.get(&id) {
                    Some(list) if !list.is_empty() => list.clone(),
                    _ => match existing_pid.filter(|p| valid_providers.contains(p)) {
                        Some(p) => vec![p],
                        None => {
                            // Orphaned canonical_channels row with no attached provider_channels and no valid provider_id.
                            continue;
                        }
                    },
                };

                for (idx, pid) in providers.iter().enumerate() {
                    let target_id = if idx == 0 {
                        id.clone()
                    } else {
                        let base = format!("canon::split::{id}::{pid}");
                        let mut candidate = base.clone();
                        let mut suffix = 1usize;
                        while used_canon_ids.contains(&candidate) {
                            candidate = format!("{base}::{suffix}");
                            suffix += 1;
                        }
                        used_canon_ids.insert(candidate.clone());
                        reparent_stmt
                            .execute(params![candidate, id, pid])
                            .map_err(|e| format!("Failed to reparent split provider_channels: {e}"))?;
                        candidate
                    };

                    let valid_pin: Option<String> = pinned_source_id.as_ref().and_then(|pin| {
                        match pc_provider_by_id.get(pin) {
                            Some(pin_pid) if pin_pid == pid => Some(pin.clone()),
                            _ => None,
                        }
                    });

                    if has_override_col {
                        insert_stmt
                            .execute(params![
                                target_id,
                                pid,
                                display_name,
                                normalized_name,
                                group_name,
                                logo_url,
                                valid_pin,
                                digits_sig,
                                timeshift,
                                lang_family,
                                region_tag,
                                created_at,
                                updated_at,
                                override_cat_id
                            ])
                            .map_err(|e| format!("Failed to insert migrated canonical_channel: {e}"))?;
                    } else {
                        insert_stmt
                            .execute(params![
                                target_id,
                                pid,
                                display_name,
                                normalized_name,
                                group_name,
                                logo_url,
                                valid_pin,
                                digits_sig,
                                timeshift,
                                lang_family,
                                region_tag,
                                created_at,
                                updated_at
                            ])
                            .map_err(|e| format!("Failed to insert migrated canonical_channel: {e}"))?;
                    }
                }
            }

            drop(insert_stmt);
            drop(reparent_stmt);

            // Clean up any match_candidates referencing dropped orphan canonical rows.
            conn.execute(
                "DELETE FROM match_candidates
                 WHERE NOT EXISTS (
                     SELECT 1 FROM canonical_channels_new cc
                     WHERE cc.id = match_candidates.canonical_channel_id
                 )",
                [],
            )
            .map_err(|e| format!("Failed to prune orphan match_candidates: {e}"))?;

            conn.execute_batch(
                "DROP TABLE canonical_channels;
                 ALTER TABLE canonical_channels_new RENAME TO canonical_channels;
                 CREATE INDEX IF NOT EXISTS idx_canonical_channels_pinned_source_id
                     ON canonical_channels(pinned_source_id);
                 CREATE INDEX IF NOT EXISTS idx_canonical_channels_normalized_name
                     ON canonical_channels(normalized_name);
                 CREATE INDEX IF NOT EXISTS idx_canonical_channels_provider_id
                     ON canonical_channels(provider_id);",
            )
            .map_err(|e| format!("Failed to swap canonical_channels_new: {e}"))?;

            if has_override_col {
                conn.execute_batch(
                    "CREATE INDEX IF NOT EXISTS idx_canonical_channels_override_category_id
                         ON canonical_channels(override_category_id);",
                )
                .map_err(|e| format!("Failed to recreate override_category_id index: {e}"))?;
            }

            Ok(())
        })();

        let finalize_res = if rebuild_res.is_ok() {
            conn.execute_batch("COMMIT;")
                .map_err(|e| format!("Failed to commit canonical_channels rebuild tx: {e}"))
        } else {
            let _ = conn.execute_batch("ROLLBACK;");
            rebuild_res
        };
        let _ = conn.execute_batch("PRAGMA foreign_keys = ON;");
        finalize_res?;
    } else {
        // Idempotent split pass in case any mixed-provider canonical row was inserted manually.
        let mixed_ids: Vec<(String, String)> = {
            let mut stmt = conn
                .prepare(
                    "SELECT DISTINCT cc.id, cc.provider_id
                     FROM canonical_channels cc
                     INNER JOIN provider_channels pc ON pc.canonical_channel_id = cc.id
                     WHERE pc.provider_id != cc.provider_id",
                )
                .map_err(|e| format!("Failed to detect mixed canonical_channels: {e}"))?;
            let rows = stmt
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
                .map_err(|e| format!("Failed to query mixed canonical_channels: {e}"))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| format!("Failed to collect mixed canonical_channels: {e}"))?;
            rows
        };
        if !mixed_ids.is_empty() {
            conn.execute_batch("BEGIN IMMEDIATE;")
                .map_err(|e| format!("Failed to begin mixed canonical split tx: {e}"))?;
            let split_res = (|| -> Result<(), String> {
                let now = Utc::now().timestamp();
                for (canon_id, owner_pid) in mixed_ids {
                    let other_pids: Vec<String> = {
                        let mut stmt = conn
                            .prepare(
                                "SELECT DISTINCT provider_id
                                 FROM provider_channels
                                 WHERE canonical_channel_id = ?1 AND provider_id != ?2
                                 ORDER BY provider_id ASC",
                            )
                            .map_err(|e| format!("Failed to list foreign provider_ids: {e}"))?;
                        let rows = stmt
                            .query_map(params![canon_id, owner_pid], |r| r.get::<_, String>(0))
                            .map_err(|e| format!("Failed to query foreign provider_ids: {e}"))?
                            .collect::<Result<Vec<_>, _>>()
                            .map_err(|e| format!("Failed to collect foreign provider_ids: {e}"))?;
                        rows
                    };
                    for foreign_pid in other_pids {
                        let new_canon_id = format!("canon::split::{canon_id}::{foreign_pid}::{}", uuid::Uuid::new_v4());
                        let old_pin: Option<String> = conn
                            .query_row(
                                "SELECT pinned_source_id FROM canonical_channels WHERE id = ?1",
                                params![canon_id],
                                |r| r.get(0),
                            )
                            .optional()
                            .map_err(|e| format!("Failed to read pin during split: {e}"))?
                            .flatten();
                        let pin_belongs_to_foreign = match old_pin.as_deref() {
                            Some(pin_id) => conn
                                .query_row(
                                    "SELECT provider_id FROM provider_channels WHERE id = ?1",
                                    params![pin_id],
                                    |r| r.get::<_, String>(0),
                                )
                                .optional()
                                .map_err(|e| format!("Failed to check pin provider during split: {e}"))?
                                .as_deref()
                                == Some(foreign_pid.as_str()),
                            None => false,
                        };
                        let new_pin = if pin_belongs_to_foreign {
                            old_pin.as_deref()
                        } else {
                            None
                        };
                        if has_override_col {
                            conn.execute(
                                "INSERT INTO canonical_channels
                                    (id, provider_id, display_name, normalized_name, group_name, logo_url,
                                     pinned_source_id, digits_sig, timeshift, lang_family, region_tag,
                                     created_at, updated_at, override_category_id)
                                 SELECT ?1, ?2, display_name, normalized_name, group_name, logo_url,
                                        ?3, digits_sig, timeshift, lang_family, region_tag,
                                        created_at, ?4, override_category_id
                                 FROM canonical_channels WHERE id = ?5",
                                params![new_canon_id, foreign_pid, new_pin, now, canon_id],
                            )
                            .map_err(|e| format!("Failed to create split canonical_channel: {e}"))?;
                        } else {
                            conn.execute(
                                "INSERT INTO canonical_channels
                                    (id, provider_id, display_name, normalized_name, group_name, logo_url,
                                     pinned_source_id, digits_sig, timeshift, lang_family, region_tag,
                                     created_at, updated_at)
                                 SELECT ?1, ?2, display_name, normalized_name, group_name, logo_url,
                                        ?3, digits_sig, timeshift, lang_family, region_tag,
                                        created_at, ?4
                                 FROM canonical_channels WHERE id = ?5",
                                params![new_canon_id, foreign_pid, new_pin, now, canon_id],
                            )
                            .map_err(|e| format!("Failed to create split canonical_channel: {e}"))?;
                        }
                        if pin_belongs_to_foreign {
                            conn.execute(
                                "UPDATE canonical_channels SET pinned_source_id = NULL WHERE id = ?1",
                                params![canon_id],
                            )
                            .map_err(|e| format!("Failed to clear foreign pin on original canonical: {e}"))?;
                        }
                        conn.execute(
                            "UPDATE provider_channels
                             SET canonical_channel_id = ?1, updated_at = ?2
                             WHERE canonical_channel_id = ?3 AND provider_id = ?4",
                            params![new_canon_id, now, canon_id, foreign_pid],
                        )
                        .map_err(|e| format!("Failed to reparent split provider_channels: {e}"))?;
                    }
                }
                Ok(())
            })();
            if split_res.is_ok() {
                conn.execute_batch("COMMIT;")
                    .map_err(|e| format!("Failed to commit mixed canonical split tx: {e}"))?;
            } else {
                let _ = conn.execute_batch("ROLLBACK;");
                return split_res;
            }
        }
    }

    // Always clear any cross-provider pins and delete any cross-provider match_candidates.
    conn.execute(
        "UPDATE canonical_channels
         SET pinned_source_id = NULL
         WHERE pinned_source_id IS NOT NULL
           AND NOT EXISTS (
               SELECT 1 FROM provider_channels pc
               WHERE pc.id = canonical_channels.pinned_source_id
                 AND pc.provider_id = canonical_channels.provider_id
           )",
        [],
    )
    .map_err(|e| format!("Failed to clear mismatched pinned_source_id values: {e}"))?;

    conn.execute(
        "DELETE FROM match_candidates
         WHERE EXISTS (
             SELECT 1
             FROM provider_channels pc
             INNER JOIN canonical_channels cc ON cc.id = match_candidates.canonical_channel_id
             WHERE pc.id = match_candidates.provider_channel_id
               AND pc.provider_id != cc.provider_id
         )",
        [],
    )
    .map_err(|e| format!("Failed to delete cross-provider match_candidates: {e}"))?;

    conn.execute_batch(
        "DROP INDEX IF EXISTS idx_canonical_channels_bucket;
         DROP INDEX IF EXISTS idx_provider_channels_bucket;
         CREATE INDEX IF NOT EXISTS idx_canonical_channels_bucket
             ON canonical_channels(provider_id, digits_sig, timeshift, lang_family);
         CREATE INDEX IF NOT EXISTS idx_provider_channels_bucket
             ON provider_channels(provider_id, digits_sig, timeshift, lang_family);
         CREATE INDEX IF NOT EXISTS idx_canonical_channels_provider_id
             ON canonical_channels(provider_id);",
    )
    .map_err(|e| format!("Failed to update single-provider bucket indexes: {e}"))?;

    verify_foreign_keys(conn)?;
    Ok(())
}

/// Idempotent Category Unifier schema migration ensuring `canonical_categories` is strictly
/// scoped by `provider_id` (`UNIQUE (provider_id, scope, normalized_key)`), rebuilding older
/// schemas safely inside a transaction and re-bucketing any previously cross-provider groups.
pub fn migrate_category_unifier_schema(conn: &Connection) -> Result<(), String> {
    let table_exists: bool = conn
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'canonical_categories'",
            [],
            |_| Ok(true),
        )
        .optional()
        .map_err(|e| format!("Failed to check canonical_categories existence: {e}"))?
        .unwrap_or(false);

    if !table_exists {
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS canonical_categories (
                id INTEGER PRIMARY KEY,
                provider_id TEXT NOT NULL REFERENCES providers(id) ON DELETE CASCADE,
                scope TEXT NOT NULL DEFAULT 'live' CHECK (scope IN ('live', 'vod', 'series')),
                display_name TEXT NOT NULL,
                normalized_key TEXT NOT NULL,
                region_tag TEXT,
                genre_key TEXT,
                sort_order INTEGER NOT NULL DEFAULT 100,
                hidden INTEGER NOT NULL DEFAULT 0 CHECK (hidden IN (0, 1)),
                is_custom INTEGER NOT NULL DEFAULT 0 CHECK (is_custom IN (0, 1)),
                UNIQUE (provider_id, scope, normalized_key)
            );",
        )
        .map_err(|e| format!("Failed to create canonical_categories table: {e}"))?;
    } else {
        let has_pid = table_has_column(conn, "canonical_categories", "provider_id")?;
        let has_new_unique = has_exact_unique_index(
            conn,
            "canonical_categories",
            &["provider_id", "scope", "normalized_key"],
        )?;

        if !has_pid || !has_new_unique {
            let has_override_col =
                table_has_column(conn, "canonical_channels", "override_category_id")?;
            let has_pcat_table: bool = conn
                .query_row(
                    "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'provider_categories'",
                    [],
                    |_| Ok(true),
                )
                .optional()
                .map_err(|e| format!("Failed to check provider_categories existence: {e}"))?
                .unwrap_or(false);

            conn.execute_batch("PRAGMA foreign_keys = OFF;").map_err(|e| {
                format!("Failed to disable foreign_keys for canonical_categories rebuild: {e}")
            })?;

            let rebuild_res = (|| -> Result<(), String> {
                conn.execute_batch("BEGIN IMMEDIATE;")
                    .map_err(|e| format!("Failed to begin canonical_categories rebuild tx: {e}"))?;

                conn.execute_batch(
                    "CREATE TABLE canonical_categories_new (
                        id INTEGER PRIMARY KEY,
                        provider_id TEXT NOT NULL REFERENCES providers(id) ON DELETE CASCADE,
                        scope TEXT NOT NULL DEFAULT 'live' CHECK (scope IN ('live', 'vod', 'series')),
                        display_name TEXT NOT NULL,
                        normalized_key TEXT NOT NULL,
                        region_tag TEXT,
                        genre_key TEXT,
                        sort_order INTEGER NOT NULL DEFAULT 100,
                        hidden INTEGER NOT NULL DEFAULT 0 CHECK (hidden IN (0, 1)),
                        is_custom INTEGER NOT NULL DEFAULT 0 CHECK (is_custom IN (0, 1)),
                        UNIQUE (provider_id, scope, normalized_key)
                    );",
                )
                .map_err(|e| format!("Failed to create canonical_categories_new: {e}"))?;

                let select_pid = if has_pid { "provider_id" } else { "NULL" };
                let old_cats: Vec<(
                    i64,
                    Option<String>,
                    String,
                    String,
                    String,
                    Option<String>,
                    Option<String>,
                    i64,
                    i64,
                    i64,
                )> = {
                    let sql = format!(
                        "SELECT id, {select_pid}, scope, display_name, normalized_key,
                                region_tag, genre_key, sort_order, hidden, is_custom
                         FROM canonical_categories
                         ORDER BY id ASC"
                    );
                    let mut stmt = conn
                        .prepare(&sql)
                        .map_err(|e| format!("Failed to read existing canonical_categories: {e}"))?;
                    let rows = stmt
                        .query_map([], |r| {
                            Ok((
                                r.get(0)?,
                                r.get(1)?,
                                r.get(2)?,
                                r.get(3)?,
                                r.get(4)?,
                                r.get(5)?,
                                r.get(6)?,
                                r.get(7)?,
                                r.get(8)?,
                                r.get(9)?,
                            ))
                        })
                        .map_err(|e| format!("Failed to query existing canonical_categories: {e}"))?
                        .collect::<Result<Vec<_>, _>>()
                        .map_err(|e| format!("Failed to map existing canonical_categories: {e}"))?;
                    rows
                };

                let mut next_id = old_cats.iter().map(|c| c.0).max().unwrap_or(0) + 1;

                let first_provider: Option<String> = conn
                    .query_row("SELECT id FROM providers ORDER BY created_at ASC, id ASC LIMIT 1", [], |r| {
                        r.get(0)
                    })
                    .optional()
                    .map_err(|e| format!("Failed to read fallback provider: {e}"))?;

                let mut pcat_providers_by_cat: HashMap<i64, Vec<String>> = HashMap::new();
                if has_pcat_table {
                    let mut stmt = conn
                        .prepare(
                            "SELECT DISTINCT canonical_category_id, provider_id
                             FROM provider_categories
                             WHERE canonical_category_id IS NOT NULL
                             ORDER BY canonical_category_id ASC, provider_id ASC",
                        )
                        .map_err(|e| format!("Failed to query provider_categories during rebuild: {e}"))?;
                    let rows = stmt
                        .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))
                        .map_err(|e| format!("Failed to map provider_categories during rebuild: {e}"))?;
                    for item in rows {
                        let (cid, pid) = item
                            .map_err(|e| format!("Failed to read provider_category during rebuild: {e}"))?;
                        pcat_providers_by_cat.entry(cid).or_default().push(pid);
                    }
                }

                let mut override_providers_by_cat: HashMap<i64, Vec<String>> = HashMap::new();
                if has_override_col {
                    let mut stmt = conn
                        .prepare(
                            "SELECT DISTINCT override_category_id, provider_id
                             FROM canonical_channels
                             WHERE override_category_id IS NOT NULL
                             ORDER BY override_category_id ASC, provider_id ASC",
                        )
                        .map_err(|e| format!("Failed to query channel overrides during rebuild: {e}"))?;
                    let rows = stmt
                        .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))
                        .map_err(|e| format!("Failed to map channel overrides during rebuild: {e}"))?;
                    for item in rows {
                        let (cid, pid) = item
                            .map_err(|e| format!("Failed to read channel override during rebuild: {e}"))?;
                        override_providers_by_cat.entry(cid).or_default().push(pid);
                    }
                }

                let mut id_map: HashMap<(i64, String), i64> = HashMap::new();
                let mut key_to_new_id: HashMap<(String, String, String), i64> = HashMap::new();
                let mut insert_cat = conn
                    .prepare(
                        "INSERT INTO canonical_categories_new
                            (id, provider_id, scope, display_name, normalized_key,
                             region_tag, genre_key, sort_order, hidden, is_custom)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                    )
                    .map_err(|e| format!("Failed to prepare canonical_categories_new insert: {e}"))?;

                for (
                    old_id,
                    existing_pid,
                    scope,
                    display_name,
                    normalized_key,
                    region_tag,
                    genre_key,
                    sort_order,
                    hidden,
                    is_custom,
                ) in old_cats
                {
                    let mut pids: Vec<String> = Vec::new();
                    if let Some(list) = pcat_providers_by_cat.get(&old_id) {
                        for p in list {
                            if !pids.contains(p) {
                                pids.push(p.clone());
                            }
                        }
                    }
                    if let Some(list) = override_providers_by_cat.get(&old_id) {
                        for p in list {
                            if !pids.contains(p) {
                                pids.push(p.clone());
                            }
                        }
                    }
                    if pids.is_empty() {
                        if let Some(p) = existing_pid.or_else(|| first_provider.clone()) {
                            pids.push(p);
                        } else {
                            continue;
                        }
                    }
                    pids.sort();

                    for (idx, pid) in pids.iter().enumerate() {
                        let key = (pid.clone(), scope.clone(), normalized_key.clone());
                        if let Some(&existing_new_id) = key_to_new_id.get(&key) {
                            id_map.insert((old_id, pid.clone()), existing_new_id);
                            continue;
                        }
                        let new_id = if idx == 0 {
                            old_id
                        } else {
                            let allocated = next_id;
                            next_id += 1;
                            allocated
                        };
                        insert_cat
                            .execute(params![
                                new_id,
                                pid,
                                scope,
                                display_name,
                                normalized_key,
                                region_tag,
                                genre_key,
                                sort_order,
                                hidden,
                                is_custom
                            ])
                            .map_err(|e| {
                                format!("Failed to insert migrated canonical_category ({old_id}, {pid}): {e}")
                            })?;
                        key_to_new_id.insert(key, new_id);
                        id_map.insert((old_id, pid.clone()), new_id);
                    }
                }
                drop(insert_cat);

                // Re-bucket provider_categories rows to their provider's canonical_categories row.
                if has_pcat_table {
                    let pcat_rows: Vec<(i64, String, i64)> = {
                        let mut stmt = conn
                            .prepare(
                                "SELECT id, provider_id, canonical_category_id
                                 FROM provider_categories
                                 WHERE canonical_category_id IS NOT NULL",
                            )
                            .map_err(|e| format!("Failed to query provider_categories for re-bucket: {e}"))?;
                        let rows = stmt
                            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                            .map_err(|e| format!("Failed to map provider_categories for re-bucket: {e}"))?
                            .collect::<Result<Vec<_>, _>>()
                            .map_err(|e| format!("Failed to collect provider_categories for re-bucket: {e}"))?;
                        rows
                    };
                    let mut upd_pcat = conn
                        .prepare(
                            "UPDATE provider_categories SET canonical_category_id = ?1 WHERE id = ?2",
                        )
                        .map_err(|e| format!("Failed to prepare provider_categories re-bucket update: {e}"))?;
                    for (pcat_id, pid, old_cat_id) in pcat_rows {
                        let new_cat_id = id_map.get(&(old_cat_id, pid)).copied();
                        upd_pcat
                            .execute(params![new_cat_id, pcat_id])
                            .map_err(|e| format!("Failed to re-bucket provider_category {pcat_id}: {e}"))?;
                    }
                }

                // Re-map canonical_channels.override_category_id only when provider matches; clear otherwise.
                if has_override_col {
                    let ch_overrides: Vec<(String, String, i64)> = {
                        let mut stmt = conn
                            .prepare(
                                "SELECT id, provider_id, override_category_id
                                 FROM canonical_channels
                                 WHERE override_category_id IS NOT NULL",
                            )
                            .map_err(|e| format!("Failed to query canonical_channels overrides: {e}"))?;
                        let rows = stmt
                            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                            .map_err(|e| format!("Failed to map canonical_channels overrides: {e}"))?
                            .collect::<Result<Vec<_>, _>>()
                            .map_err(|e| format!("Failed to collect canonical_channels overrides: {e}"))?;
                        rows
                    };
                    let mut upd_ch = conn
                        .prepare(
                            "UPDATE canonical_channels SET override_category_id = ?1 WHERE id = ?2",
                        )
                        .map_err(|e| format!("Failed to prepare override_category_id update: {e}"))?;
                    for (canon_id, pid, old_cat_id) in ch_overrides {
                        let new_cat_id = id_map.get(&(old_cat_id, pid)).copied();
                        upd_ch
                            .execute(params![new_cat_id, canon_id])
                            .map_err(|e| format!("Failed to update override_category_id for '{canon_id}': {e}"))?;
                    }
                    drop(upd_ch);

                    conn.execute(
                        "UPDATE canonical_channels
                         SET override_category_id = NULL
                         WHERE override_category_id IS NOT NULL
                           AND NOT EXISTS (
                               SELECT 1 FROM canonical_categories_new cat
                               WHERE cat.id = canonical_channels.override_category_id
                                 AND cat.provider_id = canonical_channels.provider_id
                           )",
                        [],
                    )
                    .map_err(|e| format!("Failed to clear mismatched override_category_id rows: {e}"))?;
                }

                conn.execute_batch(
                    "DROP TABLE canonical_categories;
                     ALTER TABLE canonical_categories_new RENAME TO canonical_categories;",
                )
                .map_err(|e| format!("Failed to swap canonical_categories_new: {e}"))?;

                Ok(())
            })();

            let finalize_res = if rebuild_res.is_ok() {
                conn.execute_batch("COMMIT;")
                    .map_err(|e| format!("Failed to commit canonical_categories rebuild tx: {e}"))
            } else {
                let _ = conn.execute_batch("ROLLBACK;");
                rebuild_res
            };
            let _ = conn.execute_batch("PRAGMA foreign_keys = ON;");
            finalize_res?;
        }
    }

    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS provider_categories (
            id INTEGER PRIMARY KEY,
            provider_id TEXT NOT NULL REFERENCES providers(id) ON DELETE CASCADE,
            scope TEXT NOT NULL DEFAULT 'live' CHECK (scope IN ('live', 'vod', 'series')),
            raw_group TEXT NOT NULL,
            normalized_key TEXT NOT NULL,
            region_tag TEXT,
            genre_key TEXT,
            canonical_category_id INTEGER REFERENCES canonical_categories(id) ON DELETE SET NULL,
            link_origin TEXT NOT NULL DEFAULT 'auto_exact' CHECK (link_origin IN ('auto_exact', 'auto_synonym', 'manual')),
            hidden INTEGER NOT NULL DEFAULT 0 CHECK (hidden IN (0, 1)),
            UNIQUE (provider_id, scope, raw_group)
        );

        CREATE INDEX IF NOT EXISTS idx_canonical_categories_provider_scope
            ON canonical_categories(provider_id, scope);
        CREATE INDEX IF NOT EXISTS idx_provider_categories_canonical_category_id
            ON provider_categories(canonical_category_id);
        CREATE INDEX IF NOT EXISTS idx_provider_categories_provider_id
            ON provider_categories(provider_id);",
    )
    .map_err(|e| format!("Failed to migrate Category Unifier tables: {e}"))?;

    ensure_column(
        conn,
        "canonical_channels",
        "override_category_id",
        "INTEGER REFERENCES canonical_categories(id) ON DELETE SET NULL",
    )?;

    // Ensure no cross-provider override_category_id or provider_categories link remains.
    conn.execute(
        "UPDATE canonical_channels
         SET override_category_id = NULL
         WHERE override_category_id IS NOT NULL
           AND NOT EXISTS (
               SELECT 1 FROM canonical_categories cat
               WHERE cat.id = canonical_channels.override_category_id
                 AND cat.provider_id = canonical_channels.provider_id
           )",
        [],
    )
    .map_err(|e| format!("Failed to sanitize cross-provider override_category_id: {e}"))?;

    conn.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_canonical_channels_override_category_id
            ON canonical_channels(override_category_id);",
    )
    .map_err(|e| format!("Failed to create override_category_id index: {e}"))?;

    verify_foreign_keys(conn)?;
    Ok(())
}

/// Idempotent migration adding per-channel audio normalization and volume offset columns
/// to `canonical_channels` with CHECK constraints.
pub fn migrate_audio_prefs_schema(conn: &Connection) -> Result<(), String> {
    ensure_column(
        conn,
        "canonical_channels",
        "audio_volume_offset",
        "INTEGER NOT NULL DEFAULT 0 CHECK (audio_volume_offset BETWEEN -30 AND 50)",
    )?;
    ensure_column(
        conn,
        "canonical_channels",
        "audio_norm_override",
        "TEXT CHECK (audio_norm_override IS NULL OR audio_norm_override IN ('off', 'night', 'dialogue', 'loudnorm'))",
    )?;
    Ok(())
}

fn validate_channel_audio_norm_override(value: Option<&str>) -> Result<Option<&'static str>, String> {
    match value.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(None),
        Some("off") => Ok(Some("off")),
        Some("night") => Ok(Some("night")),
        Some("dialogue") => Ok(Some("dialogue")),
        Some("loudnorm") => Ok(Some("loudnorm")),
        Some(other) => Err(format!(
            "Invalid audio normalization preset '{other}': expected 'off', 'night', 'dialogue', or 'loudnorm'"
        )),
    }
}

pub fn get_channel_audio_prefs_sync(
    conn: &Connection,
    canonical_id: &str,
) -> Result<ChannelAudioPrefs, String> {
    let trimmed = canonical_id.trim();
    if trimmed.is_empty() {
        return Ok(ChannelAudioPrefs::default());
    }
    let row = conn
        .query_row(
            "SELECT audio_volume_offset, audio_norm_override
             FROM canonical_channels
             WHERE id = ?1",
            params![trimmed],
            |r| {
                Ok(ChannelAudioPrefs {
                    volume_offset: r.get(0)?,
                    norm_override: r.get(1)?,
                })
            },
        )
        .optional()
        .map_err(|e| format!("Failed to read audio prefs for '{trimmed}': {e}"))?;
    Ok(row.unwrap_or_default())
}

pub fn set_channel_audio_prefs_sync(
    conn: &Connection,
    canonical_id: &str,
    volume_offset: i32,
    norm_override: Option<&str>,
) -> Result<ChannelAudioPrefs, String> {
    let trimmed = canonical_id.trim();
    if trimmed.is_empty() {
        return Err("canonical_id cannot be empty".to_string());
    }
    if !(-30..=50).contains(&volume_offset) {
        return Err(format!(
            "volume_offset {volume_offset} out of range: expected between -30 and 50"
        ));
    }
    let validated_override = validate_channel_audio_norm_override(norm_override)?;
    let now = Utc::now().timestamp();
    let updated = conn
        .execute(
            "UPDATE canonical_channels
             SET audio_volume_offset = ?1,
                 audio_norm_override = ?2,
                 updated_at = ?3
             WHERE id = ?4",
            params![volume_offset, validated_override, now, trimmed],
        )
        .map_err(|e| format!("Failed to update audio prefs for '{trimmed}': {e}"))?;
    if updated == 0 {
        return Err(format!("Canonical channel '{trimmed}' not found"));
    }
    Ok(ChannelAudioPrefs {
        volume_offset,
        norm_override: validated_override.map(str::to_string),
    })
}

/// Idempotent migration adding:
/// - Pre-folded `search_text` column on `provider_channels` and `canonical_channels`
/// - Covering/lookup indexes eliminating full scans & temp B-trees on list/category queries
/// - FTS5 `trigram` virtual table (`provider_channels_fts`) with sync triggers when compiled in
pub fn migrate_search_and_perf_schema(conn: &Connection) -> Result<(), String> {
    ensure_column(
        conn,
        "provider_channels",
        "search_text",
        "TEXT NOT NULL DEFAULT ''",
    )?;
    ensure_column(
        conn,
        "canonical_channels",
        "search_text",
        "TEXT NOT NULL DEFAULT ''",
    )?;

    // Composite covering/lookup indexes derived from EXPLAIN QUERY PLAN analysis.
    conn.execute_batch(
        "DROP INDEX IF EXISTS idx_canonical_channels_exact_lookup;
         DROP INDEX IF EXISTS idx_provider_channels_prov_active_group;
         CREATE INDEX IF NOT EXISTS idx_provider_channels_prov_active_canon
             ON provider_channels(provider_id, is_active, canonical_channel_id);
         CREATE INDEX IF NOT EXISTS idx_provider_channels_prov_active_group_canon
             ON provider_channels(provider_id, is_active, group_name, canonical_channel_id);
         CREATE INDEX IF NOT EXISTS idx_canonical_channels_prov_override
             ON canonical_channels(provider_id, override_category_id);
         CREATE INDEX IF NOT EXISTS idx_canonical_channels_prov_lower_name
             ON canonical_channels(provider_id, LOWER(display_name), id);
         CREATE INDEX IF NOT EXISTS idx_provider_channels_prov_lower_raw_name
             ON provider_channels(provider_id, is_active, LOWER(raw_name), id);
         CREATE INDEX IF NOT EXISTS idx_provider_categories_prov_scope_hidden
             ON provider_categories(provider_id, scope, hidden, raw_group);
         CREATE INDEX IF NOT EXISTS idx_canonical_categories_prov_scope_sort
             ON canonical_categories(provider_id, scope, hidden, sort_order, LOWER(display_name), id);",
    )
    .map_err(|e| format!("Failed to create perf covering indexes: {e}"))?;

    // Backfill search_text for any rows with empty search_text.
    let pending_cc: Vec<(String, String)> = {
        let mut stmt = conn
            .prepare("SELECT id, display_name FROM canonical_channels WHERE search_text = ''")
            .map_err(|e| format!("Failed to prepare cc search_text backfill: {e}"))?;
        let rows = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .map_err(|e| format!("Failed to query cc search_text backfill: {e}"))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("Failed to map cc search_text backfill: {e}"))?;
        rows
    };
    if !pending_cc.is_empty() {
        let mut upd = conn
            .prepare_cached("UPDATE canonical_channels SET search_text = ?1 WHERE id = ?2")
            .map_err(|e| format!("Failed to prepare cc search_text update: {e}"))?;
        for (id, name) in pending_cc {
            let st = normalize_search_text(&name);
            upd.execute(params![st, id])
                .map_err(|e| format!("Failed to backfill cc search_text: {e}"))?;
        }
    }

    let pending_pc: Vec<(String, String, String, String, String)> = {
        let mut stmt = conn
            .prepare(
                "SELECT id, raw_name, normalized_name, group_name, display_number
                 FROM provider_channels WHERE search_text = ''",
            )
            .map_err(|e| format!("Failed to prepare pc search_text backfill: {e}"))?;
        let rows = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))
            .map_err(|e| format!("Failed to query pc search_text backfill: {e}"))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("Failed to map pc search_text backfill: {e}"))?;
        rows
    };
    if !pending_pc.is_empty() {
        let mut upd = conn
            .prepare_cached("UPDATE provider_channels SET search_text = ?1 WHERE id = ?2")
            .map_err(|e| format!("Failed to prepare pc search_text update: {e}"))?;
        for (id, raw_name, norm_name, group_name, display_number) in pending_pc {
            let st = build_provider_channel_search_text(
                &raw_name,
                &norm_name,
                &group_name,
                &display_number,
            );
            upd.execute(params![st, id])
                .map_err(|e| format!("Failed to backfill pc search_text: {e}"))?;
        }
    }

    // Create FTS5 trigram index if bundled SQLite supports it.
    let fts5_available = sqlite_compile_options(conn)
        .iter()
        .any(|o| o.eq_ignore_ascii_case("ENABLE_FTS5"));
    if fts5_available {
        let fts_exists: bool = conn
            .query_row(
                "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'provider_channels_fts'",
                [],
                |_| Ok(true),
            )
            .optional()
            .unwrap_or(None)
            .unwrap_or(false);

        let needs_rebuild = !fts_exists
            || conn
                .query_row(
                    "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'provider_channels_fts'",
                    [],
                    |r| r.get::<_, String>(0),
                )
                .optional()
                .unwrap_or(None)
                .map(|sql| sql.contains("raw_name"))
                .unwrap_or(false);

        if needs_rebuild {
            conn.execute_batch(
                "DROP TRIGGER IF EXISTS trg_pc_fts_ai;
                 DROP TRIGGER IF EXISTS trg_pc_fts_ad;
                 DROP TRIGGER IF EXISTS trg_pc_fts_au;
                 DROP TABLE IF EXISTS provider_channels_fts;",
            )
            .map_err(|e| format!("Failed to drop old provider_channels_fts: {e}"))?;
        }

        conn.execute_batch(
            "CREATE VIRTUAL TABLE IF NOT EXISTS provider_channels_fts USING fts5(
                pc_id UNINDEXED,
                provider_id UNINDEXED,
                search_text,
                tokenize='trigram'
            );",
        )
        .map_err(|e| format!("Failed to create provider_channels_fts table: {e}"))?;
        create_pc_fts_triggers(conn)?;

        if needs_rebuild {
            rebuild_pc_fts(conn)?;
        }
    }

    Ok(())
}

fn create_pc_fts_triggers(conn: &Connection) -> Result<(), String> {
    conn.execute_batch(
        "CREATE TRIGGER IF NOT EXISTS trg_pc_fts_ai
         AFTER INSERT ON provider_channels
         BEGIN
             INSERT INTO provider_channels_fts(rowid, pc_id, provider_id, search_text)
             VALUES (new.rowid, new.id, new.provider_id, new.search_text);
         END;

         CREATE TRIGGER IF NOT EXISTS trg_pc_fts_ad
         AFTER DELETE ON provider_channels
         BEGIN
             DELETE FROM provider_channels_fts WHERE rowid = old.rowid;
         END;

         CREATE TRIGGER IF NOT EXISTS trg_pc_fts_au
         AFTER UPDATE OF search_text, raw_name, group_name, display_number ON provider_channels
         BEGIN
             DELETE FROM provider_channels_fts WHERE rowid = old.rowid;
             INSERT INTO provider_channels_fts(rowid, pc_id, provider_id, search_text)
             VALUES (
                 new.rowid,
                 new.id,
                 new.provider_id,
                 CASE
                     WHEN new.search_text != '' AND new.search_text != old.search_text THEN new.search_text
                     ELSE new.search_text || ' ' || new.raw_name || ' ' || new.group_name || ' ' || new.display_number
                 END
             );
         END;",
    )
    .map_err(|e| format!("Failed to create provider_channels_fts triggers: {e}"))
}

fn drop_pc_fts_triggers(conn: &Connection) -> Result<(), String> {
    conn.execute_batch(
        "DROP TRIGGER IF EXISTS trg_pc_fts_ai;
         DROP TRIGGER IF EXISTS trg_pc_fts_ad;
         DROP TRIGGER IF EXISTS trg_pc_fts_au;",
    )
    .map_err(|e| format!("Failed to drop provider_channels_fts triggers: {e}"))
}

fn rebuild_pc_fts(conn: &Connection) -> Result<(), String> {
    conn.execute("DELETE FROM provider_channels_fts", [])
        .map_err(|e| format!("Failed to clear provider_channels_fts: {e}"))?;
    conn.execute(
        "INSERT INTO provider_channels_fts(rowid, pc_id, provider_id, search_text)
         SELECT rowid, id, provider_id, search_text FROM provider_channels",
        [],
    )
    .map_err(|e| format!("Failed to rebuild provider_channels_fts: {e}"))?;
    Ok(())
}

pub fn build_provider_channel_search_text(
    raw_name: &str,
    normalized_name: &str,
    group_name: &str,
    display_number: &str,
) -> String {
    normalize_search_text(&format!(
        "{raw_name} {normalized_name} {group_name} {display_number}"
    ))
}

pub fn validate_category_scope(scope: &str) -> Result<&'static str, String> {
    match scope.trim() {
        "live" => Ok("live"),
        "vod" => Ok("vod"),
        "series" => Ok("series"),
        other => Err(format!(
            "Invalid category scope '{other}': expected 'live', 'vod', or 'series'"
        )),
    }
}

fn sync_provider_categories_in_tx(
    tx: &Connection,
    provider_id: &str,
    scope: &str,
    raw_groups: &[String],
) -> Result<usize, String> {
    let valid_scope = validate_category_scope(scope)?;
    if raw_groups.is_empty() {
        return Ok(0);
    }

    let mut seen: HashSet<&str> = HashSet::new();
    let mut processed = 0usize;

    let mut select_existing_pc = tx
        .prepare_cached(
            "SELECT link_origin, hidden
             FROM provider_categories
             WHERE provider_id = ?1 AND scope = ?2 AND raw_group = ?3",
        )
        .map_err(|e| format!("Failed to prepare existing provider_category lookup: {e}"))?;

    let mut insert_canon_cat = tx
        .prepare_cached(
            "INSERT INTO canonical_categories
                (provider_id, scope, display_name, normalized_key, region_tag, genre_key)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(provider_id, scope, normalized_key) DO NOTHING",
        )
        .map_err(|e| format!("Failed to prepare canonical_categories insert: {e}"))?;

    let mut select_canon_cat_id = tx
        .prepare_cached(
            "SELECT id
             FROM canonical_categories
             WHERE provider_id = ?1 AND scope = ?2 AND normalized_key = ?3",
        )
        .map_err(|e| format!("Failed to prepare canonical_categories id lookup: {e}"))?;

    let mut upsert_prov_cat = tx
        .prepare_cached(
            "INSERT INTO provider_categories
                (provider_id, scope, raw_group, normalized_key, region_tag, genre_key,
                 canonical_category_id, link_origin, hidden)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 0)
             ON CONFLICT(provider_id, scope, raw_group) DO UPDATE SET
                normalized_key = excluded.normalized_key,
                region_tag = excluded.region_tag,
                genre_key = excluded.genre_key,
                canonical_category_id = excluded.canonical_category_id,
                link_origin = excluded.link_origin
             WHERE provider_categories.link_origin != 'manual'
               AND provider_categories.hidden = 0",
        )
        .map_err(|e| format!("Failed to prepare provider_categories upsert: {e}"))?;

    for raw_group in raw_groups {
        let trimmed = raw_group.trim();
        if trimmed.is_empty() || !seen.insert(raw_group.as_str()) {
            continue;
        }

        // Preserve manual merges/unlinks and hidden rows untouched on every sync/resync.
        let existing: Option<(String, i64)> = select_existing_pc
            .query_row(params![provider_id, valid_scope, raw_group], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .optional()
            .map_err(|e| format!("Failed to inspect existing provider_category: {e}"))?;

        if let Some((link_origin, hidden)) = existing {
            if link_origin == "manual" || hidden != 0 {
                continue;
            }
        }

        let norm = normalize_category(raw_group);
        let (normalized_key, display_name, region_tag, genre_key, link_origin) =
            if norm.normalized_key.is_empty() {
                (
                    trimmed.to_lowercase(),
                    trimmed.to_string(),
                    None,
                    None,
                    LINK_ORIGIN_AUTO_EXACT.to_string(),
                )
            } else {
                let display = if norm.display_name.is_empty() {
                    trimmed.to_string()
                } else {
                    norm.display_name
                };
                (
                    norm.normalized_key,
                    display,
                    norm.region_tag,
                    norm.genre_key,
                    norm.link_origin,
                )
            };

        insert_canon_cat
            .execute(params![
                provider_id,
                valid_scope,
                display_name,
                normalized_key,
                region_tag,
                genre_key
            ])
            .map_err(|e| format!("Failed to upsert canonical_category '{normalized_key}': {e}"))?;

        let canon_cat_id: i64 = select_canon_cat_id
            .query_row(params![provider_id, valid_scope, normalized_key], |r| r.get(0))
            .map_err(|e| {
                format!("Failed to resolve canonical_category id for '{provider_id}:{valid_scope}:{normalized_key}': {e}")
            })?;

        upsert_prov_cat
            .execute(params![
                provider_id,
                valid_scope,
                raw_group,
                normalized_key,
                region_tag,
                genre_key,
                canon_cat_id,
                link_origin
            ])
            .map_err(|e| format!("Failed to upsert provider_category '{raw_group}': {e}"))?;

        processed += 1;
    }

    Ok(processed)
}

/// Upserts distinct `(provider_id, scope, raw_group)` rows into `provider_categories` and links
/// them to `canonical_categories` via `category_normalizer`, preserving rows where
/// `link_origin = 'manual'` or `hidden = 1` and never touching `override_category_id`.
pub fn sync_provider_categories_sync(
    conn: &mut Connection,
    provider_id: &str,
    scope: &str,
    raw_groups: &[String],
) -> Result<usize, String> {
    let valid_scope = validate_category_scope(scope)?;
    if raw_groups.is_empty() {
        return Ok(0);
    }
    let tx = conn
        .transaction()
        .map_err(|e| format!("Failed to start category sync transaction: {e}"))?;
    let processed = sync_provider_categories_in_tx(&tx, provider_id, valid_scope, raw_groups)?;
    tx.commit()
        .map_err(|e| format!("Failed to commit category sync transaction: {e}"))?;
    Ok(processed)
}

/// One-time idempotent backfill populating `provider_categories` and `canonical_categories`
/// from existing `provider_channels.group_name` values (`scope = 'live'`).
pub fn backfill_categories_from_provider_channels_sync(
    conn: &mut Connection,
) -> Result<usize, String> {
    let pending: Vec<(String, String)> = {
        let mut stmt = conn
            .prepare(
                "SELECT DISTINCT pc.provider_id, pc.group_name
                 FROM provider_channels pc
                 WHERE TRIM(pc.group_name) != ''
                   AND NOT EXISTS (
                       SELECT 1
                       FROM provider_categories pcat
                       WHERE pcat.provider_id = pc.provider_id
                         AND pcat.scope = 'live'
                         AND pcat.raw_group = pc.group_name
                   )
                 ORDER BY pc.provider_id ASC, pc.group_name ASC",
            )
            .map_err(|e| format!("Failed to prepare category backfill query: {e}"))?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .map_err(|e| format!("Failed to query category backfill rows: {e}"))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("Failed to read category backfill rows: {e}"))?
    };

    if pending.is_empty() {
        return Ok(0);
    }

    let mut by_provider: HashMap<String, Vec<String>> = HashMap::new();
    for (provider_id, group_name) in pending {
        by_provider.entry(provider_id).or_default().push(group_name);
    }

    let tx = conn
        .transaction()
        .map_err(|e| format!("Failed to start category backfill transaction: {e}"))?;
    let mut total = 0usize;
    for (provider_id, groups) in by_provider {
        total += sync_provider_categories_in_tx(&tx, &provider_id, "live", &groups)?;
    }
    tx.commit()
        .map_err(|e| format!("Failed to commit category backfill transaction: {e}"))?;
    Ok(total)
}

/// Returns unified canonical categories for the given `(provider_id, scope)` with deduplicated
/// `canonical_channel_count` (only populated for `scope = 'live'`) and mapped `raw_group_count`.
pub fn get_unified_categories_sync(
    conn: &Connection,
    provider_id: &str,
    scope: &str,
    include_hidden: bool,
) -> Result<Vec<UnifiedCategorySummary>, String> {
    let valid_scope = validate_category_scope(scope)?;
    let include_hidden_int: i64 = if include_hidden { 1 } else { 0 };

    let mut stmt = conn
        .prepare(
            "WITH raw_counts AS (
                SELECT canonical_category_id AS cat_id, COUNT(*) AS cnt
                FROM provider_categories
                WHERE provider_id = ?1
                  AND scope = ?2
                  AND canonical_category_id IS NOT NULL
                  AND (?3 = 1 OR hidden = 0)
                GROUP BY canonical_category_id
            ),
            live_channel_members AS (
                SELECT cc.override_category_id AS cat_id, cc.id AS canon_id
                FROM canonical_channels cc
                WHERE ?2 = 'live'
                  AND cc.provider_id = ?1
                  AND cc.override_category_id IS NOT NULL
                  AND EXISTS (
                      SELECT 1
                      FROM provider_channels pc_a
                      WHERE pc_a.canonical_channel_id = cc.id
                        AND pc_a.provider_id = ?1
                        AND pc_a.is_active = 1
                  )
                UNION
                SELECT pcat.canonical_category_id AS cat_id, pc.canonical_channel_id AS canon_id
                FROM provider_categories pcat
                INNER JOIN provider_channels pc INDEXED BY idx_provider_channels_prov_active_group_canon
                    ON pc.provider_id = pcat.provider_id
                   AND pc.is_active = 1
                   AND pc.group_name = pcat.raw_group
                INNER JOIN canonical_channels cc
                    ON cc.id = pc.canonical_channel_id
                   AND cc.provider_id = ?1
                   AND cc.override_category_id IS NULL
                WHERE ?2 = 'live'
                  AND pcat.provider_id = ?1
                  AND pcat.scope = 'live'
                  AND pcat.canonical_category_id IS NOT NULL
                  AND (?3 = 1 OR pcat.hidden = 0)
            ),
            channel_counts AS (
                SELECT cat_id, COUNT(DISTINCT canon_id) AS cnt
                FROM live_channel_members
                GROUP BY cat_id
            )
            SELECT
                cat.id,
                cat.provider_id,
                cat.scope,
                cat.display_name,
                cat.normalized_key,
                cat.region_tag,
                cat.genre_key,
                cat.sort_order,
                cat.hidden,
                cat.is_custom,
                COALESCE(ch.cnt, 0) AS canonical_channel_count,
                COALESCE(rc.cnt, 0) AS raw_group_count
            FROM canonical_categories cat
            LEFT JOIN channel_counts ch ON ch.cat_id = cat.id
            LEFT JOIN raw_counts rc ON rc.cat_id = cat.id
            WHERE cat.provider_id = ?1
              AND cat.scope = ?2
              AND (?3 = 1 OR cat.hidden = 0)
              AND (?3 = 1 OR ?2 != 'live' OR COALESCE(ch.cnt, 0) > 0)
            ORDER BY cat.sort_order ASC, LOWER(cat.display_name) ASC, cat.id ASC",
        )
        .map_err(|e| format!("Failed to prepare unified categories query: {e}"))?;

    let rows = stmt
        .query_map(params![provider_id, valid_scope, include_hidden_int], |r| {
            Ok(UnifiedCategorySummary {
                id: r.get(0)?,
                provider_id: r.get(1)?,
                scope: r.get(2)?,
                display_name: r.get(3)?,
                normalized_key: r.get(4)?,
                region_tag: r.get(5)?,
                genre_key: r.get(6)?,
                sort_order: r.get(7)?,
                hidden: r.get::<_, i64>(8)? != 0,
                is_custom: r.get::<_, i64>(9)? != 0,
                canonical_channel_count: r.get::<_, i64>(10)?.max(0) as usize,
                raw_group_count: r.get::<_, i64>(11)?.max(0) as usize,
            })
        })
        .map_err(|e| format!("Failed to execute unified categories query: {e}"))?;

    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(|e| format!("Failed to read unified category row: {e}"))?);
    }
    Ok(out)
}

/// Returns raw `provider_categories` rows for the given `(provider_id, scope)`.
pub fn get_provider_categories_sync(
    conn: &Connection,
    provider_id: &str,
    scope: &str,
) -> Result<Vec<ProviderCategoryRow>, String> {
    let valid_scope = validate_category_scope(scope)?;
    let mut stmt = conn
        .prepare(
            "SELECT
                pcat.id,
                pcat.provider_id,
                pcat.scope,
                pcat.raw_group,
                pcat.normalized_key,
                pcat.region_tag,
                pcat.genre_key,
                pcat.canonical_category_id,
                cc.display_name,
                pcat.link_origin,
                pcat.hidden
             FROM provider_categories pcat
             LEFT JOIN canonical_categories cc
                ON cc.id = pcat.canonical_category_id
             WHERE pcat.provider_id = ?1
               AND pcat.scope = ?2
             ORDER BY LOWER(pcat.raw_group) ASC, pcat.id ASC",
        )
        .map_err(|e| format!("Failed to prepare provider categories query: {e}"))?;

    let rows = stmt
        .query_map(params![provider_id, valid_scope], |r| {
            Ok(ProviderCategoryRow {
                id: r.get(0)?,
                provider_id: r.get(1)?,
                scope: r.get(2)?,
                raw_group: r.get(3)?,
                normalized_key: r.get(4)?,
                region_tag: r.get(5)?,
                genre_key: r.get(6)?,
                canonical_category_id: r.get(7)?,
                canonical_display_name: r.get(8)?,
                link_origin: r.get(9)?,
                hidden: r.get::<_, i64>(10)? != 0,
            })
        })
        .map_err(|e| format!("Failed to execute provider categories query: {e}"))?;

    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(|e| format!("Failed to read provider category row: {e}"))?);
    }
    Ok(out)
}

/// Returns deduplicated `ChannelItem` rows (one row per `canonical_id`) inside the given
/// `canonical_category_id` scoped strictly to that category's `provider_id`.
pub fn get_channels_for_canonical_category_sync(
    conn: &Connection,
    canonical_category_id: i64,
) -> Result<Vec<ChannelItem>, String> {
    get_channels_for_canonical_category_with_mode_sync(conn, canonical_category_id, true)
}

/// Returns channels inside `canonical_category_id` strictly scoped to its `provider_id`.
/// When `channel_merging_enabled == false`, returns 1 row per active `provider_channel`
/// while preserving its `probe_telemetry` resolution badge.
pub fn get_channels_for_canonical_category_with_mode_sync(
    conn: &Connection,
    canonical_category_id: i64,
    channel_merging_enabled: bool,
) -> Result<Vec<ChannelItem>, String> {
    let cat_meta: Option<(String, String)> = conn
        .query_row(
            "SELECT provider_id, scope FROM canonical_categories WHERE id = ?1",
            params![canonical_category_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(|e| format!("Failed to inspect canonical category {canonical_category_id}: {e}"))?;

    let Some((cat_provider_id, cat_scope)) = cat_meta else {
        return Ok(Vec::new());
    };
    if cat_scope != "live" {
        return Ok(Vec::new());
    }

    let canon_ids: Vec<String> = {
        let mut stmt = conn
            .prepare_cached(
                "WITH members AS (
                    SELECT cc.id AS canon_id, cc.display_name AS display_name
                    FROM canonical_channels cc
                    WHERE cc.provider_id = ?2
                      AND cc.override_category_id = ?1
                      AND EXISTS (
                          SELECT 1
                          FROM provider_channels pc_a
                          WHERE pc_a.provider_id = ?2
                            AND pc_a.is_active = 1
                            AND pc_a.canonical_channel_id = cc.id
                      )
                    UNION
                    SELECT cc.id AS canon_id, cc.display_name AS display_name
                    FROM provider_categories pcat
                    INNER JOIN provider_channels pc INDEXED BY idx_provider_channels_prov_active_group_canon
                        ON pc.provider_id = pcat.provider_id
                       AND pc.is_active = 1
                       AND pc.group_name = pcat.raw_group
                    INNER JOIN canonical_channels cc
                        ON cc.id = pc.canonical_channel_id
                       AND cc.provider_id = ?2
                       AND cc.override_category_id IS NULL
                    WHERE pcat.provider_id = ?2
                      AND pcat.scope = 'live'
                      AND pcat.canonical_category_id = ?1
                )
                SELECT canon_id FROM members
                ORDER BY LOWER(display_name) ASC, canon_id ASC",
            )
            .map_err(|e| format!("Failed to prepare canonical category channels query: {e}"))?;

        let rows = stmt
            .query_map(params![canonical_category_id, cat_provider_id], |r| r.get::<_, String>(0))
            .map_err(|e| format!("Failed to execute canonical category channels query: {e}"))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("Failed to read canonical category channel id: {e}"))?
    };

    if canon_ids.is_empty() {
        return Ok(Vec::new());
    }

    let now_ts = Utc::now().timestamp();
    let feeds_map = load_canonical_feeds_map_sync(conn, &canon_ids, now_ts)?;
    let category_id_str = canonical_category_id.to_string();

    if !channel_merging_enabled {
        let mut raw_out = Vec::new();
        for canon_id in canon_ids {
            if let Some((_, _, feeds)) = feeds_map.get(&canon_id) {
                for feed in feeds {
                    if feed.provider_id != cat_provider_id {
                        continue;
                    }
                    if let Some(item) = build_canonical_channel_item(
                        canon_id.clone(),
                        &feed.raw_name,
                        feed.logo_url.as_deref(),
                        category_id_str.clone(),
                        vec![feed.clone()],
                    ) {
                        raw_out.push(item);
                    }
                }
            }
        }
        return Ok(raw_out);
    }

    let mut out = Vec::with_capacity(canon_ids.len());
    for canon_id in canon_ids {
        if let Some((canon_name, canon_logo, feeds)) = feeds_map.get(&canon_id) {
            let same_provider_feeds: Vec<ChannelFeedDto> = feeds
                .iter()
                .filter(|f| f.provider_id == cat_provider_id)
                .cloned()
                .collect();
            if let Some(item) = build_canonical_channel_item(
                canon_id,
                canon_name,
                canon_logo.as_deref(),
                category_id_str.clone(),
                same_provider_feeds,
            ) {
                out.push(item);
            }
        }
    }

    Ok(out)
}

/// Manually merges one or more `provider_categories` rows into `target_canonical_category_id`,
/// setting `link_origin = 'manual'`. Rejects empty input, missing rows, `provider_id` mismatches,
/// and `scope` mismatches.
pub fn merge_categories_sync(
    conn: &mut Connection,
    source_ids: &[i64],
    target_canonical_category_id: i64,
) -> Result<usize, String> {
    if source_ids.is_empty() {
        return Err("source_ids must not be empty".to_string());
    }

    let mut unique_ids: Vec<i64> = Vec::with_capacity(source_ids.len());
    let mut seen: HashSet<i64> = HashSet::new();
    for &id in source_ids {
        if seen.insert(id) {
            unique_ids.push(id);
        }
    }

    let tx = conn
        .transaction()
        .map_err(|e| format!("Failed to start merge_categories transaction: {e}"))?;

    let (target_provider_id, target_scope): (String, String) = tx
        .query_row(
            "SELECT provider_id, scope FROM canonical_categories WHERE id = ?1",
            params![target_canonical_category_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(|e| format!("Failed to look up target canonical category: {e}"))?
        .ok_or_else(|| {
            format!("Target canonical category {target_canonical_category_id} not found")
        })?;

    let mut updated = 0usize;
    {
        let mut select_src = tx
            .prepare_cached("SELECT provider_id, scope FROM provider_categories WHERE id = ?1")
            .map_err(|e| format!("Failed to prepare source category lookup: {e}"))?;
        let mut update_src = tx
            .prepare_cached(
                "UPDATE provider_categories
                 SET canonical_category_id = ?1,
                     link_origin = 'manual'
                 WHERE id = ?2",
            )
            .map_err(|e| format!("Failed to prepare provider category merge update: {e}"))?;

        for src_id in &unique_ids {
            let (src_provider_id, src_scope): (String, String) = select_src
                .query_row(params![src_id], |r| Ok((r.get(0)?, r.get(1)?)))
                .optional()
                .map_err(|e| format!("Failed to look up provider category {src_id}: {e}"))?
                .ok_or_else(|| format!("Provider category {src_id} not found"))?;

            if src_provider_id != target_provider_id {
                return Err(format!(
                    "Provider mismatch: cannot merge category {src_id} from provider '{src_provider_id}' into canonical category {target_canonical_category_id} owned by provider '{target_provider_id}'"
                ));
            }
            if src_scope != target_scope {
                return Err(format!(
                    "Scope mismatch: cannot merge '{src_scope}' category {src_id} into '{target_scope}' canonical category {target_canonical_category_id}"
                ));
            }

            updated += update_src
                .execute(params![target_canonical_category_id, src_id])
                .map_err(|e| format!("Failed to merge provider category {src_id}: {e}"))?;
        }
    }

    tx.commit()
        .map_err(|e| format!("Failed to commit merge_categories transaction: {e}"))?;

    Ok(updated)
}

/// Renames a canonical category's `display_name`, rejecting blank names.
pub fn rename_canonical_category_sync(
    conn: &Connection,
    id: i64,
    display_name: &str,
) -> Result<(), String> {
    let trimmed = display_name.trim();
    if trimmed.is_empty() {
        return Err("Category display_name must not be blank".to_string());
    }

    let changed = conn
        .execute(
            "UPDATE canonical_categories SET display_name = ?1 WHERE id = ?2",
            params![trimmed, id],
        )
        .map_err(|e| format!("Failed to rename canonical category {id}: {e}"))?;

    if changed == 0 {
        return Err(format!("Canonical category {id} not found"));
    }

    Ok(())
}

/// Sets `hidden` on either a `canonical_categories` row (`is_canonical = true`)
/// or a `provider_categories` row (`is_canonical = false`).
pub fn set_category_hidden_sync(
    conn: &Connection,
    id: i64,
    is_canonical: bool,
    hidden: bool,
) -> Result<(), String> {
    let hidden_int: i64 = if hidden { 1 } else { 0 };
    let sql = if is_canonical {
        "UPDATE canonical_categories SET hidden = ?1 WHERE id = ?2"
    } else {
        "UPDATE provider_categories SET hidden = ?1 WHERE id = ?2"
    };

    let changed = conn
        .execute(sql, params![hidden_int, id])
        .map_err(|e| format!("Failed to update hidden flag for category {id}: {e}"))?;

    if changed == 0 {
        let kind = if is_canonical {
            "Canonical"
        } else {
            "Provider"
        };
        return Err(format!("{kind} category {id} not found"));
    }

    Ok(())
}

/// Creates a user-defined canonical category scoped to `provider_id` with `is_custom = 1`.
pub fn create_custom_category_sync(
    conn: &Connection,
    provider_id: &str,
    scope: &str,
    display_name: &str,
) -> Result<UnifiedCategorySummary, String> {
    let valid_provider = provider_id.trim();
    if valid_provider.is_empty() {
        return Err("provider_id must not be blank".to_string());
    }
    let valid_scope = validate_category_scope(scope)?;
    let trimmed = display_name.trim();
    if trimmed.is_empty() {
        return Err("Category display_name must not be blank".to_string());
    }

    let slug = {
        let norm = normalize_category(trimmed);
        if !norm.normalized_key.is_empty() {
            norm.normalized_key
        } else {
            trimmed.to_lowercase()
        }
    };
    let normalized_key = format!("custom:{slug}");

    let existing: Option<i64> = conn
        .query_row(
            "SELECT id FROM canonical_categories
             WHERE provider_id = ?1 AND scope = ?2 AND normalized_key = ?3",
            params![valid_provider, valid_scope, normalized_key],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| format!("Failed to check existing custom category: {e}"))?;

    if existing.is_some() {
        return Err(format!(
            "A custom category named '{trimmed}' already exists for provider '{valid_provider}' in scope '{valid_scope}'"
        ));
    }

    conn.execute(
        "INSERT INTO canonical_categories
            (provider_id, scope, display_name, normalized_key, region_tag, genre_key, sort_order, hidden, is_custom)
         VALUES (?1, ?2, ?3, ?4, NULL, NULL, 100, 0, 1)",
        params![valid_provider, valid_scope, trimmed, normalized_key],
    )
    .map_err(|e| format!("Failed to create custom category '{trimmed}': {e}"))?;

    let id = conn.last_insert_rowid();
    Ok(UnifiedCategorySummary {
        id,
        provider_id: valid_provider.to_string(),
        scope: valid_scope.to_string(),
        display_name: trimmed.to_string(),
        normalized_key,
        region_tag: None,
        genre_key: None,
        sort_order: 100,
        hidden: false,
        is_custom: true,
        canonical_channel_count: 0,
        raw_group_count: 0,
    })
}

/// Assigns or clears (`None`) `canonical_channels.override_category_id`.
/// Hard-rejects cross-provider or non-live assignments.
pub fn assign_channel_category_sync(
    conn: &Connection,
    canonical_id: &str,
    canonical_category_id: Option<i64>,
) -> Result<(), String> {
    let channel_provider_id: String = conn
        .query_row(
            "SELECT provider_id FROM canonical_channels WHERE id = ?1",
            params![canonical_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| format!("Failed to look up canonical channel '{canonical_id}': {e}"))?
        .ok_or_else(|| format!("Canonical channel '{canonical_id}' not found"))?;

    if let Some(cat_id) = canonical_category_id {
        let (cat_provider_id, scope): (String, String) = conn
            .query_row(
                "SELECT provider_id, scope FROM canonical_categories WHERE id = ?1",
                params![cat_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(|e| format!("Failed to look up canonical category {cat_id}: {e}"))?
            .ok_or_else(|| format!("Canonical category {cat_id} not found"))?;

        if scope != "live" {
            return Err(format!(
                "Cannot assign live canonical channel to '{scope}' canonical category {cat_id}"
            ));
        }
        if cat_provider_id != channel_provider_id {
            return Err(format!(
                "Provider mismatch: cannot assign channel '{canonical_id}' (provider '{channel_provider_id}') to category {cat_id} (provider '{cat_provider_id}')"
            ));
        }
    }

    let now = Utc::now().timestamp();
    let changed = conn
        .execute(
            "UPDATE canonical_channels
             SET override_category_id = ?1,
                 updated_at = ?2
             WHERE id = ?3",
            params![canonical_category_id, now, canonical_id],
        )
        .map_err(|e| format!("Failed to assign category to channel '{canonical_id}': {e}"))?;

    if changed == 0 {
        return Err(format!("Canonical channel '{canonical_id}' not found"));
    }

    Ok(())
}

/// Recomputes auto-normalization mappings for all non-manual, non-hidden `provider_categories`
/// rows in `(provider_id, scope)`. Preserves `link_origin = 'manual'`, `hidden = 1`, and never
/// modifies `canonical_channels.override_category_id`.
pub fn resync_auto_categories_sync(
    conn: &mut Connection,
    provider_id: &str,
    scope: &str,
) -> Result<usize, String> {
    let valid_scope = validate_category_scope(scope)?;

    let pending: Vec<String> = {
        let mut stmt = conn
            .prepare(
                "SELECT raw_group
                 FROM provider_categories
                 WHERE provider_id = ?1
                   AND scope = ?2
                   AND link_origin != 'manual'
                   AND hidden = 0
                 ORDER BY raw_group ASC",
            )
            .map_err(|e| format!("Failed to prepare resync_auto_categories query: {e}"))?;
        let rows = stmt
            .query_map(params![provider_id, valid_scope], |r| r.get::<_, String>(0))
            .map_err(|e| format!("Failed to execute resync_auto_categories query: {e}"))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("Failed to read resync_auto_categories rows: {e}"))?
    };

    if pending.is_empty() {
        return Ok(0);
    }

    let tx = conn
        .transaction()
        .map_err(|e| format!("Failed to start resync_auto_categories transaction: {e}"))?;
    let total = sync_provider_categories_in_tx(&tx, provider_id, valid_scope, &pending)?;
    tx.commit()
        .map_err(|e| format!("Failed to commit resync_auto_categories transaction: {e}"))?;

    Ok(total)
}

/// Transactionally detaches every `provider_categories` row (optionally scoped to `provider_id`
/// and/or `scope`) into its own standalone 1-to-1 `canonical_categories` row using `raw_group`
/// as `display_name` (`link_origin = 'auto_exact'`), resets `canonical_channels.override_category_id`
/// for affected live channels, preserves `provider_categories.hidden`, and deletes orphaned
/// non-custom merged `canonical_categories`.
pub fn unmerge_all_categories_sync(
    conn: &mut Connection,
    provider_id: Option<&str>,
    scope: Option<&str>,
) -> Result<UnmergeSummary, String> {
    let valid_scope = match scope {
        Some(s) if !s.trim().is_empty() => Some(validate_category_scope(s)?),
        _ => None,
    };
    let valid_pid = provider_id.map(str::trim).filter(|s| !s.is_empty());

    let tx = conn
        .transaction()
        .map_err(|e| format!("Failed to start unmerge_all_categories transaction: {e}"))?;

    // Snapshot matching provider_categories rows.
    let rows: Vec<(i64, String, String, String, Option<String>, Option<String>, Option<i64>)> = {
        let mut stmt = tx
            .prepare(
                "SELECT id, provider_id, scope, raw_group, region_tag, genre_key, canonical_category_id
                 FROM provider_categories
                 WHERE (?1 IS NULL OR provider_id = ?1)
                   AND (?2 IS NULL OR scope = ?2)
                 ORDER BY provider_id ASC, scope ASC, id ASC",
            )
            .map_err(|e| format!("Failed to prepare unmerge_all_categories select: {e}"))?;
        let rows = stmt
            .query_map(params![valid_pid, valid_scope], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                ))
            })
            .map_err(|e| format!("Failed to execute unmerge_all_categories select: {e}"))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("Failed to read unmerge_all_categories rows: {e}"))?;
        rows
    };

    // Count groups that currently have > 1 provider_categories row attached.
    let mut group_counts: HashMap<i64, usize> = HashMap::new();
    for (_, _, _, _, _, _, canon_id) in &rows {
        if let Some(cid) = canon_id {
            *group_counts.entry(*cid).or_insert(0) += 1;
        }
    }
    let affected_groups = group_counts.values().filter(|&&cnt| cnt > 1).count();
    let affected_feeds = rows.len();

    let mut used_keys: HashSet<(String, String, String)> = HashSet::new();
    {
        let mut insert_cat = tx
            .prepare_cached(
                "INSERT INTO canonical_categories
                    (provider_id, scope, display_name, normalized_key, region_tag, genre_key,
                     sort_order, hidden, is_custom)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, 100, 0, 0)
                 ON CONFLICT(provider_id, scope, normalized_key) DO UPDATE SET
                    display_name = excluded.display_name,
                    region_tag = excluded.region_tag,
                    genre_key = excluded.genre_key,
                    hidden = 0,
                    is_custom = 0",
            )
            .map_err(|e| format!("Failed to prepare standalone canonical_category insert: {e}"))?;
        let mut select_cat_id = tx
            .prepare_cached(
                "SELECT id FROM canonical_categories
                 WHERE provider_id = ?1 AND scope = ?2 AND normalized_key = ?3",
            )
            .map_err(|e| format!("Failed to prepare standalone canonical_category lookup: {e}"))?;
        let mut update_pcat = tx
            .prepare_cached(
                "UPDATE provider_categories
                 SET canonical_category_id = ?1,
                     link_origin = 'auto_exact'
                 WHERE id = ?2",
            )
            .map_err(|e| format!("Failed to prepare provider_category detach update: {e}"))?;

        for (pcat_id, pid, row_scope, raw_group, region_tag, genre_key, _) in &rows {
            let base_key = format!("raw:{}", raw_group.trim().to_lowercase());
            let mut key = base_key.clone();
            if !used_keys.insert((pid.clone(), row_scope.clone(), key.clone())) {
                key = format!("{base_key}::{pcat_id}");
                used_keys.insert((pid.clone(), row_scope.clone(), key.clone()));
            }
            insert_cat
                .execute(params![pid, row_scope, raw_group, key, region_tag, genre_key])
                .map_err(|e| format!("Failed to create standalone category for '{raw_group}': {e}"))?;
            let new_cat_id: i64 = select_cat_id
                .query_row(params![pid, row_scope, key], |r| r.get(0))
                .map_err(|e| format!("Failed to resolve standalone category id for '{raw_group}': {e}"))?;
            // Note: intentionally preserves provider_categories.hidden intact.
            update_pcat
                .execute(params![new_cat_id, pcat_id])
                .map_err(|e| format!("Failed to detach provider_category {pcat_id}: {e}"))?;
        }
    }

    // Reset canonical_channels.override_category_id for affected live channels.
    if valid_scope.is_none() || valid_scope == Some("live") {
        tx.execute(
            "UPDATE canonical_channels
             SET override_category_id = NULL
             WHERE (?1 IS NULL OR provider_id = ?1)
               AND override_category_id IS NOT NULL",
            params![valid_pid],
        )
        .map_err(|e| format!("Failed to clear override_category_id: {e}"))?;
    }

    // Delete orphaned non-custom canonical_categories matching the filter.
    tx.execute(
        "DELETE FROM canonical_categories
         WHERE is_custom = 0
           AND (?1 IS NULL OR provider_id = ?1)
           AND (?2 IS NULL OR scope = ?2)
           AND NOT EXISTS (
               SELECT 1 FROM provider_categories pcat
               WHERE pcat.canonical_category_id = canonical_categories.id
           )
           AND NOT EXISTS (
               SELECT 1 FROM canonical_channels cc
               WHERE cc.override_category_id = canonical_categories.id
           )",
        params![valid_pid, valid_scope],
    )
    .map_err(|e| format!("Failed to delete orphaned merged canonical_categories: {e}"))?;

    tx.commit()
        .map_err(|e| format!("Failed to commit unmerge_all_categories transaction: {e}"))?;

    Ok(UnmergeSummary {
        affected_groups,
        affected_feeds,
        setting_enabled: false,
    })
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
    upsert_live_channels_with_options_sync(conn, provider_id, channels, true, true)
}

/// Inserts/updates live channels for `provider_id`, respecting `auto_merge_channels` and
/// `auto_unify_categories`. Always strictly scoped to `provider_id`.
pub fn upsert_live_channels_with_options_sync(
    conn: &mut Connection,
    provider_id: &str,
    channels: &[(ChannelItem, String)],
    auto_merge_channels: bool,
    auto_unify_categories: bool,
) -> Result<usize, String> {
    if channels.is_empty() {
        return Ok(0);
    }
    let now = Utc::now().timestamp();
    let tx = conn
        .transaction()
        .map_err(|e| format!("Failed to start channel upsert transaction: {e}"))?;

    // For large batch upserts, defer FTS5 trigram indexing to a single batch rebuild
    // at transaction end instead of 25k row-by-row trigger updates.
    let bulk_fts_defer = channels.len() >= 250
        && tx
            .query_row(
                "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'provider_channels_fts'",
                [],
                |_| Ok(true),
            )
            .optional()
            .unwrap_or(None)
            .unwrap_or(false);
    if bulk_fts_defer {
        drop_pc_fts_triggers(&tx)?;
    }

    let mut count = 0usize;
    {
        let mut insert_canon = tx
            .prepare_cached(
                "INSERT INTO canonical_channels
                    (id, provider_id, display_name, normalized_name, group_name, logo_url, pinned_source_id,
                     digits_sig, timeshift, lang_family, region_tag, search_text, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL, ?7, ?8, ?9, ?10, ?11, ?12, ?12)
                 ON CONFLICT(id) DO UPDATE SET
                    display_name = excluded.display_name,
                    normalized_name = excluded.normalized_name,
                    group_name = excluded.group_name,
                    logo_url = COALESCE(NULLIF(TRIM(excluded.logo_url), ''), canonical_channels.logo_url),
                    digits_sig = excluded.digits_sig,
                    timeshift = excluded.timeshift,
                    lang_family = excluded.lang_family,
                    region_tag = excluded.region_tag,
                    search_text = excluded.search_text,
                    updated_at = excluded.updated_at",
            )
            .map_err(|e| format!("Failed to prepare canonical insert: {e}"))?;

        let mut insert_pc = tx
            .prepare_cached(
                "INSERT INTO provider_channels
                    (id, provider_id, remote_id, canonical_channel_id, raw_name, group_name, logo_url, cmd,
                     advertised_res, has_catchup, archive_duration_hours, is_active,
                     normalized_name, tokens_json, digits_sig, timeshift, lang_family, region_tag,
                     is_backup_tag, display_number, epg_id, search_text, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 1, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?22)
                 ON CONFLICT(provider_id, remote_id) DO UPDATE SET
                    raw_name = excluded.raw_name,
                    group_name = excluded.group_name,
                    logo_url = COALESCE(NULLIF(TRIM(excluded.logo_url), ''), provider_channels.logo_url),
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
                    search_text = excluded.search_text,
                    updated_at = excluded.updated_at",
            )
            .map_err(|e| format!("Failed to prepare provider_channel insert: {e}"))?;

        let mut select_existing_canon = tx
            .prepare_cached(
                "SELECT canonical_channel_id FROM provider_channels WHERE provider_id = ?1 AND remote_id = ?2",
            )
            .map_err(|e| format!("Failed to prepare existing canonical lookup: {e}"))?;

        let mut update_canon_logo = tx
            .prepare_cached(
                "UPDATE canonical_channels
                 SET logo_url = ?1, updated_at = ?2
                 WHERE id = ?3 AND (logo_url IS NULL OR TRIM(logo_url) = '')",
            )
            .map_err(|e| format!("Failed to prepare canonical logo update: {e}"))?;

        let mut find_exact_canon = tx
            .prepare_cached(
                "SELECT cc.id
                 FROM canonical_channels cc
                 WHERE cc.provider_id = ?7
                   AND cc.normalized_name = ?1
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

        let mut exact_cache: HashMap<(String, String, i32, String, Option<String>), String> =
            HashMap::new();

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
            let pc_search_text = build_provider_channel_search_text(
                &ch.name,
                &norm.normalized_name,
                group_name,
                &clean_number,
            );

            let existing_canon: Option<String> = select_existing_canon
                .query_row(params![provider_id, ch.id], |row| row.get(0))
                .optional()
                .map_err(|e| format!("Failed to look up existing provider channel: {e}"))?;

            let target_canon = if let Some(existing) = existing_canon {
                existing
            } else {
                let exact_key = if auto_merge_channels
                    && !norm.lang_family.is_empty()
                    && !norm.normalized_name.is_empty()
                {
                    Some((
                        norm.normalized_name.clone(),
                        norm.digits_sig.clone(),
                        norm.timeshift,
                        norm.lang_family.clone(),
                        norm.region_tag.clone(),
                    ))
                } else {
                    None
                };

                let matched_exact = if let Some(ref key) = exact_key {
                    if let Some(cached_id) = exact_cache.get(key) {
                        Some(cached_id.clone())
                    } else {
                        find_exact_canon
                            .query_row(
                                params![
                                    norm.normalized_name,
                                    norm.digits_sig,
                                    norm.timeshift,
                                    norm.lang_family,
                                    norm.region_tag,
                                    pc_id,
                                    provider_id
                                ],
                                |row| row.get::<_, String>(0),
                            )
                            .optional()
                            .map_err(|e| format!("Failed to query exact canonical match: {e}"))?
                    }
                } else {
                    None
                };

                if let Some(matched_id) = matched_exact {
                    if let Some(key) = exact_key {
                        exact_cache.entry(key).or_insert_with(|| matched_id.clone());
                    }
                    if let Some(ref logo) = ch.logo {
                        if !logo.trim().is_empty() {
                            let _ = update_canon_logo.execute(params![logo, now, matched_id]);
                        }
                    }
                    matched_id
                } else {
                    let cc_search_text = normalize_search_text(&ch.name);
                    insert_canon
                        .execute(params![
                            canon_id,
                            provider_id,
                            ch.name,
                            norm.normalized_name,
                            group_name,
                            ch.logo,
                            norm.digits_sig,
                            norm.timeshift,
                            norm.lang_family,
                            norm.region_tag,
                            cc_search_text,
                            now
                        ])
                        .map_err(|e| format!("Failed to insert canonical channel: {e}"))?;
                    if let Some(key) = exact_key {
                        exact_cache.insert(key, canon_id.clone());
                    }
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
                    pc_search_text,
                    now
                ])
                .map_err(|e| format!("Failed to upsert provider channel: {e}"))?;
            count += 1;
        }

        if auto_unify_categories {
            let distinct_groups: Vec<String> = {
                let mut seen = HashSet::new();
                let mut groups = Vec::new();
                for (_, group_name) in channels {
                    if !group_name.trim().is_empty() && seen.insert(group_name.as_str()) {
                        groups.push(group_name.clone());
                    }
                }
                groups
            };
            if !distinct_groups.is_empty() {
                sync_provider_categories_in_tx(&tx, provider_id, "live", &distinct_groups)?;
            }
        }
    }

    if bulk_fts_defer {
        rebuild_pc_fts(&tx)?;
        create_pc_fts_triggers(&tx)?;
    }

    tx.commit()
        .map_err(|e| format!("Failed to commit channel upsert transaction: {e}"))?;
    Ok(count)
}

/// Re-normalizes all `provider_channels` and `canonical_channels` when the stored
/// `normalizer_version` in `catalog_meta` is older than `NORMALIZER_VERSION`.
/// Preserves manual merges (`canonical_channel_id`, `pinned_source_id`), `rejected` pairs,
/// `logo_url`, `has_catchup`, and `probe_telemetry`.
pub fn renormalize_catalog_if_needed_sync(conn: &mut Connection) -> Result<bool, String> {
    let current_ver: i64 = conn
        .query_row(
            "SELECT value FROM catalog_meta WHERE key = 'normalizer_version'",
            [],
            |r| r.get::<_, String>(0),
        )
        .optional()
        .map_err(|e| format!("Failed to read normalizer_version from catalog_meta: {e}"))?
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(0);

    if current_ver >= NORMALIZER_VERSION {
        return Ok(false);
    }

    let now = Utc::now().timestamp();
    let tx = conn
        .transaction()
        .map_err(|e| format!("Failed to start catalog renormalization transaction: {e}"))?;

    {
        let mut pc_stmt = tx
            .prepare("SELECT id, raw_name, group_name FROM provider_channels")
            .map_err(|e| format!("Failed to prepare provider_channels renorm scan: {e}"))?;
        let pc_rows: Vec<(String, String, String)> = pc_stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .map_err(|e| format!("Failed to scan provider_channels for renorm: {e}"))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("Failed to read provider_channel row for renorm: {e}"))?;
        drop(pc_stmt);

        let mut upd_pc = tx
            .prepare_cached(
                "UPDATE provider_channels
                 SET normalized_name = ?1,
                     tokens_json = ?2,
                     digits_sig = ?3,
                     timeshift = ?4,
                     lang_family = ?5,
                     region_tag = ?6,
                     advertised_res = ?7,
                     is_backup_tag = ?8,
                     updated_at = ?9
                 WHERE id = ?10",
            )
            .map_err(|e| format!("Failed to prepare provider_channels renorm update: {e}"))?;

        for (id, raw_name, group_name) in pc_rows {
            let norm = normalize_channel(&raw_name, &group_name);
            let tokens_json =
                serde_json::to_string(&norm.tokens).unwrap_or_else(|_| "[]".to_string());
            let adv_res = norm.advertised_res.or_else(|| infer_advertised_res(&raw_name));
            let is_backup = if norm.is_backup_tag { 1i64 } else { 0i64 };
            upd_pc
                .execute(params![
                    norm.normalized_name,
                    tokens_json,
                    norm.digits_sig,
                    norm.timeshift,
                    norm.lang_family,
                    norm.region_tag,
                    adv_res,
                    is_backup,
                    now,
                    id
                ])
                .map_err(|e| format!("Failed to update provider_channel '{id}' during renorm: {e}"))?;
        }
    }

    {
        let mut cc_stmt = tx
            .prepare("SELECT id, display_name, COALESCE(group_name, '') FROM canonical_channels")
            .map_err(|e| format!("Failed to prepare canonical_channels renorm scan: {e}"))?;
        let cc_rows: Vec<(String, String, String)> = cc_stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .map_err(|e| format!("Failed to scan canonical_channels for renorm: {e}"))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("Failed to read canonical_channel row for renorm: {e}"))?;
        drop(cc_stmt);

        let mut upd_cc = tx
            .prepare_cached(
                "UPDATE canonical_channels
                 SET normalized_name = ?1,
                     digits_sig = ?2,
                     timeshift = ?3,
                     lang_family = ?4,
                     region_tag = ?5,
                     updated_at = ?6
                 WHERE id = ?7",
            )
            .map_err(|e| format!("Failed to prepare canonical_channels renorm update: {e}"))?;

        for (id, display_name, group_name) in cc_rows {
            let norm = normalize_channel(&display_name, &group_name);
            upd_cc
                .execute(params![
                    norm.normalized_name,
                    norm.digits_sig,
                    norm.timeshift,
                    norm.lang_family,
                    norm.region_tag,
                    now,
                    id
                ])
                .map_err(|e| format!("Failed to update canonical_channel '{id}' during renorm: {e}"))?;
        }
    }

    tx.execute(
        "INSERT INTO catalog_meta (key, value) VALUES ('normalizer_version', ?1)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![NORMALIZER_VERSION.to_string()],
    )
    .map_err(|e| format!("Failed to persist normalizer_version: {e}"))?;

    tx.commit()
        .map_err(|e| format!("Failed to commit catalog renormalization transaction: {e}"))?;
    Ok(true)
}

pub fn pin_canonical_source_sync(
    conn: &Connection,
    canonical_channel_id: &str,
    provider_channel_id: Option<&str>,
) -> Result<(), String> {
    let canon_provider_id: String = conn
        .query_row(
            "SELECT provider_id FROM canonical_channels WHERE id = ?1",
            params![canonical_channel_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| format!("Failed to look up canonical channel '{canonical_channel_id}': {e}"))?
        .ok_or_else(|| format!("Canonical channel '{canonical_channel_id}' not found"))?;

    if let Some(pc_id) = provider_channel_id {
        let pc_provider_id: String = conn
            .query_row(
                "SELECT provider_id FROM provider_channels WHERE id = ?1",
                params![pc_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| format!("Failed to look up provider channel '{pc_id}': {e}"))?
            .ok_or_else(|| format!("Provider channel '{pc_id}' not found"))?;

        if pc_provider_id != canon_provider_id {
            return Err(format!(
                "Provider mismatch: cannot pin source '{pc_id}' (provider '{pc_provider_id}') onto canonical channel '{canonical_channel_id}' (provider '{canon_provider_id}')"
            ));
        }
    }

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
             INNER JOIN provider_channels pc
                ON pc.canonical_channel_id = cc.id
               AND pc.provider_id = cc.provider_id
               AND pc.is_active = 1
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
            .prepare_cached(&sql)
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
        let fallback_cid = fallback
            .canonical_id
            .clone()
            .unwrap_or_else(|| canonical_channel_id_for(provider_id, &fallback.id));
        if !emitted_canon.insert(fallback_cid.clone()) {
            continue;
        }
        fallback.canonical_id = Some(fallback_cid);
        if fallback.feed_count == 0 {
            fallback.feed_count = 1;
        }
        out.push(fallback);
    }

    Ok(out)
}

/// Enriches unmerged `ChannelItem`s (1 row per `provider_channel`) with each feed's own
/// `probe_telemetry` badges without collapsing merged canonical groups.
pub fn enrich_unmerged_channels_sync(
    conn: &Connection,
    provider_id: &str,
    items: &[ChannelItem],
) -> Result<Vec<ChannelItem>, String> {
    if items.is_empty() {
        return Ok(Vec::new());
    }

    let remote_ids: Vec<String> = items.iter().map(|c| c.id.clone()).collect();
    let telemetry_list = get_channel_telemetry_sync(conn, provider_id, &remote_ids)?;
    let tel_map: HashMap<String, ChannelTelemetry> = telemetry_list
        .into_iter()
        .map(|t| (t.remote_id.clone(), t))
        .collect();

    let mut canon_map: HashMap<String, String> = HashMap::new();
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
            .map_err(|e| format!("Failed to query canonical ids for unmerged channels: {e}"))?;
        let rows = stmt
            .query_map(params_from_iter(bind), |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })
            .map_err(|e| format!("Failed to execute unmerged canonical lookup: {e}"))?;
        for row in rows {
            let (rid, cid) =
                row.map_err(|e| format!("Failed to read unmerged canonical row: {e}"))?;
            canon_map.insert(rid, cid);
        }
    }

    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let mut row = item.clone();
        row.canonical_id = canon_map
            .get(&item.id)
            .cloned()
            .or_else(|| Some(canonical_channel_id_for(provider_id, &item.id)));
        row.feed_count = 1;
        row.feeds = Vec::new();
        if let Some(tel) = tel_map.get(&item.id) {
            row.best_is_fake_4k = tel.is_fake_4k;
            row.best_resolution_label =
                format_probed_resolution_label(&tel.status, tel.height, tel.fps, tel.is_fake_4k);
        }
        out.push(row);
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

/// Returns SQLite `PRAGMA compile_options` reported by the bundled `rusqlite` engine.
pub fn sqlite_compile_options(conn: &Connection) -> Vec<String> {
    let Ok(mut stmt) = conn.prepare("PRAGMA compile_options") else {
        return Vec::new();
    };
    stmt.query_map([], |r| r.get::<_, String>(0))
        .ok()
        .map(|rows| rows.filter_map(Result::ok).collect())
        .unwrap_or_default()
}

/// Normalizes a search query or haystack: NFD folds diacritics/accents, strips Arabic tatweel,
/// replaces common IPTV delimiters (`|`, `:`, `-`, `/`, `_`, brackets, punctuation) with spaces,
/// lowercases, and collapses whitespace.
pub fn normalize_search_text(input: &str) -> String {
    let folded = fold_nfd(input);
    let mut out = String::with_capacity(folded.len());
    let mut last_space = true;
    for c in folded.chars() {
        if c == '\u{0640}' {
            // Arabic tatweel / kashida
            continue;
        }
        if c.is_alphanumeric() {
            out.push(c);
            last_space = false;
        } else if !last_space {
            out.push(' ');
            last_space = true;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

/// Counts active live `provider_channels` synced for `provider_id`.
pub fn count_active_live_channels_sync(
    conn: &Connection,
    provider_id: &str,
) -> Result<usize, String> {
    let cnt: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM provider_channels WHERE provider_id = ?1 AND is_active = 1",
            params![provider_id],
            |r| r.get(0),
        )
        .map_err(|e| format!("Failed to count active live channels for '{provider_id}': {e}"))?;
    Ok(cnt.max(0) as usize)
}

/// Provider-scoped, accent/delimiter-normalized, paginated live channel search.
///
/// - When `channel_merging_enabled == true`: returns strictly 1 row per `canonical_id`,
///   matching either the canonical `display_name` OR any active feed's `raw_name`,
///   `normalized_name`, `group_name`, or `display_number`.
/// - When `channel_merging_enabled == false`: returns strictly 1 row per `provider_channel_id`,
///   matching that feed's `raw_name`, `normalized_name`, `group_name`, or `display_number`.
/// - Paginates BEFORE calling `load_canonical_feeds_map_sync` or loading telemetry so only
///   the current page's rows are enriched and serialized over IPC.
pub fn search_live_channels_sync(
    conn: &Connection,
    provider_id: &str,
    query: &str,
    category_filter: &LiveCategoryFilter,
    channel_merging_enabled: bool,
    page: usize,
    page_size: usize,
) -> Result<PagedChannelResponse, String> {
    let effective_page_size = page_size.clamp(1, 200);
    let target_page = page.max(1);
    let offset = (target_page - 1) * effective_page_size;
    let norm_query = normalize_search_text(query);
    let query_tokens: Vec<&str> = norm_query.split_whitespace().collect();
    let cat_id_label = match category_filter {
        LiveCategoryFilter::All => "*".to_string(),
        LiveCategoryFilter::Unified(id) => id.to_string(),
        LiveCategoryFilter::ProviderGroup(g) => g.clone(),
    };

    // Fast SQL-paginated path for empty query on `All` channels (no full-table load in Rust!).
    if query_tokens.is_empty() && matches!(category_filter, LiveCategoryFilter::All) {
        if channel_merging_enabled {
            let total_items: usize = conn
                .query_row(
                    "SELECT COUNT(*) FROM canonical_channels cc
                     WHERE cc.provider_id = ?1
                       AND EXISTS (
                           SELECT 1 FROM provider_channels pc
                           WHERE pc.provider_id = ?1
                             AND pc.is_active = 1
                             AND pc.canonical_channel_id = cc.id
                       )",
                    params![provider_id],
                    |r| r.get::<_, i64>(0),
                )
                .map_err(|e| format!("Failed to count active canonical channels: {e}"))?
                .max(0) as usize;
            let page_canon_ids: Vec<String> = {
                let mut stmt = conn
                    .prepare_cached(
                        "SELECT cc.id FROM canonical_channels cc
                         WHERE cc.provider_id = ?1
                           AND EXISTS (
                               SELECT 1 FROM provider_channels pc
                               WHERE pc.provider_id = ?1
                                 AND pc.is_active = 1
                                 AND pc.canonical_channel_id = cc.id
                           )
                         ORDER BY LOWER(cc.display_name) ASC, cc.id ASC
                         LIMIT ?2 OFFSET ?3",
                    )
                    .map_err(|e| format!("Failed to prepare paged canonical list: {e}"))?;
                let rows = stmt
                    .query_map(
                        params![provider_id, effective_page_size as i64, offset as i64],
                        |r| r.get::<_, String>(0),
                    )
                    .map_err(|e| format!("Failed to execute paged canonical list: {e}"))?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|e| format!("Failed to read paged canonical id: {e}"))?;
                rows
            };
            if page_canon_ids.is_empty() {
                return Ok(PagedChannelResponse {
                    page: target_page,
                    total_items,
                    page_size: effective_page_size,
                    items: Vec::new(),
                    cancelled: false,
                });
            }
            let now_ts = Utc::now().timestamp();
            let feeds_map = load_canonical_feeds_map_sync(conn, &page_canon_ids, now_ts)?;
            let mut items = Vec::with_capacity(page_canon_ids.len());
            for cid in page_canon_ids {
                if let Some((canon_name, canon_logo, feeds)) = feeds_map.get(&cid) {
                    let same_provider_feeds: Vec<ChannelFeedDto> = feeds
                        .iter()
                        .filter(|f| f.provider_id == provider_id)
                        .cloned()
                        .collect();
                    if let Some(item) = build_canonical_channel_item(
                        cid,
                        canon_name,
                        canon_logo.as_deref(),
                        cat_id_label.clone(),
                        same_provider_feeds,
                    ) {
                        items.push(item);
                    }
                }
            }
            return Ok(PagedChannelResponse {
                page: target_page,
                total_items,
                page_size: effective_page_size,
                items,
                cancelled: false,
            });
        } else {
            let total_items: usize = conn
                .query_row(
                    "SELECT COUNT(*) FROM provider_channels
                     WHERE provider_id = ?1 AND is_active = 1",
                    params![provider_id],
                    |r| r.get::<_, i64>(0),
                )
                .map_err(|e| format!("Failed to count active provider channels: {e}"))?
                .max(0) as usize;
            let mut stmt = conn
                .prepare_cached(
                    "SELECT pc.remote_id, pc.canonical_channel_id, pc.raw_name,
                            pc.display_number, pc.logo_url, pc.cmd, pc.has_catchup,
                            pc.archive_duration_hours, pc.epg_id,
                            COALESCE(pt.status, 'unknown'), pt.height, pt.fps, pc.advertised_res
                     FROM provider_channels pc
                     LEFT JOIN probe_telemetry pt ON pt.provider_channel_id = pc.id
                     WHERE pc.provider_id = ?1 AND pc.is_active = 1
                     ORDER BY LOWER(pc.raw_name) ASC, pc.id ASC
                     LIMIT ?2 OFFSET ?3",
                )
                .map_err(|e| format!("Failed to prepare paged unmerged list: {e}"))?;
            let items: Vec<ChannelItem> = stmt
                .query_map(
                    params![provider_id, effective_page_size as i64, offset as i64],
                    |r| {
                        let remote_id: String = r.get(0)?;
                        let canon_id: String = r.get(1)?;
                        let raw_name: String = r.get(2)?;
                        let display_number: String = r.get(3)?;
                        let logo_url: Option<String> = r.get(4)?;
                        let cmd: String = r.get(5)?;
                        let has_catchup: i64 = r.get(6)?;
                        let archive_duration_hours: Option<i64> = r.get(7)?;
                        let epg_id: Option<String> = r.get(8)?;
                        let status: String = r.get(9)?;
                        let height: Option<i64> = r.get(10)?;
                        let fps: Option<f64> = r.get(11)?;
                        let adv_res: Option<i64> = r.get(12)?;
                        let is_fake_4k = compute_is_fake_4k(adv_res, &status, height);
                        let best_resolution_label =
                            format_probed_resolution_label(&status, height, fps, is_fake_4k);
                        let number = if display_number.trim().is_empty() {
                            remote_id.clone()
                        } else {
                            display_number
                        };
                        Ok(ChannelItem {
                            id: remote_id,
                            number,
                            name: raw_name,
                            logo: logo_url,
                            category_id: cat_id_label.clone(),
                            cmd,
                            has_archive: has_catchup != 0,
                            archive_duration_hours,
                            canonical_id: Some(canon_id),
                            epg_id,
                            feed_count: 1,
                            feeds: Vec::new(),
                            best_resolution_label,
                            best_is_fake_4k: is_fake_4k,
                        })
                    },
                )
                .map_err(|e| format!("Failed to execute paged unmerged list: {e}"))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| format!("Failed to read paged unmerged row: {e}"))?;
            return Ok(PagedChannelResponse {
                page: target_page,
                total_items,
                page_size: effective_page_size,
                items,
                cancelled: false,
            });
        }
    }

    // Build optional FTS5 trigram pre-filter expression for tokens with >= 3 Unicode chars.
    // Short tokens (1-2 chars) are NEVER dropped: they are enforced in SQL as an additional
    // stage-2 AND filter (word-boundary for non-final completed words, substring for the final
    // token while typing) AND verified in Rust against pre-folded search_text.
    let mut fts_tokens: Vec<String> = Vec::new();
    let mut short_tokens: Vec<(&str, bool)> = Vec::new(); // (token, require_word_boundary)
    for (idx, &tok) in query_tokens.iter().enumerate() {
        if tok.chars().count() >= 3 {
            fts_tokens.push(format!("\"{}\"", tok.replace('"', "\"\"")));
        } else {
            let is_final = idx + 1 == query_tokens.len();
            short_tokens.push((tok, !is_final));
        }
    }
    let use_fts = !fts_tokens.is_empty()
        && conn
            .query_row(
                "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'provider_channels_fts'",
                [],
                |_| Ok(true),
            )
            .optional()
            .unwrap_or(None)
            .unwrap_or(false);
    let fts_expr = if use_fts {
        Some(fts_tokens.join(" AND "))
    } else {
        None
    };

    // Build stage-2 SQL AND clauses for short tokens (1-2 chars) and bind values.
    let build_short_sql = |start_param_idx: usize,
                           include_canon: bool,
                           short_toks: &[(&str, bool)]|
     -> (String, Vec<String>) {
        let mut sql = String::new();
        let mut binds = Vec::with_capacity(short_toks.len());
        for (i, &(tok, word_boundary)) in short_toks.iter().enumerate() {
            let p = start_param_idx + i;
            if word_boundary {
                if include_canon {
                    sql.push_str(&format!(
                        " AND ((' ' || pc.search_text || ' ') LIKE ?{p} OR (' ' || cc.search_text || ' ') LIKE ?{p})"
                    ));
                } else {
                    sql.push_str(&format!(" AND (' ' || pc.search_text || ' ') LIKE ?{p}"));
                }
                binds.push(format!("% {tok} %"));
            } else {
                if include_canon {
                    sql.push_str(&format!(
                        " AND (instr(pc.search_text, ?{p}) > 0 OR instr(cc.search_text, ?{p}) > 0)"
                    ));
                } else {
                    sql.push_str(&format!(" AND instr(pc.search_text, ?{p}) > 0"));
                }
                binds.push(tok.to_string());
            }
        }
        (sql, binds)
    };

    // Row tuple uses pre-folded `search_text` columns (zero NFD normalization per row!).
    type SearchRow = (
        String,         // 0: pc.id
        String,         // 1: pc.remote_id
        String,         // 2: pc.canonical_channel_id
        String,         // 3: pc.raw_name
        String,         // 4: pc.search_text
        String,         // 5: pc.display_number
        Option<String>, // 6: pc.logo_url
        String,         // 7: pc.cmd
        i64,            // 8: pc.has_catchup
        Option<i64>,    // 9: pc.archive_duration_hours
        Option<String>, // 10: pc.epg_id
        String,         // 11: cc.display_name
        String,         // 12: cc.search_text
        String,         // 13: pc.group_name
    );

    let map_row = |r: &rusqlite::Row<'_>| -> rusqlite::Result<SearchRow> {
        Ok((
            r.get(0)?,
            r.get(1)?,
            r.get(2)?,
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
            r.get(13)?,
        ))
    };

    let raw_rows: Vec<SearchRow> = match (category_filter, fts_expr.as_deref()) {
        (LiveCategoryFilter::All, Some(expr)) => {
            let (short_sql, short_binds) =
                build_short_sql(3, channel_merging_enabled, &short_tokens);
            let sql = format!(
                "SELECT pc.id, pc.remote_id, pc.canonical_channel_id,
                        pc.raw_name, pc.search_text, pc.display_number,
                        pc.logo_url, pc.cmd, pc.has_catchup, pc.archive_duration_hours,
                        pc.epg_id, cc.display_name, cc.search_text, pc.group_name
                 FROM provider_channels_fts fts
                 INNER JOIN provider_channels pc ON pc.rowid = fts.rowid
                 INNER JOIN canonical_channels cc ON cc.id = pc.canonical_channel_id
                 WHERE provider_channels_fts MATCH ?1
                   AND pc.provider_id = ?2
                   AND cc.provider_id = ?2
                   AND pc.is_active = 1{short_sql}"
            );
            let mut stmt = conn
                .prepare_cached(&sql)
                .map_err(|e| format!("Failed to prepare FTS live search query (all): {e}"))?;
            let mut bind_vals: Vec<&dyn rusqlite::ToSql> = Vec::with_capacity(2 + short_binds.len());
            bind_vals.push(&expr);
            bind_vals.push(&provider_id);
            for b in &short_binds {
                bind_vals.push(b);
            }
            let rows = stmt
                .query_map(rusqlite::params_from_iter(bind_vals), map_row)
                .map_err(|e| format!("Failed to execute FTS live search query (all): {e}"))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| format!("Failed to read FTS live search row (all): {e}"))?;
            rows
        }
        (LiveCategoryFilter::All, None) => {
            let (short_sql, short_binds) =
                build_short_sql(2, channel_merging_enabled, &short_tokens);
            let sql = format!(
                "SELECT pc.id, pc.remote_id, pc.canonical_channel_id,
                        pc.raw_name, pc.search_text, pc.display_number,
                        pc.logo_url, pc.cmd, pc.has_catchup, pc.archive_duration_hours,
                        pc.epg_id, cc.display_name, cc.search_text, pc.group_name
                 FROM provider_channels pc INDEXED BY idx_provider_channels_provider_id
                 INNER JOIN canonical_channels cc ON cc.id = pc.canonical_channel_id
                 WHERE pc.provider_id = ?1
                   AND cc.provider_id = ?1
                   AND pc.is_active = 1{short_sql}"
            );
            let mut stmt = conn
                .prepare_cached(&sql)
                .map_err(|e| format!("Failed to prepare live search query (all): {e}"))?;
            let mut bind_vals: Vec<&dyn rusqlite::ToSql> = Vec::with_capacity(1 + short_binds.len());
            bind_vals.push(&provider_id);
            for b in &short_binds {
                bind_vals.push(b);
            }
            let rows = stmt
                .query_map(rusqlite::params_from_iter(bind_vals), map_row)
                .map_err(|e| format!("Failed to execute live search query (all): {e}"))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| format!("Failed to read live search row (all): {e}"))?;
            rows
        }
        (LiveCategoryFilter::ProviderGroup(group_name), Some(expr)) => {
            let target_group = group_name.trim().to_string();
            let (short_sql, short_binds) =
                build_short_sql(4, channel_merging_enabled, &short_tokens);
            let sql = format!(
                "SELECT pc.id, pc.remote_id, pc.canonical_channel_id,
                        pc.raw_name, pc.search_text, pc.display_number,
                        pc.logo_url, pc.cmd, pc.has_catchup, pc.archive_duration_hours,
                        pc.epg_id, cc.display_name, cc.search_text, pc.group_name
                 FROM provider_channels_fts fts
                 INNER JOIN provider_channels pc ON pc.rowid = fts.rowid
                 INNER JOIN canonical_channels cc ON cc.id = pc.canonical_channel_id
                 WHERE provider_channels_fts MATCH ?1
                   AND pc.provider_id = ?2
                   AND cc.provider_id = ?2
                   AND pc.is_active = 1
                   AND LOWER(TRIM(pc.group_name)) = LOWER(?3){short_sql}"
            );
            let mut stmt = conn
                .prepare_cached(&sql)
                .map_err(|e| format!("Failed to prepare FTS live search query (group): {e}"))?;
            let mut bind_vals: Vec<&dyn rusqlite::ToSql> = Vec::with_capacity(3 + short_binds.len());
            bind_vals.push(&expr);
            bind_vals.push(&provider_id);
            bind_vals.push(&target_group);
            for b in &short_binds {
                bind_vals.push(b);
            }
            let rows = stmt
                .query_map(rusqlite::params_from_iter(bind_vals), map_row)
                .map_err(|e| format!("Failed to execute FTS live search query (group): {e}"))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| format!("Failed to read FTS live search row (group): {e}"))?;
            rows
        }
        (LiveCategoryFilter::ProviderGroup(group_name), None) => {
            let target_group = group_name.trim().to_string();
            let (short_sql, short_binds) =
                build_short_sql(3, channel_merging_enabled, &short_tokens);
            let sql_exact = format!(
                "SELECT pc.id, pc.remote_id, pc.canonical_channel_id,
                        pc.raw_name, pc.search_text, pc.display_number,
                        pc.logo_url, pc.cmd, pc.has_catchup, pc.archive_duration_hours,
                        pc.epg_id, cc.display_name, cc.search_text, pc.group_name
                 FROM provider_channels pc INDEXED BY idx_provider_channels_prov_active_group_canon
                 INNER JOIN canonical_channels cc ON cc.id = pc.canonical_channel_id
                 WHERE pc.provider_id = ?1
                   AND pc.is_active = 1
                   AND pc.group_name = ?2
                   AND cc.provider_id = ?1{short_sql}"
            );
            let mut stmt_exact = conn
                .prepare_cached(&sql_exact)
                .map_err(|e| format!("Failed to prepare exact live search query (group): {e}"))?;
            let mut bind_vals: Vec<&dyn rusqlite::ToSql> = Vec::with_capacity(2 + short_binds.len());
            bind_vals.push(&provider_id);
            bind_vals.push(&target_group);
            for b in &short_binds {
                bind_vals.push(b);
            }
            let exact_rows = stmt_exact
                .query_map(rusqlite::params_from_iter(bind_vals.iter().copied()), map_row)
                .map_err(|e| format!("Failed to execute exact live search query (group): {e}"))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| format!("Failed to read exact live search row (group): {e}"))?;
            if !exact_rows.is_empty() {
                exact_rows
            } else {
                let sql_ci = format!(
                    "SELECT pc.id, pc.remote_id, pc.canonical_channel_id,
                            pc.raw_name, pc.search_text, pc.display_number,
                            pc.logo_url, pc.cmd, pc.has_catchup, pc.archive_duration_hours,
                            pc.epg_id, cc.display_name, cc.search_text, pc.group_name
                     FROM provider_channels pc INDEXED BY idx_provider_channels_provider_id
                     INNER JOIN canonical_channels cc ON cc.id = pc.canonical_channel_id
                     WHERE pc.provider_id = ?1
                       AND cc.provider_id = ?1
                       AND pc.is_active = 1
                       AND LOWER(TRIM(pc.group_name)) = LOWER(?2){short_sql}"
                );
                let mut stmt = conn
                    .prepare_cached(&sql_ci)
                    .map_err(|e| format!("Failed to prepare live search query (group): {e}"))?;
                let rows = stmt
                    .query_map(rusqlite::params_from_iter(bind_vals), map_row)
                    .map_err(|e| format!("Failed to execute live search query (group): {e}"))?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|e| format!("Failed to read live search row (group): {e}"))?;
                rows
            }
        }
        (LiveCategoryFilter::Unified(cat_id), Some(expr)) => {
            let (short_sql, short_binds) =
                build_short_sql(4, channel_merging_enabled, &short_tokens);
            let sql = format!(
                "SELECT pc.id, pc.remote_id, pc.canonical_channel_id,
                        pc.raw_name, pc.search_text, pc.display_number,
                        pc.logo_url, pc.cmd, pc.has_catchup, pc.archive_duration_hours,
                        pc.epg_id, cc.display_name, cc.search_text, pc.group_name
                 FROM provider_channels_fts fts
                 INNER JOIN provider_channels pc ON pc.rowid = fts.rowid
                 INNER JOIN canonical_channels cc ON cc.id = pc.canonical_channel_id
                 WHERE provider_channels_fts MATCH ?1
                   AND pc.provider_id = ?2
                   AND cc.provider_id = ?2
                   AND pc.is_active = 1
                   AND (
                       cc.override_category_id = ?3
                       OR (
                           cc.override_category_id IS NULL
                           AND EXISTS (
                               SELECT 1
                               FROM provider_categories pcat
                               WHERE pcat.provider_id = pc.provider_id
                                 AND pcat.scope = 'live'
                                 AND pcat.raw_group = pc.group_name
                                 AND pcat.canonical_category_id = ?3
                           )
                       )
                   ){short_sql}"
            );
            let mut stmt = conn
                .prepare_cached(&sql)
                .map_err(|e| format!("Failed to prepare FTS live search query (unified): {e}"))?;
            let mut bind_vals: Vec<&dyn rusqlite::ToSql> = Vec::with_capacity(3 + short_binds.len());
            bind_vals.push(&expr);
            bind_vals.push(&provider_id);
            bind_vals.push(cat_id);
            for b in &short_binds {
                bind_vals.push(b);
            }
            let rows = stmt
                .query_map(rusqlite::params_from_iter(bind_vals), map_row)
                .map_err(|e| format!("Failed to execute FTS live search query (unified): {e}"))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| format!("Failed to read FTS live search row (unified): {e}"))?;
            rows
        }
        (LiveCategoryFilter::Unified(cat_id), None) => {
            let (short_sql, short_binds) =
                build_short_sql(3, channel_merging_enabled, &short_tokens);
            let sql = format!(
                "SELECT pc.id, pc.remote_id, pc.canonical_channel_id,
                        pc.raw_name, pc.search_text, pc.display_number,
                        pc.logo_url, pc.cmd, pc.has_catchup, pc.archive_duration_hours,
                        pc.epg_id, cc.display_name, cc.search_text, pc.group_name
                 FROM provider_channels pc
                 INNER JOIN canonical_channels cc ON cc.id = pc.canonical_channel_id
                 WHERE pc.provider_id = ?1
                   AND cc.provider_id = ?1
                   AND pc.is_active = 1
                   AND (
                       cc.override_category_id = ?2
                       OR (
                           cc.override_category_id IS NULL
                           AND EXISTS (
                               SELECT 1
                               FROM provider_categories pcat
                               WHERE pcat.provider_id = pc.provider_id
                                 AND pcat.scope = 'live'
                                 AND pcat.raw_group = pc.group_name
                                 AND pcat.canonical_category_id = ?2
                           )
                       )
                   ){short_sql}"
            );
            let mut stmt = conn
                .prepare_cached(&sql)
                .map_err(|e| format!("Failed to prepare live search query (unified): {e}"))?;
            let mut bind_vals: Vec<&dyn rusqlite::ToSql> = Vec::with_capacity(2 + short_binds.len());
            bind_vals.push(&provider_id);
            bind_vals.push(cat_id);
            for b in &short_binds {
                bind_vals.push(b);
            }
            let rows = stmt
                .query_map(rusqlite::params_from_iter(bind_vals), map_row)
                .map_err(|e| format!("Failed to execute live search query (unified): {e}"))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| format!("Failed to read live search row (unified): {e}"))?;
            rows
        }
    };

    // Zero-allocation word-boundary helper for normalized space-delimited text.
    let token_matches = |haystack: &str, tok: &str, word_boundary: bool| -> bool {
        if word_boundary {
            haystack.split(' ').any(|w| w == tok)
        } else {
            haystack.contains(tok)
        }
    };

    // Fast zero-allocation check against pre-folded `search_text`; enforces word-boundary
    // matching on non-final short tokens (1-2 chars) and substring/prefix matching on the
    // final token and 3+ char tokens.
    let row_matches = |row: &SearchRow, include_canon: bool| -> bool {
        if query_tokens.is_empty() {
            return true;
        }
        let pc_st = row.4.as_str();
        let cc_st = row.12.as_str();
        let all_in_pre_folded = query_tokens.iter().enumerate().all(|(idx, tok)| {
            let is_final = idx + 1 == query_tokens.len();
            let need_boundary = tok.chars().count() < 3 && !is_final;
            token_matches(pc_st, tok, need_boundary)
                || (include_canon && token_matches(cc_st, tok, need_boundary))
        });
        if all_in_pre_folded {
            return true;
        }
        if use_fts {
            let fallback = normalize_search_text(&format!(
                "{} {} {} {}",
                row.3,
                row.13,
                row.5,
                if include_canon { row.11.as_str() } else { "" }
            ));
            return query_tokens.iter().enumerate().all(|(idx, tok)| {
                let is_final = idx + 1 == query_tokens.len();
                let need_boundary = tok.chars().count() < 3 && !is_final;
                token_matches(&fallback, tok, need_boundary)
            });
        }
        false
    };

    if channel_merging_enabled {
        // Strictly 1 row per `canonical_id`. Match if canonical display_name OR any active feed matches.
        let mut matched_canons: HashMap<String, String> = HashMap::new();
        for row in &raw_rows {
            let canon_id = &row.2;
            if matched_canons.contains_key(canon_id) {
                continue;
            }
            if row_matches(row, true) {
                matched_canons.insert(canon_id.clone(), row.11.clone());
            }
        }

        let mut ordered: Vec<(String, String)> = matched_canons
            .into_iter()
            .map(|(cid, name)| (cid, name.to_lowercase()))
            .collect();
        ordered.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));

        let total_items = ordered.len();
        let page_canon_ids: Vec<String> = ordered
            .into_iter()
            .skip(offset)
            .take(effective_page_size)
            .map(|(cid, _)| cid)
            .collect();

        if page_canon_ids.is_empty() {
            return Ok(PagedChannelResponse {
                page: target_page,
                total_items,
                page_size: effective_page_size,
                items: Vec::new(),
                cancelled: false,
            });
        }

        let now_ts = Utc::now().timestamp();
        let feeds_map = load_canonical_feeds_map_sync(conn, &page_canon_ids, now_ts)?;
        let mut items = Vec::with_capacity(page_canon_ids.len());
        for cid in page_canon_ids {
            if let Some((canon_name, canon_logo, feeds)) = feeds_map.get(&cid) {
                let same_provider_feeds: Vec<ChannelFeedDto> = feeds
                    .iter()
                    .filter(|f| f.provider_id == provider_id)
                    .cloned()
                    .collect();
                if let Some(item) = build_canonical_channel_item(
                    cid,
                    canon_name,
                    canon_logo.as_deref(),
                    cat_id_label.clone(),
                    same_provider_feeds,
                ) {
                    items.push(item);
                }
            }
        }

        return Ok(PagedChannelResponse {
            page: target_page,
            total_items,
            page_size: effective_page_size,
            items,
            cancelled: false,
        });
    }

    // Merging OFF: strictly 1 row per `provider_channel_id`.
    let mut matched_indices: Vec<(usize, String, String)> = Vec::new();
    for (idx, row) in raw_rows.iter().enumerate() {
        if row_matches(row, false) {
            matched_indices.push((idx, row.3.to_lowercase(), row.0.clone()));
        }
    }

    matched_indices.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.2.cmp(&b.2)));
    let total_items = matched_indices.len();
    let page_slice: Vec<usize> = matched_indices
        .into_iter()
        .skip(offset)
        .take(effective_page_size)
        .map(|(idx, _, _)| idx)
        .collect();

    if page_slice.is_empty() {
        return Ok(PagedChannelResponse {
            page: target_page,
            total_items,
            page_size: effective_page_size,
            items: Vec::new(),
            cancelled: false,
        });
    }

    let page_remote_ids: Vec<String> = page_slice
        .iter()
        .map(|&idx| raw_rows[idx].1.clone())
        .collect();
    let tel_map: HashMap<String, ChannelTelemetry> =
        get_channel_telemetry_sync(conn, provider_id, &page_remote_ids)?
            .into_iter()
            .map(|t| (t.remote_id.clone(), t))
            .collect();

    let mut items = Vec::with_capacity(page_slice.len());
    for idx in page_slice {
        let row = &raw_rows[idx];
        let remote_id = &row.1;
        let canon_id = &row.2;
        let raw_name = &row.3;
        let display_number = &row.5;
        let logo_url = &row.6;
        let cmd = &row.7;
        let has_catchup = row.8;
        let archive_duration_hours = row.9;
        let epg_id = &row.10;
        let number = if display_number.trim().is_empty() {
            remote_id.clone()
        } else {
            display_number.clone()
        };
        let (best_resolution_label, best_is_fake_4k) = match tel_map.get(remote_id) {
            Some(tel) => (
                format_probed_resolution_label(&tel.status, tel.height, tel.fps, tel.is_fake_4k),
                tel.is_fake_4k,
            ),
            None => (None, false),
        };
        items.push(ChannelItem {
            id: remote_id.clone(),
            number,
            name: raw_name.clone(),
            logo: logo_url.clone(),
            category_id: cat_id_label.clone(),
            cmd: cmd.clone(),
            has_archive: has_catchup != 0,
            archive_duration_hours,
            canonical_id: Some(canon_id.clone()),
            epg_id: epg_id.clone(),
            feed_count: 1,
            feeds: Vec::new(),
            best_resolution_label,
            best_is_fake_4k,
        });
    }

    Ok(PagedChannelResponse {
        page: target_page,
        total_items,
        page_size: effective_page_size,
        items,
        cancelled: false,
    })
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
                (id, provider_id, display_name, normalized_name, pinned_source_id, created_at, updated_at)
             VALUES ('c1', 'p1', 'Test', 'test', 'nonexistent-pc', 1, 1)",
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
            "INSERT INTO canonical_channels (id, provider_id, display_name, normalized_name, pinned_source_id, created_at, updated_at)
             VALUES ('c1', 'p1', 'Ch', 'ch', NULL, 1, 1)",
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

    #[test]
    fn category_unifier_migration_is_idempotent_and_enforces_constraints() {
        let db = CatalogDb::open_in_memory().expect("open in-memory db");
        let conn = db.conn.lock().unwrap();

        // Running initialization and migration a second time must be idempotent.
        init_schema(&conn).expect("second init_schema must succeed");
        migrate_phase2_schema(&conn).expect("second migrate_phase2_schema must succeed");
        migrate_category_unifier_schema(&conn)
            .expect("second migrate_category_unifier_schema must succeed");

        let fk_enabled: i64 = conn
            .query_row("PRAGMA foreign_keys;", [], |r| r.get(0))
            .unwrap();
        assert_eq!(fk_enabled, 1, "PRAGMA foreign_keys must be ON");

        upsert_provider_sync(&conn, "p1", "Provider One", "stalker", "acct-1").unwrap();

        // scope CHECK must reject invalid values on both canonical_categories and provider_categories.
        let bad_canon_scope = conn.execute(
            "INSERT INTO canonical_categories (provider_id, scope, display_name, normalized_key)
             VALUES ('p1', 'radio', 'Radio', 'radio')",
            [],
        );
        assert!(bad_canon_scope.is_err(), "canonical_categories.scope CHECK must reject 'radio'");

        let bad_prov_scope = conn.execute(
            "INSERT INTO provider_categories (provider_id, scope, raw_group, normalized_key)
             VALUES ('p1', 'invalid', 'Group', 'group')",
            [],
        );
        assert!(bad_prov_scope.is_err(), "provider_categories.scope CHECK must reject 'invalid'");

        // link_origin CHECK must reject invalid values.
        let bad_origin = conn.execute(
            "INSERT INTO provider_categories (provider_id, scope, raw_group, normalized_key, link_origin)
             VALUES ('p1', 'live', 'Sports', 'sports', 'auto_guess')",
            [],
        );
        assert!(bad_origin.is_err(), "provider_categories.link_origin CHECK must reject 'auto_guess'");

        // Insert valid canonical category, provider category, and canonical channel referencing it.
        conn.execute(
            "INSERT INTO canonical_categories (id, provider_id, scope, display_name, normalized_key)
             VALUES (1, 'p1', 'live', 'Sports', 'sports')",
            [],
        )
        .unwrap();

        conn.execute(
            "INSERT INTO provider_categories
                (id, provider_id, scope, raw_group, normalized_key, canonical_category_id, link_origin)
             VALUES (10, 'p1', 'live', 'UK | SPORTS', 'sports', 1, 'auto_exact')",
            [],
        )
        .unwrap();

        conn.execute(
            "INSERT INTO canonical_channels
                (id, provider_id, display_name, normalized_name, override_category_id, created_at, updated_at)
             VALUES ('cc1', 'p1', 'Sky Sports', 'sky sports', 1, 1, 1)",
            [],
        )
        .unwrap();

        // Deleting canonical_categories row must ON DELETE SET NULL on both child tables.
        conn.execute("DELETE FROM canonical_categories WHERE id = 1", [])
            .unwrap();

        let pc_cat_id: Option<i64> = conn
            .query_row(
                "SELECT canonical_category_id FROM provider_categories WHERE id = 10",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(
            pc_cat_id.is_none(),
            "provider_categories.canonical_category_id must be set to NULL on delete"
        );

        let cc_override_id: Option<i64> = conn
            .query_row(
                "SELECT override_category_id FROM canonical_channels WHERE id = 'cc1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(
            cc_override_id.is_none(),
            "canonical_channels.override_category_id must be set to NULL on delete"
        );
    }

    #[test]
    fn live_and_vod_uk_movies_stay_separate_canonical_categories() {
        let db = CatalogDb::open_in_memory().expect("open in-memory db");
        let mut conn = db.conn.lock().unwrap();
        upsert_provider_sync(&conn, "p1", "Provider One", "xtream", "acct-1").unwrap();

        upsert_live_channels_sync(
            &mut conn,
            "p1",
            &[(sample_channel("10", "Sky Cinema"), "UK | MOVIES 4K".to_string())],
        )
        .unwrap();

        let vod_synced = sync_provider_categories_sync(
            &mut conn,
            "p1",
            "vod",
            &["UK: Films HD".to_string()],
        )
        .unwrap();
        assert_eq!(vod_synced, 1);

        let live_cats = get_unified_categories_sync(&conn, "p1", "live", false).unwrap();
        let vod_cats = get_unified_categories_sync(&conn, "p1", "vod", false).unwrap();
        let series_cats = get_unified_categories_sync(&conn, "p1", "series", false).unwrap();

        assert_eq!(live_cats.len(), 1);
        assert_eq!(vod_cats.len(), 1);
        assert!(series_cats.is_empty());

        assert_eq!(live_cats[0].display_name, "UK • Movies");
        assert_eq!(vod_cats[0].display_name, "UK • Movies");
        assert_eq!(live_cats[0].normalized_key, "uk:movies");
        assert_eq!(vod_cats[0].normalized_key, "uk:movies");
        assert_ne!(
            live_cats[0].id, vod_cats[0].id,
            "live and vod categories must remain distinct rows"
        );
        assert_eq!(live_cats[0].canonical_channel_count, 1);
        assert_eq!(
            vod_cats[0].canonical_channel_count, 0,
            "vod category must not count live channels"
        );

        let live_raw = get_provider_categories_sync(&conn, "p1", "live").unwrap();
        let vod_raw = get_provider_categories_sync(&conn, "p1", "vod").unwrap();
        assert_eq!(live_raw.len(), 1);
        assert_eq!(live_raw[0].raw_group, "UK | MOVIES 4K");
        assert_eq!(live_raw[0].link_origin, "auto_exact");
        assert_eq!(vod_raw.len(), 1);
        assert_eq!(vod_raw[0].raw_group, "UK: Films HD");
        assert_eq!(vod_raw[0].link_origin, "auto_synonym");
    }

    #[test]
    fn manual_merge_hidden_and_override_category_survive_resync() {
        let db = CatalogDb::open_in_memory().expect("open in-memory db");
        let mut conn = db.conn.lock().unwrap();
        upsert_provider_sync(&conn, "p1", "Provider One", "stalker", "acct-1").unwrap();

        let ch_a = sample_channel("1", "Sky Cinema Action");
        let ch_b = sample_channel("2", "Mystery Movie Channel");
        let ch_c = sample_channel("3", "Adult Hidden Feed");
        upsert_live_channels_sync(
            &mut conn,
            "p1",
            &[
                (ch_a.clone(), "UK | MOVIES".to_string()),
                (ch_b.clone(), "UK | CUSTOM GROUP".to_string()),
                (ch_c.clone(), "UK | HIDDEN GROUP".to_string()),
            ],
        )
        .unwrap();

        // Create a custom canonical category for manual merge & per-channel override.
        conn.execute(
            "INSERT INTO canonical_categories
                (provider_id, scope, display_name, normalized_key, sort_order, hidden, is_custom)
             VALUES ('p1', 'live', 'My Cinema', 'custom:my_cinema', 10, 0, 1)",
            [],
        )
        .unwrap();
        let my_cinema_id: i64 = conn
            .query_row(
                "SELECT id FROM canonical_categories
                 WHERE provider_id = 'p1' AND scope = 'live' AND normalized_key = 'custom:my_cinema'",
                [],
                |r| r.get(0),
            )
            .unwrap();

        // Manual merge on raw group 'UK | CUSTOM GROUP'.
        conn.execute(
            "UPDATE provider_categories
             SET canonical_category_id = ?1, link_origin = 'manual'
             WHERE provider_id = 'p1' AND scope = 'live' AND raw_group = 'UK | CUSTOM GROUP'",
            params![my_cinema_id],
        )
        .unwrap();

        // Hide raw group 'UK | HIDDEN GROUP' (and leave link_origin as auto).
        let hidden_orig_cat_id: i64 = conn
            .query_row(
                "SELECT canonical_category_id FROM provider_categories
                 WHERE provider_id = 'p1' AND scope = 'live' AND raw_group = 'UK | HIDDEN GROUP'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        conn.execute(
            "UPDATE provider_categories
             SET hidden = 1
             WHERE provider_id = 'p1' AND scope = 'live' AND raw_group = 'UK | HIDDEN GROUP'",
            [],
        )
        .unwrap();

        // Override channel #1 to 'My Cinema'.
        let canon_a = canonical_channel_id_for("p1", "1");
        conn.execute(
            "UPDATE canonical_channels SET override_category_id = ?1 WHERE id = ?2",
            params![my_cinema_id, canon_a],
        )
        .unwrap();

        // Re-sync via category sync, live channel sync, AND backfill.
        let resynced = sync_provider_categories_sync(
            &mut conn,
            "p1",
            "live",
            &[
                "UK | MOVIES".to_string(),
                "UK | CUSTOM GROUP".to_string(),
                "UK | HIDDEN GROUP".to_string(),
            ],
        )
        .unwrap();
        assert_eq!(resynced, 1, "manual and hidden rows must be skipped on resync");

        upsert_live_channels_sync(
            &mut conn,
            "p1",
            &[
                (ch_a, "UK | MOVIES".to_string()),
                (ch_b, "UK | CUSTOM GROUP".to_string()),
                (ch_c, "UK | HIDDEN GROUP".to_string()),
            ],
        )
        .unwrap();
        let backfilled = backfill_categories_from_provider_channels_sync(&mut conn).unwrap();
        assert_eq!(backfilled, 0);

        // Assert manual merge preserved.
        let (custom_cat_id, custom_origin): (Option<i64>, String) = conn
            .query_row(
                "SELECT canonical_category_id, link_origin FROM provider_categories
                 WHERE provider_id = 'p1' AND scope = 'live' AND raw_group = 'UK | CUSTOM GROUP'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(custom_cat_id, Some(my_cinema_id));
        assert_eq!(custom_origin, "manual");

        // Assert hidden = 1 preserved.
        let (hidden_cat_id, hidden_flag): (Option<i64>, i64) = conn
            .query_row(
                "SELECT canonical_category_id, hidden FROM provider_categories
                 WHERE provider_id = 'p1' AND scope = 'live' AND raw_group = 'UK | HIDDEN GROUP'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(hidden_cat_id, Some(hidden_orig_cat_id));
        assert_eq!(hidden_flag, 1);

        // Assert override_category_id preserved.
        let override_after: Option<i64> = conn
            .query_row(
                "SELECT override_category_id FROM canonical_channels WHERE id = ?1",
                params![canon_a],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(override_after, Some(my_cinema_id));

        // Assert unified category counts respect override and include_hidden.
        let visible_cats = get_unified_categories_sync(&conn, "p1", "live", false).unwrap();
        let my_cinema_vis = visible_cats.iter().find(|c| c.id == my_cinema_id).unwrap();
        assert_eq!(my_cinema_vis.canonical_channel_count, 2, "override #1 + manual-merged #2");
        assert_eq!(my_cinema_vis.raw_group_count, 1);

        assert!(
            !visible_cats.iter().any(|c| c.normalized_key == "uk:movies"),
            "channel #1 moved to override_category_id leaves UK • Movies empty and auto-hidden"
        );
        assert!(
            !visible_cats.iter().any(|c| c.id == hidden_orig_cat_id),
            "category whose only raw group is hidden has 0 visible channels and must be auto-hidden"
        );

        let all_cats = get_unified_categories_sync(&conn, "p1", "live", true).unwrap();
        let uk_movies_all = all_cats
            .iter()
            .find(|c| c.normalized_key == "uk:movies")
            .unwrap();
        assert_eq!(uk_movies_all.canonical_channel_count, 0);
        assert!(!uk_movies_all.hidden, "empty category must keep hidden = 0 in DB");
        let hidden_all = all_cats.iter().find(|c| c.id == hidden_orig_cat_id).unwrap();
        assert_eq!(hidden_all.raw_group_count, 1);
        assert_eq!(hidden_all.canonical_channel_count, 1);
    }

    #[test]
    fn merged_channel_across_two_raw_groups_returns_single_row_with_both_feeds() {
        let db = CatalogDb::open_in_memory().expect("open in-memory db");
        let mut conn = db.conn.lock().unwrap();
        upsert_provider_sync(&conn, "p1", "Provider One", "stalker", "acct-1").unwrap();

        let ch_525 = ChannelItem {
            id: "525".into(),
            number: "525".into(),
            name: "UK: SKY CINEMA GREATS".into(),
            logo: None,
            category_id: "sky".into(),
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
        let ch_509 = ChannelItem {
            id: "509".into(),
            number: "509".into(),
            name: "UK: SKY CINEMA GREATS 4K".into(),
            logo: Some("https://img.example.com/greats.png".into()),
            category_id: "4k".into(),
            cmd: "ffmpeg http://example.com/509.ts".into(),
            has_archive: true,
            archive_duration_hours: Some(48),
            canonical_id: None,
            epg_id: Some("SkyCinemaGreats.uk".into()),
            feed_count: 1,
            feeds: Vec::new(),
            best_resolution_label: None,
            best_is_fake_4k: false,
        };

        upsert_live_channels_sync(
            &mut conn,
            "p1",
            &[
                (ch_525, "UK: SKY CINEMA".to_string()),
                (ch_509, "UK | 4K MOVIES".to_string()),
            ],
        )
        .unwrap();

        // Merge feed #509 onto feed #525's canonical_channel_id (as channel_matcher does).
        let canon_525 = canonical_channel_id_for("p1", "525");
        let canon_509 = canonical_channel_id_for("p1", "509");
        let pc_509 = provider_channel_id_for("p1", "509");
        conn.execute(
            "UPDATE provider_channels SET canonical_channel_id = ?1 WHERE id = ?2",
            params![canon_525, pc_509],
        )
        .unwrap();
        conn.execute(
            "DELETE FROM canonical_channels WHERE id = ?1",
            params![canon_509],
        )
        .unwrap();

        // Map both raw groups to the same canonical category.
        let target_cat_id: i64 = conn
            .query_row(
                "SELECT canonical_category_id FROM provider_categories
                 WHERE provider_id = 'p1' AND scope = 'live' AND raw_group = 'UK: SKY CINEMA'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        conn.execute(
            "UPDATE provider_categories
             SET canonical_category_id = ?1, link_origin = 'manual'
             WHERE provider_id = 'p1' AND scope = 'live' AND raw_group = 'UK | 4K MOVIES'",
            params![target_cat_id],
        )
        .unwrap();

        let rows = get_channels_for_canonical_category_sync(&conn, target_cat_id).unwrap();
        assert_eq!(rows.len(), 1, "merged canonical channel must appear once, not twice");
        assert_eq!(rows[0].canonical_id.as_deref(), Some(canon_525.as_str()));
        assert_eq!(rows[0].feed_count, 2);
        assert_eq!(rows[0].feeds.len(), 2);
        assert!(rows[0].has_archive);
        assert_eq!(rows[0].archive_duration_hours, Some(48));

        let feed_ids: HashSet<&str> = rows[0].feeds.iter().map(|f| f.remote_id.as_str()).collect();
        assert!(feed_ids.contains("525"));
        assert!(feed_ids.contains("509"));

        let unified = get_unified_categories_sync(&conn, "p1", "live", false).unwrap();
        let target_summary = unified.iter().find(|c| c.id == target_cat_id).unwrap();
        assert_eq!(target_summary.canonical_channel_count, 1);
        assert_eq!(target_summary.raw_group_count, 2);
    }

    #[test]
    fn one_time_backfill_populates_existing_provider_channels_idempotently() {
        let db = CatalogDb::open_in_memory().expect("open in-memory db");
        let mut conn = db.conn.lock().unwrap();
        upsert_provider_sync(&conn, "p1", "Provider One", "stalker", "acct-1").unwrap();

        // Simulate pre-upgrade rows already present in provider_channels without provider_categories.
        conn.execute(
            "INSERT INTO canonical_channels (id, provider_id, display_name, normalized_name, created_at, updated_at)
             VALUES ('c1', 'p1', 'ESPN', 'espn', 1, 1)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO provider_channels
                (id, provider_id, remote_id, canonical_channel_id, raw_name, group_name, created_at, updated_at)
             VALUES ('p1::1', 'p1', '1', 'c1', 'ESPN HD', 'US | SPORTS 4K', 1, 1)",
            [],
        )
        .unwrap();

        let first = backfill_categories_from_provider_channels_sync(&mut conn).unwrap();
        assert_eq!(first, 1);

        let second = backfill_categories_from_provider_channels_sync(&mut conn).unwrap();
        assert_eq!(second, 0, "backfill must be idempotent");

        let cats = get_unified_categories_sync(&conn, "p1", "live", false).unwrap();
        assert_eq!(cats.len(), 1);
        assert_eq!(cats[0].display_name, "US • Sports");
        assert_eq!(cats[0].canonical_channel_count, 1);
        assert_eq!(cats[0].raw_group_count, 1);
    }

    #[test]
    fn empty_categories_auto_hide_without_mutating_hidden_flag() {
        let db = CatalogDb::open_in_memory().expect("open in-memory db");
        let mut conn = db.conn.lock().unwrap();
        upsert_provider_sync(&conn, "p1", "Provider One", "stalker", "acct-1").unwrap();

        // Sync a provider category that has 0 active channels, plus create a custom empty category.
        sync_provider_categories_sync(&mut conn, "p1", "live", &["UK | NEWS".to_string()]).unwrap();
        let custom = create_custom_category_sync(&conn, "p1", "live", "My Empty Custom").unwrap();

        let visible = get_unified_categories_sync(&conn, "p1", "live", false).unwrap();
        assert!(
            visible.is_empty(),
            "0-channel categories must be excluded when include_hidden = false"
        );

        // Verify hidden column in DB remains 0 for both auto and custom empty categories.
        let hidden_flags: Vec<i64> = {
            let mut stmt = conn
                .prepare("SELECT hidden FROM canonical_categories WHERE provider_id = 'p1' AND scope = 'live'")
                .unwrap();
            stmt.query_map([], |r| r.get(0))
                .unwrap()
                .map(|r| r.unwrap())
                .collect()
        };
        assert_eq!(hidden_flags, vec![0, 0]);

        // include_hidden = true must still return both 0-channel categories, including is_custom = 1.
        let all = get_unified_categories_sync(&conn, "p1", "live", true).unwrap();
        assert_eq!(all.len(), 2);
        assert!(all.iter().any(|c| c.id == custom.id && c.is_custom && c.canonical_channel_count == 0));
        assert!(all.iter().any(|c| c.normalized_key == "uk:news" && !c.hidden && c.canonical_channel_count == 0));

        // Adding an active channel makes UK • News reappear automatically.
        upsert_live_channels_sync(
            &mut conn,
            "p1",
            &[(sample_channel("1", "BBC News"), "UK | NEWS".to_string())],
        )
        .unwrap();
        let visible_after_add = get_unified_categories_sync(&conn, "p1", "live", false).unwrap();
        assert_eq!(visible_after_add.len(), 1);
        assert_eq!(visible_after_add[0].normalized_key, "uk:news");
        assert_eq!(visible_after_add[0].canonical_channel_count, 1);

        // Moving the only channel to the custom category hides UK • News and shows My Empty Custom.
        let canon_id = canonical_channel_id_for("p1", "1");
        assign_channel_category_sync(&conn, &canon_id, Some(custom.id)).unwrap();
        let visible_after_move = get_unified_categories_sync(&conn, "p1", "live", false).unwrap();
        assert_eq!(visible_after_move.len(), 1);
        assert_eq!(visible_after_move[0].id, custom.id);
        assert_eq!(visible_after_move[0].canonical_channel_count, 1);

        // Confirm DB hidden column for UK • News is still 0.
        let news_hidden: i64 = conn
            .query_row(
                "SELECT hidden FROM canonical_categories WHERE provider_id = 'p1' AND scope = 'live' AND normalized_key = 'uk:news'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(news_hidden, 0);

        // Deactivating the channel hides the custom category again; re-enabling brings it back.
        conn.execute("UPDATE provider_channels SET is_active = 0 WHERE provider_id = 'p1'", [])
            .unwrap();
        assert!(get_unified_categories_sync(&conn, "p1", "live", false).unwrap().is_empty());

        conn.execute("UPDATE provider_channels SET is_active = 1 WHERE provider_id = 'p1'", [])
            .unwrap();
        let visible_reenabled = get_unified_categories_sync(&conn, "p1", "live", false).unwrap();
        assert_eq!(visible_reenabled.len(), 1);
        assert_eq!(visible_reenabled[0].id, custom.id);
    }

    #[test]
    fn migration_splits_cross_provider_channels_and_categories_preserving_telemetry() {
        let conn = Connection::open_in_memory().expect("open in-memory sqlite");
        init_connection(&conn, false).unwrap();
        conn.execute_batch(
            "CREATE TABLE providers (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                provider_type TEXT NOT NULL,
                account_ref TEXT NOT NULL,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL
            );
            CREATE TABLE canonical_channels (
                id TEXT PRIMARY KEY,
                display_name TEXT NOT NULL,
                normalized_name TEXT NOT NULL,
                group_name TEXT,
                logo_url TEXT,
                pinned_source_id TEXT NULL,
                digits_sig TEXT NOT NULL DEFAULT '',
                timeshift INTEGER NOT NULL DEFAULT 0,
                lang_family TEXT NOT NULL DEFAULT '',
                region_tag TEXT NULL,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL,
                override_category_id INTEGER NULL
            );
            CREATE TABLE provider_channels (
                id TEXT PRIMARY KEY,
                provider_id TEXT NOT NULL REFERENCES providers(id) ON DELETE CASCADE,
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
                normalized_name TEXT NOT NULL DEFAULT '',
                tokens_json TEXT NOT NULL DEFAULT '[]',
                digits_sig TEXT NOT NULL DEFAULT '',
                timeshift INTEGER NOT NULL DEFAULT 0,
                lang_family TEXT NOT NULL DEFAULT '',
                region_tag TEXT NULL,
                is_backup_tag INTEGER NOT NULL DEFAULT 0,
                display_number TEXT NOT NULL DEFAULT '',
                epg_id TEXT NULL,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL,
                UNIQUE(provider_id, remote_id)
            );
            CREATE TABLE match_candidates (
                id TEXT PRIMARY KEY,
                provider_channel_id TEXT NOT NULL REFERENCES provider_channels(id) ON DELETE CASCADE,
                canonical_channel_id TEXT NOT NULL,
                score REAL NOT NULL,
                reason TEXT,
                status TEXT NOT NULL DEFAULT 'pending',
                created_at INTEGER NOT NULL,
                UNIQUE(provider_channel_id, canonical_channel_id)
            );
            CREATE TABLE probe_telemetry (
                provider_channel_id TEXT PRIMARY KEY REFERENCES provider_channels(id) ON DELETE CASCADE,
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
                latency_ms INTEGER NULL
            );
            CREATE TABLE canonical_categories (
                id INTEGER PRIMARY KEY,
                scope TEXT NOT NULL DEFAULT 'live' CHECK (scope IN ('live', 'vod', 'series')),
                display_name TEXT NOT NULL,
                normalized_key TEXT NOT NULL,
                region_tag TEXT,
                genre_key TEXT,
                sort_order INTEGER NOT NULL DEFAULT 100,
                hidden INTEGER NOT NULL DEFAULT 0 CHECK (hidden IN (0, 1)),
                is_custom INTEGER NOT NULL DEFAULT 0 CHECK (is_custom IN (0, 1)),
                UNIQUE (scope, normalized_key)
            );
            CREATE TABLE provider_categories (
                id INTEGER PRIMARY KEY,
                provider_id TEXT NOT NULL REFERENCES providers(id) ON DELETE CASCADE,
                scope TEXT NOT NULL DEFAULT 'live' CHECK (scope IN ('live', 'vod', 'series')),
                raw_group TEXT NOT NULL,
                normalized_key TEXT NOT NULL,
                region_tag TEXT,
                genre_key TEXT,
                canonical_category_id INTEGER REFERENCES canonical_categories(id) ON DELETE SET NULL,
                link_origin TEXT NOT NULL DEFAULT 'auto_exact' CHECK (link_origin IN ('auto_exact', 'auto_synonym', 'manual')),
                hidden INTEGER NOT NULL DEFAULT 0 CHECK (hidden IN (0, 1)),
                UNIQUE (provider_id, scope, raw_group)
            );",
        )
        .unwrap();

        upsert_provider_sync(&conn, "pA", "Provider A", "stalker", "a").unwrap();
        upsert_provider_sync(&conn, "pB", "Provider B", "xtream", "b").unwrap();

        // Cross-provider canonical category (id=100) shared by both pA and pB.
        conn.execute(
            "INSERT INTO canonical_categories (id, scope, display_name, normalized_key)
             VALUES (100, 'live', 'UK • Movies', 'uk:movies')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO provider_categories (id, provider_id, scope, raw_group, normalized_key, canonical_category_id, link_origin)
             VALUES (1, 'pA', 'live', 'UK | MOVIES', 'uk:movies', 100, 'auto_exact'),
                    (2, 'pB', 'live', 'UK | MOVIES', 'uk:movies', 100, 'auto_exact')",
            [],
        )
        .unwrap();

        // Cross-provider canonical_channel mixing pA::1 and pB::2, pinned to pB::2.
        conn.execute(
            "INSERT INTO canonical_channels
                (id, display_name, normalized_name, group_name, pinned_source_id, created_at, updated_at, override_category_id)
             VALUES ('c-mixed', 'Sky Cinema', 'sky cinema', 'UK | MOVIES', 'pB::2', 1, 1, 100)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO provider_channels
                (id, provider_id, remote_id, canonical_channel_id, raw_name, group_name, created_at, updated_at)
             VALUES ('pA::1', 'pA', '1', 'c-mixed', 'Sky Cinema HD', 'UK | MOVIES', 1, 1),
                    ('pB::2', 'pB', '2', 'c-mixed', 'Sky Cinema FHD', 'UK | MOVIES', 1, 1)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO probe_telemetry (provider_channel_id, status, width, height, fps, source)
             VALUES ('pA::1', 'alive', 1280, 720, 50.0, 'mpv_passive'),
                    ('pB::2', 'alive', 1920, 1080, 50.0, 'mpv_passive')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO match_candidates (id, provider_channel_id, canonical_channel_id, score, reason, status, created_at)
             VALUES ('mc-cross', 'pB::2', 'c-mixed', 0.99, 'legacy_cross', 'accepted', 1)",
            [],
        )
        .unwrap();

        migrate_channel_provider_scope_schema(&conn).unwrap();
        migrate_category_unifier_schema(&conn).unwrap();
        // Run a second time to verify idempotency.
        migrate_channel_provider_scope_schema(&conn).unwrap();
        migrate_category_unifier_schema(&conn).unwrap();

        // Zero foreign key violations.
        verify_foreign_keys(&conn).unwrap();

        // Mixed canonical_channel must now be split into 2 separate per-provider rows.
        let canon_a: String = conn
            .query_row("SELECT canonical_channel_id FROM provider_channels WHERE id = 'pA::1'", [], |r| r.get(0))
            .unwrap();
        let canon_b: String = conn
            .query_row("SELECT canonical_channel_id FROM provider_channels WHERE id = 'pB::2'", [], |r| r.get(0))
            .unwrap();
        assert_ne!(canon_a, canon_b, "cross-provider feeds must be split");

        let pin_a: Option<String> = conn
            .query_row("SELECT pinned_source_id FROM canonical_channels WHERE id = ?1", params![canon_a], |r| r.get(0))
            .unwrap();
        let pin_b: Option<String> = conn
            .query_row("SELECT pinned_source_id FROM canonical_channels WHERE id = ?1", params![canon_b], |r| r.get(0))
            .unwrap();
        assert!(pin_a.is_none(), "cross-provider pin pB::2 must be cleared from pA canonical");
        assert_eq!(pin_b.as_deref(), Some("pB::2"), "same-provider pin pB::2 must be kept on pB canonical");

        // All probe_telemetry rows must remain intact.
        let tel_count: i64 = conn
            .query_row("SELECT COUNT(*) FROM probe_telemetry", [], |r| r.get(0))
            .unwrap();
        assert_eq!(tel_count, 2);

        // Cross-provider match_candidates must be deleted.
        let mc_cross_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM match_candidates WHERE id = 'mc-cross'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(mc_cross_count, 0);

        // Cross-provider canonical_categories must be split into 2 per-provider rows.
        let cat_a: i64 = conn
            .query_row("SELECT canonical_category_id FROM provider_categories WHERE id = 1", [], |r| r.get(0))
            .unwrap();
        let cat_b: i64 = conn
            .query_row("SELECT canonical_category_id FROM provider_categories WHERE id = 2", [], |r| r.get(0))
            .unwrap();
        assert_ne!(cat_a, cat_b, "pA and pB UK | MOVIES must have separate canonical_categories");

        let ov_a: Option<i64> = conn
            .query_row("SELECT override_category_id FROM canonical_channels WHERE id = ?1", params![canon_a], |r| r.get(0))
            .unwrap();
        let ov_b: Option<i64> = conn
            .query_row("SELECT override_category_id FROM canonical_channels WHERE id = ?1", params![canon_b], |r| r.get(0))
            .unwrap();
        assert_eq!(ov_a, Some(cat_a));
        assert_eq!(ov_b, Some(cat_b));

        // Verify cross-provider override_category_id gets cleared if mismatched.
        conn.execute(
            "UPDATE canonical_channels SET override_category_id = ?1 WHERE id = ?2",
            params![cat_b, canon_a],
        )
        .unwrap();
        migrate_category_unifier_schema(&conn).unwrap();
        let ov_a_after: Option<i64> = conn
            .query_row("SELECT override_category_id FROM canonical_channels WHERE id = ?1", params![canon_a], |r| r.get(0))
            .unwrap();
        assert!(ov_a_after.is_none());
    }

    #[test]
    fn categories_stay_separate_per_provider_and_reject_cross_provider_ops() {
        let db = CatalogDb::open_in_memory().expect("open in-memory db");
        let mut conn = db.conn.lock().unwrap();
        upsert_provider_sync(&conn, "pA", "Provider A", "stalker", "a").unwrap();
        upsert_provider_sync(&conn, "pB", "Provider B", "xtream", "b").unwrap();

        upsert_live_channels_sync(
            &mut conn,
            "pA",
            &[(sample_channel("1", "UK: Sky Cinema"), "UK | MOVIES".to_string())],
        )
        .unwrap();
        upsert_live_channels_sync(
            &mut conn,
            "pB",
            &[(sample_channel("1", "UK: Sky Cinema"), "UK | MOVIES".to_string())],
        )
        .unwrap();

        let cats_a = get_unified_categories_sync(&conn, "pA", "live", false).unwrap();
        let cats_b = get_unified_categories_sync(&conn, "pB", "live", false).unwrap();
        assert_eq!(cats_a.len(), 1);
        assert_eq!(cats_b.len(), 1);
        assert_ne!(cats_a[0].id, cats_b[0].id);
        assert_eq!(cats_a[0].provider_id, "pA");
        assert_eq!(cats_b[0].provider_id, "pB");

        let raw_b = get_provider_categories_sync(&conn, "pB", "live").unwrap();
        let err_merge = merge_categories_sync(&mut conn, &[raw_b[0].id], cats_a[0].id)
            .expect_err("cross-provider merge_categories must fail");
        assert!(err_merge.to_lowercase().contains("provider mismatch"));

        let canon_a = canonical_channel_id_for("pA", "1");
        let err_assign = assign_channel_category_sync(&conn, &canon_a, Some(cats_b[0].id))
            .expect_err("cross-provider assign_channel_category must fail");
        assert!(err_assign.to_lowercase().contains("provider mismatch"));

        let pc_b = provider_channel_id_for("pB", "1");
        let err_pin = pin_canonical_source_sync(&conn, &canon_a, Some(&pc_b))
            .expect_err("cross-provider pin_source must fail");
        assert!(err_pin.to_lowercase().contains("provider mismatch"));
    }

    #[test]
    fn unmerge_all_categories_restores_one_to_one_and_clears_overrides() {
        let db = CatalogDb::open_in_memory().expect("open in-memory db");
        let mut conn = db.conn.lock().unwrap();
        upsert_provider_sync(&conn, "pA", "Provider A", "stalker", "a").unwrap();

        upsert_live_channels_sync(
            &mut conn,
            "pA",
            &[
                (sample_channel("1", "Sky Cinema 1"), "UK | MOVIES 4K".to_string()),
                (sample_channel("2", "Sky Cinema 2"), "UK: Films HD".to_string()),
                (sample_channel("3", "BBC News"), "UK | NEWS".to_string()),
            ],
        )
        .unwrap();

        // Hide one raw group to confirm hidden flag is preserved.
        conn.execute(
            "UPDATE provider_categories SET hidden = 1 WHERE provider_id = 'pA' AND raw_group = 'UK | NEWS'",
            [],
        )
        .unwrap();

        // Override channel 1 into custom category.
        let custom = create_custom_category_sync(&conn, "pA", "live", "Favorites Group").unwrap();
        let canon_1 = canonical_channel_id_for("pA", "1");
        assign_channel_category_sync(&conn, &canon_1, Some(custom.id)).unwrap();

        let before = get_unified_categories_sync(&conn, "pA", "live", true).unwrap();
        assert!(before.iter().any(|c| c.raw_group_count == 2));

        let summary = unmerge_all_categories_sync(&mut conn, Some("pA"), Some("live")).unwrap();
        assert_eq!(summary.affected_groups, 1);
        assert_eq!(summary.affected_feeds, 3);
        assert!(!summary.setting_enabled);

        // Each raw group now has its own 1-to-1 canonical_category with raw_group as display_name.
        let prov_cats = get_provider_categories_sync(&conn, "pA", "live").unwrap();
        let distinct_canon_ids: HashSet<i64> = prov_cats
            .iter()
            .filter_map(|p| p.canonical_category_id)
            .collect();
        assert_eq!(distinct_canon_ids.len(), 3);
        assert!(prov_cats.iter().all(|p| p.link_origin == "auto_exact"));
        assert!(prov_cats.iter().any(|p| p.raw_group == "UK | NEWS" && p.hidden));

        // Override reset to NULL.
        let ov_after: Option<i64> = conn
            .query_row(
                "SELECT override_category_id FROM canonical_channels WHERE id = ?1",
                params![canon_1],
                |r| r.get(0),
            )
            .unwrap();
        assert!(ov_after.is_none());

        // No orphaned non-custom merged categories remain.
        let orphans: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM canonical_categories cc
                 WHERE cc.provider_id = 'pA' AND cc.is_custom = 0
                   AND NOT EXISTS (SELECT 1 FROM provider_categories p WHERE p.canonical_category_id = cc.id)",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(orphans, 0);
    }

    #[test]
    fn disabled_flags_prevent_auto_merge_and_auto_unify_and_keep_badges() {
        let db = CatalogDb::open_in_memory().expect("open in-memory db");
        let mut conn = db.conn.lock().unwrap();
        upsert_provider_sync(&conn, "p1", "Provider 1", "stalker", "a1").unwrap();

        let ch1 = sample_channel("10", "UK: Sky Cinema Greats 4K");
        let ch2 = sample_channel("11", "UK: Sky Cinema Greats FHD");
        upsert_live_channels_with_options_sync(
            &mut conn,
            "p1",
            &[
                (ch1.clone(), "UK | MOVIES 4K".to_string()),
                (ch2.clone(), "UK: Films HD".to_string()),
            ],
            false,
            false,
        )
        .unwrap();

        // No auto-merging occurred: 2 separate canonical channels.
        let canon_count: i64 = conn
            .query_row("SELECT COUNT(*) FROM canonical_channels WHERE provider_id = 'p1'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(canon_count, 2);

        // No auto-unification occurred: 0 provider_categories created.
        let cat_count: i64 = conn
            .query_row("SELECT COUNT(*) FROM provider_categories WHERE provider_id = 'p1'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(cat_count, 0);

        // Passive telemetry badge is still enriched when returning unmerged rows.
        record_mpv_passive_telemetry_sync(
            &conn,
            &PassiveProbeSnapshot {
                provider_id: "p1".into(),
                remote_id: "10".into(),
                width: 1920,
                height: Some(1080),
                fps: Some(50.0),
                video_codec: Some("h264".into()),
                audio_codec: Some("aac".into()),
                bitrate_bps: None,
            },
        )
        .unwrap();

        let unmerged = enrich_unmerged_channels_sync(&conn, "p1", &[ch1, ch2]).unwrap();
        assert_eq!(unmerged.len(), 2);
        assert_eq!(unmerged[0].feed_count, 1);
        assert_eq!(unmerged[0].best_resolution_label.as_deref(), Some("1080P50"));
        assert_eq!(unmerged[1].feed_count, 1);
    }

    #[test]
    fn audio_prefs_migration_is_idempotent_and_enforces_checks() {
        let conn = Connection::open_in_memory().expect("open in-memory db");
        init_connection(&conn, false).unwrap();
        init_schema(&conn).unwrap();
        migrate_phase2_schema(&conn).unwrap();
        migrate_channel_provider_scope_schema(&conn).unwrap();
        migrate_category_unifier_schema(&conn).unwrap();

        // Columns should not exist before audio prefs migration.
        assert!(!table_has_column(&conn, "canonical_channels", "audio_volume_offset").unwrap());
        assert!(!table_has_column(&conn, "canonical_channels", "audio_norm_override").unwrap());

        // Run twice to verify idempotency.
        migrate_audio_prefs_schema(&conn).unwrap();
        migrate_audio_prefs_schema(&conn).unwrap();

        assert!(table_has_column(&conn, "canonical_channels", "audio_volume_offset").unwrap());
        assert!(table_has_column(&conn, "canonical_channels", "audio_norm_override").unwrap());

        upsert_provider_sync(&conn, "p1", "Provider 1", "stalker", "a1").unwrap();
        conn.execute(
            "INSERT INTO canonical_channels (id, provider_id, display_name, normalized_name, created_at, updated_at)
             VALUES ('canon1', 'p1', 'Test Ch', 'test ch', 100, 100)",
            [],
        )
        .unwrap();

        // Defaults read back cleanly.
        let defaults = get_channel_audio_prefs_sync(&conn, "canon1").unwrap();
        assert_eq!(defaults.volume_offset, 0);
        assert_eq!(defaults.norm_override, None);

        // Missing canonical_id falls back to defaults.
        let missing = get_channel_audio_prefs_sync(&conn, "nonexistent").unwrap();
        assert_eq!(missing.volume_offset, 0);
        assert_eq!(missing.norm_override, None);

        // CHECK constraints reject out-of-range offsets and invalid presets at SQLite level.
        assert!(conn
            .execute(
                "UPDATE canonical_channels SET audio_volume_offset = -31 WHERE id = 'canon1'",
                [],
            )
            .is_err());
        assert!(conn
            .execute(
                "UPDATE canonical_channels SET audio_volume_offset = 51 WHERE id = 'canon1'",
                [],
            )
            .is_err());
        assert!(conn
            .execute(
                "UPDATE canonical_channels SET audio_norm_override = 'volnorm' WHERE id = 'canon1'",
                [],
            )
            .is_err());

        // Valid boundaries and presets succeed.
        let updated = set_channel_audio_prefs_sync(&conn, "canon1", 50, Some("night")).unwrap();
        assert_eq!(updated.volume_offset, 50);
        assert_eq!(updated.norm_override.as_deref(), Some("night"));

        let updated = set_channel_audio_prefs_sync(&conn, "canon1", -30, None).unwrap();
        assert_eq!(updated.volume_offset, -30);
        assert_eq!(updated.norm_override, None);

        // Rust-level validation rejects invalid inputs.
        assert!(set_channel_audio_prefs_sync(&conn, "canon1", -31, None).is_err());
        assert!(set_channel_audio_prefs_sync(&conn, "canon1", 51, None).is_err());
        assert!(set_channel_audio_prefs_sync(&conn, "canon1", 0, Some("invalid")).is_err());
    }

    #[test]
    fn four_feed_channel_across_categories_returns_one_row_merged_and_four_unmerged() {
        let db = CatalogDb::open_in_memory().expect("open in-memory db");
        let mut conn = db.conn.lock().unwrap();

        upsert_provider_sync(&conn, "p1", "Provider One", "stalker", "acct-1").unwrap();

        // 4 feeds for the same channel spanning 2 raw categories with mixed catchup.
        let make_ch = |id: &str, num: &str, name: &str, cat_id: &str, catchup: bool| ChannelItem {
            id: id.to_string(),
            number: num.to_string(),
            name: name.to_string(),
            logo: None,
            category_id: cat_id.to_string(),
            cmd: format!("ffmpeg http://example.com/live/{id}.ts"),
            has_archive: catchup,
            archive_duration_hours: if catchup { Some(72) } else { None },
            canonical_id: None,
            epg_id: None,
            feed_count: 1,
            feeds: Vec::new(),
            best_resolution_label: None,
            best_is_fake_4k: false,
        };

        let f1 = make_ch("14", "14", "BE| RTL TVI HEVC", "cat_hevc", true);
        let f2 = make_ch("15", "15", "BE| RTL TVI FHD", "cat_gen", false);
        let f3 = make_ch("16", "16", "BE| RTL TVI HD", "cat_gen", true);
        let f4 = make_ch("17", "17", "BE| RTL TVI SD", "cat_sd", false);
        let all_raw = vec![f1.clone(), f2.clone(), f3.clone(), f4.clone()];

        let pairs = vec![
            (f1.clone(), "BE | HEVC".to_string()),
            (f2.clone(), "BE | GENERAL".to_string()),
            (f3.clone(), "BE | GENERAL".to_string()),
            (f4.clone(), "BE | SD".to_string()),
        ];

        upsert_live_channels_with_options_sync(&mut conn, "p1", &pairs, true, true).unwrap();

        // Merge all 4 feeds under one canonical channel (non-destructive).
        let canon_id = canonical_channel_id_for("p1", "14");
        for rid in ["15", "16", "17"] {
            let pc_id = provider_channel_id_for("p1", rid);
            conn.execute(
                "UPDATE provider_channels SET canonical_channel_id = ?1 WHERE id = ?2",
                params![canon_id, pc_id],
            )
            .unwrap();
        }

        // Insert mixed probe_telemetry for feeds.
        conn.execute(
            "INSERT INTO probe_telemetry (provider_channel_id, status, width, height, fps, source)
             VALUES (?1, 'alive', 1920, 1080, 50.0, 'probe')",
            params![provider_channel_id_for("p1", "14")],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO probe_telemetry (provider_channel_id, status, width, height, fps, source)
             VALUES (?1, 'alive', 1280, 720, 25.0, 'probe')",
            params![provider_channel_id_for("p1", "16")],
        )
        .unwrap();

        // Create a single unified canonical category and link all 3 raw groups to it.
        conn.execute(
            "INSERT INTO canonical_categories
                (provider_id, scope, display_name, normalized_key, sort_order, hidden, is_custom)
             VALUES ('p1', 'live', 'BE | Unified', 'be_unified', 1, 0, 0)",
            [],
        )
        .unwrap();
        let unified_cat_id = conn.last_insert_rowid();
        conn.execute(
            "UPDATE provider_categories SET canonical_category_id = ?1 WHERE provider_id = 'p1' AND scope = 'live'",
            params![unified_cat_id],
        )
        .unwrap();

        // 1. Unified category query
        let unified_on =
            get_channels_for_canonical_category_with_mode_sync(&conn, unified_cat_id, true).unwrap();
        assert_eq!(unified_on.len(), 1, "Unified ON must return strictly 1 row");
        assert_eq!(unified_on[0].feed_count, 4);
        assert!(unified_on[0].has_archive, "Aggregated catch-up must be true");
        assert_eq!(unified_on[0].canonical_id.as_deref(), Some(canon_id.as_str()));

        let unified_off =
            get_channels_for_canonical_category_with_mode_sync(&conn, unified_cat_id, false).unwrap();
        assert_eq!(unified_off.len(), 4, "Unified OFF must return 4 distinct rows");
        let off_ids: HashSet<String> = unified_off.iter().map(|c| c.id.clone()).collect();
        assert_eq!(off_ids.len(), 4, "Each unmerged row must have a unique remote id");
        for row in &unified_off {
            assert_eq!(row.feed_count, 1);
            assert_eq!(row.feeds.len(), 1);
        }

        // 2. All Channels query (collapse vs unmerged enrich)
        let all_on = collapse_channels_to_canonical_sync(&conn, "p1", &all_raw).unwrap();
        assert_eq!(all_on.len(), 1, "All Channels ON must return strictly 1 row");
        assert_eq!(all_on[0].feed_count, 4);
        assert!(all_on[0].has_archive);

        let all_off = enrich_unmerged_channels_sync(&conn, "p1", &all_raw).unwrap();
        assert_eq!(all_off.len(), 4, "All Channels OFF must return 4 distinct rows");
        let all_off_ids: HashSet<String> = all_off.iter().map(|c| c.id.clone()).collect();
        assert_eq!(all_off_ids.len(), 4);

        // 3. By Provider category query (e.g. BE | GENERAL which holds feeds 15 and 16)
        let by_prov_raw: Vec<ChannelItem> = all_raw
            .iter()
            .filter(|c| c.category_id == "cat_gen")
            .cloned()
            .collect();
        let by_prov_on = collapse_channels_to_canonical_sync(&conn, "p1", &by_prov_raw).unwrap();
        assert_eq!(by_prov_on.len(), 1, "By Provider ON must return strictly 1 collapsed row");
        assert_eq!(by_prov_on[0].feed_count, 4);

        let by_prov_off = enrich_unmerged_channels_sync(&conn, "p1", &by_prov_raw).unwrap();
        assert_eq!(by_prov_off.len(), 2, "By Provider OFF must return both distinct rows in that category");

        // 4. Search query ("rtl tvi")
        let search_raw: Vec<ChannelItem> = all_raw
            .iter()
            .filter(|c| c.name.to_lowercase().contains("rtl tvi"))
            .cloned()
            .collect();
        let search_on = collapse_channels_to_canonical_sync(&conn, "p1", &search_raw).unwrap();
        assert_eq!(search_on.len(), 1, "Search ON must return strictly 1 row");
        assert_eq!(search_on[0].feed_count, 4);

        let search_off = enrich_unmerged_channels_sync(&conn, "p1", &search_raw).unwrap();
        assert_eq!(search_off.len(), 4, "Search OFF must return 4 distinct rows");

        // 5. Duplicate raw rows passed into collapse must never emit twice (including fallback path).
        let mut with_dup = all_raw.clone();
        with_dup.push(make_ch("999", "999", "Unindexed", "cat_x", false));
        with_dup.push(make_ch("999", "999", "Unindexed", "cat_x", false));
        let deduped = collapse_channels_to_canonical_sync(&conn, "p1", &with_dup).unwrap();
        assert_eq!(deduped.len(), 2, "1 merged canonical + 1 unique unindexed fallback");
    }

    #[test]
    fn test_search_live_channels_normalization_scoping_and_merging_modes() {
        let db = CatalogDb::open_in_memory().unwrap();
        let mut conn = db.conn.lock().unwrap();

        upsert_provider_sync(&conn, "p1", "Provider 1", "stalker", "p1").unwrap();
        upsert_provider_sync(&conn, "p2", "Provider 2", "stalker", "p2").unwrap();

        let make_ch = |id: &str, num: &str, name: &str, cat: &str, archive: bool| ChannelItem {
            id: id.to_string(),
            number: num.to_string(),
            name: name.to_string(),
            logo: None,
            category_id: cat.to_string(),
            cmd: format!("http://example.com/{id}.ts"),
            has_archive: archive,
            archive_duration_hours: if archive { Some(48) } else { None },
            canonical_id: None,
            epg_id: None,
            feed_count: 1,
            feeds: Vec::new(),
            best_resolution_label: None,
            best_is_fake_4k: false,
        };

        // Provider 1 channels: merged 2-feed "BE| La Une", French accented "Télé Cinéma", Arabic "الجزيرة"
        let p1_rows = vec![
            (make_ch("10", "10", "BE| La Une HD", "cat_be", false), "BE | General".into()),
            (make_ch("11", "11", "BE| La Une FHD Backup", "cat_be_bk", true), "BE | Backup".into()),
            (make_ch("20", "20", "FR| Télé Cinéma", "cat_fr", false), "FR | Cinema".into()),
            (make_ch("30", "30", "AR| الجزيرة الإخبارية", "cat_ar", false), "AR | News".into()),
            (make_ch("40", "40", "UK: Sky Sport 1", "cat_uk", false), "UK | Sports".into()),
        ];
        upsert_live_channels_with_options_sync(&mut conn, "p1", &p1_rows, true, true).unwrap();

        // Mark one p1 channel inactive to verify inactive rows never appear.
        conn.execute(
            "UPDATE provider_channels SET is_active = 0 WHERE provider_id = 'p1' AND remote_id = '40'",
            [],
        )
        .unwrap();

        // Give feed 11 a distinct feed name while keeping both linked to canon::p1::10.
        let canon_une = canonical_channel_id_for("p1", "10");
        conn.execute(
            "UPDATE provider_channels SET canonical_channel_id = ?1, raw_name = 'La Une Reserve FHD' WHERE provider_id = 'p1' AND remote_id = '11'",
            params![canon_une],
        )
        .unwrap();

        // Provider 2 channel with overlapping name to verify provider isolation.
        let p2_rows = vec![
            (make_ch("100", "100", "BE| La Une 4K", "cat_be", false), "BE | General".into()),
        ];
        upsert_live_channels_with_options_sync(&mut conn, "p2", &p2_rows, true, true).unwrap();

        // Create unified category linking BE | General and BE | Backup on p1.
        conn.execute(
            "INSERT INTO canonical_categories (provider_id, scope, display_name, normalized_key, sort_order, hidden, is_custom)
             VALUES ('p1', 'live', 'BE | Unified', 'be_unified_test', 1, 0, 0)",
            [],
        )
        .unwrap();
        let unified_be_id = conn.last_insert_rowid();
        conn.execute(
            "UPDATE provider_categories SET canonical_category_id = ?1 WHERE provider_id = 'p1' AND raw_group IN ('BE | General', 'BE | Backup')",
            params![unified_be_id],
        )
        .unwrap();

        // 1. Delimiter query ("be| la une") — merging ON => strictly 1 row; OFF => 2 rows?
        // Note: feed 11 raw_name is "La Une Reserve FHD" and group is "BE | Backup", so both contain be + la + une!
        let r_on = search_live_channels_sync(&conn, "p1", "be| la une", &LiveCategoryFilter::All, true, 1, 50).unwrap();
        assert_eq!(r_on.total_items, 1, "merging ON must collapse to 1 canonical row");
        assert_eq!(r_on.items[0].canonical_id.as_deref(), Some(canon_une.as_str()));
        assert_eq!(r_on.items[0].feed_count, 2);
        assert!(r_on.items[0].has_archive);

        let r_off = search_live_channels_sync(&conn, "p1", "be| la une", &LiveCategoryFilter::All, false, 1, 50).unwrap();
        assert_eq!(r_off.total_items, 2, "merging OFF must return both distinct provider rows");
        let off_ids: HashSet<String> = r_off.items.iter().map(|c| c.id.clone()).collect();
        assert_eq!(off_ids.len(), 2);

        // 2. Feed-name-only match ("reserve") finds canonical channel when merging ON.
        let r_feed_on = search_live_channels_sync(&conn, "p1", "reserve", &LiveCategoryFilter::All, true, 1, 50).unwrap();
        assert_eq!(r_feed_on.total_items, 1);
        assert_eq!(r_feed_on.items[0].canonical_id.as_deref(), Some(canon_une.as_str()));

        let r_feed_off = search_live_channels_sync(&conn, "p1", "reserve", &LiveCategoryFilter::All, false, 1, 50).unwrap();
        assert_eq!(r_feed_off.total_items, 1);
        assert_eq!(r_feed_off.items[0].id, "11");

        // 3. Accent/diacritic folding ("tele" <-> "Télé Cinéma", "télé" <-> "cinema").
        let r_accent1 = search_live_channels_sync(&conn, "p1", "tele", &LiveCategoryFilter::All, true, 1, 50).unwrap();
        assert_eq!(r_accent1.total_items, 1);
        let r_accent2 = search_live_channels_sync(&conn, "p1", "télé", &LiveCategoryFilter::All, true, 1, 50).unwrap();
        assert_eq!(r_accent2.total_items, 1);
        let r_accent3 = search_live_channels_sync(&conn, "p1", "cinema", &LiveCategoryFilter::All, true, 1, 50).unwrap();
        assert_eq!(r_accent3.total_items, 1);

        // 4. Arabic search.
        let r_ar = search_live_channels_sync(&conn, "p1", "الجزيرة", &LiveCategoryFilter::All, true, 1, 50).unwrap();
        assert_eq!(r_ar.total_items, 1);
        assert_eq!(r_ar.items[0].id, "30");

        // 5. 1-char & 2-char queries work.
        let r_1c = search_live_channels_sync(&conn, "p1", "m", &LiveCategoryFilter::All, true, 1, 50).unwrap();
        assert_eq!(r_1c.total_items, 1, "'m' matches FR| Télé Cinéma");
        let r_2c = search_live_channels_sync(&conn, "p1", "be", &LiveCategoryFilter::All, true, 1, 50).unwrap();
        assert_eq!(r_2c.total_items, 1);

        // 6. Inactive channel excluded.
        let r_inactive = search_live_channels_sync(&conn, "p1", "sport", &LiveCategoryFilter::All, true, 1, 50).unwrap();
        assert_eq!(r_inactive.total_items, 0);

        // 7. Zero-match query.
        let r_zero = search_live_channels_sync(&conn, "p1", "zzzxxyy", &LiveCategoryFilter::All, true, 1, 50).unwrap();
        assert_eq!(r_zero.total_items, 0);
        assert!(r_zero.items.is_empty());

        // 8. Unified category filter ON vs OFF.
        let r_uni_on = search_live_channels_sync(&conn, "p1", "une", &LiveCategoryFilter::Unified(unified_be_id), true, 1, 50).unwrap();
        assert_eq!(r_uni_on.total_items, 1);
        let r_uni_off = search_live_channels_sync(&conn, "p1", "une", &LiveCategoryFilter::Unified(unified_be_id), false, 1, 50).unwrap();
        assert_eq!(r_uni_off.total_items, 2);

        // 9. By Provider group filter ON vs OFF.
        let r_grp_on = search_live_channels_sync(&conn, "p1", "une", &LiveCategoryFilter::ProviderGroup("BE | General".into()), true, 1, 50).unwrap();
        assert_eq!(r_grp_on.total_items, 1);
        let r_grp_off = search_live_channels_sync(&conn, "p1", "une", &LiveCategoryFilter::ProviderGroup("BE | General".into()), false, 1, 50).unwrap();
        assert_eq!(r_grp_off.total_items, 1);

        // 10. Provider isolation: p2 query only sees p2 channel.
        let r_p2 = search_live_channels_sync(&conn, "p2", "la une", &LiveCategoryFilter::All, true, 1, 50).unwrap();
        assert_eq!(r_p2.total_items, 1);
        assert_eq!(r_p2.items[0].id, "100");
    }

    #[test]
    fn search_short_tokens_word_boundaries_and_two_stage_and_filter() {
        let db = CatalogDb::open_in_memory().unwrap();
        let mut conn = db.conn.lock().unwrap();
        upsert_provider_sync(&conn, "p1", "Provider 1", "stalker", "p1").unwrap();

        let make_ch = |id: &str, name: &str| ChannelItem {
            id: id.into(),
            number: id.into(),
            name: name.into(),
            logo: None,
            category_id: "cat".into(),
            cmd: format!("http://example.invalid/{id}.ts"),
            has_archive: false,
            archive_duration_hours: None,
            canonical_id: None,
            epg_id: None,
            feed_count: 1,
            feeds: Vec::new(),
            best_resolution_label: None,
            best_is_fake_4k: false,
        };

        let rows = vec![
            (make_ch("1", "FR| FORTUNE"), "FR | General".into()),
            (make_ch("2", "FR| CLAIRE UNE"), "FR | General".into()),
            (make_ch("3", "FR| LA UNE"), "FR | General".into()),
            (make_ch("4", "BE| LA UNE FHD"), "BE | General".into()),
        ];
        upsert_live_channels_with_options_sync(&mut conn, "p1", &rows, true, true).unwrap();

        // Search-only normalizer must keep 1-2 char tokens and strip delimiters.
        assert_eq!(normalize_search_text("BE| LA UNE"), "be la une");
        assert_eq!(normalize_search_text("FR｜M6 / TF-1"), "fr m6 tf 1");

        // 1. "une" matches all 4 channels (merge=OFF and merge=ON).
        let r_une_off = search_live_channels_sync(&conn, "p1", "une", &LiveCategoryFilter::All, false, 1, 50).unwrap();
        assert_eq!(r_une_off.total_items, 4, "'une' must match all 4 channels (merge=OFF)");
        let r_une_on = search_live_channels_sync(&conn, "p1", "une", &LiveCategoryFilter::All, true, 1, 50).unwrap();
        assert_eq!(r_une_on.total_items, 4, "'une' must match all 4 distinct canonical channels (merge=ON)");

        // 2. "la une" matches ONLY "FR| LA UNE" and "BE| LA UNE FHD" (NOT "FR| CLAIRE UNE" or "FR| FORTUNE").
        let r_la_off = search_live_channels_sync(&conn, "p1", "la une", &LiveCategoryFilter::All, false, 1, 50).unwrap();
        let la_ids: HashSet<String> = r_la_off.items.iter().map(|c| c.id.clone()).collect();
        assert_eq!(r_la_off.total_items, 2, "'la une' must exclude 'CLAIRE UNE' and 'FORTUNE'");
        assert!(la_ids.contains("3") && la_ids.contains("4"), "got ids: {la_ids:?}");
        let r_la_on = search_live_channels_sync(&conn, "p1", "la une", &LiveCategoryFilter::All, true, 1, 50).unwrap();
        assert_eq!(r_la_on.total_items, 2, "'la une' merge=ON must match 2 canonical channels");

        // 3. "be| la une" matches ONLY "BE| LA UNE FHD".
        let r_be_off = search_live_channels_sync(&conn, "p1", "be| la une", &LiveCategoryFilter::All, false, 1, 50).unwrap();
        assert_eq!(r_be_off.total_items, 1, "'be| la une' must match only BE| LA UNE FHD");
        assert_eq!(r_be_off.items[0].id, "4");
        let r_be_on = search_live_channels_sync(&conn, "p1", "be| la une", &LiveCategoryFilter::All, true, 1, 50).unwrap();
        assert_eq!(r_be_on.total_items, 1, "'be| la une' merge=ON must match only 1 canonical row");
        assert_eq!(r_be_on.items[0].id, "4");

        // 4. Final short token still supports prefix/substring matching while typing.
        let r_typing = search_live_channels_sync(&conn, "p1", "la u", &LiveCategoryFilter::All, false, 1, 50).unwrap();
        assert_eq!(r_typing.total_items, 2, "'la u' must match 'FR| LA UNE' and 'BE| LA UNE FHD'");

        // 5. Merged row whose feed carries "be|" / "la" is still found by "be| la une" when merge=ON.
        let canon_be = canonical_channel_id_for("p1", "4");
        let feed_row = vec![(make_ch("5", "BE| LA UNE HD"), "BE | Backup".into())];
        upsert_live_channels_with_options_sync(&mut conn, "p1", &feed_row, true, true).unwrap();
        conn.execute(
            "UPDATE provider_channels SET canonical_channel_id = ?1 WHERE provider_id = 'p1' AND remote_id = '5'",
            params![canon_be],
        )
        .unwrap();
        let r_merged_on = search_live_channels_sync(&conn, "p1", "be| la une", &LiveCategoryFilter::All, true, 1, 50).unwrap();
        assert_eq!(r_merged_on.total_items, 1, "merge=ON must collapse feeds to 1 canonical row");
        assert_eq!(r_merged_on.items[0].canonical_id.as_deref(), Some(canon_be.as_str()));
        assert_eq!(r_merged_on.items[0].feed_count, 2);

        let r_merged_off = search_live_channels_sync(&conn, "p1", "be| la une", &LiveCategoryFilter::All, false, 1, 50).unwrap();
        assert_eq!(r_merged_off.total_items, 2, "merge=OFF must return both distinct raw rows");
        let merged_off_ids: HashSet<String> = r_merged_off.items.iter().map(|c| c.id.clone()).collect();
        assert_eq!(merged_off_ids.len(), 2);
    }
}
