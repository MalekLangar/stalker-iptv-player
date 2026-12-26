use crate::catalog_db::{normalize_search_text, LiveCategoryFilter};
use crate::channel_normalizer::{fold_nfd, leading_delim_tag_re, lookup_tag};
use crate::models::RawEpgEvent;
use crate::security::{has_allowed_extension, validate_remote_http_url};
use chrono::{NaiveDateTime, Utc};
use flate2::read::MultiGzDecoder;
use quick_xml::events::Event;
use quick_xml::Reader;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;
use uuid::Uuid;

/// Hard cap on compressed/raw downloaded or local input bytes (150 MiB).
pub const MAX_EPG_COMPRESSED_BYTES: u64 = 150 * 1024 * 1024;
/// Hard cap on decompressed XML bytes read into the streaming parser (512 MiB, zip-bomb guard).
pub const MAX_EPG_DECOMPRESSED_BYTES: u64 = 512 * 1024 * 1024;
/// HTTP request timeout for remote XMLTV fetches.
pub const EPG_DOWNLOAD_TIMEOUT_SECS: u64 = 60;
/// Retain programmes that ended within the last 48 hours (supports catch-up).
pub const EPG_RETENTION_PAST_SECS: i64 = 48 * 3600;
/// Retain programmes starting up to 7 days into the future.
pub const EPG_RETENTION_FUTURE_SECS: i64 = 7 * 24 * 3600;
/// Allowed local EPG file extensions (gzip is still detected by magic bytes, not extension).
pub const ALLOWED_EPG_EXTENSIONS: &[&str] = &["xml", "gz"];

/// Trailing quality/codec/noise tokens stripped during EPG name normalization.
/// Short brand/article tokens such as `be`, `la`, `m6` are intentionally NOT in this list.
const EPG_QUALITY_TOKENS: &[&str] = &[
    "4k", "8k", "uhd", "uhd4k", "fhd", "fhd50", "fullhd", "full", "hd", "hd50", "sd", "hevc",
    "h265", "h264", "x265", "x264", "avc", "hdr", "hdr10", "raw", "vip", "lq", "hq", "lqhd",
    "hqhd", "fps", "2160p", "2160", "1080p", "1080i", "1080", "720p", "720", "576p", "576",
    "480p", "480", "25fps", "30fps", "50fps", "60fps",
];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EpgSourceDto {
    pub id: String,
    pub name: String,
    pub source_type: String,
    pub location: String,
    pub enabled: bool,
    pub priority: i64,
    pub tz_offset_min: i32,
    pub last_refreshed_at: Option<i64>,
    pub last_status: String,
    pub last_error: Option<String>,
    pub channel_count: i64,
    pub programme_count: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EpgImportStats {
    pub source_id: String,
    pub channel_count: usize,
    pub programme_count: usize,
    pub skipped_count: usize,
    pub pruned_count: usize,
    pub auto_matched_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EpgChannelSearchHit {
    pub source_id: String,
    pub source_name: String,
    pub xmltv_id: String,
    pub display_name: String,
    pub norm_name: String,
    pub region_tag: Option<String>,
    pub icon_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EpgGridParams {
    #[serde(default = "default_grid_limit")]
    pub limit: usize,
    #[serde(default)]
    pub offset: usize,
    /// `"all"` | `"unified"` | `"provider"`
    #[serde(default = "default_scope_type")]
    pub scope_type: String,
    #[serde(default)]
    pub scope_value: Option<String>,
    #[serde(default)]
    pub channel_merging_enabled: bool,
    #[serde(default)]
    pub search: Option<String>,
    #[serde(default)]
    pub category_hint: Option<String>,
    pub window_start_utc: i64,
    pub window_end_utc: i64,
}

fn default_grid_limit() -> usize {
    50
}

fn default_scope_type() -> String {
    "all".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EpgGridChannelMeta {
    pub id: String,
    pub canonical_id: Option<String>,
    pub number: String,
    pub name: String,
    pub logo: Option<String>,
    pub category_id: String,
    pub cmd: String,
    pub has_archive: bool,
    pub archive_duration_hours: Option<i64>,
    pub epg_id: Option<String>,
    pub feed_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EpgGridProgram {
    pub id: i64,
    pub start_utc: i64,
    pub stop_utc: i64,
    pub title: String,
    pub category: String,
    pub has_description: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EpgGridRow {
    pub channel_meta: EpgGridChannelMeta,
    #[serde(default)]
    pub epg_source_id: Option<String>,
    pub epg_source_label: Option<String>,
    pub programs: Vec<EpgGridProgram>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EpgGridResponse {
    pub total_channels: usize,
    pub rows: Vec<EpgGridRow>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EpgProgramDetail {
    pub id: i64,
    pub source_id: String,
    pub xmltv_id: String,
    pub title: String,
    pub subtitle: String,
    pub description: String,
    pub category: String,
    pub icon_url: Option<String>,
    pub start_utc: i64,
    pub stop_utc: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedEpgTarget {
    pub source_id: String,
    pub source_name: String,
    pub xmltv_id: String,
    pub match_source: String,
}

/// Idempotent SQLite migration for Custom EPG (XMLTV) tables and indexes.
pub fn migrate_custom_epg_schema(conn: &Connection) -> Result<(), String> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS epg_sources (
            id TEXT PRIMARY KEY,
            name TEXT NOT NULL,
            source_type TEXT NOT NULL CHECK (source_type IN ('url', 'file')),
            location TEXT NOT NULL,
            enabled INTEGER NOT NULL DEFAULT 1,
            priority INTEGER NOT NULL DEFAULT 100,
            tz_offset_min INTEGER NOT NULL DEFAULT 0,
            last_refreshed_at INTEGER NULL,
            last_status TEXT NOT NULL DEFAULT 'idle' CHECK (last_status IN ('idle', 'ok', 'error')),
            last_error TEXT NULL,
            channel_count INTEGER NOT NULL DEFAULT 0,
            programme_count INTEGER NOT NULL DEFAULT 0
        );

        CREATE INDEX IF NOT EXISTS idx_epg_sources_enabled_priority
            ON epg_sources(enabled, priority, id);

        CREATE TABLE IF NOT EXISTS epg_channels (
            source_id TEXT NOT NULL,
            xmltv_id TEXT NOT NULL,
            display_name TEXT NOT NULL,
            norm_name TEXT NOT NULL,
            region_tag TEXT NULL,
            icon_url TEXT NULL,
            PRIMARY KEY (source_id, xmltv_id),
            FOREIGN KEY (source_id) REFERENCES epg_sources(id) ON DELETE CASCADE
        );

        CREATE INDEX IF NOT EXISTS idx_epg_channels_xmltv_id
            ON epg_channels(xmltv_id);
        CREATE INDEX IF NOT EXISTS idx_epg_channels_norm_name
            ON epg_channels(norm_name);

        CREATE TABLE IF NOT EXISTS epg_programs (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            source_id TEXT NOT NULL,
            xmltv_id TEXT NOT NULL,
            start_utc INTEGER NOT NULL,
            stop_utc INTEGER NOT NULL,
            title TEXT NOT NULL,
            subtitle TEXT NOT NULL DEFAULT '',
            description TEXT NOT NULL DEFAULT '',
            category TEXT NOT NULL DEFAULT '',
            icon_url TEXT NULL,
            UNIQUE(source_id, xmltv_id, start_utc),
            FOREIGN KEY (source_id) REFERENCES epg_sources(id) ON DELETE CASCADE
        );

        CREATE INDEX IF NOT EXISTS idx_epg_programs_lookup
            ON epg_programs(source_id, xmltv_id, start_utc, stop_utc);
        CREATE INDEX IF NOT EXISTS idx_epg_programs_window
            ON epg_programs(start_utc, stop_utc);

        CREATE TABLE IF NOT EXISTS channel_epg_overrides (
            provider_id TEXT NOT NULL,
            channel_key TEXT NOT NULL,
            source_id TEXT NOT NULL,
            xmltv_id TEXT NOT NULL,
            match_source TEXT NOT NULL CHECK (match_source IN ('manual', 'auto_id', 'auto_name')),
            updated_at INTEGER NOT NULL,
            PRIMARY KEY (provider_id, channel_key),
            FOREIGN KEY (source_id) REFERENCES epg_sources(id) ON DELETE CASCADE
        );

        CREATE INDEX IF NOT EXISTS idx_channel_epg_overrides_source
            ON channel_epg_overrides(source_id);
        CREATE INDEX IF NOT EXISTS idx_channel_epg_overrides_prov_match
            ON channel_epg_overrides(provider_id, match_source);",
    )
    .map_err(|e| format!("Failed to migrate custom EPG schema: {e}"))
}

// ---------------------------------------------------------------------------
// Validation & Temp File Guard
// ---------------------------------------------------------------------------

pub fn validate_epg_source(source_type: &str, location: &str) -> Result<String, String> {
    match source_type {
        "url" => validate_remote_http_url(location),
        "file" => {
            let path = validate_local_epg_path(location)?;
            Ok(path.to_string_lossy().into_owned())
        }
        other => Err(format!(
            "Invalid EPG source_type '{other}'. Expected 'url' or 'file'."
        )),
    }
}

pub fn validate_local_epg_path(raw: &str) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Local EPG file path cannot be empty.".to_string());
    }
    if trimmed.starts_with('-') {
        return Err("Invalid local EPG file path.".to_string());
    }
    let canon = std::fs::canonicalize(trimmed)
        .map_err(|_| "Local EPG file does not exist or cannot be accessed.".to_string())?;
    if !canon.is_file() {
        return Err("Local EPG path must point to a regular file.".to_string());
    }
    if !has_allowed_extension(&canon, ALLOWED_EPG_EXTENSIONS) {
        return Err("Local EPG file must have a .xml or .xml.gz extension.".to_string());
    }
    Ok(canon)
}

pub struct TempEpgFile {
    path: PathBuf,
}

impl TempEpgFile {
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempEpgFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Downloads a remote XMLTV URL into a temporary file while strictly enforcing
/// scheme (`http`/`https`), timeout, and compressed/raw byte limit.
pub async fn download_epg_to_temp_file(
    client: &reqwest::Client,
    raw_url: &str,
    max_bytes: u64,
    timeout_secs: u64,
) -> Result<TempEpgFile, String> {
    let url = validate_remote_http_url(raw_url)?;
    let mut resp = client
        .get(&url)
        .timeout(Duration::from_secs(timeout_secs))
        .send()
        .await
        .map_err(|e| format!("Failed to fetch XMLTV source: {e}"))?;

    if !resp.status().is_success() {
        return Err(format!("XMLTV server returned HTTP {}", resp.status()));
    }

    if let Some(len) = resp.content_length() {
        if len > max_bytes {
            return Err(format!(
                "XMLTV file too large ({len} bytes exceeds limit of {max_bytes} bytes)."
            ));
        }
    }

    let tmp_path = std::env::temp_dir().join(format!("stalker_pulse_epg_{}.tmp", Uuid::new_v4()));
    let mut file = std::fs::File::create(&tmp_path)
        .map_err(|e| format!("Failed to create temporary EPG file: {e}"))?;
    let guard = TempEpgFile { path: tmp_path };

    let mut total: u64 = 0;
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| format!("Failed reading XMLTV download stream: {e}"))?
    {
        total = total.saturating_add(chunk.len() as u64);
        if total > max_bytes {
            return Err(format!(
                "XMLTV download exceeded maximum allowed size of {max_bytes} bytes."
            ));
        }
        file.write_all(&chunk)
            .map_err(|e| format!("Failed writing temporary EPG file: {e}"))?;
    }
    file.flush()
        .map_err(|e| format!("Failed flushing temporary EPG file: {e}"))?;
    Ok(guard)
}

/// Byte-counting reader wrapper used to enforce hard decompression bounds against zip bombs.
struct LimitedReader<R> {
    inner: R,
    remaining: u64,
}

impl<R> LimitedReader<R> {
    fn new(inner: R, limit: u64) -> Self {
        Self {
            inner,
            remaining: limit,
        }
    }
}

impl<R: Read> Read for LimitedReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if self.remaining == 0 {
            let mut probe = [0u8; 1];
            if self.inner.read(&mut probe)? == 0 {
                return Ok(0);
            }
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Decompressed XMLTV stream exceeded maximum allowed size limit",
            ));
        }
        let max_read = (buf.len() as u64).min(self.remaining) as usize;
        let n = self.inner.read(&mut buf[..max_read])?;
        self.remaining = self.remaining.saturating_sub(n as u64);
        Ok(n)
    }
}

// ---------------------------------------------------------------------------
// Name Normalization & Timestamp Parsing
// ---------------------------------------------------------------------------

/// Normalizes a channel or XMLTV display name for EPG matching:
/// - NFD folds accents/diacritics and strips combining marks
/// - Extracts optional leading delimited region prefix (`BE|`, `FR|`, `UK:`, `[DE]`, etc.)
/// - Keeps short tokens like `be`, `la`, `m6`
/// - Strips trailing quality/codec tokens (`hd`, `fhd`, `4k`, `hevc`, `50fps`, etc.)
pub fn normalize_epg_name(raw: &str) -> (String, Option<String>) {
    let folded = fold_nfd(raw);
    let re = leading_delim_tag_re();
    let mut working = folded.as_str();
    let mut region_tag: Option<String> = None;

    for _ in 0..2 {
        let Some(caps) = re.captures(working) else {
            break;
        };
        let tag_str = caps
            .get(1)
            .or_else(|| caps.get(2))
            .or_else(|| caps.get(3))
            .map(|m| m.as_str());
        let Some(tag_str) = tag_str else {
            break;
        };
        let Some(rule) = lookup_tag(tag_str) else {
            break;
        };
        if let Some(r) = rule.region {
            region_tag = Some(r.to_string());
        } else if region_tag.is_none() {
            // Keep language-level hint only if it isn't overridden by a specific region.
            // Note: we only store concrete country regions (`be`, `fr`, `uk`, etc.).
        }
        let end = caps.get(0).map(|m| m.end()).unwrap_or(0);
        working = &working[end..];
    }

    let base = normalize_search_text(working);
    if base.is_empty() {
        return (String::new(), region_tag);
    }

    let mut tokens: Vec<&str> = base.split_whitespace().collect();
    while tokens.len() > 1 {
        let last = tokens[tokens.len() - 1];
        if is_epg_quality_token(last) {
            tokens.pop();
        } else {
            break;
        }
    }

    (tokens.join(" "), region_tag)
}

fn is_epg_quality_token(tok: &str) -> bool {
    if EPG_QUALITY_TOKENS.contains(&tok) {
        return true;
    }
    if let Some(prefix) = tok.strip_suffix("fps") {
        if !prefix.is_empty() && prefix.len() <= 3 && prefix.chars().all(|c| c.is_ascii_digit()) {
            return true;
        }
    }
    false
}

/// Guards against short ambiguous auto-name collisions (e.g. `"be"`, `"la"`, `"tv"`).
/// Allows multi-token names (`"la une"`) and short alphanumeric brands containing digits (`"m6"`, `"c8"`).
pub fn is_matchable_epg_name(norm_name: &str) -> bool {
    let trimmed = norm_name.trim();
    if trimmed.is_empty() {
        return false;
    }
    if trimmed.contains(' ') {
        return true;
    }
    let char_count = trimmed.chars().count();
    if char_count >= 3 {
        return true;
    }
    char_count == 2 && trimmed.chars().any(|c| c.is_ascii_digit())
}

/// Parses an XMLTV timestamp into UTC Unix seconds (`i64`).
///
/// Supports:
/// - `YYYYMMDDHHMMSS +HHMM` / `-HHMM`
/// - `YYYYMMDDHHMMSS+HHMM` / `YYYYMMDDHHMMSS +HH:MM` / `YYYYMMDDHHMMSS +HH`
/// - `YYYYMMDDHHMMSS Z` / `UTC` / `GMT`
/// - Shorter `YYYYMMDDHHMM`, `YYYYMMDDHH`, `YYYYMMDD`
/// - Timezone-less timestamps, interpreted as local offset `tz_offset_min` minutes from UTC
///   (e.g. `tz_offset_min = 120` means feed time is UTC+2, so UTC = feed_time - 2h).
pub fn parse_xmltv_timestamp(raw: &str, tz_offset_min: i32) -> Option<i64> {
    let trimmed = raw.trim();
    if trimmed.len() < 8 {
        return None;
    }

    let digit_end = trimmed
        .bytes()
        .take_while(|b| b.is_ascii_digit())
        .count();
    if !(digit_end == 8 || digit_end == 10 || digit_end == 12 || digit_end == 14) {
        return None;
    }

    let digits = &trimmed[..digit_end];
    let mut padded = [b'0'; 14];
    padded[..digit_end].copy_from_slice(digits.as_bytes());
    let padded_str = std::str::from_utf8(&padded).ok()?;
    let naive = NaiveDateTime::parse_from_str(padded_str, "%Y%m%d%H%M%S").ok()?;
    let naive_utc = naive.and_utc().timestamp();

    let tz_part = trimmed[digit_end..].trim();
    if tz_part.is_empty() {
        return Some(naive_utc - (tz_offset_min as i64) * 60);
    }

    if tz_part.eq_ignore_ascii_case("z")
        || tz_part.eq_ignore_ascii_case("utc")
        || tz_part.eq_ignore_ascii_case("gmt")
    {
        return Some(naive_utc);
    }

    let (sign, rest) = match tz_part.as_bytes()[0] {
        b'+' => (1i64, &tz_part[1..]),
        b'-' => (-1i64, &tz_part[1..]),
        _ => return None,
    };

    let clean_rest: String = rest.chars().filter(|c| *c != ':').collect();
    if !clean_rest.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let (hh, mm): (i64, i64) = match clean_rest.len() {
        2 => (clean_rest.parse().ok()?, 0),
        4 => (
            clean_rest[..2].parse().ok()?,
            clean_rest[2..4].parse().ok()?,
        ),
        _ => return None,
    };
    if hh > 23 || mm > 59 {
        return None;
    }
    let offset_secs = sign * (hh * 3600 + mm * 60);
    Some(naive_utc - offset_secs)
}

// ---------------------------------------------------------------------------
// Streaming XMLTV Import
// ---------------------------------------------------------------------------

fn detect_is_gzip(reader: &mut BufReader<impl Read>) -> io::Result<bool> {
    let buf = reader.fill_buf()?;
    Ok(buf.len() >= 2 && buf[0] == 0x1F && buf[1] == 0x8B)
}

/// Opens a file path, detects gzip by magic bytes `[0x1F, 0x8B]` (ignoring extension),
/// wraps decompression in `LimitedReader`, and imports into SQLite inside one transaction.
pub fn import_xmltv_from_file(
    conn: &mut Connection,
    source_id: &str,
    path: &Path,
    tz_offset_min: i32,
    now_utc: i64,
) -> Result<EpgImportStats, String> {
    let file =
        File::open(path).map_err(|e| format!("Failed to open XMLTV file '{}': {e}", path.display()))?;
    let mut buffered = BufReader::with_capacity(64 * 1024, file);
    let is_gzip = detect_is_gzip(&mut buffered)
        .map_err(|e| format!("Failed to inspect XMLTV header: {e}"))?;

    if is_gzip {
        let gz = MultiGzDecoder::new(buffered);
        let limited = LimitedReader::new(gz, MAX_EPG_DECOMPRESSED_BYTES);
        let xml_reader = BufReader::with_capacity(64 * 1024, limited);
        import_xmltv_from_reader(conn, source_id, tz_offset_min, now_utc, xml_reader)
    } else {
        let limited = LimitedReader::new(buffered, MAX_EPG_DECOMPRESSED_BYTES);
        let xml_reader = BufReader::with_capacity(64 * 1024, limited);
        import_xmltv_from_reader(conn, source_id, tz_offset_min, now_utc, xml_reader)
    }
}

/// Streaming import from any in-memory/file `Read` source with gzip magic-byte detection.
pub fn import_xmltv_from_bytes(
    conn: &mut Connection,
    source_id: &str,
    bytes: &[u8],
    tz_offset_min: i32,
    now_utc: i64,
) -> Result<EpgImportStats, String> {
    let mut buffered = BufReader::new(io::Cursor::new(bytes));
    let is_gzip = detect_is_gzip(&mut buffered)
        .map_err(|e| format!("Failed to inspect XMLTV header: {e}"))?;

    if is_gzip {
        let gz = MultiGzDecoder::new(buffered);
        let limited = LimitedReader::new(gz, MAX_EPG_DECOMPRESSED_BYTES);
        let xml_reader = BufReader::with_capacity(64 * 1024, limited);
        import_xmltv_from_reader(conn, source_id, tz_offset_min, now_utc, xml_reader)
    } else {
        let limited = LimitedReader::new(buffered, MAX_EPG_DECOMPRESSED_BYTES);
        let xml_reader = BufReader::with_capacity(64 * 1024, limited);
        import_xmltv_from_reader(conn, source_id, tz_offset_min, now_utc, xml_reader)
    }
}

fn push_general_ref(out: &mut String, name: &str) {
    if let Some(ch) = resolve_xml_entity(name) {
        out.push(ch);
    } else {
        out.push('&');
        out.push_str(name);
        out.push(';');
    }
}

fn resolve_xml_entity(name: &str) -> Option<char> {
    match name {
        "amp" => Some('&'),
        "lt" => Some('<'),
        "gt" => Some('>'),
        "quot" => Some('"'),
        "apos" => Some('\''),
        _ => {
            if let Some(hex) = name.strip_prefix("#x").or_else(|| name.strip_prefix("#X")) {
                u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)
            } else if let Some(dec) = name.strip_prefix('#') {
                dec.parse::<u32>().ok().and_then(char::from_u32)
            } else {
                None
            }
        }
    }
}

