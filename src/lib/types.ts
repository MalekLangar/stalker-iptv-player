export type ProviderType = 'stalker' | 'xtream' | 'm3u';

export interface AccountStatus {
  valid: boolean;
  status_label: string;
  expires_at: string | null;
  tariff_plan: string | null;
  resolved_endpoint: string;
  max_connections?: string | null;
  active_connections?: string | null;
  timezone?: string | null;
  channel_count?: number | null;
  group_count?: number | null;
  http_status?: number | null;
}

export interface ConnectionDiagnostic {
  category: 'network' | 'handshake' | 'profile';
  summary: string;
  endpoint_url: string;
  http_status: number | null;
  handshake_raw: string | null;
  profile_raw: string | null;
  server_status: string | null;
  expire_billing_date: string | null;
  server_msg: string | null;
}

export interface PortalProfile {
  id: string;
  name: string;
  provider_type?: ProviderType;
  portal_url: string;
  mac_address: string;
  username?: string | null;
  has_password?: boolean;
  m3u_source?: string | null;
  xmltv_url?: string | null;
  epg_offset_minutes: number;
  allow_insecure_tls?: boolean;
  stb_model: string | null;
  has_sn?: boolean;
  has_device_id?: boolean;
  has_device_id2?: boolean;
  has_signature?: boolean;
  last_connected_at: number | null;
  account_info: AccountStatus | null;
}

export type DefaultPlayer = 'built-in' | 'vlc' | 'mpv';

export type AudioNormPreset = 'off' | 'night' | 'dialogue' | 'loudnorm';

export interface AudioSettingsDto {
  audio_norm_preset: AudioNormPreset;
  audio_normalize_downmix: boolean;
}

export interface ChannelAudioPrefs {
  volume_offset: number;
  norm_override: AudioNormPreset | null;
}

export interface AppSettings {
  default_to_vlc: boolean;
  default_player?: DefaultPlayer | null;
  vlc_custom_path: string | null;
  auto_refresh_epg_secs: number;
  proxy_vlc_streams: boolean;
  recordings_dir?: string | null;
  channel_merging_enabled?: boolean;
  category_unification_enabled?: boolean;
  audio_norm_preset?: AudioNormPreset;
  audio_normalize_downmix?: boolean;
}

export interface GroupingSettings {
  channel_merging_enabled: boolean;
  category_unification_enabled: boolean;
}

export interface UnmergeSummary {
  affected_groups: number;
  affected_feeds: number;
  setting_enabled: boolean;
}

export interface RecordingEntry {
  id: string;
  portal_id: string;
  channel_name: string;
  file_path: string;
  started_at: number;
  ended_at: number | null;
  duration_secs: number;
  bytes_written: number;
  is_recording: boolean;
}

export interface FavoriteItem {
  portal_id: string;
  kind: 'live' | 'vod' | 'series';
  item_id: string;
  title: string;
  poster: string | null;
  cmd: string | null;
  category_id: string | null;
  extra: string | null;
}

export interface WatchHistoryItem {
  portal_id: string;
  kind: 'live' | 'vod' | 'series';
  item_id: string;
  title: string;
  poster: string | null;
  watched_at: number;
}

export interface CategoryPref {
  portal_id: string;
  section: 'live' | 'vod' | 'series';
  category_id: string;
  hidden: boolean;
  sort_order: number;
  pin_protected: boolean;
}

export interface WatchProgressEntry {
  portal_id: string;
  item_id: string;
  media_type: 'vod' | 'episode';
  series_id?: string | null;
  season_id?: string | null;
  season_num?: number | null;
  episode_num?: number | null;
  is_episode?: boolean | null;
  uses_inline_series?: boolean | null;
  episode_media_type?: string | null;
  title: string;
  poster?: string | null;
  cmd: string;
  position_secs: number;
  duration_secs: number;
  completed: boolean;
  updated_at: number;
}

export interface PersistedStore {
  portals: PortalProfile[];
  active_portal_id: string | null;
  settings: AppSettings;
  favorites: FavoriteItem[];
  history: WatchHistoryItem[];
  recordings?: RecordingEntry[];
  category_prefs?: CategoryPref[];
  has_parental_pin?: boolean;
  watch_progress?: WatchProgressEntry[];
}

