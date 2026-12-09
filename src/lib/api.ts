import { invoke } from '@tauri-apps/api/core';
import type {
  AppSettings,
  CategoryItem,
  ChannelEpgSummary,
  ConnectionDiagnostic,
  EpisodeItem,
  FavoriteItem,
  PagedChannelResponse,
  PagedMediaResponse,
  PersistedStore,
  PlaybackResolution,
  PortalProfile,
  SeasonItem,
  VlcStatus,
} from './types';

const MAX_THUMBNAIL_CACHE = 150;
const MAX_FAILED_IMAGES = 500;
const loadedThumbnails = new Set<string>();
const failedImageUrls = new Set<string>();

export function trackThumbnailUrl(url: string | null): string | null {
  if (!url || failedImageUrls.has(url)) return null;
  if (loadedThumbnails.has(url)) {
    loadedThumbnails.delete(url);
    loadedThumbnails.add(url);
    return url;
  }
  if (loadedThumbnails.size >= MAX_THUMBNAIL_CACHE) {
    const oldest = loadedThumbnails.values().next().value;
    if (oldest) loadedThumbnails.delete(oldest);
  }
  loadedThumbnails.add(url);
  return url;
}

export function markImageFailed(url: string | null | undefined) {
  if (!url) return;
  if (failedImageUrls.size >= MAX_FAILED_IMAGES) {
    const oldest = failedImageUrls.values().next().value;
    if (oldest) failedImageUrls.delete(oldest);
  }
  failedImageUrls.add(url);
  loadedThumbnails.delete(url);
}

/** Keeps at most `maxEntries` items closest to `anchorIndex` in Svelte memory. */
export function pruneSlotMap<T>(
  slots: Record<number, T>,
  anchorIndex: number,
  maxEntries = 240
): Record<number, T> {
  const keys = Object.keys(slots);
  if (keys.length <= maxEntries) return slots;
  keys.sort(
    (a, b) => Math.abs(Number(a) - anchorIndex) - Math.abs(Number(b) - anchorIndex)
  );
  const kept: Record<number, T> = {};
  for (let i = 0; i < maxEntries; i++) {
    const k = Number(keys[i]);
    kept[k] = slots[k];
  }
  return kept;
}

/** Bounds a string-keyed cache map in Svelte memory. */
export function pruneRecord<T>(
  record: Record<string, T>,
  maxEntries = 60
): Record<string, T> {
  const keys = Object.keys(record);
  if (keys.length <= maxEntries) return record;
  const trimmed: Record<string, T> = {};
  for (const k of keys.slice(keys.length - maxEntries)) {
    trimmed[k] = record[k];
  }
  return trimmed;
}

export function normalizeConnectionError(err: unknown): ConnectionDiagnostic {
  if (err && typeof err === 'object' && 'summary' in err && 'category' in err) {
    return err as ConnectionDiagnostic;
  }
  const msg = String(err ?? 'Unknown connection failure');
  try {
    const parsed = JSON.parse(msg);
    if (parsed && typeof parsed === 'object' && 'summary' in parsed) {
      return parsed as ConnectionDiagnostic;
    }
  } catch {}
  return {
    category: 'network',
    summary: msg,
    endpoint_url: '',
    http_status: null,
    handshake_raw: null,
    profile_raw: null,
    server_status: null,
    expire_billing_date: null,
    server_msg: null,
  };
}