fn attr_value_string(attr: &quick_xml::events::attributes::Attribute<'_>) -> Option<String> {
    attr.normalized_value(quick_xml::XmlVersion::Implicit1_0)
        .ok()
        .map(|s| s.into_owned())
        .or_else(|| Some(attr.value.as_ref().to_string()))
}

enum ParseContext {
    Root,
    Channel {
        xmltv_id: String,
        display_name: String,
        icon_url: Option<String>,
        sub: ChannelSub,
    },
    Programme {
        xmltv_id: String,
        start_utc: i64,
        stop_utc: i64,
        title: String,
        subtitle: String,
        description: String,
        categories: Vec<String>,
        icon_url: Option<String>,
        sub: ProgrammeSub,
        buf: String,
    },
}

enum ChannelSub {
    None,
    DisplayName(String),
}

enum ProgrammeSub {
    None,
    Title,
    SubTitle,
    Desc,
    Category,
}

/// Stream-parses an XMLTV document from `reader` and replaces all data for `source_id`
/// inside a single SQLite transaction. Any fatal I/O or XML syntax error rolls back the
/// transaction so previously committed data for `source_id` is preserved intact.
pub fn import_xmltv_from_reader<R: BufRead>(
    conn: &mut Connection,
    source_id: &str,
    tz_offset_min: i32,
    now_utc: i64,
    reader: R,
) -> Result<EpgImportStats, String> {
    let min_stop_utc = now_utc - EPG_RETENTION_PAST_SECS;
    let max_start_utc = now_utc + EPG_RETENTION_FUTURE_SECS;

    let tx = conn
        .transaction()
        .map_err(|e| format!("Failed to start XMLTV import transaction: {e}"))?;

    // Clear previous data for this source inside the transaction (rolls back on failure).
    tx.execute(
        "DELETE FROM epg_programs WHERE source_id = ?1",
        params![source_id],
    )
    .map_err(|e| format!("Failed to clear old epg_programs: {e}"))?;
    tx.execute(
        "DELETE FROM epg_channels WHERE source_id = ?1",
        params![source_id],
    )
    .map_err(|e| format!("Failed to clear old epg_channels: {e}"))?;
    tx.execute(
        "DELETE FROM channel_epg_overrides WHERE source_id = ?1 AND match_source != 'manual'",
        params![source_id],
    )
    .map_err(|e| format!("Failed to clear old auto epg overrides: {e}"))?;

    let mut xml = Reader::from_reader(reader);
    xml.config_mut().trim_text(false);

    let mut event_buf = Vec::with_capacity(8 * 1024);
    let mut ctx = ParseContext::Root;
    let mut channel_count = 0usize;
    let mut programme_count = 0usize;
    let mut skipped_count = 0usize;
    let mut pruned_count = 0usize;

    {
        let mut ins_ch = tx
            .prepare_cached(
                "INSERT INTO epg_channels (source_id, xmltv_id, display_name, norm_name, region_tag, icon_url)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(source_id, xmltv_id) DO UPDATE SET
                     display_name = excluded.display_name,
                     norm_name = excluded.norm_name,
                     region_tag = excluded.region_tag,
                     icon_url = COALESCE(excluded.icon_url, epg_channels.icon_url)",
            )
            .map_err(|e| format!("Failed to prepare epg_channels insert: {e}"))?;

        let mut ins_prog = tx
            .prepare_cached(
                "INSERT INTO epg_programs
                     (source_id, xmltv_id, start_utc, stop_utc, title, subtitle, description, category, icon_url)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                 ON CONFLICT(source_id, xmltv_id, start_utc) DO UPDATE SET
                     stop_utc = excluded.stop_utc,
                     title = excluded.title,
                     subtitle = excluded.subtitle,
                     description = excluded.description,
                     category = excluded.category,
                     icon_url = excluded.icon_url",
            )
            .map_err(|e| format!("Failed to prepare epg_programs insert: {e}"))?;

        loop {
            event_buf.clear();
            let event = xml
                .read_event_into(&mut event_buf)
                .map_err(|e| format!("XMLTV parse error at position {}: {e}", xml.error_position()))?;

            match event {
                Event::Eof => {
                    if !matches!(ctx, ParseContext::Root) {
                        return Err(
                            "Unexpected EOF inside unclosed XMLTV element; keeping previous EPG data."
                                .to_string(),
                        );
                    }
                    break;
                }
                Event::Start(ref e) => {
                    let qname = e.name();
                    let tag = qname.as_ref();
                    match ctx {
                        ParseContext::Root => {
                            if tag == "channel" {
                                let mut xmltv_id = String::new();
                                for a in e.attributes().flatten() {
                                    if a.key.as_ref() == "id" {
                                        if let Some(v) = attr_value_string(&a) {
                                            xmltv_id = v.trim().to_string();
                                        }
                                    }
                                }
                                if xmltv_id.is_empty() {
                                    skipped_count += 1;
                                } else {
                                    ctx = ParseContext::Channel {
                                        xmltv_id,
                                        display_name: String::new(),
                                        icon_url: None,
                                        sub: ChannelSub::None,
                                    };
                                }
                            } else if tag == "programme" {
                                let mut xmltv_id = String::new();
                                let mut start_raw = String::new();
                                let mut stop_raw = String::new();
                                for a in e.attributes().flatten() {
                                    match a.key.as_ref() {
                                        "channel" => {
                                            if let Some(v) = attr_value_string(&a) {
                                                xmltv_id = v.trim().to_string();
                                            }
                                        }
                                        "start" => {
                                            if let Some(v) = attr_value_string(&a) {
                                                start_raw = v;
                                            }
                                        }
                                        "stop" => {
                                            if let Some(v) = attr_value_string(&a) {
                                                stop_raw = v;
                                            }
                                        }
                                        _ => {}
                                    }
                                }
                                let start_opt = parse_xmltv_timestamp(&start_raw, tz_offset_min);
                                let stop_opt = parse_xmltv_timestamp(&stop_raw, tz_offset_min);
                                match (xmltv_id.is_empty(), start_opt, stop_opt) {
                                    (false, Some(start_utc), Some(stop_utc))
                                        if stop_utc > start_utc =>
                                    {
                                        if stop_utc < min_stop_utc || start_utc > max_start_utc {
                                            pruned_count += 1;
                                            // Stay in Root so child tags of this pruned programme are ignored cheaply.
                                        } else {
                                            ctx = ParseContext::Programme {
                                                xmltv_id,
                                                start_utc,
                                                stop_utc,
                                                title: String::new(),
                                                subtitle: String::new(),
                                                description: String::new(),
                                                categories: Vec::new(),
                                                icon_url: None,
                                                sub: ProgrammeSub::None,
                                                buf: String::new(),
                                            };
                                        }
                                    }
                                    _ => {
                                        skipped_count += 1;
                                    }
                                }
                            }
                        }
                        ParseContext::Channel {
                            ref mut icon_url,
                            ref mut sub,
                            ..
                        } => {
                            if tag == "display-name" {
                                *sub = ChannelSub::DisplayName(String::new());
                            } else if tag == "icon" && icon_url.is_none() {
                                for a in e.attributes().flatten() {
                                    if a.key.as_ref() == "src" {
                                        if let Some(v) = attr_value_string(&a) {
                                            let trimmed = v.trim();
                                            if !trimmed.is_empty() {
                                                *icon_url = Some(trimmed.to_string());
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        ParseContext::Programme {
                            ref mut icon_url,
                            ref mut sub,
                            ref mut buf,
                            ..
                        } => match tag {
                            "title" => {
                                buf.clear();
                                *sub = ProgrammeSub::Title;
                            }
                            "sub-title" => {
                                buf.clear();
                                *sub = ProgrammeSub::SubTitle;
                            }
                            "desc" => {
                                buf.clear();
                                *sub = ProgrammeSub::Desc;
                            }
                            "category" => {
                                buf.clear();
                                *sub = ProgrammeSub::Category;
                            }
                            "icon" if icon_url.is_none() => {
                                for a in e.attributes().flatten() {
                                    if a.key.as_ref() == "src" {
                                        if let Some(v) = attr_value_string(&a) {
                                            let trimmed = v.trim();
                                            if !trimmed.is_empty() {
                                                *icon_url = Some(trimmed.to_string());
                                            }
                                        }
                                    }
                                }
                            }
                            _ => {}
                        },
                    }
                }
                Event::Empty(ref e) => {
                    let qname = e.name();
                    let tag = qname.as_ref();
                    if tag == "icon" {
                        let mut src_val = None;
                        for a in e.attributes().flatten() {
                            if a.key.as_ref() == "src" {
                                if let Some(v) = attr_value_string(&a) {
                                    let trimmed = v.trim();
                                    if !trimmed.is_empty() {
                                        src_val = Some(trimmed.to_string());
                                    }
                                }
                            }
                        }
                        if let Some(src) = src_val {
                            match ctx {
                                ParseContext::Channel { ref mut icon_url, .. }
                                    if icon_url.is_none() =>
                                {
                                    *icon_url = Some(src);
                                }
                                ParseContext::Programme { ref mut icon_url, .. }
                                    if icon_url.is_none() =>
                                {
                                    *icon_url = Some(src);
                                }
                                _ => {}
                            }
                        }
                    } else if tag == "programme" {
                        skipped_count += 1;
                    }
                }
                Event::Text(ref e) => {
                    let text = e.as_ref();
                    match ctx {
                        ParseContext::Channel {
                            sub: ChannelSub::DisplayName(ref mut buf),
                            ..
                        } => {
                            buf.push_str(text);
                        }
                        ParseContext::Programme {
                            ref mut sub,
                            ref mut buf,
                            ..
                        } if !matches!(sub, ProgrammeSub::None) => {
                            buf.push_str(text);
                        }
                        _ => {}
                    }
                }
                Event::CData(ref e) => {
                    let text = e.as_ref();
                    match ctx {
                        ParseContext::Channel {
                            sub: ChannelSub::DisplayName(ref mut buf),
                            ..
                        } => {
                            buf.push_str(text);
                        }
                        ParseContext::Programme {
                            ref mut sub,
                            ref mut buf,
                            ..
                        } if !matches!(sub, ProgrammeSub::None) => {
                            buf.push_str(text);
                        }
                        _ => {}
                    }
                }
                Event::GeneralRef(ref e) => match ctx {
                    ParseContext::Channel {
                        sub: ChannelSub::DisplayName(ref mut buf),
                        ..
                    } => {
                        push_general_ref(buf, e.as_ref());
                    }
                    ParseContext::Programme {
                        ref mut sub,
                        ref mut buf,
                        ..
                    } if !matches!(sub, ProgrammeSub::None) => {
                        push_general_ref(buf, e.as_ref());
                    }
                    _ => {}
                },
                Event::End(ref e) => {
                    let qname = e.name();
                    let tag = qname.as_ref();
                    match ctx {
                        ParseContext::Channel {
                            ref mut display_name,
                            ref mut sub,
                            ..
                        } if tag == "display-name" => {
                            if let ChannelSub::DisplayName(raw_dn) =
                                std::mem::replace(sub, ChannelSub::None)
                            {
                                let trimmed = raw_dn.trim();
                                if display_name.is_empty() && !trimmed.is_empty() {
                                    *display_name = trimmed.to_string();
                                }
                            }
                        }
                        ParseContext::Channel { .. } if tag == "channel" => {
                            if let ParseContext::Channel {
                                xmltv_id,
                                display_name,
                                icon_url,
                                ..
                            } = std::mem::replace(&mut ctx, ParseContext::Root)
                            {
                                let final_name = if display_name.is_empty() {
                                    xmltv_id.clone()
                                } else {
                                    display_name
                                };
                                let (norm_name, region_tag) = normalize_epg_name(&final_name);
                                ins_ch
                                    .execute(params![
                                        source_id,
                                        xmltv_id,
                                        final_name,
                                        norm_name,
                                        region_tag,
                                        icon_url
                                    ])
                                    .map_err(|e| format!("Failed to insert epg_channel: {e}"))?;
                                channel_count += 1;
                            }
                        }
                        ParseContext::Programme {
                            ref mut title,
                            ref mut subtitle,
                            ref mut description,
                            ref mut categories,
                            ref mut sub,
                            ref mut buf,
                            ..
                        } if tag == "title"
                            || tag == "sub-title"
                            || tag == "desc"
                            || tag == "category" =>
                        {
                            let val = buf.trim().to_string();
                            buf.clear();
                            match *sub {
                                ProgrammeSub::Title if title.is_empty() && !val.is_empty() => {
                                    *title = val;
                                }
                                ProgrammeSub::SubTitle
                                    if subtitle.is_empty() && !val.is_empty() =>
                                {
                                    *subtitle = val;
                                }
                                ProgrammeSub::Desc
                                    if description.is_empty() && !val.is_empty() =>
                                {
                                    *description = val;
                                }
                                ProgrammeSub::Category if !val.is_empty() => {
                                    if !categories
                                        .iter()
                                        .any(|c| c.eq_ignore_ascii_case(&val))
                                    {
                                        categories.push(val);
                                    }
                                }
                                _ => {}
                            }
                            *sub = ProgrammeSub::None;
                        }
                        ParseContext::Programme { .. } if tag == "programme" => {
                            if let ParseContext::Programme {
                                xmltv_id,
                                start_utc,
                                stop_utc,
                                title,
                                subtitle,
                                description,
                                categories,
                                icon_url,
                                ..
                            } = std::mem::replace(&mut ctx, ParseContext::Root)
                            {
                                let category = categories.join(", ");
                                ins_prog
                                    .execute(params![
                                        source_id,
                                        xmltv_id,
                                        start_utc,
                                        stop_utc,
                                        title,
                                        subtitle,
                                        description,
                                        category,
                                        icon_url
                                    ])
                                    .map_err(|e| format!("Failed to insert epg_program: {e}"))?;
                                programme_count += 1;
                            }
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }
    }

    let auto_matched_count = recompute_auto_matches_tx(&tx, now_utc)?;

    tx.execute(
        "UPDATE epg_sources
         SET last_refreshed_at = ?2,
             last_status = 'ok',
             last_error = NULL,
             channel_count = ?3,
             programme_count = ?4
         WHERE id = ?1",
        params![
            source_id,
            now_utc,
            channel_count as i64,
            programme_count as i64
        ],
    )
    .map_err(|e| format!("Failed to update epg_source status: {e}"))?;

    tx.commit()
        .map_err(|e| format!("Failed to commit XMLTV import transaction: {e}"))?;

    Ok(EpgImportStats {
        source_id: source_id.to_string(),
        channel_count,
        programme_count,
        skipped_count,
        pruned_count,
        auto_matched_count,
    })
}

pub fn record_epg_source_error(
    conn: &Connection,
    source_id: &str,
    error_msg: &str,
) -> Result<(), String> {
    conn.execute(
        "UPDATE epg_sources
         SET last_status = 'error',
             last_error = ?2
         WHERE id = ?1",
        params![source_id, error_msg],
    )
    .map_err(|e| format!("Failed to record EPG source error: {e}"))?;
    Ok(())
}

// ---------------------------------------------------------------------------
// 4-Tier Resolution Index & Auto-Matching (Provider-Scoped)
// ---------------------------------------------------------------------------

struct EnabledEpgIndex {
    source_names: HashMap<String, String>,
    /// `xmltv_id` -> `(source_id, xmltv_id)` from highest-priority enabled source.
    by_id: HashMap<String, (String, String)>,
    /// `(norm_name, region_tag)` -> unambiguous `(source_id, xmltv_id)` from highest-priority enabled source.
    by_name_region: HashMap<(String, Option<String>), (String, String)>,
    /// `norm_name` -> unambiguous `(source_id, xmltv_id, region_tag)` when a name appears cleanly in a single source.
    by_name_any: HashMap<String, (String, String, Option<String>)>,
    /// `norm_name` keys that are ambiguous (multiple channels or regions) and must not auto-match.
    ambiguous_names: HashSet<String>,
}

impl EnabledEpgIndex {
    fn load(conn: &Connection) -> Result<Option<Self>, String> {
        let mut src_stmt = conn
            .prepare_cached(
                "SELECT id, name FROM epg_sources
                 WHERE enabled = 1
                 ORDER BY priority ASC, id ASC",
            )
            .map_err(|e| format!("Failed to query enabled EPG sources: {e}"))?;
        let sources: Vec<(String, String)> = src_stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .map_err(|e| format!("Failed to read enabled EPG sources: {e}"))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("Failed to map enabled EPG sources: {e}"))?;

        if sources.is_empty() {
            return Ok(None);
        }

        let source_names: HashMap<String, String> = sources.iter().cloned().collect();
        let mut by_id: HashMap<String, (String, String)> = HashMap::new();
        let mut by_name_region: HashMap<(String, Option<String>), (String, String)> =
            HashMap::new();
        let mut by_name_any: HashMap<String, (String, String, Option<String>)> = HashMap::new();
        let mut ambiguous_names: HashSet<String> = HashSet::new();

        let mut ch_stmt = conn
            .prepare_cached(
                "SELECT xmltv_id, norm_name, region_tag
                 FROM epg_channels
                 WHERE source_id = ?1",
            )
            .map_err(|e| format!("Failed to prepare epg_channels index query: {e}"))?;

        for (source_id, _) in &sources {
            // Track intra-source ambiguity for `(norm_name, region_tag)` and `norm_name`.
            let mut src_region_counts: HashMap<(String, Option<String>), usize> = HashMap::new();
            let mut src_name_counts: HashMap<String, usize> = HashMap::new();
            let mut rows_buf: Vec<(String, String, Option<String>)> = Vec::new();

            let rows = ch_stmt
                .query_map(params![source_id], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<String>>(2)?,
                    ))
                })
                .map_err(|e| format!("Failed to query epg_channels for '{source_id}': {e}"))?;

            for row in rows {
                let (xmltv_id, norm_name, region_tag) =
                    row.map_err(|e| format!("Failed to read epg_channels row: {e}"))?;
                by_id
                    .entry(xmltv_id.clone())
                    .or_insert_with(|| (source_id.clone(), xmltv_id.clone()));

                if is_matchable_epg_name(&norm_name) {
                    *src_region_counts
                        .entry((norm_name.clone(), region_tag.clone()))
                        .or_insert(0) += 1;
                    *src_name_counts.entry(norm_name.clone()).or_insert(0) += 1;
                }
                rows_buf.push((xmltv_id, norm_name, region_tag));
            }

            for (xmltv_id, norm_name, region_tag) in rows_buf {
                if !is_matchable_epg_name(&norm_name) {
                    continue;
                }
                let rk = (norm_name.clone(), region_tag.clone());
                if src_region_counts.get(&rk).copied().unwrap_or(0) == 1 {
                    by_name_region
                        .entry(rk)
                        .or_insert_with(|| (source_id.clone(), xmltv_id.clone()));
                }
                if src_name_counts.get(&norm_name).copied().unwrap_or(0) == 1 {
                    by_name_any
                        .entry(norm_name)
                        .or_insert_with(|| (source_id.clone(), xmltv_id, region_tag));
                } else {
                    ambiguous_names.insert(norm_name);
                }
            }
        }

        Ok(Some(Self {
            source_names,
            by_id,
            by_name_region,
            by_name_any,
            ambiguous_names,
        }))
    }

    fn resolve_auto_id(&self, epg_id: &str) -> Option<ResolvedEpgTarget> {
        let trimmed = epg_id.trim();
        if trimmed.is_empty() {
            return None;
        }
        let (sid, xid) = self.by_id.get(trimmed)?;
        let sname = self.source_names.get(sid)?.clone();
        Some(ResolvedEpgTarget {
            source_id: sid.clone(),
            source_name: sname,
            xmltv_id: xid.clone(),
            match_source: "auto_id".to_string(),
        })
    }

    fn resolve_auto_name(&self, raw_name: &str) -> Option<ResolvedEpgTarget> {
        let (norm_name, region_tag) = normalize_epg_name(raw_name);
        if !is_matchable_epg_name(&norm_name) {
            return None;
        }

        // 1. Exact `(norm_name, region_tag)` match (prevents BE| <-> FR| cross-matching).
        if let Some((sid, xid)) = self.by_name_region.get(&(norm_name.clone(), region_tag.clone()))
        {
            if let Some(sname) = self.source_names.get(sid) {
                return Some(ResolvedEpgTarget {
                    source_id: sid.clone(),
                    source_name: sname.clone(),
                    xmltv_id: xid.clone(),
                    match_source: "auto_name".to_string(),
                });
            }
        }

        // 2. If channel has a region hint, allow matching an untagged (`None`) EPG entry,
        //    never a conflicting region (`Some("fr")` when channel is `Some("be")`).
        if region_tag.is_some() {
            if let Some((sid, xid)) = self.by_name_region.get(&(norm_name.clone(), None)) {
                if let Some(sname) = self.source_names.get(sid) {
                    return Some(ResolvedEpgTarget {
                        source_id: sid.clone(),
                        source_name: sname.clone(),
                        xmltv_id: xid.clone(),
                        match_source: "auto_name".to_string(),
                    });
                }
            }
            return None;
        }

        // 3. If channel has NO region hint, match only when the name is unambiguous in the source.
        if self.ambiguous_names.contains(&norm_name) {
            return None;
        }
        if let Some((sid, xid, _)) = self.by_name_any.get(&norm_name) {
            if let Some(sname) = self.source_names.get(sid) {
                return Some(ResolvedEpgTarget {
                    source_id: sid.clone(),
                    source_name: sname.clone(),
                    xmltv_id: xid.clone(),
                    match_source: "auto_name".to_string(),
                });
            }
        }

        None
    }
}

/// Recomputes `auto_id` and `auto_name` entries in `channel_epg_overrides` across all active
/// provider channels while strictly preserving every `manual` override.
pub fn recompute_auto_matches_tx(conn: &Connection, now_utc: i64) -> Result<usize, String> {
    conn.execute(
        "DELETE FROM channel_epg_overrides WHERE match_source != 'manual'",
        [],
    )
    .map_err(|e| format!("Failed to clear stale auto EPG matches: {e}"))?;

    let Some(index) = EnabledEpgIndex::load(conn)? else {
        return Ok(0);
    };

    let mut manual_keys: HashSet<(String, String)> = HashSet::new();
    {
        let mut mstmt = conn
            .prepare_cached(
                "SELECT provider_id, channel_key FROM channel_epg_overrides WHERE match_source = 'manual'",
            )
            .map_err(|e| format!("Failed to load manual EPG overrides: {e}"))?;
        let rows = mstmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .map_err(|e| format!("Failed to query manual EPG overrides: {e}"))?;
        for row in rows {
            manual_keys.insert(row.map_err(|e| format!("Failed to read manual override: {e}"))?);
        }
    }

    let mut matched = 0usize;
    let mut pc_stmt = conn
        .prepare_cached(
            "SELECT provider_id, remote_id, epg_id, raw_name
             FROM provider_channels
             WHERE is_active = 1",
        )
        .map_err(|e| format!("Failed to query provider channels for auto EPG match: {e}"))?;
    let mut ins = conn
        .prepare_cached(
            "INSERT INTO channel_epg_overrides
                 (provider_id, channel_key, source_id, xmltv_id, match_source, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(provider_id, channel_key) DO NOTHING",
        )
        .map_err(|e| format!("Failed to prepare auto EPG override insert: {e}"))?;

    let rows = pc_stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, String>(3)?,
            ))
        })
        .map_err(|e| format!("Failed to execute auto EPG channel scan: {e}"))?;

    for row in rows {
        let (provider_id, remote_id, epg_id, raw_name) =
            row.map_err(|e| format!("Failed to read provider channel row: {e}"))?;
        if manual_keys.contains(&(provider_id.clone(), remote_id.clone())) {
            continue;
        }
        let resolved = epg_id
            .as_deref()
            .and_then(|id| index.resolve_auto_id(id))
            .or_else(|| index.resolve_auto_name(&raw_name));
        if let Some(target) = resolved {
            ins.execute(params![
                provider_id,
                remote_id,
                target.source_id,
                target.xmltv_id,
                target.match_source,
                now_utc
            ])
            .map_err(|e| format!("Failed to insert auto EPG override: {e}"))?;
            matched += 1;
        }
    }

    Ok(matched)
}

fn load_manual_overrides_for_provider(
    conn: &Connection,
    provider_id: &str,
    enabled_sources: &HashMap<String, String>,
) -> Result<HashMap<String, (String, String, String)>, String> {
    let mut out = HashMap::new();
    let mut stmt = conn
        .prepare_cached(
            "SELECT channel_key, source_id, xmltv_id
             FROM channel_epg_overrides
             WHERE provider_id = ?1 AND match_source = 'manual'",
        )
        .map_err(|e| format!("Failed to prepare manual override lookup: {e}"))?;
    let rows = stmt
        .query_map(params![provider_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })
        .map_err(|e| format!("Failed to query manual overrides for '{provider_id}': {e}"))?;
    for row in rows {
        let (ck, sid, xid) = row.map_err(|e| format!("Failed to read manual override: {e}"))?;
        if let Some(sname) = enabled_sources.get(&sid) {
            out.insert(ck, (sid, sname.clone(), xid));
        }
    }
    Ok(out)
}

struct ResolutionCandidate {
    channel_key: String,
    epg_id: Option<String>,
    raw_name: String,
}

fn resolve_target_for_candidates(
    manual_map: &HashMap<String, (String, String, String)>,
    index: &EnabledEpgIndex,
    primary_canon_key: Option<&str>,
    candidates: &[ResolutionCandidate],
) -> Option<ResolvedEpgTarget> {
    // Tier 1: Manual override (check canonical key first when merged, then ordered feeds).
    if let Some(ck) = primary_canon_key {
        if let Some((sid, sname, xid)) = manual_map.get(ck) {
            return Some(ResolvedEpgTarget {
                source_id: sid.clone(),
                source_name: sname.clone(),
                xmltv_id: xid.clone(),
                match_source: "manual".to_string(),
            });
        }
    }
    for c in candidates {
        if let Some((sid, sname, xid)) = manual_map.get(&c.channel_key) {
            return Some(ResolvedEpgTarget {
                source_id: sid.clone(),
                source_name: sname.clone(),
                xmltv_id: xid.clone(),
                match_source: "manual".to_string(),
            });
        }
    }

    // Tier 2: Auto exact match (`epg_id` <-> `xmltv_id`) ordered by source priority.
    for c in candidates {
        if let Some(ref eid) = c.epg_id {
            if let Some(hit) = index.resolve_auto_id(eid) {
                return Some(hit);
            }
        }
    }

    // Tier 3: Auto normalized name match respecting region hints & short collision guards.
    for c in candidates {
        if let Some(hit) = index.resolve_auto_name(&c.raw_name) {
            return Some(hit);
        }
    }

    // Tier 4: Caller falls back to existing portal EPG.
    None
}

// ---------------------------------------------------------------------------
// CRUD & Search Helpers
// ---------------------------------------------------------------------------

pub fn list_epg_sources_sync(conn: &Connection) -> Result<Vec<EpgSourceDto>, String> {
    let mut stmt = conn
        .prepare_cached(
            "SELECT id, name, source_type, location, enabled, priority, tz_offset_min,
                    last_refreshed_at, last_status, last_error, channel_count, programme_count
             FROM epg_sources
             ORDER BY priority ASC, LOWER(name) ASC, id ASC",
        )
        .map_err(|e| format!("Failed to prepare list_epg_sources: {e}"))?;
    let rows = stmt
        .query_map([], map_epg_source_row)
        .map_err(|e| format!("Failed to query epg_sources: {e}"))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("Failed to map epg_sources rows: {e}"))?;
    Ok(rows)
}

pub fn get_epg_source_sync(conn: &Connection, id: &str) -> Result<Option<EpgSourceDto>, String> {
    conn.query_row(
        "SELECT id, name, source_type, location, enabled, priority, tz_offset_min,
                last_refreshed_at, last_status, last_error, channel_count, programme_count
         FROM epg_sources WHERE id = ?1",
        params![id],
        map_epg_source_row,
    )
    .optional()
    .map_err(|e| format!("Failed to get epg_source '{id}': {e}"))
}

fn map_epg_source_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<EpgSourceDto> {
    Ok(EpgSourceDto {
        id: r.get(0)?,
        name: r.get(1)?,
        source_type: r.get(2)?,
        location: r.get(3)?,
        enabled: r.get::<_, i64>(4)? != 0,
        priority: r.get(5)?,
        tz_offset_min: r.get(6)?,
        last_refreshed_at: r.get(7)?,
        last_status: r.get(8)?,
        last_error: r.get(9)?,
        channel_count: r.get(10)?,
        programme_count: r.get(11)?,
    })
}

pub fn add_epg_source_sync(
    conn: &Connection,
    name: &str,
    source_type: &str,
    location: &str,
    priority: i64,
    tz_offset_min: i32,
) -> Result<EpgSourceDto, String> {
    let trimmed_name = name.trim();
    if trimmed_name.is_empty() {
        return Err("EPG source name cannot be empty.".to_string());
    }
    let validated_loc = validate_epg_source(source_type, location)?;
    let id = Uuid::new_v4().to_string();
    conn.execute(
        "INSERT INTO epg_sources
             (id, name, source_type, location, enabled, priority, tz_offset_min, last_status)
         VALUES (?1, ?2, ?3, ?4, 1, ?5, ?6, 'idle')",
        params![id, trimmed_name, source_type, validated_loc, priority, tz_offset_min],
    )
    .map_err(|e| format!("Failed to add EPG source: {e}"))?;
    get_epg_source_sync(conn, &id)?.ok_or_else(|| "Inserted EPG source not found".to_string())
}

#[allow(clippy::too_many_arguments)]
pub fn update_epg_source_sync(
    conn: &mut Connection,
    id: &str,
    name: Option<String>,
    location: Option<String>,
    enabled: Option<bool>,
    priority: Option<i64>,
    tz_offset_min: Option<i32>,
) -> Result<EpgSourceDto, String> {
    let existing =
        get_epg_source_sync(conn, id)?.ok_or_else(|| format!("EPG source '{id}' not found."))?;
    let next_name = name
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or(existing.name);
    let next_loc = match location {
        Some(raw) => validate_epg_source(&existing.source_type, &raw)?,
        None => existing.location,
    };
    let next_enabled = enabled.unwrap_or(existing.enabled);
    let next_priority = priority.unwrap_or(existing.priority);
    let next_tz = tz_offset_min.unwrap_or(existing.tz_offset_min);

    let tx = conn
        .transaction()
        .map_err(|e| format!("Failed to start update_epg_source tx: {e}"))?;
    tx.execute(
        "UPDATE epg_sources
         SET name = ?2, location = ?3, enabled = ?4, priority = ?5, tz_offset_min = ?6
         WHERE id = ?1",
        params![
            id,
            next_name,
            next_loc,
            if next_enabled { 1i64 } else { 0i64 },
            next_priority,
            next_tz
        ],
    )
    .map_err(|e| format!("Failed to update EPG source '{id}': {e}"))?;
    if enabled.is_some() || priority.is_some() {
        let _ = recompute_auto_matches_tx(&tx, Utc::now().timestamp())?;
    }
    tx.commit()
        .map_err(|e| format!("Failed to commit update_epg_source tx: {e}"))?;
    get_epg_source_sync(conn, id)?.ok_or_else(|| format!("EPG source '{id}' not found."))
}

pub fn delete_epg_source_sync(conn: &mut Connection, id: &str) -> Result<bool, String> {
    let tx = conn
        .transaction()
        .map_err(|e| format!("Failed to start delete_epg_source tx: {e}"))?;
    let deleted = tx
        .execute("DELETE FROM epg_sources WHERE id = ?1", params![id])
        .map_err(|e| format!("Failed to delete EPG source '{id}': {e}"))?;
    if deleted > 0 {
        let _ = recompute_auto_matches_tx(&tx, Utc::now().timestamp())?;
    }
    tx.commit()
        .map_err(|e| format!("Failed to commit delete_epg_source tx: {e}"))?;
    Ok(deleted > 0)
}

pub fn search_epg_channels_sync(
    conn: &Connection,
    query: &str,
    source_id_opt: Option<&str>,
    limit: usize,
) -> Result<Vec<EpgChannelSearchHit>, String> {
    let capped_limit = limit.clamp(1, 200) as i64;
    let (norm_q, _) = normalize_epg_name(query);
    let raw_lower = query.trim().to_lowercase();
    let like_norm = format!("%{norm_q}%");
    let like_id = format!("%{raw_lower}%");

    let sql = match source_id_opt.filter(|s| !s.trim().is_empty()) {
        Some(_) if !norm_q.is_empty() || !raw_lower.is_empty() => {
            "SELECT c.source_id, s.name, c.xmltv_id, c.display_name, c.norm_name, c.region_tag, c.icon_url
             FROM epg_channels c
             INNER JOIN epg_sources s ON s.id = c.source_id
             WHERE c.source_id = ?1
               AND (instr(c.norm_name, ?2) > 0 OR LOWER(c.xmltv_id) LIKE ?3 OR c.norm_name LIKE ?4)
             ORDER BY s.priority ASC, LOWER(c.display_name) ASC
             LIMIT ?5"
        }
        Some(_) => {
            "SELECT c.source_id, s.name, c.xmltv_id, c.display_name, c.norm_name, c.region_tag, c.icon_url
             FROM epg_channels c
             INNER JOIN epg_sources s ON s.id = c.source_id
             WHERE c.source_id = ?1
             ORDER BY s.priority ASC, LOWER(c.display_name) ASC
             LIMIT ?2"
        }
        None if !norm_q.is_empty() || !raw_lower.is_empty() => {
            "SELECT c.source_id, s.name, c.xmltv_id, c.display_name, c.norm_name, c.region_tag, c.icon_url
             FROM epg_channels c
             INNER JOIN epg_sources s ON s.id = c.source_id
             WHERE (instr(c.norm_name, ?1) > 0 OR LOWER(c.xmltv_id) LIKE ?2 OR c.norm_name LIKE ?3)
             ORDER BY s.priority ASC, LOWER(c.display_name) ASC
             LIMIT ?4"
        }
        None => {
            "SELECT c.source_id, s.name, c.xmltv_id, c.display_name, c.norm_name, c.region_tag, c.icon_url
             FROM epg_channels c
             INNER JOIN epg_sources s ON s.id = c.source_id
             ORDER BY s.priority ASC, LOWER(c.display_name) ASC
             LIMIT ?1"
        }
    };

    let mut stmt = conn
        .prepare_cached(sql)
        .map_err(|e| format!("Failed to prepare search_epg_channels: {e}"))?;

    let map_row = |r: &rusqlite::Row<'_>| {
        Ok(EpgChannelSearchHit {
            source_id: r.get(0)?,
            source_name: r.get(1)?,
            xmltv_id: r.get(2)?,
            display_name: r.get(3)?,
            norm_name: r.get(4)?,
            region_tag: r.get(5)?,
            icon_url: r.get(6)?,
        })
    };

    let out = match (
        source_id_opt.filter(|s| !s.trim().is_empty()),
        !norm_q.is_empty() || !raw_lower.is_empty(),
    ) {
        (Some(sid), true) => stmt
            .query_map(params![sid, norm_q, like_id, like_norm, capped_limit], map_row)
            .map_err(|e| format!("Failed to search EPG channels: {e}"))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("Failed to read EPG channel search row: {e}"))?,
        (Some(sid), false) => stmt
            .query_map(params![sid, capped_limit], map_row)
            .map_err(|e| format!("Failed to list EPG channels: {e}"))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("Failed to read EPG channel row: {e}"))?,
        (None, true) => stmt
            .query_map(params![norm_q, like_id, like_norm, capped_limit], map_row)
            .map_err(|e| format!("Failed to search EPG channels: {e}"))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("Failed to read EPG channel search row: {e}"))?,
        (None, false) => stmt
            .query_map(params![capped_limit], map_row)
            .map_err(|e| format!("Failed to list EPG channels: {e}"))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("Failed to read EPG channel row: {e}"))?,
    };
    Ok(out)
}