export interface CategoryItem {
  id: string;
  title: string;
  count: number | null;
}

export interface ChannelFeedDto {
  provider_channel_id: string;
  provider_id: string;
  provider_name: string;
  remote_id: string;
  display_number: string;
  raw_name: string;
  group_name: string;
  cmd: string;
  logo_url: string | null;
  epg_id: string | null;
  has_catchup: boolean;
  archive_duration_hours: number | null;
  is_pinned: boolean;
  is_backup_tag: boolean;
  status: string;
  advertised_res: number | null;
  probed_width: number | null;
  probed_height: number | null;
  fps: number | null;
  latency_ms: number | null;
  consecutive_failures: number;
  cooldown_until: number;
  is_fake_4k: boolean;
}

export interface ChannelItem {
  id: string;
  number: string;
  name: string;
  logo: string | null;
  category_id: string;
  cmd: string;
  has_archive: boolean;
  archive_duration_hours?: number | null;
  canonical_id?: string | null;
  epg_id?: string | null;
  feed_count?: number;
  feeds?: ChannelFeedDto[];
  best_resolution_label?: string | null;
  best_is_fake_4k?: boolean;
}

export interface PagedChannelResponse {
  page: number;
  total_items: number;
  page_size: number;
  items: ChannelItem[];
  cancelled?: boolean;
}

export interface EpgProgram {
  id: string;
  channel_id: string;
  title: string;
  description: string;
  start_ts: number;
  end_ts: number;
  start_formatted: string;
  end_formatted: string;
  is_live: boolean;
  progress_percent: number;
}

export interface ChannelEpgSummary {
  channel_id: string;
  now_playing: EpgProgram | null;
  up_next: EpgProgram[];
}

export interface MediaItem {
  id: string;
  name: string;
  original_name: string | null;
  description: string;
  poster: string | null;
  year: string | null;
  rating: string | null;
  genres: string | null;
  director: string | null;
  actors: string | null;
  duration: string | null;
  cmd: string;
  category_id: string;
  is_series: boolean;
}

export interface PagedMediaResponse {
  page: number;
  total_items: number;
  page_size: number;
  items: MediaItem[];
  cancelled?: boolean;
}

export interface SeasonItem {
  id: string;
  name: string;
  season_number: string;
  cmd: string;
  screenshot_uri?: string | null;
  video_id?: string | null;
  series: number[];
  media_type: string;
}

export interface EpisodeItem {
  id: string;
  series_id: string;
  season_id: string;
  episode_number: number;
  title: string;
  cmd: string;
  is_episode: boolean;
  uses_inline_series: boolean;
  media_type: string;
}

export interface PlaybackResolution {
  proxy_url: string;
  direct_url: string;
  title: string;
  launched_vlc: boolean;
  vlc_error: string | null;
  resume_position_secs?: number | null;
}

export interface VlcStatus {
  detected_path: string | null;
  active_path: string | null;
  available: boolean;
}

export interface DiagnosticCheck {
  name: string;
  passed: boolean;
  detail: string;
  latency_ms: number | null;
}

export interface PortalDiagnosticsReport {
  portal_name: string;
  provider_type: ProviderType;
  latency_ms: number | null;
  checks: DiagnosticCheck[];
  account_info: AccountStatus | null;
}

export type ActiveTab = 'live' | 'vod' | 'series' | 'favorites' | 'settings';

export interface MpvBounds {
  x: number;
  y: number;
  width: number;
  height: number;
}

export interface MpvTrack {
  id: number;
  track_type: 'audio' | 'sub' | string;
  title: string | null;
  lang: string | null;
  codec: string | null;
  selected: boolean;
  is_default: boolean;
  external: boolean;
}

export interface MpvPlaybackState {
  available: boolean;
  active: boolean;
  paused: boolean;
  buffering: boolean;
  eof_reached: boolean;
  position_secs: number;
  duration_secs: number;
  volume: number;
  base_volume?: number;
  channel_volume_offset?: number;
  audio_norm_preset?: AudioNormPreset;
  audio_normalize_downmix?: boolean;
  audio_norm_warning?: string | null;
  audio_track_id: number | null;
  subtitle_track_id: number | null;
  audio_tracks: MpvTrack[];
  subtitle_tracks: MpvTrack[];
  video_width: number | null;
  video_height: number | null;
  hwdec_current: string | null;
  error: string | null;
}

