import { invoke } from '@tauri-apps/api/core';
import type {
  AppSettings,
  AudioNormPreset,
  AudioSettingsDto,
  CategoryItem,
  CategoryPref,
  CategoryScope,
  ChannelAudioPrefs,
  ChannelEpgSummary,
  ChannelItem,
  ChannelTelemetry,
  ConnectionDiagnostic,
  DownloadEnqueueRequest,
  DownloadItem,
  EpgChannelSearchHit,
  EpgGridParams,
  EpgGridResponse,
  EpgImportStats,
  EpgProgramDetail,
  EpgSourceDto,
  EpgSourceType,
  EpisodeItem,
  FailoverSwitchedPayload,
  FavoriteItem,
  GroupingSettings,
  LinkedGroupDto,
  MatchCandidateDto,
  MatchRunSummary,
  MpvBounds,
  MpvPlaybackState,
  PagedChannelResponse,
  PagedMediaResponse,
  PersistedStore,
  PlaybackResolution,
  PortalDiagnosticsReport,
  PortalProfile,
  ProviderCategoryRow,
  ProviderType,
  RecordingEntry,
  SeasonEnqueueResult,
  SeasonEpisodeDescriptor,
  SeasonItem,
  SmartCollection,
  SmartCollectionChannel,
  UnifiedCategorySummary,
  UnmergeSummary,
  VlcStatus,
  WatchProgressEntry,
} from './types';

const MAX_THUMBNAIL_CACHE = 150;
const MAX_FAILED_IMAGES = 500;
const FAILED_IMAGE_TTL_MS = 60_000;
const loadedThumbnails = new Set<string>();
const failedImageUrls = new Map<string, number>();