pub fn set_channel_epg_override_sync(
    conn: &Connection,
    provider_id: &str,
    channel_key: &str,
    source_id: &str,
    xmltv_id: &str,
) -> Result<(), String> {
    let exists: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM epg_channels WHERE source_id = ?1 AND xmltv_id = ?2",
            params![source_id, xmltv_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| format!("Failed to validate epg_channel: {e}"))?;
    if exists.is_none() {
        return Err(format!(
            "EPG channel '{xmltv_id}' does not exist in source '{source_id}'."
        ));
    }
    let now_utc = Utc::now().timestamp();
    conn.execute(
        "INSERT INTO channel_epg_overrides
             (provider_id, channel_key, source_id, xmltv_id, match_source, updated_at)
         VALUES (?1, ?2, ?3, ?4, 'manual', ?5)
         ON CONFLICT(provider_id, channel_key) DO UPDATE SET
             source_id = excluded.source_id,
             xmltv_id = excluded.xmltv_id,
             match_source = 'manual',
             updated_at = excluded.updated_at",
        params![provider_id, channel_key, source_id, xmltv_id, now_utc],
    )
    .map_err(|e| format!("Failed to set manual EPG override: {e}"))?;
    Ok(())
}

pub fn clear_channel_epg_override_sync(
    conn: &mut Connection,
    provider_id: &str,
    channel_key: &str,
) -> Result<bool, String> {
    let tx = conn
        .transaction()
        .map_err(|e| format!("Failed to start clear_channel_epg_override tx: {e}"))?;
    let deleted = tx
        .execute(
            "DELETE FROM channel_epg_overrides WHERE provider_id = ?1 AND channel_key = ?2",
            params![provider_id, channel_key],
        )
        .map_err(|e| format!("Failed to clear EPG override: {e}"))?;
    if deleted > 0 {
        let _ = recompute_auto_matches_tx(&tx, Utc::now().timestamp())?;
    }
    tx.commit()
        .map_err(|e| format!("Failed to commit clear_channel_epg_override tx: {e}"))?;
    Ok(deleted > 0)
}