export const api = {
  getPersistedState: () => invoke<PersistedStore>('get_persisted_state'),

  savePortalProfile: (params: {
    id: string | null;
    name: string;
    portalUrl: string;
    macAddress: string;
    epgOffsetMinutes: number;
    stbModel?: string | null;
    sn?: string | null;
    deviceId?: string | null;
    deviceId2?: string | null;
    signature?: string | null;
  }) =>
    invoke<PortalProfile>('save_portal_profile', {
      id: params.id,
      name: params.name,
      portalUrl: params.portalUrl,
      macAddress: params.macAddress,
      epgOffsetMinutes: params.epgOffsetMinutes,
      stbModel: params.stbModel ?? null,
      sn: params.sn ?? null,
      deviceId: params.deviceId ?? null,
      deviceId2: params.deviceId2 ?? null,
      signature: params.signature ?? null,
    }),

  deletePortalProfile: (portalId: string) =>
    invoke<void>('delete_portal_profile', { portalId }),

  connectPortal: (portalId: string) =>
    invoke<PortalProfile>('connect_portal', { portalId }),

  updateEpgOffset: (portalId: string, offsetMinutes: number) =>
    invoke<number>('update_epg_offset', { portalId, offsetMinutes }),

  cancelCatalogRequests: (section: 'live' | 'vod' | 'series') =>
    invoke<void>('cancel_catalog_requests', { section }),

  getLiveCategories: () => invoke<CategoryItem[]>('get_live_categories'),

  getLiveChannelsPage: (params: {
    categoryId: string;
    page: number;
    search: string;
    reset?: boolean;
  }) =>
    invoke<PagedChannelResponse>('get_live_channels_page', {
      categoryId: params.categoryId,
      page: params.page,
      search: params.search,
      reset: params.reset ?? false,
    }),

  getChannelEpg: (channelId: string, forceRefresh = false) =>
    invoke<ChannelEpgSummary>('get_channel_epg', { channelId, forceRefresh }),

  getBatchNowPlaying: (channelIds: string[]) =>
    invoke<Record<string, ChannelEpgSummary>>('get_batch_now_playing', { channelIds }),

  getVodCategories: () => invoke<CategoryItem[]>('get_vod_categories'),

  getVodList: (categoryId: string, page: number, search: string, reset = false) =>
    invoke<PagedMediaResponse>('get_vod_list', { categoryId, page, search, reset }),

  getSeriesCategories: () => invoke<CategoryItem[]>('get_series_categories'),

  getSeriesList: (categoryId: string, page: number, search: string, reset = false) =>
    invoke<PagedMediaResponse>('get_series_list', { categoryId, page, search, reset }),

  getSeriesSeasons: (seriesId: string) =>
    invoke<SeasonItem[]>('get_series_seasons', { seriesId }),

  getSeriesEpisodes: (seriesId: string, season: SeasonItem) =>
    invoke<EpisodeItem[]>('get_series_episodes', { seriesId, season }),

  getSeasonEpisodes: (seriesId: string, season: SeasonItem) =>
    invoke<EpisodeItem[]>('get_series_episodes', { seriesId, season }),

  createEpisodeLink: (episode: EpisodeItem) =>
    invoke<string>('create_episode_link', { episode }),

  playEpisode: (params: {
    episode: EpisodeItem;
    title: string;
    poster: string | null;
    forceVlc?: boolean;
  }) =>
    invoke<PlaybackResolution>('play_episode', {
      episode: params.episode,
      title: params.title,
      poster: params.poster,
      forceVlc: params.forceVlc ?? null,
    }),

  resolveStreamUrl: (params: {
    mediaType: 'itv' | 'vod';
    cmd: string;
    channelId?: string | null;
    seriesEpisode?: number;
  }) =>
    invoke<string>('resolve_channel_stream_url', {
      mediaType: params.mediaType,
      cmd: params.cmd,
      channelId: params.channelId ?? null,
      seriesEpisode: params.seriesEpisode ?? null,
    }),

  playMedia: (params: {
    mediaType: 'itv' | 'vod';
    itemId: string;
    title: string;
    poster: string | null;
    cmd: string;
    seriesEpisode?: number;
    forceVlc?: boolean;
  }) =>
    invoke<PlaybackResolution>('play_media', {
      mediaType: params.mediaType,
      itemId: params.itemId,
      title: params.title,
      poster: params.poster,
      cmd: params.cmd,
      seriesEpisode: params.seriesEpisode ?? null,
      forceVlc: params.forceVlc ?? null,
    }),

  toggleFavorite: (item: FavoriteItem) =>
    invoke<FavoriteItem[]>('toggle_favorite', { item }),

  updateAppSettings: (settings: AppSettings) =>
    invoke<AppSettings>('update_app_settings', { settings }),

  checkVlcStatus: () => invoke<VlcStatus>('check_vlc_status'),
};

export function formatOffsetLabel(minutes: number): string {
  if (minutes === 0) return '0h';
  const sign = minutes > 0 ? '+' : '-';
  const abs = Math.abs(minutes);
  const hrs = Math.floor(abs / 60);
  const mins = abs % 60;
  return mins === 0 ? `${sign}${hrs}h` : `${sign}${hrs}h${mins}m`;
}