export function trackThumbnailUrl(url: string | null): string | null {
  if (!url) return null;
  const failedAt = failedImageUrls.get(url);
  if (failedAt !== undefined) {
    if (Date.now() - failedAt < FAILED_IMAGE_TTL_MS) {
      return null;
    }
    failedImageUrls.delete(url);
  }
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
    const oldest = failedImageUrls.keys().next().value;
    if (oldest) failedImageUrls.delete(oldest);
  }
  failedImageUrls.set(url, Date.now());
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
    providerType?: ProviderType;
    portalUrl: string;
    macAddress: string;
    username?: string | null;
    password?: string | null;
    m3uSource?: string | null;
    xmltvUrl?: string | null;
    epgOffsetMinutes: number;
    allowInsecureTls?: boolean;
    stbModel?: string | null;
    sn?: string | null;
    deviceId?: string | null;
    deviceId2?: string | null;
    signature?: string | null;
  }) =>
    invoke<PortalProfile>('save_portal_profile', {
      id: params.id,
      name: params.name,
      providerType: params.providerType ?? 'stalker',
      portalUrl: params.portalUrl,
      macAddress: params.macAddress,
      username: params.username ?? null,
      password: params.password ?? null,
      m3uSource: params.m3uSource ?? null,
      xmltvUrl: params.xmltvUrl ?? null,
      epgOffsetMinutes: params.epgOffsetMinutes,
      allowInsecureTls: params.allowInsecureTls ?? false,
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

  runPortalDiagnostics: () => invoke<PortalDiagnosticsReport>('run_portal_diagnostics'),

  startRecording: (channelName: string, streamUrl: string, portalId: string) =>
    invoke<RecordingEntry>('start_recording', { channelName, streamUrl, portalId }),

  stopRecording: (recordingId: string) =>
    invoke<RecordingEntry>('stop_recording', { recordingId }),

  listRecordings: () => invoke<RecordingEntry[]>('list_recordings'),

  deleteRecording: (recordingId: string) =>
    invoke<void>('delete_recording', { recordingId }),

  openRecordingsFolder: () => invoke<void>('open_recordings_folder'),

  playRecording: (filePath: string, title: string) =>
    invoke<void>('play_recording', { filePath, title }),

  resolveCatchupStream: (params: {
    channelId: string;
    cmd: string;
    startTs: number;
    endTs: number;
    title: string;
    forceVlc?: boolean;
  }) =>
    invoke<PlaybackResolution>('resolve_catchup_stream', {
      channelId: params.channelId,
      cmd: params.cmd,
      startTs: params.startTs,
      endTs: params.endTs,
      title: params.title,
      forceVlc: params.forceVlc ?? null,
    }),

  getFavorites: (portalId?: string | null) =>
    invoke<FavoriteItem[]>('get_favorites', { portalId: portalId ?? null }),

  getCategoryPrefs: (portalId: string, section: 'live' | 'vod' | 'series') =>
    invoke<CategoryPref[]>('get_category_prefs', { portalId, section }),

  saveCategoryPrefs: (
    portalId: string,
    section: 'live' | 'vod' | 'series',
    prefs: CategoryPref[],
    currentPin?: string | null
  ) =>
    invoke<CategoryPref[]>('save_category_prefs', {
      portalId,
      section,
      prefs,
      currentPin: currentPin ?? null,
    }),

  hasParentalPin: () => invoke<boolean>('has_parental_pin'),

  setParentalPin: (pin: string, currentPin?: string | null) =>
    invoke<void>('set_parental_pin', { pin, currentPin: currentPin ?? null }),

  verifyParentalPin: (pin: string) => invoke<boolean>('verify_parental_pin', { pin }),

  clearParentalPin: (pin: string) => invoke<boolean>('clear_parental_pin', { pin }),

  getWatchProgress: (portalId: string) =>
    invoke<WatchProgressEntry[]>('get_watch_progress', { portalId }),

  upsertWatchProgress: (entry: WatchProgressEntry) =>
    invoke<WatchProgressEntry[]>('upsert_watch_progress', { entry }),

  removeWatchProgress: (portalId: string, itemId: string, mediaType: 'vod' | 'episode') =>
    invoke<WatchProgressEntry[]>('remove_watch_progress', { portalId, itemId, mediaType }),

  toggleWatchedStatus: (params: {
    portalId: string;
    itemId: string;
    mediaType: 'vod' | 'episode';
    seriesId?: string | null;
    seasonNum?: number | null;
    episodeNum?: number | null;
    title: string;
    poster?: string | null;
    cmd: string;
    completed: boolean;
  }) =>
    invoke<WatchProgressEntry[]>('toggle_watched_status', {
      portalId: params.portalId,
      itemId: params.itemId,
      mediaType: params.mediaType,
      seriesId: params.seriesId ?? null,
      seasonNum: params.seasonNum ?? null,
      episodeNum: params.episodeNum ?? null,
      title: params.title,
      poster: params.poster ?? null,
      cmd: params.cmd,
      completed: params.completed,
    }),

  mpvPlay: (
    url: string,
    startSecs?: number,
    bounds?: MpvBounds,
    canonicalId?: string | null
  ) =>
    invoke<MpvPlaybackState>('mpv_play', {
      url,
      startSecs: startSecs ?? null,
      bounds: bounds ?? null,
      canonicalId: canonicalId ?? null,
    }),

  mpvSwitchFeed: (params: {
    url: string;
    providerId?: string | null;
    remoteId?: string | null;
    stopFirst?: boolean;
    delayMs?: number;
    canonicalId?: string | null;
  }) =>
    invoke<MpvPlaybackState>('mpv_switch_feed', {
      url: params.url,
      providerId: params.providerId ?? null,
      remoteId: params.remoteId ?? null,
      stopFirst: params.stopFirst ?? null,
      delayMs: params.delayMs ?? null,
      canonicalId: params.canonicalId ?? null,
    }),

  mpvPauseToggle: () => invoke<boolean>('mpv_pause_toggle'),

  mpvSeek: (seconds: number, relative = false) =>
    invoke<void>('mpv_seek', { seconds, relative }),

  mpvSetVolume: (level: number) => invoke<number>('mpv_set_volume', { level }),

  mpvApplyAudioSettings: (params: {
    normPreset?: AudioNormPreset | null;
    normalizeDownmix?: boolean | null;
    volumeOffset?: number | null;
  }) =>
    invoke<MpvPlaybackState>('mpv_apply_audio_settings', {
      normPreset: params.normPreset ?? null,
      normalizeDownmix: params.normalizeDownmix ?? null,
      volumeOffset: params.volumeOffset ?? null,
    }),

  getAudioSettings: () => invoke<AudioSettingsDto>('get_audio_settings'),

  setAudioSettings: (audioNormPreset: AudioNormPreset, audioNormalizeDownmix: boolean) =>
    invoke<AudioSettingsDto>('set_audio_settings', {
      audioNormPreset,
      audioNormalizeDownmix,
    }),

  getChannelAudioPrefs: (canonicalId: string) =>
    invoke<ChannelAudioPrefs>('get_channel_audio_prefs', { canonicalId }),

  setChannelAudioPrefs: (
    canonicalId: string,
    volumeOffset: number,
    normOverride: AudioNormPreset | null
  ) =>
    invoke<ChannelAudioPrefs>('set_channel_audio_prefs', {
      canonicalId,
      volumeOffset,
      normOverride,
    }),

  mpvSetAudioTrack: (id: number) => invoke<void>('mpv_set_audio_track', { id }),

  mpvSetSubtitleTrack: (id: number) => invoke<void>('mpv_set_subtitle_track', { id }),

  mpvLoadSubtitle: (path: string) =>
    invoke<MpvPlaybackState>('mpv_load_subtitle', { path }),

  mpvStop: () => invoke<void>('mpv_stop'),

  mpvGetState: () => invoke<MpvPlaybackState>('mpv_get_state'),

  mpvSetBounds: (bounds: MpvBounds) =>
    invoke<void>('mpv_set_bounds', {
      x: bounds.x,
      y: bounds.y,
      width: bounds.width,
      height: bounds.height,
    }),

  mpvSetVisible: (visible: boolean) => invoke<void>('mpv_set_visible', { visible }),

  playLocalMedia: (params: {
    filePath: string;
    title: string;
    forceVlc?: boolean;
    resumeSecs?: number;
  }) =>
    invoke<PlaybackResolution>('play_local_media', {
      filePath: params.filePath,
      title: params.title,
      forceVlc: params.forceVlc ?? null,
      resumeSecs: params.resumeSecs ?? null,
    }),

  vodDownloadEnqueue: (req: DownloadEnqueueRequest) =>
    invoke<DownloadItem>('vod_download_enqueue', { req }),

  vodDownloadEnqueueSeason: (episodes: SeasonEpisodeDescriptor[]) =>
    invoke<SeasonEnqueueResult>('vod_download_enqueue_season', { episodes }),

  vodDownloadPauseSeason: (sourceId: string, seriesName: string, seasonNumber: number) =>
    invoke<void>('vod_download_pause_season', { sourceId, seriesName, seasonNumber }),

  vodDownloadResumeSeason: (sourceId: string, seriesName: string, seasonNumber: number) =>
    invoke<void>('vod_download_resume_season', { sourceId, seriesName, seasonNumber }),

  vodDownloadCancelSeason: (sourceId: string, seriesName: string, seasonNumber: number) =>
    invoke<void>('vod_download_cancel_season', { sourceId, seriesName, seasonNumber }),

  vodDownloadPause: (id: string) => invoke<void>('vod_download_pause', { id }),

  vodDownloadResume: (id: string) => invoke<void>('vod_download_resume', { id }),

  vodDownloadCancel: (id: string) => invoke<void>('vod_download_cancel', { id }),

  vodDownloadList: () => invoke<DownloadItem[]>('vod_download_list'),

  vodDownloadDelete: (id: string) => invoke<void>('vod_download_delete', { id }),

  openDownloadsFolder: () => invoke<void>('open_downloads_folder'),

  listSmartCollections: () => invoke<SmartCollection[]>('list_smart_collections'),

  saveSmartCollection: (params: {
    id?: string | null;
    name: string;
    rulesJson: string;
    sortOrder?: number | null;
  }) =>
    invoke<SmartCollection>('save_smart_collection', {
      id: params.id ?? null,
      name: params.name,
      rulesJson: params.rulesJson,
      sortOrder: params.sortOrder ?? null,
    }),

  deleteSmartCollection: (id: string) =>
    invoke<boolean>('delete_smart_collection', { id }),

  evaluateSmartCollection: (params: {
    id: string;
    providerId?: string | null;
    limit?: number | null;
  }) =>
    invoke<SmartCollectionChannel[]>('evaluate_smart_collection', {
      id: params.id,
      providerId: params.providerId ?? null,
      limit: params.limit ?? null,
    }),

  getChannelTelemetry: (providerId: string, remoteIds: string[]) =>
    invoke<ChannelTelemetry[]>('get_channel_telemetry', { providerId, remoteIds }),

  listMatchCandidates: (params?: { statusFilter?: string; limit?: number }) =>
    invoke<MatchCandidateDto[]>('list_match_candidates', {
      statusFilter: params?.statusFilter ?? 'pending',
      limit: params?.limit ?? 200,
    }),

  resolveMatchCandidate: (candidateId: string, action: 'accept' | 'reject') =>
    invoke<MatchCandidateDto>('resolve_match_candidate', { candidateId, action }),

  mergeChannels: (sourceProviderChannelId: string, targetCanonicalChannelId: string) =>
    invoke<string>('merge_channels', {
      sourceProviderChannelId,
      targetCanonicalChannelId,
    }),

  unmergeChannel: (providerChannelId: string) =>
    invoke<string>('unmerge_channel', { providerChannelId }),

  pinSource: (canonicalChannelId: string, providerChannelId: string | null) =>
    invoke<void>('pin_source', { canonicalChannelId, providerChannelId }),

  runChannelMatcher: (allowUntaggedAutoExact = false) =>
    invoke<MatchRunSummary>('run_channel_matcher', { allowUntaggedAutoExact }),

  listLinkedGroups: (limit = 150) =>
    invoke<LinkedGroupDto[]>('list_linked_groups', { limit }),

  getCanonicalChannel: (providerId: string, remoteId: string) =>
    invoke<ChannelItem | null>('get_canonical_channel', { providerId, remoteId }),

  switchChannelFeed: (params: {
    providerId: string;
    remoteId: string;
    cmd: string;
    title: string;
    forceVlc?: boolean;
  }) =>
    invoke<PlaybackResolution>('switch_channel_feed', {
      providerId: params.providerId,
      remoteId: params.remoteId,
      cmd: params.cmd,
      title: params.title,
      forceVlc: params.forceVlc ?? null,
    }),

  failoverSwitchChannel: (params: {
    providerId: string;
    remoteId: string;
    triedProviderChannelIds: string[];
    errorMsg?: string | null;
  }) =>
    invoke<FailoverSwitchedPayload | null>('failover_switch_channel', {
      providerId: params.providerId,
      remoteId: params.remoteId,
      triedProviderChannelIds: params.triedProviderChannelIds,
      errorMsg: params.errorMsg ?? null,
    }),

  listUnifiedCategories: (
    providerId: string,
    scope: CategoryScope,
    includeHidden = false
  ) =>
    invoke<UnifiedCategorySummary[]>('list_unified_categories', {
      providerId,
      scope,
      includeHidden,
    }),

  listProviderCategories: (providerId: string, scope: CategoryScope) =>
    invoke<ProviderCategoryRow[]>('list_provider_categories', {
      providerId,
      scope,
    }),

  listUnifiedCategoryChannels: (canonicalCategoryId: number) =>
    invoke<ChannelItem[]>('list_unified_category_channels', {
      canonicalCategoryId,
    }),

  mergeCategories: (sourceIds: number[], targetCanonicalCategoryId: number) =>
    invoke<number>('merge_categories', {
      sourceIds,
      targetCanonicalCategoryId,
    }),

  renameCanonicalCategory: (id: number, displayName: string) =>
    invoke<void>('rename_canonical_category', { id, displayName }),

  setCategoryHidden: (id: number, isCanonical: boolean, hidden: boolean) =>
    invoke<void>('set_category_hidden', { id, isCanonical, hidden }),

  createCustomCategory: (
    providerId: string,
    scope: CategoryScope,
    displayName: string
  ) =>
    invoke<UnifiedCategorySummary>('create_custom_category', {
      providerId,
      scope,
      displayName,
    }),

  assignChannelCategory: (canonicalId: string, canonicalCategoryId: number | null) =>
    invoke<void>('assign_channel_category', {
      canonicalId,
      canonicalCategoryId,
    }),

  resyncAutoCategories: (providerId: string, scope: CategoryScope) =>
    invoke<number>('resync_auto_categories', { providerId, scope }),

  getGroupingSettings: () =>
    invoke<GroupingSettings>('get_grouping_settings'),

  setGroupingSettings: (params: {
    channelMergingEnabled?: boolean | null;
    categoryUnificationEnabled?: boolean | null;
  }) =>
    invoke<GroupingSettings>('set_grouping_settings', {
      channelMergingEnabled: params.channelMergingEnabled ?? null,
      categoryUnificationEnabled: params.categoryUnificationEnabled ?? null,
    }),

  unmergeAllChannels: (providerId?: string | null) =>
    invoke<UnmergeSummary>('unmerge_all_channels', {
      providerId: providerId ?? null,
    }),

  unmergeAllCategories: (providerId?: string | null, scope?: CategoryScope | null) =>
    invoke<UnmergeSummary>('unmerge_all_categories', {
      providerId: providerId ?? null,
      scope: scope ?? null,
    }),

  listEpgSources: () => invoke<EpgSourceDto[]>('list_epg_sources'),

  addEpgSource: (params: {
    name: string;
    sourceType: EpgSourceType;
    location: string;
    priority?: number;
    tzOffsetMin?: number;
  }) =>
    invoke<EpgSourceDto>('add_epg_source', {
      name: params.name,
      sourceType: params.sourceType,
      location: params.location,
      priority: params.priority ?? 100,
      tzOffsetMin: params.tzOffsetMin ?? 0,
    }),

  updateEpgSource: (params: {
    id: string;
    name?: string | null;
    location?: string | null;
    enabled?: boolean | null;
    priority?: number | null;
    tzOffsetMin?: number | null;
  }) =>
    invoke<EpgSourceDto>('update_epg_source', {
      id: params.id,
      name: params.name ?? null,
      location: params.location ?? null,
      enabled: params.enabled ?? null,
      priority: params.priority ?? null,
      tzOffsetMin: params.tzOffsetMin ?? null,
    }),

  deleteEpgSource: (id: string) => invoke<boolean>('delete_epg_source', { id }),

  refreshEpgSource: (id: string) =>
    invoke<EpgImportStats>('refresh_epg_source', { id }),

  refreshAllEpgSources: () => invoke<EpgImportStats[]>('refresh_all_epg_sources'),

  searchEpgChannels: (query: string, sourceIdOpt?: string | null, limit = 50) =>
    invoke<EpgChannelSearchHit[]>('search_epg_channels', {
      query,
      sourceIdOpt: sourceIdOpt ?? null,
      limit,
    }),

  setChannelEpgOverride: (
    providerId: string,
    channelKey: string,
    sourceId: string,
    xmltvId: string
  ) =>
    invoke<void>('set_channel_epg_override', {
      providerId,
      channelKey,
      sourceId,
      xmltvId,
    }),

  clearChannelEpgOverride: (providerId: string, channelKey: string) =>
    invoke<boolean>('clear_channel_epg_override', {
      providerId,
      channelKey,
    }),

  getEpgGrid: (params: EpgGridParams, providerId?: string | null) =>
    invoke<EpgGridResponse>('get_epg_grid', {
      params,
      providerId: providerId ?? null,
    }),

  getEpgProgramDetail: (sourceId: string, programId: number) =>
    invoke<EpgProgramDetail | null>('get_epg_program_detail', {
      sourceId,
      programId,
    }),
};

export function formatResolutionBadge(
  telemetry: Pick<ChannelTelemetry, 'height' | 'fps' | 'is_fake_4k' | 'status'> | undefined
): { label: string; isFake4k: boolean } | null {
  if (!telemetry || telemetry.status !== 'alive' || !telemetry.height || telemetry.height <= 0) {
    return null;
  }
  if (telemetry.is_fake_4k) {
    return { label: 'Fake 4K', isFake4k: true };
  }
  const h = telemetry.height;
  const base =
    h >= 2100 ? '2160p' : h >= 1060 ? '1080p' : h >= 700 ? '720p' : h >= 540 ? '576p' : `${h}p`;
  const roundedFps = telemetry.fps && telemetry.fps >= 45 ? Math.round(telemetry.fps) : null;
  return {
    label: roundedFps ? `${base}${roundedFps}` : base,
    isFake4k: false,
  };
}

export function parseExpiryTimestampMs(expiresAt: string | null | undefined): number | null {
  if (!expiresAt) return null;
  const trimmed = expiresAt.trim();
  if (
    !trimmed ||
    trimmed.toLowerCase() === 'null' ||
    trimmed.toLowerCase() === 'none' ||
    trimmed.toLowerCase() === 'n/a' ||
    trimmed.toLowerCase() === 'unlimited' ||
    trimmed === '0' ||
    trimmed === '-1' ||
    trimmed.startsWith('0000-00-00') ||
    trimmed.startsWith('1970-01-01')
  ) {
    return null;
  }

  if (/^\d+$/.test(trimmed)) {
    let ts = Number(trimmed);
    if (!Number.isFinite(ts) || ts <= 0) return null;
    if (ts < 10_000_000_000) ts *= 1000;
    return ts;
  }

  const normalized = /^\d{4}-\d{2}-\d{2} \d{2}:\d{2}(:\d{2})?$/.test(trimmed)
    ? `${trimmed.replace(' ', 'T')}Z`
    : trimmed.replace(' UTC', 'Z').replace(' ', 'T');
  const parsed = Date.parse(normalized);
  if (!Number.isNaN(parsed) && parsed > 0) return parsed;

  const fallback = Date.parse(trimmed);
  return !Number.isNaN(fallback) && fallback > 0 ? fallback : null;
}

export function formatExpiryDisplay(expiresAt: string | null | undefined): string {
  const ts = parseExpiryTimestampMs(expiresAt);
  if (ts === null) return 'N/A';
  try {
    return new Date(ts).toLocaleDateString(undefined, {
      year: 'numeric',
      month: 'short',
      day: 'numeric',
    });
  } catch {
    return expiresAt?.trim() || 'N/A';
  }
}

export function formatDaysRemaining(expiresAt: string | null | undefined): string | null {
  const ts = parseExpiryTimestampMs(expiresAt);
  if (ts === null) return null;
  const diffDays = Math.ceil((ts - Date.now()) / (1000 * 60 * 60 * 24));
  if (diffDays < 0) return 'Expired';
  if (diffDays === 0) return 'Expires today';
  return `${diffDays}d left`;
}

export function formatOffsetLabel(minutes: number): string {
  if (minutes === 0) return '0h';
  const sign = minutes > 0 ? '+' : '-';
  const abs = Math.abs(minutes);
  const hrs = Math.floor(abs / 60);
  const mins = abs % 60;
  return mins === 0 ? `${sign}${hrs}h` : `${sign}${hrs}h${mins}m`;
}

const ADULT_CATEGORY_RE = /\b(adult|xxx|18\+|erotic|porn)\b/i;

export function applyCategoryPrefsFrontend(
  categories: CategoryItem[],
  prefs: CategoryPref[]
): CategoryItem[] {
  if (prefs.length === 0) return categories;
  const prefMap = new Map(prefs.map((p) => [p.category_id, p]));
  return categories
    .map((c, idx) => ({ c, idx, pref: prefMap.get(c.id) }))
    .filter((entry) => entry.c.id === '*' || !entry.pref?.hidden)
    .sort((a, b) => {
      if (a.c.id === '*') return -1;
      if (b.c.id === '*') return 1;
      const oa = a.pref?.sort_order ?? 100000 + a.idx;
      const ob = b.pref?.sort_order ?? 100000 + b.idx;
      return oa - ob || a.idx - b.idx;
    })
    .map((entry) => entry.c);
}

export function isCategoryPinProtected(
  category: CategoryItem,
  prefs: CategoryPref[],
  pinEnabled: boolean
): boolean {
  if (!pinEnabled || category.id === '*') return false;
  const pref = prefs.find((p) => p.category_id === category.id);
  if (pref) return pref.pin_protected;
  return ADULT_CATEGORY_RE.test(category.title);
}