// ---------------------------------------------------------------------------
// 4-Tier Public Resolver (for Now Playing & Tests)
// ---------------------------------------------------------------------------

/// Resolves a single channel's Custom EPG target for `provider_id` using the 4-tier priority:
/// 1. Manual override (`match_source = 'manual'`)
/// 2. Auto exact ID match (`epg_id` <-> enabled `epg_channels.xmltv_id`, by source priority)
/// 3. Auto normalized name match (region-safe & collision-guarded, by source priority)
/// 4. Returns `None` so caller falls back to built-in portal EPG.
pub fn resolve_channel_epg_target_sync(
    conn: &Connection,
    provider_id: &str,
    remote_id: &str,
    channel_merging_enabled: bool,
) -> Result<Option<ResolvedEpgTarget>, String> {
    let Some(index) = EnabledEpgIndex::load(conn)? else {
        return Ok(None);
    };
    let manual_map = load_manual_overrides_for_provider(conn, provider_id, &index.source_names)?;
    resolve_single_with_index(conn, provider_id, remote_id, channel_merging_enabled, &index, &manual_map)
}

fn resolve_single_with_index(
    conn: &Connection,
    provider_id: &str,
    remote_id: &str,
    channel_merging_enabled: bool,
    index: &EnabledEpgIndex,
    manual_map: &HashMap<String, (String, String, String)>,
) -> Result<Option<ResolvedEpgTarget>, String> {
    let primary: Option<(String, Option<String>, String)> = conn
        .query_row(
            "SELECT canonical_channel_id, epg_id, raw_name
             FROM provider_channels
             WHERE provider_id = ?1 AND remote_id = ?2 AND is_active = 1",
            params![provider_id, remote_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .map_err(|e| format!("Failed to look up channel for EPG resolution: {e}"))?;

    let Some((canon_id, epg_id, raw_name)) = primary else {
        // Still allow manual override lookup by raw remote_id if channel isn't in catalog yet.
        let cands = vec![ResolutionCandidate {
            channel_key: remote_id.to_string(),
            epg_id: None,
            raw_name: String::new(),
        }];
        return Ok(resolve_target_for_candidates(manual_map, index, None, &cands));
    };

    if !channel_merging_enabled {
        let cands = vec![ResolutionCandidate {
            channel_key: remote_id.to_string(),
            epg_id,
            raw_name,
        }];
        return Ok(resolve_target_for_candidates(manual_map, index, None, &cands));
    }

    let mut stmt = conn
        .prepare_cached(
            "SELECT remote_id, epg_id, raw_name
             FROM provider_channels
             WHERE provider_id = ?1 AND canonical_channel_id = ?2 AND is_active = 1
             ORDER BY CASE WHEN remote_id = ?3 THEN 0 ELSE 1 END, remote_id ASC",
        )
        .map_err(|e| format!("Failed to prepare merged EPG candidates query: {e}"))?;
    let cands: Vec<ResolutionCandidate> = stmt
        .query_map(params![provider_id, canon_id, remote_id], |r| {
            Ok(ResolutionCandidate {
                channel_key: r.get(0)?,
                epg_id: r.get(1)?,
                raw_name: r.get(2)?,
            })
        })
        .map_err(|e| format!("Failed to query merged EPG candidates: {e}"))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("Failed to read merged EPG candidate row: {e}"))?;

    Ok(resolve_target_for_candidates(
        manual_map,
        index,
        Some(&canon_id),
        &cands,
    ))
}

/// Batch-fetches upcoming/current `RawEpgEvent`s from Custom EPG for up to N channels.
/// Returns only channels that resolved to an enabled Custom EPG source **and** had at least
/// one programme overlapping `[now_utc - 6h, now_utc + 24h]` (so empty custom feeds fall back
/// cleanly to Tier 4 portal EPG).
pub fn fetch_batch_custom_epg_events_sync(
    conn: &Connection,
    provider_id: &str,
    remote_ids: &[String],
    channel_merging_enabled: bool,
    now_utc: i64,
) -> Result<HashMap<String, Vec<RawEpgEvent>>, String> {
    let mut out = HashMap::new();
    if remote_ids.is_empty() {
        return Ok(out);
    }
    let Some(index) = EnabledEpgIndex::load(conn)? else {
        return Ok(out);
    };
    let manual_map = load_manual_overrides_for_provider(conn, provider_id, &index.source_names)?;
    let window_start = now_utc - 6 * 3600;
    let window_end = now_utc + 24 * 3600;

    let mut prog_stmt = conn
        .prepare_cached(
            "SELECT id, title, description, start_utc, stop_utc
             FROM epg_programs
             WHERE source_id = ?1 AND xmltv_id = ?2
               AND stop_utc > ?3 AND start_utc < ?4
             ORDER BY start_utc ASC
             LIMIT 20",
        )
        .map_err(|e| format!("Failed to prepare custom now-playing query: {e}"))?;

    for remote_id in remote_ids {
        let Some(target) = resolve_single_with_index(
            conn,
            provider_id,
            remote_id,
            channel_merging_enabled,
            &index,
            &manual_map,
        )? else {
            continue;
        };
        let events: Vec<RawEpgEvent> = prog_stmt
            .query_map(
                params![target.source_id, target.xmltv_id, window_start, window_end],
                |r| {
                    let pid: i64 = r.get(0)?;
                    Ok(RawEpgEvent {
                        id: format!("cepg:{}:{}", target.source_id, pid),
                        channel_id: remote_id.clone(),
                        title: r.get(1)?,
                        description: r.get(2)?,
                        start_ts: r.get(3)?,
                        end_ts: r.get(4)?,
                    })
                },
            )
            .map_err(|e| format!("Failed to query custom now-playing events: {e}"))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("Failed to read custom now-playing event: {e}"))?;
        if !events.is_empty() {
            out.insert(remote_id.clone(), events);
        }
    }

    Ok(out)
}