export type DownloadStatus =
  | 'queued'
  | 'waiting_for_playback'
  | 'downloading'
  | 'paused'
  | 'completed'
  | 'failed'
  | 'cancelled';
export type DownloadMediaType = 'movie' | 'episode';

export interface SeasonEpisodeDescriptor {
  episodeId: string;
  sourceId: string;
  seriesId: string;
  seriesName: string;
  seasonNumber: number;
  episodeNumber: number;
  episodeTitle: string;
  posterUrl?: string | null;
  streamCmdOrUrl: string;
  episodeMeta?: EpisodeItem | null;
}

export interface SeasonEnqueueResult {
  queuedCount: number;
  skippedCount: number;
}

export interface DownloadItem {
  id: string;
  mediaType: DownloadMediaType;
  mediaId: string;
  title: string;
  seriesName?: string | null;
  seasonNumber?: number | null;
  episodeNumber?: number | null;
  posterUrl?: string | null;
  sourceId: string;
  streamCmdOrUrl: string;
  episodeMeta?: EpisodeItem | null;
  filePath: string;
  bytesDownloaded: number;
  totalBytes: number;
  status: DownloadStatus;
  errorMessage?: string | null;
  createdAt: number;
  updatedAt: number;
}

export interface DownloadProgressEvent {
  id: string;
  bytesDownloaded: number;
  totalBytes: number;
  speedBps: number;
  status: DownloadStatus;
}

export interface DownloadEnqueueRequest {
  mediaType: DownloadMediaType;
  mediaId: string;
  title: string;
  seriesName?: string | null;
  seasonNumber?: number | null;
  episodeNumber?: number | null;
  posterUrl?: string | null;
  sourceId: string;
  streamCmdOrUrl: string;
  episodeMeta?: EpisodeItem | null;
}

export interface ChannelTelemetry {
  provider_channel_id: string;
  provider_id: string;
  remote_id: string;
  status: string;
  width: number | null;
  height: number | null;
  fps: number | null;
  video_codec: string | null;
  audio_codec: string | null;
  bitrate_bps: number | null;
  source: string;
  last_probed_at: number | null;
  last_alive_at: number | null;
  consecutive_failures: number;
  cooldown_until: number;
  last_error: string | null;
  advertised_res: number | null;
  is_fake_4k: boolean;
}

export interface SmartCollection {
  id: string;
  name: string;
  rules_json: string;
  is_builtin: boolean;
  sort_order: number;
  created_at: number;
  updated_at: number;
}

export interface SmartCollectionChannel {
  provider_channel_id: string;
  provider_id: string;
  remote_id: string;
  canonical_channel_id: string;
  raw_name: string;
  group_name: string;
  logo_url: string | null;
  cmd: string;
  advertised_res: number | null;
  has_catchup: boolean;
  archive_duration_hours: number | null;
  linked_count: number;
  status: string;
  width: number | null;
  height: number | null;
  fps: number | null;
  video_codec: string | null;
  audio_codec: string | null;
  bitrate_bps: number | null;
  source: string;
  is_fake_4k: boolean;
  display_number?: string;
  epg_id?: string | null;
  feed_count?: number;
  feeds?: ChannelFeedDto[];
  best_resolution_label?: string | null;
}

export interface MatchCandidateDto {
  id: string;
  provider_channel_id: string;
  canonical_channel_id: string;
  score: number;
  reason: string | null;
  status: string;
  created_at: number;
  source_raw_name: string;
  source_group_name: string;
  source_provider_id: string;
  source_provider_name: string;
  source_current_canonical_id: string;
  target_display_name: string;
  target_group_name: string;
  target_pinned_source_id: string | null;
  target_linked_count: number;
}

export interface MatchRunSummary {
  buckets_scanned: number;
  pairs_compared: number;
  auto_exact: number;
  auto_fuzzy: number;
  candidates_added: number;
  skipped_rejected: number;
}

