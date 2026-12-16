use serde::{Deserialize, Serialize};
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ProviderType {
    #[default]
    Stalker,
    Xtream,
    M3u,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccountStatus {
    pub valid: bool,
    pub status_label: String,
    pub expires_at: Option<String>,
    pub tariff_plan: Option<String>,
    pub resolved_endpoint: String,
    #[serde(default)]
    pub max_connections: Option<String>,
    #[serde(default)]
    pub active_connections: Option<String>,
    #[serde(default)]
    pub timezone: Option<String>,
    #[serde(default)]
    pub channel_count: Option<usize>,
    #[serde(default)]
    pub group_count: Option<usize>,
    #[serde(default)]
    pub http_status: Option<u16>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConnectionDiagnostic {
    pub category: String, // "network" | "handshake" | "profile"
    pub summary: String,
    pub endpoint_url: String,
    pub http_status: Option<u16>,
    pub handshake_raw: Option<String>,
    pub profile_raw: Option<String>,
    pub server_status: Option<String>,
    pub expire_billing_date: Option<String>,
    pub server_msg: Option<String>,
}

impl fmt::Display for ConnectionDiagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.summary)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PortalProfile {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub provider_type: ProviderType,
    pub portal_url: String,
    #[serde(default)]
    pub mac_address: String,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub password: Option<String>,
    #[serde(default)]
    pub m3u_source: Option<String>,
    #[serde(default)]
    pub xmltv_url: Option<String>,
    pub epg_offset_minutes: i32,
    #[serde(default)]
    pub stb_model: Option<String>,
    #[serde(default)]
    pub sn: Option<String>,
    #[serde(default)]
    pub device_id: Option<String>,
    #[serde(default)]
    pub device_id2: Option<String>,
    #[serde(default)]
    pub signature: Option<String>,
    pub last_connected_at: Option<i64>,
    pub account_info: Option<AccountStatus>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppSettings {
    pub default_to_vlc: bool,
    #[serde(default)]
    pub default_player: Option<String>, // "built-in" | "vlc" | "mpv"
    pub vlc_custom_path: Option<String>,
    pub auto_refresh_epg_secs: u64,
    #[serde(default = "default_true")]
    pub proxy_vlc_streams: bool,
    #[serde(default)]
    pub recordings_dir: Option<String>,
}

impl AppSettings {
    pub fn resolved_default_player(&self) -> &'static str {
        match self.default_player.as_deref().map(str::trim) {
            Some("vlc") => "vlc",
            Some("mpv") => "mpv",
            Some("built-in") => "built-in",
            _ => {
                if self.default_to_vlc {
                    "vlc"
                } else {
                    "built-in"
                }
            }
        }
    }
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            default_to_vlc: false,
            default_player: Some("built-in".to_string()),
            vlc_custom_path: None,
            auto_refresh_epg_secs: 300,
            proxy_vlc_streams: true,
            recordings_dir: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecordingEntry {
    pub id: String,
    pub portal_id: String,
    pub channel_name: String,
    pub file_path: String,
    pub started_at: i64,
    pub ended_at: Option<i64>,
    pub duration_secs: u64,
    pub bytes_written: u64,
    #[serde(default)]
    pub is_recording: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FavoriteItem {
    pub portal_id: String,
    pub kind: String,
    pub item_id: String,
    pub title: String,
    pub poster: Option<String>,
    pub cmd: Option<String>,
    pub category_id: Option<String>,
    pub extra: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WatchHistoryItem {
    pub portal_id: String,
    pub kind: String,
    pub item_id: String,
    pub title: String,
    pub poster: Option<String>,
    pub watched_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CategoryPref {
    pub portal_id: String,
    pub section: String, // "live" | "vod" | "series"
    pub category_id: String,
    #[serde(default)]
    pub hidden: bool,
    #[serde(default)]
    pub sort_order: usize,
    #[serde(default)]
    pub pin_protected: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WatchProgressEntry {
    pub portal_id: String,
    pub item_id: String,
    pub media_type: String, // "vod" | "episode"
    #[serde(default)]
    pub series_id: Option<String>,
    #[serde(default)]
    pub season_id: Option<String>,
    #[serde(default)]
    pub season_num: Option<u32>,
    #[serde(default)]
    pub episode_num: Option<u32>,
    #[serde(default)]
    pub is_episode: Option<bool>,
    #[serde(default)]
    pub uses_inline_series: Option<bool>,
    #[serde(default)]
    pub episode_media_type: Option<String>,
    pub title: String,
    #[serde(default)]
    pub poster: Option<String>,
    #[serde(default)]
    pub cmd: String,
    #[serde(default)]
    pub position_secs: u64,
    #[serde(default)]
    pub duration_secs: u64,
    #[serde(default)]
    pub completed: bool,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PersistedStore {
    pub portals: Vec<PortalProfile>,
    pub active_portal_id: Option<String>,
    pub settings: AppSettings,
    pub favorites: Vec<FavoriteItem>,
    pub history: Vec<WatchHistoryItem>,
    #[serde(default)]
    pub recordings: Vec<RecordingEntry>,
    #[serde(default)]
    pub category_prefs: Vec<CategoryPref>,
    #[serde(default)]
    pub parental_pin_hash: Option<String>,
    #[serde(default)]
    pub parental_pin_salt: Option<String>,
    #[serde(default)]
    pub watch_progress: Vec<WatchProgressEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CategoryItem {
    pub id: String,
    pub title: String,
    pub count: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChannelItem {
    pub id: String,
    pub number: String,
    pub name: String,
    pub logo: Option<String>,
    pub category_id: String,
    pub cmd: String,
    pub has_archive: bool,
    #[serde(default)]
    pub archive_duration_hours: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PagedChannelResponse {
    pub page: usize,
    pub total_items: usize,
    pub page_size: usize,
    pub items: Vec<ChannelItem>,
    #[serde(default)]
    pub cancelled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RawEpgEvent {
    pub id: String,
    pub channel_id: String,
    pub title: String,
    pub description: String,
    pub start_ts: i64,
    pub end_ts: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EpgProgram {
    pub id: String,
    pub channel_id: String,
    pub title: String,
    pub description: String,
    pub start_ts: i64,
    pub end_ts: i64,
    pub start_formatted: String,
    pub end_formatted: String,
    pub is_live: bool,
    pub progress_percent: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChannelEpgSummary {
    pub channel_id: String,
    pub now_playing: Option<EpgProgram>,
    pub up_next: Vec<EpgProgram>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaItem {
    pub id: String,
    pub name: String,
    pub original_name: Option<String>,
    pub description: String,
    pub poster: Option<String>,
    pub year: Option<String>,
    pub rating: Option<String>,
    pub genres: Option<String>,
    pub director: Option<String>,
    pub actors: Option<String>,
    pub duration: Option<String>,
    pub cmd: String,
    pub category_id: String,
    pub is_series: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PagedMediaResponse {
    pub page: usize,
    pub total_items: usize,
    pub page_size: usize,
    pub items: Vec<MediaItem>,
    #[serde(default)]
    pub cancelled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SeasonItem {
    pub id: String,
    pub name: String,
    pub season_number: String,
    pub cmd: String,
    #[serde(default)]
    pub screenshot_uri: Option<String>,
    #[serde(default)]
    pub video_id: Option<String>,
    #[serde(default)]
    pub series: Vec<u32>,
    #[serde(default)]
    pub media_type: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EpisodeItem {
    pub id: String,
    #[serde(default)]
    pub series_id: String,
    pub season_id: String,
    pub episode_number: u32,
    pub title: String,
    pub cmd: String,
    #[serde(default)]
    pub is_episode: bool,
    #[serde(default)]
    pub uses_inline_series: bool,
    #[serde(default)]
    pub media_type: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlaybackResolution {
    pub proxy_url: String,
    pub direct_url: String,
    pub title: String,
    pub launched_vlc: bool,
    pub vlc_error: Option<String>,
    #[serde(default)]
    pub resume_position_secs: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VlcStatus {
    pub detected_path: Option<String>,
    pub active_path: Option<String>,
    pub available: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagnosticCheck {
    pub name: String,
    pub passed: bool,
    pub detail: String,
    pub latency_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PortalDiagnosticsReport {
    pub portal_name: String,
    pub provider_type: ProviderType,
    pub latency_ms: Option<u64>,
    pub checks: Vec<DiagnosticCheck>,
    pub account_info: Option<AccountStatus>,
}