// ---------------------------------------------------------------------------
// Windowed TV Guide Grid & Detail Queries
// ---------------------------------------------------------------------------

struct GridChannelEntry {
    channel_meta: EpgGridChannelMeta,
    canon_key: Option<String>,
    group_name: String,
    candidates: Vec<ResolutionCandidate>,
}

pub fn get_epg_grid_sync(
    conn: &Connection,
    provider_id: &str,
    params: &EpgGridParams,
) -> Result<EpgGridResponse, String> {
    if params.window_end_utc <= params.window_start_utc {
        return Err("window_end_utc must be greater than window_start_utc.".to_string());
    }

    let limit = params.limit.clamp(1, 200);
    let offset = params.offset;
    let scope = match params.scope_type.trim().to_ascii_lowercase().as_str() {
        "unified" => {
            let cid = params
                .scope_value
                .as_deref()
                .ok_or_else(|| "scope_value is required for unified scope.".to_string())?
                .trim()
                .parse::<i64>()
                .map_err(|_| "scope_value must be a numeric canonical category id.".to_string())?;
            LiveCategoryFilter::Unified(cid)
        }
        "provider" => {
            let g = params
                .scope_value
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "scope_value is required for provider scope.".to_string())?;
            LiveCategoryFilter::ProviderGroup(g.to_string())
        }
        _ => LiveCategoryFilter::All,
    };

    let cat_id_label = match &scope {
        LiveCategoryFilter::All => "*".to_string(),
        LiveCategoryFilter::Unified(id) => id.to_string(),
        LiveCategoryFilter::ProviderGroup(g) => g.clone(),
    };

    let search_norm = params
        .search
        .as_deref()
        .map(normalize_search_text)
        .unwrap_or_default();
    let search_tokens: Vec<&str> = search_norm.split_whitespace().collect();
    let category_hint = params
        .category_hint
        .as_deref()
        .map(normalize_search_text)
        .filter(|s| !s.is_empty());

    let epg_index = EnabledEpgIndex::load(conn)?;
    let manual_map = if let Some(ref idx) = epg_index {
        load_manual_overrides_for_provider(conn, provider_id, &idx.source_names)?
    } else {
        HashMap::new()
    };

    // Fast SQL-paginated path when there is no search or category_hint filter.
    if search_tokens.is_empty() && category_hint.is_none() && matches!(scope, LiveCategoryFilter::All) {
        let total_channels = count_grid_channels_all(conn, provider_id, params.channel_merging_enabled)?;
        let entries = load_grid_channels_all_paged(
            conn,
            provider_id,
            params.channel_merging_enabled,
            &cat_id_label,
            limit,
            offset,
        )?;
        let rows = attach_grid_programs(
            conn,
            entries,
            epg_index.as_ref(),
            &manual_map,
            params.window_start_utc,
            params.window_end_utc,
        )?;
        return Ok(EpgGridResponse {
            total_channels,
            rows,
        });
    }

    // Filtered path (scope, search, and/or category_hint).
    let mut entries = load_grid_channels_for_scope(
        conn,
        provider_id,
        &scope,
        params.channel_merging_enabled,
        &cat_id_label,
    )?;

    if !search_tokens.is_empty() {
        entries.retain(|entry| {
            let hay_name = normalize_search_text(&entry.channel_meta.name);
            let hay_grp = normalize_search_text(&entry.group_name);
            let hay_num = entry.channel_meta.number.to_lowercase();
            let hay_feeds = entry
                .candidates
                .iter()
                .map(|c| normalize_search_text(&c.raw_name))
                .collect::<Vec<_>>()
                .join(" ");
            search_tokens.iter().all(|tok| {
                hay_name.contains(tok)
                    || hay_grp.contains(tok)
                    || hay_num.contains(tok)
                    || hay_feeds.contains(tok)
            })
        });
    }

    // Resolve EPG targets once when `category_hint` needs programme-category matching.
    if let Some(ref hint) = category_hint {
        let mut matched_entries = Vec::new();
        let mut hint_stmt = conn
            .prepare_cached(
                "SELECT 1 FROM epg_programs
                 WHERE source_id = ?1 AND xmltv_id = ?2
                   AND stop_utc > ?3 AND start_utc < ?4
                   AND LOWER(category) LIKE ?5
                 LIMIT 1",
            )
            .map_err(|e| format!("Failed to prepare category_hint query: {e}"))?;
        let like_hint = format!("%{hint}%");

        for entry in entries {
            let grp_norm = normalize_search_text(&entry.group_name);
            if grp_norm.contains(hint.as_str()) {
                matched_entries.push(entry);
                continue;
            }
            if let Some(ref idx) = epg_index {
                if let Some(target) = resolve_target_for_candidates(
                    &manual_map,
                    idx,
                    entry.canon_key.as_deref(),
                    &entry.candidates,
                ) {
                    let has_match: Option<i64> = hint_stmt
                        .query_row(
                            params![
                                target.source_id,
                                target.xmltv_id,
                                params.window_start_utc,
                                params.window_end_utc,
                                like_hint
                            ],
                            |r| r.get(0),
                        )
                        .optional()
                        .map_err(|e| format!("Failed to evaluate category_hint: {e}"))?;
                    if has_match.is_some() {
                        matched_entries.push(entry);
                    }
                }
            }
        }
        entries = matched_entries;
    }

    let total_channels = entries.len();
    let page_entries: Vec<GridChannelEntry> = entries.into_iter().skip(offset).take(limit).collect();
    let rows = attach_grid_programs(
        conn,
        page_entries,
        epg_index.as_ref(),
        &manual_map,
        params.window_start_utc,
        params.window_end_utc,
    )?;

    Ok(EpgGridResponse {
        total_channels,
        rows,
    })
}

