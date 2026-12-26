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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    #[serde(default)]
    pub has_password: bool,
    #[serde(default)]
    pub m3u_source: Option<String>,
    #[serde(default)]
    pub xmltv_url: Option<String>,
    pub epg_offset_minutes: i32,
    #[serde(default)]
    pub allow_insecure_tls: bool,
    #[serde(default)]
    pub stb_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sn: Option<String>,
    #[serde(default)]
    pub has_sn: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
    #[serde(default)]
    pub has_device_id: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id2: Option<String>,
    #[serde(default)]
    pub has_device_id2: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
    #[serde(default)]
    pub has_signature: bool,
    pub last_connected_at: Option<i64>,
    pub account_info: Option<AccountStatus>,
}

/// Redacted IPC representation of `PortalProfile` that never exposes credentials,
/// signatures, or hardware identifiers to the WebView.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PortalProfileDto {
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
    pub has_password: bool,
    #[serde(default)]
    pub m3u_source: Option<String>,
    #[serde(default)]
    pub xmltv_url: Option<String>,
    pub epg_offset_minutes: i32,
    #[serde(default)]
    pub allow_insecure_tls: bool,
    #[serde(default)]
    pub stb_model: Option<String>,
    #[serde(default)]
    pub has_sn: bool,
    #[serde(default)]
    pub has_device_id: bool,
    #[serde(default)]
    pub has_device_id2: bool,
    #[serde(default)]
    pub has_signature: bool,
    pub last_connected_at: Option<i64>,
    pub account_info: Option<AccountStatus>,
}

impl From<&PortalProfile> for PortalProfileDto {
    fn from(p: &PortalProfile) -> Self {
        Self {
            id: p.id.clone(),
            name: p.name.clone(),
            provider_type: p.provider_type,
            portal_url: p.portal_url.clone(),
            mac_address: p.mac_address.clone(),
            username: p.username.clone(),
            has_password: p.has_password
                || p.password.as_deref().map(|s| !s.is_empty()).unwrap_or(false),
            m3u_source: p.m3u_source.clone(),
            xmltv_url: p.xmltv_url.clone(),
            epg_offset_minutes: p.epg_offset_minutes,
            allow_insecure_tls: p.allow_insecure_tls,
            stb_model: p.stb_model.clone(),
            has_sn: p.has_sn || p.sn.as_deref().map(|s| !s.is_empty()).unwrap_or(false),
            has_device_id: p.has_device_id
                || p.device_id.as_deref().map(|s| !s.is_empty()).unwrap_or(false),
            has_device_id2: p.has_device_id2
                || p.device_id2.as_deref().map(|s| !s.is_empty()).unwrap_or(false),
            has_signature: p.has_signature
                || p.signature.as_deref().map(|s| !s.is_empty()).unwrap_or(false),
            last_connected_at: p.last_connected_at,
            account_info: p.account_info.clone(),
        }
    }
}

fn default_true() -> bool {
    true
}

fn default_audio_norm_preset() -> String {
    "off".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChannelAudioPrefs {
    pub volume_offset: i32,
    pub norm_override: Option<String>,
}

impl Default for ChannelAudioPrefs {
    fn default() -> Self {
        Self {
            volume_offset: 0,
            norm_override: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AudioSettingsDto {
    pub audio_norm_preset: String,
    pub audio_normalize_downmix: bool,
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
    #[serde(default = "default_true")]
    pub channel_merging_enabled: bool,
    #[serde(default = "default_true")]
    pub category_unification_enabled: bool,
    #[serde(default = "default_audio_norm_preset")]
    pub audio_norm_preset: String,
    #[serde(default)]
    pub audio_normalize_downmix: bool,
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
            channel_merging_enabled: true,
            category_unification_enabled: true,
            audio_norm_preset: default_audio_norm_preset(),
            audio_normalize_downmix: false,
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
    pub pin_failed_attempts: u32,
    #[serde(default)]
    pub pin_lockout_until_ts: i64,
    #[serde(default)]
    pub watch_progress: Vec<WatchProgressEntry>,
}

/// Redacted IPC representation of `PersistedStore` sent to the WebView.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PersistedStoreDto {
    pub portals: Vec<PortalProfileDto>,
    pub active_portal_id: Option<String>,
    pub settings: AppSettings,
    pub favorites: Vec<FavoriteItem>,
    pub history: Vec<WatchHistoryItem>,
    #[serde(default)]
    pub recordings: Vec<RecordingEntry>,
    #[serde(default)]
    pub category_prefs: Vec<CategoryPref>,
    #[serde(default)]
    pub has_parental_pin: bool,
    #[serde(default)]
    pub watch_progress: Vec<WatchProgressEntry>,
}

impl From<&PersistedStore> for PersistedStoreDto {
    fn from(s: &PersistedStore) -> Self {
        Self {
            portals: s.portals.iter().map(PortalProfileDto::from).collect(),
            active_portal_id: s.active_portal_id.clone(),
            settings: s.settings.clone(),
            favorites: s.favorites.clone(),
            history: s.history.clone(),
            recordings: s.recordings.clone(),
            category_prefs: s.category_prefs.clone(),
            has_parental_pin: s.parental_pin_hash.is_some()
                && (s.parental_pin_salt.is_some()
                    || s.parental_pin_hash
                        .as_deref()
                        .map(|h| h.starts_with("$argon2"))
                        .unwrap_or(false)),
            watch_progress: s.watch_progress.clone(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CategoryItem {
    pub id: String,
    pub title: String,
    pub count: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ChannelFeedDto {
    pub provider_channel_id: String,
    pub provider_id: String,
    pub provider_name: String,
    pub remote_id: String,
    pub display_number: String,
    pub raw_name: String,
    pub group_name: String,
    pub cmd: String,
    pub logo_url: Option<String>,
    pub epg_id: Option<String>,
    pub has_catchup: bool,
    pub archive_duration_hours: Option<i64>,
    pub is_pinned: bool,
    pub is_backup_tag: bool,
    pub status: String,
    pub advertised_res: Option<i64>,
    pub probed_width: Option<i64>,
    pub probed_height: Option<i64>,
    pub fps: Option<f64>,
    pub latency_ms: Option<i64>,
    pub consecutive_failures: i64,
    pub cooldown_until: i64,
    pub is_fake_4k: bool,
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
    #[serde(default)]
    pub canonical_id: Option<String>,
    #[serde(default)]
    pub epg_id: Option<String>,
    #[serde(default)]
    pub feed_count: usize,
    #[serde(default)]
    pub feeds: Vec<ChannelFeedDto>,
    #[serde(default)]
    pub best_resolution_label: Option<String>,
    #[serde(default)]
    pub best_is_fake_4k: bool,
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