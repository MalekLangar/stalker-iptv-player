export interface AccountStatus {
  valid: boolean;
  status_label: string;
  expires_at: string | null;
  tariff_plan: string | null;
  resolved_endpoint: string;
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
  portal_url: string;
  mac_address: string;
  epg_offset_minutes: number;
  stb_model: string | null;
  sn: string | null;
  device_id: string | null;
  device_id2: string | null;
  signature: string | null;
  last_connected_at: number | null;
  account_info: AccountStatus | null;
}

export interface AppSettings {
  default_to_vlc: boolean;
  vlc_custom_path: string | null;
  auto_refresh_epg_secs: number;
  proxy_vlc_streams: boolean;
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

export interface PersistedStore {
  portals: PortalProfile[];
  active_portal_id: string | null;
  settings: AppSettings;
  favorites: FavoriteItem[];
  history: WatchHistoryItem[];
}

export interface CategoryItem {
  id: string;
  title: string;
  count: number | null;
}

export interface ChannelItem {
  id: string;
  number: string;
  name: string;
  logo: string | null;
  category_id: string;
  cmd: string;
  has_archive: boolean;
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
}

export interface VlcStatus {
  detected_path: string | null;
  active_path: string | null;
  available: boolean;
}

export type ActiveTab = 'live' | 'vod' | 'series' | 'favorites' | 'settings';