fn count_grid_channels_all(
    conn: &Connection,
    provider_id: &str,
    merge: bool,
) -> Result<usize, String> {
    let cnt: i64 = if merge {
        conn.query_row(
            "SELECT COUNT(*) FROM canonical_channels cc
             WHERE cc.provider_id = ?1
               AND EXISTS (
                   SELECT 1 FROM provider_channels pc
                   WHERE pc.provider_id = ?1 AND pc.is_active = 1 AND pc.canonical_channel_id = cc.id
               )",
            params![provider_id],
            |r| r.get(0),
        )
    } else {
        conn.query_row(
            "SELECT COUNT(*) FROM provider_channels WHERE provider_id = ?1 AND is_active = 1",
            params![provider_id],
            |r| r.get(0),
        )
    }
    .map_err(|e| format!("Failed to count EPG grid channels: {e}"))?;
    Ok(cnt.max(0) as usize)
}

fn load_grid_channels_all_paged(
    conn: &Connection,
    provider_id: &str,
    merge: bool,
    cat_id_label: &str,
    limit: usize,
    offset: usize,
) -> Result<Vec<GridChannelEntry>, String> {
    if !merge {
        let mut stmt = conn
            .prepare_cached(
                "SELECT remote_id, canonical_channel_id, display_number, raw_name, logo_url,
                        cmd, has_catchup, archive_duration_hours, epg_id, group_name
                 FROM provider_channels
                 WHERE provider_id = ?1 AND is_active = 1
                 ORDER BY LOWER(raw_name) ASC, id ASC
                 LIMIT ?2 OFFSET ?3",
            )
            .map_err(|e| format!("Failed to prepare paged unmerged grid query: {e}"))?;
        let entries = stmt
            .query_map(params![provider_id, limit as i64, offset as i64], |r| {
                let remote_id: String = r.get(0)?;
                let canon_id: String = r.get(1)?;
                let display_number: String = r.get(2)?;
                let raw_name: String = r.get(3)?;
                let logo_url: Option<String> = r.get(4)?;
                let cmd: String = r.get(5)?;
                let has_catchup: i64 = r.get(6)?;
                let archive_duration_hours: Option<i64> = r.get(7)?;
                let epg_id: Option<String> = r.get(8)?;
                let group_name: String = r.get(9)?;
                let number = if display_number.trim().is_empty() {
                    remote_id.clone()
                } else {
                    display_number
                };
                Ok(GridChannelEntry {
                    channel_meta: EpgGridChannelMeta {
                        id: remote_id.clone(),
                        canonical_id: Some(canon_id),
                        number,
                        name: raw_name.clone(),
                        logo: logo_url,
                        category_id: cat_id_label.to_string(),
                        cmd,
                        has_archive: has_catchup != 0,
                        archive_duration_hours,
                        epg_id: epg_id.clone(),
                        feed_count: 1,
                    },
                    canon_key: None,
                    group_name,
                    candidates: vec![ResolutionCandidate {
                        channel_key: remote_id,
                        epg_id,
                        raw_name,
                    }],
                })
            })
            .map_err(|e| format!("Failed to execute paged unmerged grid query: {e}"))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("Failed to read paged unmerged grid row: {e}"))?;
        return Ok(entries);
    }

    let mut stmt = conn
        .prepare_cached(
            "SELECT cc.id, cc.display_name, cc.logo_url
             FROM canonical_channels cc
             WHERE cc.provider_id = ?1
               AND EXISTS (
                   SELECT 1 FROM provider_channels pc
                   WHERE pc.provider_id = ?1 AND pc.is_active = 1 AND pc.canonical_channel_id = cc.id
               )
             ORDER BY LOWER(cc.display_name) ASC, cc.id ASC
             LIMIT ?2 OFFSET ?3",
        )
        .map_err(|e| format!("Failed to prepare paged canonical grid query: {e}"))?;
    let canon_rows: Vec<(String, String, Option<String>)> = stmt
        .query_map(params![provider_id, limit as i64, offset as i64], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .map_err(|e| format!("Failed to execute paged canonical grid query: {e}"))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("Failed to read paged canonical grid row: {e}"))?;

    load_canonical_entries_batch(conn, provider_id, canon_rows, cat_id_label)
}

fn load_grid_channels_for_scope(
    conn: &Connection,
    provider_id: &str,
    scope: &LiveCategoryFilter,
    merge: bool,
    cat_id_label: &str,
) -> Result<Vec<GridChannelEntry>, String> {
    if !merge {
        let mut out = Vec::new();
        let sql = match scope {
            LiveCategoryFilter::All => {
                "SELECT pc.remote_id, pc.canonical_channel_id, pc.display_number, pc.raw_name,
                        pc.logo_url, pc.cmd, pc.has_catchup, pc.archive_duration_hours,
                        pc.epg_id, pc.group_name
                 FROM provider_channels pc
                 WHERE pc.provider_id = ?1 AND pc.is_active = 1
                 ORDER BY LOWER(pc.raw_name) ASC, pc.id ASC"
            }
            LiveCategoryFilter::ProviderGroup(_) => {
                "SELECT pc.remote_id, pc.canonical_channel_id, pc.display_number, pc.raw_name,
                        pc.logo_url, pc.cmd, pc.has_catchup, pc.archive_duration_hours,
                        pc.epg_id, pc.group_name
                 FROM provider_channels pc
                 WHERE pc.provider_id = ?1 AND pc.is_active = 1
                   AND LOWER(TRIM(pc.group_name)) = LOWER(?2)
                 ORDER BY LOWER(pc.raw_name) ASC, pc.id ASC"
            }
            LiveCategoryFilter::Unified(_) => {
                "SELECT DISTINCT pc.remote_id, pc.canonical_channel_id, pc.display_number, pc.raw_name,
                        pc.logo_url, pc.cmd, pc.has_catchup, pc.archive_duration_hours,
                        pc.epg_id, pc.group_name
                 FROM provider_channels pc
                 INNER JOIN canonical_channels cc
                     ON cc.id = pc.canonical_channel_id AND cc.provider_id = ?1
                 LEFT JOIN provider_categories pcat
                     ON pcat.provider_id = pc.provider_id AND pcat.scope = 'live' AND pcat.raw_group = pc.group_name
                 WHERE pc.provider_id = ?1 AND pc.is_active = 1
                   AND (cc.override_category_id = ?2
                        OR (cc.override_category_id IS NULL AND pcat.canonical_category_id = ?2))
                 ORDER BY LOWER(pc.raw_name) ASC, pc.id ASC"
            }
        };
        let mut stmt = conn
            .prepare_cached(sql)
            .map_err(|e| format!("Failed to prepare scoped unmerged grid query: {e}"))?;
        let map_row = |r: &rusqlite::Row<'_>| {
            let remote_id: String = r.get(0)?;
            let canon_id: String = r.get(1)?;
            let display_number: String = r.get(2)?;
            let raw_name: String = r.get(3)?;
            let logo_url: Option<String> = r.get(4)?;
            let cmd: String = r.get(5)?;
            let has_catchup: i64 = r.get(6)?;
            let archive_duration_hours: Option<i64> = r.get(7)?;
            let epg_id: Option<String> = r.get(8)?;
            let group_name: String = r.get(9)?;
            let number = if display_number.trim().is_empty() {
                remote_id.clone()
            } else {
                display_number
            };
            Ok(GridChannelEntry {
                channel_meta: EpgGridChannelMeta {
                    id: remote_id.clone(),
                    canonical_id: Some(canon_id),
                    number,
                    name: raw_name.clone(),
                    logo: logo_url,
                    category_id: cat_id_label.to_string(),
                    cmd,
                    has_archive: has_catchup != 0,
                    archive_duration_hours,
                    epg_id: epg_id.clone(),
                    feed_count: 1,
                },
                canon_key: None,
                group_name,
                candidates: vec![ResolutionCandidate {
                    channel_key: remote_id,
                    epg_id,
                    raw_name,
                }],
            })
        };
        let rows = match scope {
            LiveCategoryFilter::All => stmt.query_map(params![provider_id], map_row),
            LiveCategoryFilter::ProviderGroup(g) => {
                stmt.query_map(params![provider_id, g.trim()], map_row)
            }
            LiveCategoryFilter::Unified(cid) => stmt.query_map(params![provider_id, cid], map_row),
        }
        .map_err(|e| format!("Failed to execute scoped unmerged grid query: {e}"))?;
        for row in rows {
            out.push(row.map_err(|e| format!("Failed to read scoped unmerged grid row: {e}"))?);
        }
        return Ok(out);
    }

    let canon_rows: Vec<(String, String, Option<String>)> = match scope {
        LiveCategoryFilter::All => {
            let mut stmt = conn
                .prepare_cached(
                    "SELECT cc.id, cc.display_name, cc.logo_url
                     FROM canonical_channels cc
                     WHERE cc.provider_id = ?1
                       AND EXISTS (
                           SELECT 1 FROM provider_channels pc
                           WHERE pc.provider_id = ?1 AND pc.is_active = 1 AND pc.canonical_channel_id = cc.id
                       )
                     ORDER BY LOWER(cc.display_name) ASC, cc.id ASC",
                )
                .map_err(|e| format!("Failed to prepare scoped canonical grid query: {e}"))?;
            let rows = stmt
                .query_map(params![provider_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .map_err(|e| format!("Failed to execute scoped canonical grid query: {e}"))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| format!("Failed to read scoped canonical grid row: {e}"))?;
            rows
        }
        LiveCategoryFilter::ProviderGroup(g) => {
            let mut stmt = conn
                .prepare_cached(
                    "SELECT DISTINCT cc.id, cc.display_name, cc.logo_url
                     FROM provider_channels pc
                     INNER JOIN canonical_channels cc
                         ON cc.id = pc.canonical_channel_id AND cc.provider_id = ?1
                     WHERE pc.provider_id = ?1 AND pc.is_active = 1
                       AND LOWER(TRIM(pc.group_name)) = LOWER(?2)
                     ORDER BY LOWER(cc.display_name) ASC, cc.id ASC",
                )
                .map_err(|e| format!("Failed to prepare provider-group canonical grid query: {e}"))?;
            let rows = stmt
                .query_map(params![provider_id, g.trim()], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                })
                .map_err(|e| format!("Failed to execute provider-group canonical grid query: {e}"))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| format!("Failed to read provider-group canonical grid row: {e}"))?;
            rows
        }
        LiveCategoryFilter::Unified(cid) => {
            let mut stmt = conn
                .prepare_cached(
                    "WITH members AS (
                        SELECT cc.id AS cid, cc.display_name AS dname, cc.logo_url AS logo
                        FROM canonical_channels cc
                        WHERE cc.provider_id = ?2 AND cc.override_category_id = ?1
                          AND EXISTS (
                              SELECT 1 FROM provider_channels pc_a
                              WHERE pc_a.provider_id = ?2 AND pc_a.is_active = 1 AND pc_a.canonical_channel_id = cc.id
                          )
                        UNION
                        SELECT cc.id AS cid, cc.display_name AS dname, cc.logo_url AS logo
                        FROM provider_categories pcat
                        INNER JOIN provider_channels pc
                            ON pc.provider_id = pcat.provider_id AND pc.is_active = 1 AND pc.group_name = pcat.raw_group
                        INNER JOIN canonical_channels cc
                            ON cc.id = pc.canonical_channel_id AND cc.provider_id = ?2 AND cc.override_category_id IS NULL
                        WHERE pcat.provider_id = ?2 AND pcat.scope = 'live' AND pcat.canonical_category_id = ?1
                     )
                     SELECT cid, dname, logo FROM members
                     ORDER BY LOWER(dname) ASC, cid ASC",
                )
                .map_err(|e| format!("Failed to prepare unified canonical grid query: {e}"))?;
            let rows = stmt
                .query_map(params![cid, provider_id], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                })
                .map_err(|e| format!("Failed to execute unified canonical grid query: {e}"))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| format!("Failed to read unified canonical grid row: {e}"))?;
            rows
        }
    };

    load_canonical_entries_batch(conn, provider_id, canon_rows, cat_id_label)
}