export interface CanonicalSourceDto {
  provider_channel_id: string;
  provider_id: string;
  provider_name: string;
  provider_priority: number;
  remote_id: string;
  canonical_channel_id: string;
  canonical_display_name: string;
  raw_name: string;
  group_name: string;
  cmd: string;
  advertised_res: number | null;
  is_backup_tag: boolean;
  is_pinned: boolean;
  status: string;
  height: number | null;
  fps: number | null;
  latency_ms: number | null;
  consecutive_failures: number;
  cooldown_until: number;
}

export interface LinkedGroupDto {
  canonical_channel_id: string;
  display_name: string;
  group_name: string;
  pinned_source_id: string | null;
  sources: CanonicalSourceDto[];
}

export interface FailoverSwitchedPayload {
  canonical_channel_id: string;
  from_provider_channel_id: string;
  from_provider_id: string;
  to_provider_channel_id: string;
  to_provider_id: string;
  to_provider_name: string;
  to_remote_id: string;
  to_raw_name: string;
  to_cmd: string;
  to_proxy_url: string;
  to_direct_url: string;
  attempt: number;
  max_attempts: number;
  same_provider: boolean;
  delay_applied_ms: number;
  reason: string;
}

export type CategoryScope = 'live' | 'vod' | 'series';

export type CategoryViewMode = 'unified' | 'provider';

export interface UnifiedCategorySummary {
  id: number;
  provider_id: string;
  scope: CategoryScope;
  display_name: string;
  normalized_key: string;
  region_tag: string | null;
  genre_key: string | null;
  sort_order: number;
  hidden: boolean;
  is_custom: boolean;
  canonical_channel_count: number;
  raw_group_count: number;
}

export interface ProviderCategoryRow {
  id: number;
  provider_id: string;
  scope: CategoryScope;
  raw_group: string;
  normalized_key: string;
  region_tag: string | null;
  genre_key: string | null;
  canonical_category_id: number | null;
  canonical_display_name: string | null;
  link_origin: string;
  hidden: boolean;
}

export type EpgSourceType = 'url' | 'file';

export interface EpgSourceDto {
  id: string;
  name: string;
  source_type: EpgSourceType | string;
  location: string;
  enabled: boolean;
  priority: number;
  tz_offset_min: number;
  last_refreshed_at: number | null;
  last_status: 'idle' | 'ok' | 'error' | string;
  last_error: string | null;
  channel_count: number;
  programme_count: number;
}

export interface EpgImportStats {
  source_id: string;
  channel_count: number;
  programme_count: number;
  skipped_count: number;
  pruned_count: number;
  auto_matched_count: number;
}

export interface EpgChannelSearchHit {
  source_id: string;
  source_name: string;
  xmltv_id: string;
  display_name: string;
  norm_name: string;
  region_tag: string | null;
  icon_url: string | null;
}

export interface EpgGridParams {
  limit: number;
  offset: number;
  scope_type: 'all' | 'unified' | 'provider';
  scope_value?: string | null;
  channel_merging_enabled: boolean;
  search?: string | null;
  category_hint?: string | null;
  window_start_utc: number;
  window_end_utc: number;
}

export interface EpgGridChannelMeta {
  id: string;
  canonical_id: string | null;
  number: string;
  name: string;
  logo: string | null;
  category_id: string;
  cmd: string;
  has_archive: boolean;
  archive_duration_hours: number | null;
  epg_id: string | null;
  feed_count: number;
}

export interface EpgGridProgram {
  id: number;
  start_utc: number;
  stop_utc: number;
  title: string;
  category: string;
  has_description: boolean;
}

export interface EpgGridRow {
  channel_meta: EpgGridChannelMeta;
  epg_source_id?: string | null;
  epg_source_label: string | null;
  programs: EpgGridProgram[];
}

export interface EpgGridResponse {
  total_channels: number;
  rows: EpgGridRow[];
}

export interface EpgProgramDetail {
  id: number;
  source_id: string;
  xmltv_id: string;
  title: string;
  subtitle: string;
  description: string;
  category: string;
  icon_url: string | null;
  start_utc: number;
  stop_utc: number;
}