fn load_canonical_entries_batch(
    conn: &Connection,
    provider_id: &str,
    canon_rows: Vec<(String, String, Option<String>)>,
    cat_id_label: &str,
) -> Result<Vec<GridChannelEntry>, String> {
    if canon_rows.is_empty() {
        return Ok(Vec::new());
    }
    let mut feed_stmt = conn
        .prepare_cached(
            "SELECT remote_id, display_number, raw_name, logo_url, cmd,
                    has_catchup, archive_duration_hours, epg_id, group_name
             FROM provider_channels
             WHERE provider_id = ?1 AND canonical_channel_id = ?2 AND is_active = 1
             ORDER BY is_backup_tag ASC, COALESCE(advertised_res, 0) DESC, remote_id ASC",
        )
        .map_err(|e| format!("Failed to prepare canonical feeds lookup for grid: {e}"))?;

    let mut out = Vec::with_capacity(canon_rows.len());
    for (canon_id, display_name, canon_logo) in canon_rows {
        let feeds: Vec<(
            String,
            String,
            String,
            Option<String>,
            String,
            i64,
            Option<i64>,
            Option<String>,
            String,
        )> = feed_stmt
            .query_map(params![provider_id, canon_id], |r| {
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
                ))
            })
            .map_err(|e| format!("Failed to execute canonical feeds lookup for grid: {e}"))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("Failed to read canonical feed row for grid: {e}"))?;

        let Some(first) = feeds.first() else {
            continue;
        };
        let first_id = first.0.clone();
        let first_number = first.1.clone();
        let first_cmd = first.4.clone();
        let group_name = first.8.clone();
        let has_archive = feeds.iter().any(|f| f.5 != 0);
        let archive_duration_hours = feeds.iter().filter_map(|f| f.6).max();
        let preferred_logo = feeds
            .iter()
            .find_map(|f| f.3.as_deref().map(str::trim).filter(|s| !s.is_empty()))
            .or_else(|| canon_logo.as_deref().map(str::trim).filter(|s| !s.is_empty()))
            .map(ToOwned::to_owned);
        let preferred_epg_id = feeds
            .iter()
            .find_map(|f| f.7.as_deref().map(str::trim).filter(|s| !s.is_empty()))
            .map(ToOwned::to_owned);
        let number = if first_number.trim().is_empty() {
            first_id.clone()
        } else {
            first_number
        };
        let feed_count = feeds.len();
        let candidates = feeds
            .into_iter()
            .map(|f| ResolutionCandidate {
                channel_key: f.0,
                epg_id: f.7,
                raw_name: f.2,
            })
            .collect();

        out.push(GridChannelEntry {
            channel_meta: EpgGridChannelMeta {
                id: first_id,
                canonical_id: Some(canon_id.clone()),
                number,
                name: display_name,
                logo: preferred_logo,
                category_id: cat_id_label.to_string(),
                cmd: first_cmd,
                has_archive,
                archive_duration_hours,
                epg_id: preferred_epg_id,
                feed_count,
            },
            canon_key: Some(canon_id),
            group_name,
            candidates,
        });
    }
    Ok(out)
}

fn attach_grid_programs(
    conn: &Connection,
    entries: Vec<GridChannelEntry>,
    epg_index: Option<&EnabledEpgIndex>,
    manual_map: &HashMap<String, (String, String, String)>,
    window_start_utc: i64,
    window_end_utc: i64,
) -> Result<Vec<EpgGridRow>, String> {
    let mut prog_stmt = if epg_index.is_some() {
        Some(
            conn.prepare_cached(
                "SELECT id, start_utc, stop_utc, title, category,
                        CASE WHEN description != '' OR subtitle != '' THEN 1 ELSE 0 END
                 FROM epg_programs
                 WHERE source_id = ?1 AND xmltv_id = ?2
                   AND stop_utc > ?3 AND start_utc < ?4
                 ORDER BY start_utc ASC",
            )
            .map_err(|e| format!("Failed to prepare grid programme overlap query: {e}"))?,
        )
    } else {
        None
    };

    let mut rows = Vec::with_capacity(entries.len());
    for entry in entries {
        let mut epg_source_id = None;
        let mut epg_source_label = None;
        let mut programs = Vec::new();
        if let (Some(idx), Some(ref mut stmt)) = (epg_index, prog_stmt.as_mut()) {
            if let Some(target) = resolve_target_for_candidates(
                manual_map,
                idx,
                entry.canon_key.as_deref(),
                &entry.candidates,
            ) {
                epg_source_id = Some(target.source_id.clone());
                epg_source_label = Some(target.source_name);
                programs = stmt
                    .query_map(
                        params![
                            target.source_id,
                            target.xmltv_id,
                            window_start_utc,
                            window_end_utc
                        ],
                        |r| {
                            Ok(EpgGridProgram {
                                id: r.get(0)?,
                                start_utc: r.get(1)?,
                                stop_utc: r.get(2)?,
                                title: r.get(3)?,
                                category: r.get(4)?,
                                has_description: r.get::<_, i64>(5)? != 0,
                            })
                        },
                    )
                    .map_err(|e| format!("Failed to execute grid programme overlap query: {e}"))?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|e| format!("Failed to read grid programme row: {e}"))?;
            }
        }
        rows.push(EpgGridRow {
            channel_meta: entry.channel_meta,
            epg_source_id,
            epg_source_label,
            programs,
        });
    }
    Ok(rows)
}

pub fn get_epg_program_detail_sync(
    conn: &Connection,
    source_id: &str,
    program_id: i64,
) -> Result<Option<EpgProgramDetail>, String> {
    conn.query_row(
        "SELECT id, source_id, xmltv_id, title, subtitle, description, category, icon_url, start_utc, stop_utc
         FROM epg_programs
         WHERE source_id = ?1 AND id = ?2",
        params![source_id, program_id],
        |r| {
            Ok(EpgProgramDetail {
                id: r.get(0)?,
                source_id: r.get(1)?,
                xmltv_id: r.get(2)?,
                title: r.get(3)?,
                subtitle: r.get(4)?,
                description: r.get(5)?,
                category: r.get(6)?,
                icon_url: r.get(7)?,
                start_utc: r.get(8)?,
                stop_utc: r.get(9)?,
            })
        },
    )
    .optional()
    .map_err(|e| format!("Failed to load EPG program detail: {e}"))
}

// ---------------------------------------------------------------------------
// Unit Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog_db::{
        upsert_live_channels_with_options_sync, upsert_provider_sync, CatalogDb,
    };
    use crate::models::ChannelItem;
    use flate2::write::GzEncoder;
    use flate2::Compression;

    fn make_channel(id: &str, name: &str, group: &str, epg_id: Option<&str>) -> (ChannelItem, String) {
        (
            ChannelItem {
                id: id.to_string(),
                number: id.to_string(),
                name: name.to_string(),
                logo: None,
                category_id: "cat1".to_string(),
                cmd: format!("http://example.invalid/{id}.ts"),
                has_archive: false,
                archive_duration_hours: None,
                canonical_id: None,
                epg_id: epg_id.map(ToOwned::to_owned),
                feed_count: 1,
                feeds: Vec::new(),
                best_resolution_label: None,
                best_is_fake_4k: false,
            },
            group.to_string(),
        )
    }

    #[test]
    fn parses_xmltv_timestamps_with_positive_negative_and_missing_offsets() {
        // Base UTC: 2026-12-26 18:00:00Z
        let expected_utc = NaiveDateTime::parse_from_str("20261226180000", "%Y%m%d%H%M%S")
            .unwrap()
            .and_utc()
            .timestamp();

        assert_eq!(
            parse_xmltv_timestamp("20261226180000 +0000", 0),
            Some(expected_utc)
        );
        assert_eq!(
            parse_xmltv_timestamp("20261226200000 +0200", 0),
            Some(expected_utc)
        );
        assert_eq!(
            parse_xmltv_timestamp("20261226130000 -0500", 0),
            Some(expected_utc)
        );
        assert_eq!(
            parse_xmltv_timestamp("20261226200000+0200", 0),
            Some(expected_utc)
        );
        assert_eq!(
            parse_xmltv_timestamp("20261226180000 Z", 120),
            Some(expected_utc)
        );
        // Timezone-less with tz_offset_min = +120 (feed is UTC+2) -> subtract 2h
        assert_eq!(
            parse_xmltv_timestamp("20261226200000", 120),
            Some(expected_utc)
        );
        // Timezone-less with tz_offset_min = -300 (feed is UTC-5) -> add 5h
        assert_eq!(
            parse_xmltv_timestamp("20261226130000", -300),
            Some(expected_utc)
        );
        // Shorter valid format
        assert_eq!(
            parse_xmltv_timestamp("202612261800 +0000", 0),
            Some(expected_utc)
        );
        // Malformed inputs
        assert_eq!(parse_xmltv_timestamp("", 0), None);
        assert_eq!(parse_xmltv_timestamp("20261399180000 +0000", 0), None);
        assert_eq!(parse_xmltv_timestamp("20261226180000 +9900", 0), None);
        assert_eq!(parse_xmltv_timestamp("not-a-timestamp", 0), None);
    }

    #[test]
    fn normalizes_epg_names_keeping_short_tokens_and_region_hints() {
        assert_eq!(
            normalize_epg_name("BE| La Une FHD 50FPS"),
            ("la une".to_string(), Some("be".to_string()))
        );
        assert_eq!(
            normalize_epg_name("FR| Télé Cinéma HD HEVC"),
            ("tele cinema".to_string(), Some("fr".to_string()))
        );
        assert_eq!(
            normalize_epg_name("M6 4K"),
            ("m6".to_string(), None)
        );
        assert_eq!(
            normalize_epg_name("UK: BBC One HD"),
            ("bbc one".to_string(), Some("uk".to_string()))
        );
        assert!(is_matchable_epg_name("m6"));
        assert!(is_matchable_epg_name("la une"));
        assert!(!is_matchable_epg_name("be"));
        assert!(!is_matchable_epg_name("la"));
        assert!(!is_matchable_epg_name("tv"));
    }

    #[tokio::test]
    async fn streaming_import_handles_gzip_magic_bytes_malformed_entries_retention_and_rollback() {
        let db = CatalogDb::open_in_memory().unwrap();
        let now = NaiveDateTime::parse_from_str("20261226120000", "%Y%m%d%H%M%S")
            .unwrap()
            .and_utc()
            .timestamp();

        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<tv>
  <channel id="bbc1.uk">
    <display-name>UK: BBC One HD</display-name>
    <icon src="https://img.example/bbc1.png"/>
  </channel>
  <channel id="">
    <display-name>Malformed Channel</display-name>
  </channel>
  <programme start="20261226110000 +0000" stop="20261226130000 +0000" channel="bbc1.uk">
    <title>News &amp; Weather</title>
    <sub-title>Midday Edition</sub-title>
    <desc>Live coverage &lt;HD&gt;</desc>
    <category>News</category>
    <category>Live</category>
    <icon src="https://img.example/news.png"/>
  </programme>
  <!-- Ended > 48h ago (should be pruned) -->
  <programme start="20261223080000 +0000" stop="20261223090000 +0000" channel="bbc1.uk">
    <title>Ancient Show</title>
  </programme>
  <!-- Starts > 7d in future (should be pruned) -->
  <programme start="20270105100000 +0000" stop="20270105110000 +0000" channel="bbc1.uk">
    <title>Far Future Show</title>
  </programme>
  <!-- Malformed timestamps & inverted range (should be skipped) -->
  <programme start="bad" stop="20261226140000 +0000" channel="bbc1.uk">
    <title>Bad Start</title>
  </programme>
  <programme start="20261226150000 +0000" stop="20261226140000 +0000" channel="bbc1.uk">
    <title>Inverted</title>
  </programme>
</tv>"#;

        // Gzip bytes with NO extension hint
        let mut gz_bytes = Vec::new();
        {
            let mut enc = GzEncoder::new(&mut gz_bytes, Compression::default());
            enc.write_all(xml.as_bytes()).unwrap();
            enc.finish().unwrap();
        }

        let source_id = db
            .with_conn(|conn| {
                let src = add_epg_source_sync(conn, "Test Gzip", "file", "C:/nonexistent.xml", 10, 0)
                    .or_else(|_| {
                        conn.execute(
                            "INSERT INTO epg_sources (id, name, source_type, location, enabled, priority, tz_offset_min, last_status)
                             VALUES ('src_gz', 'Test Gzip', 'url', 'https://epg.example.invalid/guide.bin', 1, 10, 0, 'idle')",
                            [],
                        ).map_err(|e| e.to_string())?;
                        Ok::<_, String>(get_epg_source_sync(conn, "src_gz")?.unwrap())
                    })?;
                Ok(src.id)
            })
            .await
            .unwrap();

        let sid = source_id.clone();
        let stats = db
            .with_conn(move |conn| import_xmltv_from_bytes(conn, &sid, &gz_bytes, 0, now))
            .await
            .unwrap();
        assert_eq!(stats.channel_count, 1);
        assert_eq!(stats.programme_count, 1);
        assert_eq!(stats.pruned_count, 2);
        assert_eq!(stats.skipped_count, 3);

        // Verify XML entity unescaping & multi-category join
        let sid2 = source_id.clone();
        let detail = db
            .with_conn(move |conn| {
                let pid: i64 = conn
                    .query_row(
                        "SELECT id FROM epg_programs WHERE source_id = ?1 LIMIT 1",
                        params![sid2],
                        |r| r.get(0),
                    )
                    .unwrap();
                get_epg_program_detail_sync(conn, &sid2, pid)
            })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(detail.title, "News & Weather");
        assert_eq!(detail.subtitle, "Midday Edition");
        assert_eq!(detail.description, "Live coverage <HD>");
        assert_eq!(detail.category, "News, Live");

        // Now verify failed import rolls back and preserves previously stored rows!
        let sid3 = source_id.clone();
        let broken = b"<tv><channel id=\"x\"><display-name>Broken".to_vec();
        let err = db
            .with_conn(move |conn| import_xmltv_from_bytes(conn, &sid3, &broken, 0, now))
            .await;
        assert!(err.is_err());

        let sid4 = source_id.clone();
        let remaining: i64 = db
            .with_conn(move |conn| {
                record_epg_source_error(conn, &sid4, "parse failure")?;
                conn.query_row(
                    "SELECT COUNT(*) FROM epg_programs WHERE source_id = ?1",
                    params![sid4],
                    |r| r.get(0),
                )
                .map_err(|e| e.to_string())
            })
            .await
            .unwrap();
        assert_eq!(remaining, 1);
        let src_after = db
            .with_conn(move |conn| get_epg_source_sync(conn, &source_id))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(src_after.last_status, "error");
        assert_eq!(src_after.last_error.as_deref(), Some("parse failure"));
    }

    #[tokio::test]
    async fn four_tier_priority_region_isolation_and_merge_provider_scoping() {
        let db = CatalogDb::open_in_memory().unwrap();
        let now = NaiveDateTime::parse_from_str("20261226120000", "%Y%m%d%H%M%S")
            .unwrap()
            .and_utc()
            .timestamp();

        let src_a_xml = r#"<tv>
          <channel id="shared.id"><display-name>Shared Priority A</display-name></channel>
          <channel id="rtl.be"><display-name>BE| RTL TVI</display-name></channel>
          <channel id="rtl.fr"><display-name>FR| RTL TVI</display-name></channel>
          <channel id="override.target"><display-name>Manual Target</display-name></channel>
          <programme start="20261226110000 +0000" stop="20261226130000 +0000" channel="shared.id">
            <title>From Source A</title>
          </programme>
          <programme start="20261226110000 +0000" stop="20261226130000 +0000" channel="rtl.be">
            <title>BE RTL Show</title>
          </programme>
          <programme start="20261226110000 +0000" stop="20261226130000 +0000" channel="rtl.fr">
            <title>FR RTL Show</title>
          </programme>
          <programme start="20261226110000 +0000" stop="20261226130000 +0000" channel="override.target">
            <title>Manual Override Show</title>
          </programme>
        </tv>"#;

        let src_b_xml = r#"<tv>
          <channel id="shared.id"><display-name>Shared Priority B</display-name></channel>
          <programme start="20261226110000 +0000" stop="20261226130000 +0000" channel="shared.id">
            <title>From Source B</title>
          </programme>
        </tv>"#;

        db.with_conn(move |conn| {
            upsert_provider_sync(conn, "p1", "Provider 1", "stalker", "p1")?;
            upsert_provider_sync(conn, "p2", "Provider 2", "stalker", "p2")?;

            // Provider 1: channel 100 has TWO feeds when merged (100_main lacks epg_id, 100_bak has epg_id="shared.id")
            // Also test region isolation: BE| RTL TVI FHD vs FR| RTL TVI HD
            let p1_chs = vec![
                make_channel("100_main", "FR| Alpha Channel HD", "FR General", None),
                make_channel("100_bak", "FR| Alpha Channel FHD", "FR General", Some("shared.id")),
                make_channel("200_be", "BE| RTL TVI FHD", "BE", None),
                make_channel("201_fr", "FR| RTL TVI HD", "FR", None),
                make_channel("300_portal", "Unique Portal Only Ch", "General", None),
            ];
            upsert_live_channels_with_options_sync(conn, "p1", &p1_chs, true, false)?;

            // Provider 2 shares remote_id "100_main" — manual override on p1 MUST NOT leak to p2!
            let p2_chs = vec![make_channel("100_main", "Totally Other Ch", "General", None)];
            upsert_live_channels_with_options_sync(conn, "p2", &p2_chs, true, false)?;

            conn.execute(
                "INSERT INTO epg_sources (id, name, source_type, location, enabled, priority, tz_offset_min, last_status)
                 VALUES ('src_a', 'Source A', 'url', 'https://a.example.invalid/epg.xml', 1, 10, 0, 'idle'),
                        ('src_b', 'Source B', 'url', 'https://b.example.invalid/epg.xml', 1, 20, 0, 'idle')",
                [],
            ).unwrap();
            import_xmltv_from_bytes(conn, "src_a", src_a_xml.as_bytes(), 0, now)?;
            import_xmltv_from_bytes(conn, "src_b", src_b_xml.as_bytes(), 0, now)?;

            // Priority check: src_a (10) wins over src_b (20) for shared.id
            let t_bak = resolve_channel_epg_target_sync(conn, "p1", "100_bak", false)?.unwrap();
            assert_eq!(t_bak.source_id, "src_a");
            assert_eq!(t_bak.match_source, "auto_id");

            // Merged OFF: 100_main has no epg_id and no matching name -> Tier 4 fallback (None)
            assert!(resolve_channel_epg_target_sync(conn, "p1", "100_main", false)?.is_none());
            // Merged ON: 100_main inherits 100_bak's EPG mapping!
            let t_merged = resolve_channel_epg_target_sync(conn, "p1", "100_main", true)?.unwrap();
            assert_eq!(t_merged.source_id, "src_a");
            assert_eq!(t_merged.xmltv_id, "shared.id");

            // Region prefix isolation: BE matches rtl.be, FR matches rtl.fr
            let t_be = resolve_channel_epg_target_sync(conn, "p1", "200_be", false)?.unwrap();
            assert_eq!(t_be.xmltv_id, "rtl.be");
            assert_eq!(t_be.match_source, "auto_name");
            let t_fr = resolve_channel_epg_target_sync(conn, "p1", "201_fr", false)?.unwrap();
            assert_eq!(t_fr.xmltv_id, "rtl.fr");
            assert_eq!(t_fr.match_source, "auto_name");

            // Tier 4 fallback for unmatched channel
            assert!(resolve_channel_epg_target_sync(conn, "p1", "300_portal", false)?.is_none());

            // Tier 1 manual override beats auto_id, and is strictly scoped to p1
            set_channel_epg_override_sync(conn, "p1", "100_main", "src_a", "override.target")?;
            let t_man = resolve_channel_epg_target_sync(conn, "p1", "100_main", false)?.unwrap();
            assert_eq!(t_man.match_source, "manual");
            assert_eq!(t_man.xmltv_id, "override.target");
            assert!(resolve_channel_epg_target_sync(conn, "p2", "100_main", false)?.is_none());

            Ok(())
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn window_overlap_query_handles_midnight_and_boundary_spans() {
        let db = CatalogDb::open_in_memory().unwrap();
        let now = NaiveDateTime::parse_from_str("20261226230000", "%Y%m%d%H%M%S")
            .unwrap()
            .and_utc()
            .timestamp();
        let win_start = NaiveDateTime::parse_from_str("20261226220000", "%Y%m%d%H%M%S")
            .unwrap()
            .and_utc()
            .timestamp();
        let win_end = NaiveDateTime::parse_from_str("20261227020000", "%Y%m%d%H%M%S")
            .unwrap()
            .and_utc()
            .timestamp();

        let xml = r#"<tv>
          <channel id="ch1"><display-name>Night Channel</display-name></channel>
          <!-- Ends exactly at win_start -> EXCLUDED -->
          <programme start="20261226200000 +0000" stop="20261226220000 +0000" channel="ch1">
            <title>Before Boundary</title>
          </programme>
          <!-- Spans left boundary -->
          <programme start="20261226213000 +0000" stop="20261226223000 +0000" channel="ch1">
            <title>Left Overlap</title>
            <desc>Has details</desc>
          </programme>
          <!-- Spans midnight -->
          <programme start="20261226233000 +0000" stop="20261227004500 +0000" channel="ch1">
            <title>Midnight Movie</title>
            <category>Sports</category>
          </programme>
          <!-- Spans right boundary -->
          <programme start="20261227013000 +0000" stop="20261227030000 +0000" channel="ch1">
            <title>Right Overlap</title>
          </programme>
          <!-- Starts exactly at win_end -> EXCLUDED -->
          <programme start="20261227020000 +0000" stop="20261227033000 +0000" channel="ch1">
            <title>After Boundary</title>
          </programme>
        </tv>"#;

        db.with_conn(move |conn| {
            upsert_provider_sync(conn, "p1", "Provider 1", "stalker", "p1")?;
            let chs = vec![make_channel("1", "Night Channel", "Movies", Some("ch1"))];
            upsert_live_channels_with_options_sync(conn, "p1", &chs, false, false)?;
            conn.execute(
                "INSERT INTO epg_sources (id, name, source_type, location, enabled, priority, tz_offset_min, last_status)
                 VALUES ('src1', 'Guide 1', 'url', 'https://g.example.invalid/e.xml', 1, 1, 0, 'idle')",
                [],
            ).unwrap();
            import_xmltv_from_bytes(conn, "src1", xml.as_bytes(), 0, now)?;

            let grid = get_epg_grid_sync(
                conn,
                "p1",
                &EpgGridParams {
                    limit: 10,
                    offset: 0,
                    scope_type: "all".into(),
                    scope_value: None,
                    channel_merging_enabled: false,
                    search: None,
                    category_hint: Some("sports".into()),
                    window_start_utc: win_start,
                    window_end_utc: win_end,
                },
            )?;
            assert_eq!(grid.total_channels, 1);
            assert_eq!(grid.rows[0].epg_source_label.as_deref(), Some("Guide 1"));
            let titles: Vec<&str> = grid.rows[0]
                .programs
                .iter()
                .map(|p| p.title.as_str())
                .collect();
            assert_eq!(
                titles,
                vec!["Left Overlap", "Midnight Movie", "Right Overlap"]
            );
            assert!(grid.rows[0].programs[0].has_description);
            assert!(!grid.rows[0].programs[1].has_description);

            // Verify grid JSON payload excludes description & feeds
            let json = serde_json::to_string(&grid).unwrap();
            assert!(!json.contains("Has details"));
            assert!(!json.contains("\"feeds\""));

            Ok(())
        })
        .await
        .unwrap();
    }
}
