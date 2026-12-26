<script lang="ts">
  import { onDestroy, tick, untrack } from 'svelte';
  import { listen, type UnlistenFn } from '@tauri-apps/api/event';
  import {
    Search,
    Play,
    ExternalLink,
    Star,
    Clock,
    RefreshCw,
    Tv,
    Minus,
    Plus,
    X,
    Copy,
    Disc,
    Square,
    History,
    SlidersHorizontal,
    Lock,
    Unlock,
    Sparkles,
    GitMerge,
  } from 'lucide-svelte';
  import {
    api,
    applyCategoryPrefsFrontend,
    formatOffsetLabel,
    formatResolutionBadge,
    isCategoryPinProtected,
    markImageFailed,
    pruneRecord,
    pruneSlotMap,
    trackThumbnailUrl,
  } from '../api';
  import {
    canonicalIdFor as canonicalIdOf,
    channelIdentityKey,
    dedupeChannelRows,
    isChannelRowActive,
    isChannelRowSelected,
    providerChannelIdFor,
  } from '../channelIdentity';
  import type {
    AppSettings,
    CategoryItem,
    CategoryPref,
    CategoryViewMode,
    ChannelEpgSummary,
    ChannelFeedDto,
    ChannelItem,
    ChannelTelemetry,
    EpgProgram,
    FailoverSwitchedPayload,
    FavoriteItem,
    PortalProfile,
    RecordingEntry,
    SmartCollection,
    UnifiedCategorySummary,
    UnmergeSummary,
  } from '../types';
  import VirtualList from './VirtualList.svelte';
  import MiniPlayer from './MiniPlayer.svelte';
  import CategoryManagerModal from './CategoryManagerModal.svelte';
  import UnifiedCategoryManagerModal from './UnifiedCategoryManagerModal.svelte';
  import DuplicateReviewModal from './DuplicateReviewModal.svelte';
  import PinModal from './PinModal.svelte';

  const CATEGORY_MODE_STORAGE_KEY = 'stalkerpulse.categoryViewMode';

  function readInitialCategoryMode(): CategoryViewMode {
    try {
      return localStorage.getItem(CATEGORY_MODE_STORAGE_KEY) === 'unified'
        ? 'unified'
        : 'provider';
    } catch {
      return 'provider';
    }
  }

  interface Props {
    portal: PortalProfile;
    portals?: PortalProfile[];
    favorites: FavoriteItem[];
    defaultToVlc: boolean;
    channelMergingEnabled?: boolean;
    categoryUnificationEnabled?: boolean;
    onSettingsUpdated?: (s: AppSettings) => void;
    onToggleFavorite: (item: FavoriteItem) => void;
    onOffsetUpdated: (newMinutes: number) => void;
    onNotify: (msg: string, isError?: boolean) => void;
  }

  let {
    portal,
    portals,
    favorites,
    defaultToVlc: _defaultToVlc,
    channelMergingEnabled = true,
    categoryUnificationEnabled = true,
    onSettingsUpdated,
    onToggleFavorite,
    onOffsetUpdated,
    onNotify,
  }: Props = $props();

  let categoryViewMode: CategoryViewMode = $state(readInitialCategoryMode());
  let skipNextDupCloseReload = false;
  let unifiedCategories: UnifiedCategorySummary[] = $state([]);
  let selectedUnifiedCategoryId: number | null = $state(null);
  let unifiedCatManagerOpen = $state(false);
  let loadingUnifiedCategories = $state(false);
  let loadingCategories = $state(false);
  let categoryError: string | null = $state(null);
  let modeRequestId = 0;

  let categories: CategoryItem[] = $state([]);
  let categoryPrefs: CategoryPref[] = $state([]);
  let pinEnabled = $state(false);
  let pinUnlocked = $state(false);
  let pendingUnlockCatId: string | null = $state(null);
  let pinModalOpen = $state(false);
  let catManagerOpen = $state(false);
  let dupReviewOpen = $state(false);
  let pendingDupCount = $state(0);
  let favoritesOnly = $state(false);
  let smartCollections: SmartCollection[] = $state([]);
  let activeSmartCollectionId: string | null = $state(null);
  let telemetryByChannelId: Record<string, ChannelTelemetry> = $state({});
  let unlistenTelemetry: UnlistenFn | null = null;
  let unlistenFailover: UnlistenFn | null = null;
  let categoryFilter = $state('');
  let selectedCategoryId = $state('*');
  let channelSearch = $state('');
  let debouncedSearch = $state('');
  let searchError: string | null = $state(null);

  let channelSlots: Record<number, ChannelItem> = $state({});
  let pageRanges: Array<{ page: number; start: number; end: number }> = [];
  let loadedCount = $state(0);
  let totalChannels = $state(0);
  let currentPage = $state(0);
  let hasMore = $state(true);
  let loadingPage = $state(false);
  let requestId = 0;
  const hydratingPages = new Set<number>();
  const seenChannelKeys = new Set<string>();
  let lastMergingEnabled = untrack(() => channelMergingEnabled);

  let selectedChannel: ChannelItem | null = $state(null);
  let selectedEpg: ChannelEpgSummary | null = $state(null);
  let batchEpg: Record<string, ChannelEpgSummary> = $state({});
  let brokenLogoUrls: Record<string, boolean> = $state({});

  function getDisplayLogoUrl(url: string | null | undefined): string | null {
    if (!url || brokenLogoUrls[url]) return null;
    return trackThumbnailUrl(url);
  }

  function handleLogoError(url: string | null | undefined) {
    if (!url) return;
    markImageFailed(url);
    brokenLogoUrls = { ...brokenLogoUrls, [url]: true };
  }
  let loadingEpg = $state(false);
  let nowTick = $state(Math.floor(Date.now() / 1000));

  let miniPlayerStreamUrl: string | null = $state(null);
  let miniPlayerBackupUrls: string[] = $state([]);
  let miniPlayerTitle = $state('');
  let activeLiveChannel: ChannelItem | null = $state(null);
  let activeLiveProviderId = $state('');
  let activeCanonicalId: string | null = $state(null);
  let activeCanonicalName = $state('');
  let activeFeeds: ChannelFeedDto[] = $state([]);
  let activeFeedProviderChannelId: string | null = $state(null);
  let switchingFeed = $state(false);
  let activeFailoverTriedIds: string[] = [];
  let playbackBusy = $state(false);
  let copyingUrl = $state(false);
  let activeRecording: RecordingEntry | null = $state(null);
  let recBusy = $state(false);
  let recTimer: ReturnType<typeof setInterval> | null = null;
  let miniPlayerRef: ReturnType<typeof MiniPlayer> | undefined = $state();
  let virtualListRef: ReturnType<typeof VirtualList<ChannelItem>> | undefined = $state();

  let searchTimer: ReturnType<typeof setTimeout> | null = null;
  let hoverEpgTimer: ReturnType<typeof setTimeout> | null = null;
  let visibleEpgTimer: ReturnType<typeof setTimeout> | null = null;
  let epgChannelSeq = 0;

  const epgTickInterval = setInterval(() => {
    nowTick = Math.floor(Date.now() / 1000);
  }, 15_000);

  let visibleCategories = $derived(applyCategoryPrefsFrontend(categories, categoryPrefs));

  let filteredCategories = $derived(
    visibleCategories.filter((c) => {
      if (c.id !== '*' && c.count !== null && c.count === 0) return false;
      return c.title.toLowerCase().includes(categoryFilter.trim().toLowerCase());
    })
  );

  let filteredUnifiedCategories = $derived(
    unifiedCategories.filter((c) =>
      c.display_name.toLowerCase().includes(categoryFilter.trim().toLowerCase())
    )
  );

  let allPortals = $derived(portals && portals.length > 0 ? portals : [portal]);

  function canonicalIdFor(ch: ChannelItem | null | undefined): string {
    return canonicalIdOf(ch, portal.id);
  }

  function warnDuplicateBatch(source: string, dupKeys: string[]) {
    if (import.meta.env.DEV && dupKeys.length > 0) {
      console.warn(
        `[LiveTvView] Duplicate channel IDs arrived from IPC (${source}, merging=${channelMergingEnabled}):`,
        dupKeys
      );
    }
  }

  function registerUniqueRows(
    rows: ChannelItem[],
    source: string,
    existingKeys?: Set<string>
  ): ChannelItem[] {
    const res = dedupeChannelRows(rows, portal.id, channelMergingEnabled, existingKeys);
    warnDuplicateBatch(source, res.duplicateKeysInBatch);
    return res.items;
  }

  function feedCountFor(ch: ChannelItem): number {
    return ch.feed_count ?? (ch.feeds?.length || 1);
  }

  function formatPlayerHeader(canonName: string, feeds: ChannelFeedDto[], activePcId: string | null): string {
    if (channelMergingEnabled && feeds.length >= 2) {
      const idx = Math.max(0, feeds.findIndex((f) => f.provider_channel_id === activePcId));
      const f = feeds[idx];
      const num = f.display_number || f.remote_id;
      return `${canonName} • Feed ${idx + 1}/${feeds.length} (#${num})`;
    }
    const f = feeds.find((item) => item.provider_channel_id === activePcId) ?? feeds[0];
    if (f) {
      const num = f.display_number || f.remote_id;
      return `${num ? `${num} - ` : ''}${canonName}`;
    }
    return canonName;
  }

  function rowResBadgeFor(ch: ChannelItem): { label: string; isFake4k: boolean } | null {
    const liveTel = telemetryByChannelId[ch.id];
    if (liveTel && liveTel.status === 'alive' && liveTel.height && liveTel.height > 0) {
      return formatResolutionBadge(liveTel);
    }
    if (ch.best_resolution_label) {
      return { label: ch.best_resolution_label, isFake4k: Boolean(ch.best_is_fake_4k) };
    }
    return null;
  }

  function isChannelFavorite(ch: ChannelItem): boolean {
    if (favoriteIds.has(ch.id)) return true;
    if (!channelMergingEnabled) return false;
    const cid = canonicalIdFor(ch);
    if (cid && favoriteIds.has(cid)) return true;
    if (ch.feeds && ch.feeds.some((f) => favoriteIds.has(f.remote_id))) return true;
    return false;
  }

  let favoriteIds = $derived(
    new Set(
      favorites
        .filter((f) => f.portal_id === portal.id && f.kind === 'live')
        .map((f) => f.item_id)
    )
  );

  $effect(() => {
    const _pid = portal.id;
    untrack(() => {
      initLiveTv();
    });
  });

  // If Category Unification is turned off while in Unified mode, pause cleanly onto By Provider.
  $effect(() => {
    if (!categoryUnificationEnabled && categoryViewMode === 'unified') {
      untrack(() => {
        void forceProviderMode();
      });
    }
  });

  // Immediately clear stale cached rows and reload when channel_merging_enabled toggles externally
  // (e.g. from SettingsView) so old-mode rows never linger or render with mismatched keys.
  $effect(() => {
    const enabled = channelMergingEnabled;
    if (enabled === lastMergingEnabled) return;
    lastMergingEnabled = enabled;
    untrack(() => {
      ++requestId;
      resetListState();
      if (activeLiveChannel) {
        miniPlayerTitle = formatPlayerHeader(
          activeCanonicalName || activeLiveChannel.name,
          enabled ? activeFeeds : [],
          activeFeedProviderChannelId
        );
      }
      void reloadCurrentChannelView();
    });
  });

  async function reloadCurrentChannelView() {
    if (favoritesOnly) {
      await loadFavoritesList();
      return;
    }
    if (activeSmartCollectionId) {
      const col = smartCollections.find((c) => c.id === activeSmartCollectionId);
      if (col) {
        await evaluateAndPopulateSmartCollection(col);
        return;
      }
    }
    if (categoryViewMode === 'unified' && selectedUnifiedCategoryId !== null) {
      const cat = unifiedCategories.find((c) => c.id === selectedUnifiedCategoryId);
      if (cat) {
        await selectUnifiedCategory(cat);
        return;
      }
    }
    await resetAndLoad(effectiveCategory(), debouncedSearch);
  }

  void listen<ChannelTelemetry>('catalog://telemetry-updated', (event) => {
    const t = event.payload;
    if (!t) return;
    if (t.provider_id === portal.id) {
      telemetryByChannelId = { ...telemetryByChannelId, [t.remote_id]: t };
    }
    // Keep active feed list resolution metadata in sync when passive probing completes.
    if (activeFeeds.some((f) => f.provider_channel_id === t.provider_channel_id)) {
      activeFeeds = activeFeeds.map((f) =>
        f.provider_channel_id === t.provider_channel_id
          ? {
              ...f,
              status: t.status,
              probed_width: t.width,
              probed_height: t.height,
              fps: t.fps,
              consecutive_failures: t.consecutive_failures,
              cooldown_until: t.cooldown_until,
              is_fake_4k: t.is_fake_4k,
            }
          : f
      );
    }
  }).then((fn) => {
    unlistenTelemetry = fn;
  });

  void listen<FailoverSwitchedPayload>('channel://failover-switched', (event) => {
    const p = event.payload;
    if (!p || !activeCanonicalId || p.canonical_channel_id !== activeCanonicalId) return;
    activeFeedProviderChannelId = p.to_provider_channel_id;
    activeLiveProviderId = p.to_provider_id;
    if (!activeFailoverTriedIds.includes(p.to_provider_channel_id)) {
      activeFailoverTriedIds = [...activeFailoverTriedIds, p.to_provider_channel_id];
    }
    miniPlayerTitle = formatPlayerHeader(activeCanonicalName, activeFeeds, p.to_provider_channel_id);
    if (activeLiveChannel) {
      activeLiveChannel = {
        ...activeLiveChannel,
        id: p.to_remote_id,
        cmd: p.to_cmd,
      };
    }
  }).then((fn) => {
    unlistenFailover = fn;
  });

  onDestroy(() => {
    unlistenTelemetry?.();
    unlistenTelemetry = null;
    unlistenFailover?.();
    unlistenFailover = null;
    clearInterval(epgTickInterval);
    if (searchTimer) clearTimeout(searchTimer);
    if (hoverEpgTimer) clearTimeout(hoverEpgTimer);
    if (visibleEpgTimer) clearTimeout(visibleEpgTimer);
    if (recTimer) clearInterval(recTimer);
    miniPlayerRef?.destroyPlayer();
    miniPlayerStreamUrl = null;
    miniPlayerBackupUrls = [];
    activeLiveChannel = null;
    api.cancelCatalogRequests('live').catch(() => {});
  });

  function computeEpgProgress(prog: EpgProgram, nowSec: number): number {
    if (nowSec >= prog.end_ts) return 100;
    if (nowSec <= prog.start_ts) return 0;
    const span = Math.max(1, prog.end_ts - prog.start_ts);
    return Math.min(100, Math.max(0, ((nowSec - prog.start_ts) / span) * 100));
  }

  function effectiveCategory(): string {
    return debouncedSearch ? '*' : selectedCategoryId;
  }

  function handleSearchInput(e: Event) {
    const q = (e.currentTarget as HTMLInputElement).value;
    channelSearch = q;
    favoritesOnly = false;
    activeSmartCollectionId = null;
    searchError = null;
    if (searchTimer) {
      clearTimeout(searchTimer);
      searchTimer = null;
    }

    const trimmed = q.trim();
    if (!trimmed) {
      if (debouncedSearch !== '') {
        debouncedSearch = '';
        if (categoryViewMode === 'unified' && selectedUnifiedCategoryId !== null) {
          const activeCat = unifiedCategories.find((c) => c.id === selectedUnifiedCategoryId);
          if (activeCat) {
            void selectUnifiedCategory(activeCat);
          } else {
            resetListState();
          }
        } else {
          resetAndLoad(selectedCategoryId, '');
        }
      }
      return;
    }

    searchTimer = setTimeout(() => {
      searchTimer = null;
      debouncedSearch = trimmed;
      resetAndLoad('*', trimmed);
    }, 300);
  }

  function clearSearch() {
    if (searchTimer) {
      clearTimeout(searchTimer);
      searchTimer = null;
    }
    channelSearch = '';
    searchError = null;
    activeSmartCollectionId = null;
    if (debouncedSearch !== '') {
      debouncedSearch = '';
      if (categoryViewMode === 'unified' && selectedUnifiedCategoryId !== null) {
        const activeCat = unifiedCategories.find((c) => c.id === selectedUnifiedCategoryId);
        if (activeCat) {
          void selectUnifiedCategory(activeCat);
        } else {
          resetListState();
        }
      } else {
        resetAndLoad(selectedCategoryId, '');
      }
    }
  }

  async function initLiveTv() {
    favoritesOnly = false;
    activeSmartCollectionId = null;
    telemetryByChannelId = {};
    if (searchTimer) {
      clearTimeout(searchTimer);
      searchTimer = null;
    }
    selectedCategoryId = '*';
    selectedUnifiedCategoryId = null;
    unifiedCategories = [];
    categoryError = null;
    channelSearch = '';
    debouncedSearch = '';
    const useUnified = categoryUnificationEnabled && categoryViewMode === 'unified';
    if (!categoryUnificationEnabled && categoryViewMode === 'unified') {
      categoryViewMode = 'provider';
    }
    const modeSeq = ++modeRequestId;
    const seq = ++requestId;
    resetListState();

    try {
      await Promise.all([
        api.getLiveCategories().then((cats) => {
          if (seq === requestId) categories = cats;
        }),
        api.getCategoryPrefs(portal.id, 'live').then((prefs) => {
          if (seq === requestId) categoryPrefs = prefs;
        }),
        api.hasParentalPin().then((has) => {
          if (seq === requestId) pinEnabled = has;
        }),
        api.listSmartCollections().then((cols) => {
          if (seq === requestId) smartCollections = cols;
        }).catch(() => {}),
        api.listMatchCandidates({ statusFilter: 'pending', limit: 200 }).then((cands) => {
          if (seq === requestId) {
            pendingDupCount = cands.filter((c) => c.source_provider_id === portal.id).length;
          }
        }).catch(() => {}),
        useUnified
          ? loadUnifiedCategories(true, modeSeq)
          : fetchLivePage(1, true, seq, '*', ''),
      ]);
    } catch (err) {
      if (seq === requestId) {
        const msg = String(err);
        categoryError = msg;
        onNotify(msg, true);
      }
    }
  }

  async function loadUnifiedCategories(
    loadSelectedChannels = false,
    expectedModeSeq = ++modeRequestId
  ) {
    loadingUnifiedCategories = true;
    categoryError = null;
    try {
      const cats = await api.listUnifiedCategories(portal.id, 'live', false);
      if (expectedModeSeq !== modeRequestId || categoryViewMode !== 'unified') {
        return;
      }
      unifiedCategories = cats;
      if (loadSelectedChannels) {
        const current = cats.find((c) => c.id === selectedUnifiedCategoryId) ?? cats[0] ?? null;
        if (current) {
          await selectUnifiedCategory(current, expectedModeSeq);
        } else {
          selectedUnifiedCategoryId = null;
          resetListState();
        }
      } else if (
        selectedUnifiedCategoryId !== null &&
        !cats.some((c) => c.id === selectedUnifiedCategoryId)
      ) {
        selectedUnifiedCategoryId = null;
        if (!favoritesOnly && !activeSmartCollectionId) {
          resetListState();
        }
      }
    } catch (err) {
      if (expectedModeSeq === modeRequestId) {
        const msg = String(err);
        categoryError = msg;
        onNotify(`Failed to load unified categories: ${msg}`, true);
      }
    } finally {
      if (expectedModeSeq === modeRequestId) {
        loadingUnifiedCategories = false;
      }
    }
  }

  async function loadRawProviderCategories(expectedModeSeq: number) {
    loadingCategories = true;
    categoryError = null;
    try {
      const [cats, prefs] = await Promise.all([
        api.getLiveCategories(),
        api.getCategoryPrefs(portal.id, 'live'),
      ]);
      if (expectedModeSeq !== modeRequestId || categoryViewMode !== 'provider') {
        return null;
      }
      categories = cats;
      categoryPrefs = prefs;
      return cats;
    } catch (err) {
      if (expectedModeSeq === modeRequestId) {
        const msg = String(err);
        categoryError = msg;
        onNotify(`Failed to load provider categories: ${msg}`, true);
      }
      return null;
    } finally {
      if (expectedModeSeq === modeRequestId) {
        loadingCategories = false;
      }
    }
  }

  async function forceProviderMode() {
    categoryViewMode = 'provider';
    categoryError = null;
    loadingUnifiedCategories = false;
    selectedUnifiedCategoryId = null;
    unifiedCategories = [];
    const modeSeq = ++modeRequestId;
    ++requestId;
    api.cancelCatalogRequests('live').catch(() => {});
    favoritesOnly = false;
    activeSmartCollectionId = null;
    if (searchTimer) {
      clearTimeout(searchTimer);
      searchTimer = null;
    }
    channelSearch = '';
    debouncedSearch = '';
    categoryFilter = '';
    resetListState();
    const cats = await loadRawProviderCategories(modeSeq);
    if (modeSeq !== modeRequestId || categoryViewMode !== 'provider') return;
    const nextRawCat =
      cats && cats.some((c) => c.id === '*')
        ? '*'
        : cats?.[0]?.id ?? '*';
    selectedCategoryId = nextRawCat;
    await resetAndLoad(nextRawCat, '');
  }

  async function setCategoryViewMode(mode: CategoryViewMode) {
    if (mode === 'unified' && !categoryUnificationEnabled) {
      return;
    }
    if (categoryViewMode === mode) return;
    categoryViewMode = mode;
    categoryError = null;
    try {
      localStorage.setItem(CATEGORY_MODE_STORAGE_KEY, mode);
    } catch {}

    const modeSeq = ++modeRequestId;
    // Invalidate any in-flight channel/category requests from the previous mode immediately.
    ++requestId;
    api.cancelCatalogRequests('live').catch(() => {});

    favoritesOnly = false;
    activeSmartCollectionId = null;
    if (searchTimer) {
      clearTimeout(searchTimer);
      searchTimer = null;
    }
    channelSearch = '';
    debouncedSearch = '';
    categoryFilter = '';
    resetListState();

    if (mode === 'unified') {
      loadingCategories = false;
      selectedCategoryId = '*';
      await loadUnifiedCategories(true, modeSeq);
    } else {
      loadingUnifiedCategories = false;
      selectedUnifiedCategoryId = null;
      const cats = await loadRawProviderCategories(modeSeq);
      if (modeSeq !== modeRequestId || categoryViewMode !== 'provider') return;
      const nextRawCat =
        cats && cats.some((c) => c.id === '*')
          ? '*'
          : cats?.[0]?.id ?? '*';
      selectedCategoryId = nextRawCat;
      await resetAndLoad(nextRawCat, '');
    }
  }

  async function handleToggleCategoryUnification(enabled: boolean) {
    const updated = await api.setGroupingSettings({ categoryUnificationEnabled: enabled });
    const full = await api.getPersistedState().catch(() => null);
    if (full) {
      onSettingsUpdated?.({
        ...full.settings,
        channel_merging_enabled: updated.channel_merging_enabled,
        category_unification_enabled: updated.category_unification_enabled,
      });
    }
    onNotify(
      enabled
        ? 'Category Unification enabled'
        : 'Category Unification paused — using raw categories (saved merges kept)'
    );
    if (!enabled) {
      await forceProviderMode();
    } else {
      await setCategoryViewMode('unified');
    }
  }

  async function handleToggleChannelMerging(enabled: boolean) {
    // Clear stale cached rows immediately before switching modes.
    lastMergingEnabled = enabled;
    ++requestId;
    resetListState();
    const updated = await api.setGroupingSettings({ channelMergingEnabled: enabled });
    const full = await api.getPersistedState().catch(() => null);
    if (full) {
      onSettingsUpdated?.({
        ...full.settings,
        channel_merging_enabled: updated.channel_merging_enabled,
        category_unification_enabled: updated.category_unification_enabled,
      });
    }
    onNotify(
      enabled
        ? 'Channel Merging enabled'
        : 'Channel Merging paused — showing 1 row per channel (saved merges kept)'
    );
    if (activeLiveChannel) {
      miniPlayerTitle = formatPlayerHeader(
        activeCanonicalName || activeLiveChannel.name,
        enabled ? activeFeeds : [],
        activeFeedProviderChannelId
      );
    }
    await reloadCurrentChannelView();
  }

  async function handleUnmergeAllChannels(_summary: UnmergeSummary) {
    skipNextDupCloseReload = true;
    lastMergingEnabled = false;
    ++requestId;
    resetListState();
    const full = await api.getPersistedState().catch(() => null);
    if (full) {
      onSettingsUpdated?.({
        ...full.settings,
        channel_merging_enabled: false,
      });
    }
    pendingDupCount = 0;

    // Update currently playing channel header & hide Feed switcher WITHOUT stopping playback.
    if (activeLiveChannel) {
      const currentFeed = activeFeeds.find((f) => f.provider_channel_id === activeFeedProviderChannelId);
      const displayNum = currentFeed?.display_number || activeLiveChannel.number || activeLiveChannel.id;
      const cleanName = currentFeed?.raw_name || activeCanonicalName || activeLiveChannel.name;
      activeFeeds = [];
      activeCanonicalName = cleanName;
      miniPlayerTitle = displayNum ? `${displayNum} - ${cleanName}` : cleanName;
    }

    await reloadCurrentChannelView();
  }

  async function handleUnmergeAllCategories(_summary: UnmergeSummary) {
    const full = await api.getPersistedState().catch(() => null);
    if (full) {
      onSettingsUpdated?.({
        ...full.settings,
        category_unification_enabled: false,
      });
    }
    await forceProviderMode();
  }

  async function selectUnifiedCategory(
    cat: UnifiedCategorySummary,
    expectedModeSeq = modeRequestId
  ) {
    if (expectedModeSeq !== modeRequestId || categoryViewMode !== 'unified') {
      return;
    }
    favoritesOnly = false;
    activeSmartCollectionId = null;
    categoryError = null;
    if (searchTimer) {
      clearTimeout(searchTimer);
      searchTimer = null;
    }
    selectedUnifiedCategoryId = cat.id;
    channelSearch = '';
    debouncedSearch = '';
    const seq = ++requestId;
    resetListState();
    loadingPage = true;
    try {
      const rows = await api.listUnifiedCategoryChannels(cat.id);
      if (
        seq !== requestId ||
        expectedModeSeq !== modeRequestId ||
        categoryViewMode !== 'unified'
      ) {
        return;
      }
      const uniqueRows = registerUniqueRows(rows, 'list_unified_category_channels');
      const nextSlots: Record<number, ChannelItem> = {};
      uniqueRows.forEach((ch, idx) => {
        nextSlots[idx] = ch;
        const k = channelIdentityKey(ch, portal.id, channelMergingEnabled);
        if (k) seenChannelKeys.add(k);
      });
      channelSlots = nextSlots;
      loadedCount = uniqueRows.length;
      totalChannels = uniqueRows.length;
      hasMore = false;
      virtualListRef?.scrollToTop();
      if (uniqueRows.length > 0 && !selectedChannel) {
        selectChannel(uniqueRows[0]);
      }
      void refreshTelemetryForIds(uniqueRows.map((item) => item.id));
      scheduleVisibleEpg(0, Math.min(uniqueRows.length, 10));
    } catch (err) {
      if (seq === requestId && expectedModeSeq === modeRequestId) {
        const msg = String(err);
        categoryError = msg;
        onNotify(`Failed to load channels for "${cat.display_name}": ${msg}`, true);
      }
    } finally {
      if (seq === requestId) loadingPage = false;
    }
  }

  function resetListState() {
    channelSlots = {};
    pageRanges = [];
    hydratingPages.clear();
    seenChannelKeys.clear();
    loadedCount = 0;
    totalChannels = 0;
    currentPage = 0;
    hasMore = true;
    loadingPage = false;
    searchError = null;
    brokenLogoUrls = {};
  }

  async function resetAndLoad(catId: string, query: string) {
    const seq = ++requestId;
    resetListState();
    loadingPage = false;
    virtualListRef?.scrollToTop();
    await fetchLivePage(1, true, seq, catId, query);
  }

  async function selectCategory(catId: string) {
    const catObj = categories.find((c) => c.id === catId);
    if (catObj && isCategoryPinProtected(catObj, categoryPrefs, pinEnabled) && !pinUnlocked) {
      pendingUnlockCatId = catId;
      pinModalOpen = true;
      return;
    }
    favoritesOnly = false;
    activeSmartCollectionId = null;
    if (searchTimer) {
      clearTimeout(searchTimer);
      searchTimer = null;
    }
    selectedCategoryId = catId;
    channelSearch = '';
    debouncedSearch = '';
    await resetAndLoad(catId, '');
  }

  async function fetchLivePage(
    targetPage: number,
    isReset: boolean,
    seq: number,
    catId = effectiveCategory(),
    query = debouncedSearch
  ) {
    if (!isReset && (loadingPage || !hasMore)) return;
    loadingPage = true;
    try {
      const res = await api.getLiveChannelsPage({
        categoryId: catId,
        page: targetPage,
        search: query,
        reset: isReset,
      });

      if (res.cancelled || seq !== requestId) return;

      totalChannels = res.total_items;
      currentPage = res.page;
      const totalPages = Math.max(1, Math.ceil(res.total_items / Math.max(1, res.page_size)));
      hasMore = res.items.length > 0 && res.page < totalPages;

      if (isReset) {
        seenChannelKeys.clear();
      }
      const uniqueItems = registerUniqueRows(
        res.items,
        `get_live_channels_page(p=${res.page})`,
        isReset ? undefined : seenChannelKeys
      );

      const startOffset = isReset ? 0 : loadedCount;
      const nextSlots = isReset ? {} : { ...channelSlots };
      uniqueItems.forEach((item, idx) => {
        nextSlots[startOffset + idx] = item;
        const k = channelIdentityKey(item, portal.id, channelMergingEnabled);
        if (k) seenChannelKeys.add(k);
      });
      const endOffset = startOffset + uniqueItems.length;
      pageRanges = isReset
        ? [{ page: res.page, start: startOffset, end: endOffset }]
        : [...pageRanges, { page: res.page, start: startOffset, end: endOffset }];
      loadedCount = endOffset;
      channelSlots = pruneSlotMap(nextSlots, Math.max(0, endOffset - 1), 240);

      if (!selectedChannel && uniqueItems.length > 0) {
        selectChannel(uniqueItems[0]);
      }
      void refreshTelemetryForIds(uniqueItems.map((item) => item.id));
      scheduleVisibleEpg(startOffset, Math.min(endOffset, startOffset + 10));
    } catch (err) {
      if (seq === requestId) {
        const msg = String(err);
        if (query) {
          searchError = msg;
        }
        onNotify(msg, true);
      }
    } finally {
      if (seq === requestId) {
        loadingPage = false;
      }
    }
  }

  function loadMore() {
    if (!loadingPage && hasMore && loadedCount > 0) {
      fetchLivePage(currentPage + 1, false, requestId);
    }
  }

  function handleRangeChange(startIdx: number, endIdx: number) {
    if (loadedCount === 0) return;

    const missingPages = new Set<number>();
    const clampedEnd = Math.min(endIdx, loadedCount);
    for (let i = startIdx; i < clampedEnd; i++) {
      if (!channelSlots[i]) {
        const range = pageRanges.find((r) => i >= r.start && i < r.end);
        if (range && !hydratingPages.has(range.page)) {
          missingPages.add(range.page);
        }
      }
    }
    if (missingPages.size > 0) {
      hydrateMissingPages(Array.from(missingPages), startIdx, requestId);
    }

    scheduleVisibleEpg(startIdx, clampedEnd);
  }

  async function hydrateMissingPages(pages: number[], anchorIdx: number, seq: number) {
    const cat = effectiveCategory();
    const q = debouncedSearch;
    for (const p of pages) {
      hydratingPages.add(p);
      try {
        const res = await api.getLiveChannelsPage({
          categoryId: cat,
          page: p,
          search: q,
          reset: false,
        });
        if (res.cancelled || seq !== requestId) return;
        const range = pageRanges.find((r) => r.page === p);
        if (range) {
          const nextSlots = { ...channelSlots };
          const existingOtherKeys = new Set<string>();
          for (const [k, v] of Object.entries(nextSlots)) {
            const idxNum = Number(k);
            if (idxNum < range.start || idxNum >= range.end) {
              const idKey = channelIdentityKey(v, portal.id, channelMergingEnabled);
              if (idKey) existingOtherKeys.add(idKey);
            }
          }
          const uniqueItems = registerUniqueRows(
            res.items,
            `hydrateMissingPages(p=${p})`,
            existingOtherKeys
          );
          uniqueItems.forEach((item, idx) => {
            if (range.start + idx < range.end) {
              nextSlots[range.start + idx] = item;
            }
          });
          channelSlots = pruneSlotMap(nextSlots, anchorIdx, 240);
        }
      } catch {
      } finally {
        hydratingPages.delete(p);
      }
    }
  }

  function scheduleVisibleEpg(startIdx: number, endIdx: number) {
    if (visibleEpgTimer) clearTimeout(visibleEpgTimer);
    visibleEpgTimer = setTimeout(() => {
      refreshVisibleEpg(startIdx, endIdx);
    }, 300);
  }

  async function refreshVisibleEpg(startIdx: number, endIdx: number) {
    const ids: string[] = [];
    for (let i = startIdx; i < endIdx && ids.length < 10; i++) {
      const ch = channelSlots[i];
      if (ch && !batchEpg[ch.id]) {
        ids.push(ch.id);
      }
    }
    if (ids.length === 0) return;
    try {
      const summaries = await api.getBatchNowPlaying(ids);
      batchEpg = pruneRecord({ ...batchEpg, ...summaries }, 60);
    } catch {}
  }

  function scheduleHoverEpg(ch: ChannelItem) {
    if (batchEpg[ch.id]) return;
    if (hoverEpgTimer) clearTimeout(hoverEpgTimer);
    hoverEpgTimer = setTimeout(async () => {
      try {
        const summary = await api.getChannelEpg(ch.id, false);
        batchEpg = pruneRecord({ ...batchEpg, [ch.id]: summary }, 60);
      } catch {}
    }, 300);
  }

  async function selectChannel(ch: ChannelItem) {
    selectedChannel = ch;
    const seq = ++epgChannelSeq;
    loadingEpg = true;
    try {
      const summary = await api.getChannelEpg(ch.id, false);
      if (seq !== epgChannelSeq) return;
      selectedEpg = summary;
      batchEpg = pruneRecord({ ...batchEpg, [ch.id]: summary }, 60);
    } catch {
      if (seq === epgChannelSeq) selectedEpg = null;
    } finally {
      if (seq === epgChannelSeq) loadingEpg = false;
    }
  }

  async function stopActiveMiniPlayer() {
    const wasPlaying = Boolean(miniPlayerStreamUrl);
    miniPlayerRef?.destroyPlayer();
    miniPlayerStreamUrl = null;
    miniPlayerBackupUrls = [];
    activeLiveChannel = null;
    activeCanonicalId = null;
    activeCanonicalName = '';
    activeFeeds = [];
    activeFeedProviderChannelId = null;
    await tick();
    if (wasPlaying) {
      await new Promise((resolve) => setTimeout(resolve, 40));
    }
  }

  async function refreshChannelEntryInLists(providerId: string, remoteId: string) {
    try {
      const fresh = await api.getCanonicalChannel(providerId, remoteId);
      if (!fresh) return null;
      const freshCid = canonicalIdFor(fresh);
      const freshKey = channelMergingEnabled
        ? freshCid
        : providerChannelIdFor(fresh, providerId);
      const nextSlots = { ...channelSlots };
      let changed = false;
      for (const [k, v] of Object.entries(nextSlots)) {
        const slotKey = channelIdentityKey(v, portal.id, channelMergingEnabled);
        if (slotKey === freshKey) {
          nextSlots[Number(k)] = { ...fresh, category_id: v.category_id };
          changed = true;
        }
      }
      if (changed) channelSlots = nextSlots;
      if (selectedChannel && channelIdentityKey(selectedChannel, portal.id, channelMergingEnabled) === freshKey) {
        selectedChannel = { ...fresh, category_id: selectedChannel.category_id };
      }
      if (activeCanonicalId === freshCid) {
        activeFeeds = fresh.feeds ?? [];
        activeCanonicalName = fresh.name;
        miniPlayerTitle = formatPlayerHeader(activeCanonicalName, activeFeeds, activeFeedProviderChannelId);
      }
      return fresh;
    } catch {
      return null;
    }
  }

  export async function playChannelFromGuide(ch: ChannelItem) {
    selectedChannel = ch;
    await handlePlayChannel(ch);
  }

  async function handlePlayChannel(ch: ChannelItem, forceVlc?: boolean) {
    if (playbackBusy) return;
    playbackBusy = true;
    try {
      await stopActiveMiniPlayer();
      const orderedFeeds = ch.feeds ?? [];
      const primaryFeed = orderedFeeds[0] ?? null;
      const targetPid = primaryFeed?.provider_id ?? portal.id;
      const targetRid = primaryFeed?.remote_id ?? ch.id;
      const targetCmd = primaryFeed?.cmd ?? ch.cmd;
      const headerTitle = formatPlayerHeader(ch.name, orderedFeeds, primaryFeed?.provider_channel_id ?? null);

      const res =
        targetPid !== portal.id
          ? await api.switchChannelFeed({
              providerId: targetPid,
              remoteId: targetRid,
              cmd: targetCmd,
              title: headerTitle,
              forceVlc,
            })
          : await api.playMedia({
              mediaType: 'itv',
              itemId: targetRid,
              title: headerTitle,
              poster: ch.logo,
              cmd: targetCmd,
              forceVlc,
            });

      if (res.launched_vlc) {
        onNotify(`Launched "${ch.name}" in external player`);
      } else {
        if (res.vlc_error) onNotify(res.vlc_error, true);
        activeLiveChannel = { ...ch, id: targetRid, cmd: targetCmd };
        activeLiveProviderId = targetPid;
        activeCanonicalId = canonicalIdFor(ch);
        activeCanonicalName = ch.name;
        activeFeeds = orderedFeeds;
        activeFeedProviderChannelId = primaryFeed?.provider_channel_id ?? `${targetPid}::${targetRid}`;
        activeFailoverTriedIds = [];
        miniPlayerTitle = headerTitle;
        miniPlayerBackupUrls =
          res.direct_url && res.direct_url !== res.proxy_url ? [res.direct_url] : [];
        miniPlayerStreamUrl = res.proxy_url;
      }
    } catch (err) {
      onNotify(String(err), true);
    } finally {
      playbackBusy = false;
    }
  }

  async function handleSelectFeed(feed: ChannelFeedDto) {
    if (switchingFeed) return;
    if (feed.provider_channel_id === activeFeedProviderChannelId) return;
    switchingFeed = true;
    const prevProviderId = activeLiveProviderId || portal.id;
    const sameProvider = prevProviderId === feed.provider_id;
    const nextTitle = formatPlayerHeader(activeCanonicalName, activeFeeds, feed.provider_channel_id);
    try {
      const res = await api.switchChannelFeed({
        providerId: feed.provider_id,
        remoteId: feed.remote_id,
        cmd: feed.cmd,
        title: nextTitle,
        forceVlc: false,
      });
      activeFeedProviderChannelId = feed.provider_channel_id;
      activeLiveProviderId = feed.provider_id;
      activeLiveChannel = activeLiveChannel
        ? { ...activeLiveChannel, id: feed.remote_id, cmd: feed.cmd }
        : null;
      miniPlayerTitle = nextTitle;
      const extras = res.direct_url && res.direct_url !== res.proxy_url ? [res.direct_url] : [];
      miniPlayerBackupUrls = extras;
      await miniPlayerRef?.switchFeedInPlace(res.proxy_url, {
        backupUrls: extras,
        providerId: feed.provider_id,
        remoteId: feed.remote_id,
        stopFirst: sameProvider,
        delayMs: sameProvider ? 400 : 0,
      });
    } catch (err) {
      onNotify(`Failed to switch feed: ${String(err)}`, true);
    } finally {
      switchingFeed = false;
    }
  }

  async function handlePinFeed(feed: ChannelFeedDto) {
    if (!activeCanonicalId) return;
    const nextPin = feed.is_pinned ? null : feed.provider_channel_id;
    try {
      await api.pinSource(activeCanonicalId, nextPin);
      onNotify(
        nextPin
          ? `Pinned #${feed.display_number || feed.remote_id} as default feed`
          : 'Unpinned default feed'
      );
      await refreshChannelEntryInLists(feed.provider_id, feed.remote_id);
    } catch (err) {
      onNotify(String(err), true);
    }
  }

  async function handleOpenActiveFeedInVlc() {
    const activeFeed = activeFeeds.find((f) => f.provider_channel_id === activeFeedProviderChannelId);
    if (activeFeed) {
      try {
        const res = await api.switchChannelFeed({
          providerId: activeFeed.provider_id,
          remoteId: activeFeed.remote_id,
          cmd: activeFeed.cmd,
          title: formatPlayerHeader(activeCanonicalName, activeFeeds, activeFeed.provider_channel_id),
          forceVlc: true,
        });
        if (res.launched_vlc) {
          onNotify(`Launched feed #${activeFeed.display_number || activeFeed.remote_id} in VLC`);
        } else if (res.vlc_error) {
          onNotify(res.vlc_error, true);
        }
      } catch (err) {
        onNotify(String(err), true);
      }
      return;
    }
    if (selectedChannel) {
      await handlePlayChannel(selectedChannel, true);
    }
  }

  async function handleCopyStreamUrl(ch: ChannelItem) {
    if (copyingUrl || playbackBusy) return;
    copyingUrl = true;
    try {
      await stopActiveMiniPlayer();
      const url = await api.resolveStreamUrl({
        mediaType: 'itv',
        cmd: ch.cmd,
        channelId: ch.id,
      });
      await navigator.clipboard.writeText(url);
      onNotify(`Copied stream URL for "${ch.name}"`);
    } catch (err) {
      onNotify(String(err), true);
    } finally {
      copyingUrl = false;
    }
  }

  async function adjustEpgOffset(deltaMinutes: number) {
    const next = Math.max(-720, Math.min(720, portal.epg_offset_minutes + deltaMinutes));
    try {
      const saved = await api.updateEpgOffset(portal.id, next);
      onOffsetUpdated(saved);
      if (selectedChannel) {
        selectedEpg = await api.getChannelEpg(selectedChannel.id, false);
      }
    } catch (err) {
      onNotify(String(err), true);
    }
  }

  function handleFav(ch: ChannelItem) {
    // When merging is ON, match any linked feed/canonical id; when OFF, match strictly this row.
    const cid = canonicalIdFor(ch);
    const existing = favorites.find(
      (f) =>
        f.portal_id === portal.id &&
        f.kind === 'live' &&
        (f.item_id === ch.id ||
          (channelMergingEnabled &&
            (f.item_id === cid ||
              Boolean(ch.feeds?.some((feed) => feed.remote_id === f.item_id)))))
    );
    if (existing) {
      onToggleFavorite(existing);
      return;
    }
    onToggleFavorite({
      portal_id: portal.id,
      kind: 'live',
      item_id: ch.id,
      title: ch.name,
      poster: ch.logo,
      cmd: ch.cmd,
      category_id: ch.category_id,
      extra: ch.number,
    });
  }

  function formatRecDuration(secs: number): string {
    const m = Math.floor(secs / 60);
    const s = secs % 60;
    return `${String(m).padStart(2, '0')}:${String(s).padStart(2, '0')}`;
  }

  async function refreshActiveRecording() {
    if (!activeRecording) return;
    try {
      const list = await api.listRecordings();
      const found = list.find((r) => r.id === activeRecording?.id && r.is_recording);
      if (found) {
        activeRecording = found;
      } else {
        activeRecording = null;
        if (recTimer) {
          clearInterval(recTimer);
          recTimer = null;
        }
      }
    } catch {}
  }

  async function handleToggleRecord(ch: ChannelItem) {
    recBusy = true;
    try {
      if (activeRecording && activeRecording.channel_name === ch.name) {
        await api.stopRecording(activeRecording.id);
        activeRecording = null;
        if (recTimer) {
          clearInterval(recTimer);
          recTimer = null;
        }
        onNotify(`Saved recording for "${ch.name}"`);
      } else {
        if (activeRecording) {
          await api.stopRecording(activeRecording.id);
        }
        const rec = await api.startRecording(ch.name, ch.cmd, portal.id);
        activeRecording = rec;
        if (recTimer) clearInterval(recTimer);
        recTimer = setInterval(refreshActiveRecording, 1000);
        onNotify(`Recording "${ch.name}"...`);
      }
    } catch (err) {
      onNotify(String(err), true);
    } finally {
      recBusy = false;
    }
  }

  function isProgramInArchive(ch: ChannelItem, prog: EpgProgram): boolean {
    if (!ch.has_archive) return false;
    const now = nowTick;
    if (prog.end_ts > now) return false;
    const maxHours = ch.archive_duration_hours ?? 168;
    return now - prog.start_ts <= maxHours * 3600;
  }

  async function refreshTelemetryForIds(ids: string[]) {
    const missing = ids.filter((id) => Boolean(id) && !telemetryByChannelId[id]);
    if (missing.length === 0) return;
    try {
      const rows = await api.getChannelTelemetry(portal.id, missing);
      if (rows.length === 0) return;
      const next = { ...telemetryByChannelId };
      for (const row of rows) {
        next[row.remote_id] = row;
      }
      telemetryByChannelId = next;
    } catch {}
  }

  async function evaluateAndPopulateSmartCollection(col: SmartCollection) {
    const seq = ++requestId;
    resetListState();
    loadingPage = true;
    try {
      const rows = await api.evaluateSmartCollection({
        id: col.id,
        providerId: portal.id,
        limit: 200,
      });
      if (seq !== requestId) return;
      const mapped: ChannelItem[] = [];
      const nextTel: Record<string, ChannelTelemetry> = { ...telemetryByChannelId };
      rows.forEach((r, idx) => {
        const feedList = r.feeds ?? [];
        const feedCount = r.feed_count ?? (feedList.length || Math.max(1, r.linked_count));
        mapped.push({
          id: r.remote_id,
          number: r.display_number || String(idx + 1),
          name: r.raw_name,
          logo: r.logo_url,
          category_id: '*',
          cmd: r.cmd,
          has_archive: r.has_catchup,
          archive_duration_hours: r.archive_duration_hours,
          canonical_id: r.canonical_channel_id,
          epg_id: r.epg_id ?? null,
          feed_count: feedCount,
          feeds: feedList,
          best_resolution_label: r.best_resolution_label ?? null,
          best_is_fake_4k: r.is_fake_4k,
        });
        if (r.status === 'alive' && r.height) {
          nextTel[r.remote_id] = {
            provider_channel_id: r.provider_channel_id,
            provider_id: r.provider_id,
            remote_id: r.remote_id,
            status: r.status,
            width: r.width,
            height: r.height,
            fps: r.fps,
            video_codec: r.video_codec,
            audio_codec: r.audio_codec,
            bitrate_bps: r.bitrate_bps,
            source: r.source,
            last_probed_at: null,
            last_alive_at: null,
            consecutive_failures: 0,
            cooldown_until: 0,
            last_error: null,
            advertised_res: r.advertised_res,
            is_fake_4k: r.is_fake_4k,
          };
        }
      });
      const uniqueRows = registerUniqueRows(mapped, 'evaluate_smart_collection');
      const nextSlots: Record<number, ChannelItem> = {};
      uniqueRows.forEach((ch, idx) => {
        nextSlots[idx] = ch;
        const k = channelIdentityKey(ch, portal.id, channelMergingEnabled);
        if (k) seenChannelKeys.add(k);
      });
      telemetryByChannelId = nextTel;
      channelSlots = nextSlots;
      loadedCount = uniqueRows.length;
      totalChannels = uniqueRows.length;
      hasMore = false;
      virtualListRef?.scrollToTop();
    } catch (err) {
      if (seq === requestId) onNotify(String(err), true);
    } finally {
      if (seq === requestId) loadingPage = false;
    }
  }

  async function selectSmartCollection(col: SmartCollection) {
    if (activeSmartCollectionId === col.id) {
      activeSmartCollectionId = null;
      await resetAndLoad(selectedCategoryId, debouncedSearch);
      return;
    }
    favoritesOnly = false;
    activeSmartCollectionId = col.id;
    if (searchTimer) {
      clearTimeout(searchTimer);
      searchTimer = null;
    }
    await evaluateAndPopulateSmartCollection(col);
  }

  async function loadFavoritesList() {
    const seq = ++requestId;
    resetListState();
    const favs = favorites.filter((f) => f.portal_id === portal.id && f.kind === 'live');
    const resolved = await Promise.all(
      favs.map(async (f, idx) => {
        if (channelMergingEnabled) {
          const canon = await api.getCanonicalChannel(portal.id, f.item_id).catch(() => null);
          if (canon) {
            return { ...canon, category_id: f.category_id ?? '*' };
          }
        }
        return {
          id: f.item_id,
          number: f.extra ?? String(idx + 1),
          name: f.title,
          logo: f.poster,
          category_id: f.category_id ?? '*',
          cmd: f.cmd ?? '',
          has_archive: false,
          archive_duration_hours: null,
          canonical_id: `${portal.id}::${f.item_id}`,
          epg_id: null,
          feed_count: 1,
          feeds: [],
        } as ChannelItem;
      })
    );
    if (seq !== requestId) return;
    const favChannels = registerUniqueRows(resolved, 'favorites');
    const nextSlots: Record<number, ChannelItem> = {};
    favChannels.forEach((ch, idx) => {
      nextSlots[idx] = ch;
      const k = channelIdentityKey(ch, portal.id, channelMergingEnabled);
      if (k) seenChannelKeys.add(k);
    });
    channelSlots = nextSlots;
    loadedCount = favChannels.length;
    totalChannels = favChannels.length;
    hasMore = false;
  }

  async function toggleFavoritesFilter() {
    favoritesOnly = !favoritesOnly;
    activeSmartCollectionId = null;
    if (favoritesOnly) {
      await loadFavoritesList();
    } else {
      resetAndLoad(selectedCategoryId, debouncedSearch);
    }
  }

  async function handlePlayCatchup(ch: ChannelItem, prog: EpgProgram) {
    playbackBusy = true;
    try {
      const catchupFeed = ch.feeds?.find((f) => f.has_catchup) ?? null;
      const targetId = catchupFeed?.remote_id ?? ch.id;
      const targetCmd = catchupFeed?.cmd ?? ch.cmd;
      const res = await api.resolveCatchupStream({
        channelId: targetId,
        cmd: targetCmd,
        startTs: prog.start_ts,
        endTs: prog.end_ts,
        title: `${ch.name} - ${prog.title}`,
      });
      if (res.launched_vlc) {
        onNotify(`Playing catch-up "${prog.title}" in VLC`);
      } else if (res.vlc_error) {
        onNotify(res.vlc_error, true);
      } else {
        miniPlayerStreamUrl = res.proxy_url;
        miniPlayerBackupUrls =
          res.direct_url && res.direct_url !== res.proxy_url ? [res.direct_url] : [];
        miniPlayerTitle = `${ch.name} - ${prog.title}`;
      }
    } catch (err) {
      onNotify(String(err), true);
    } finally {
      playbackBusy = false;
    }
  }
</script>

<div class="grid h-full min-h-0 grid-cols-12 grid-rows-[minmax(0,1fr)] overflow-hidden">
  <div
    class="col-span-3 flex h-full min-h-0 flex-col overflow-hidden border-r border-surface-700/70 bg-surface-900/60"
    style="contain: content;"
  >
    <div class="shrink-0 border-b border-surface-700/70 p-3 space-y-2">
      {#if categoryUnificationEnabled}
        <div class="grid grid-cols-2 rounded-lg border border-surface-700 bg-surface-950 p-0.5">
          <button
            type="button"
            onclick={() => setCategoryViewMode('unified')}
            class="rounded-md px-2 py-1 text-[11px] font-semibold transition-colors {categoryViewMode === 'unified'
              ? 'bg-accent-500/20 text-accent-300'
              : 'text-slate-400 hover:text-slate-200'}"
          >
            Unified
          </button>
          <button
            type="button"
            onclick={() => setCategoryViewMode('provider')}
            class="rounded-md px-2 py-1 text-[11px] font-semibold transition-colors {categoryViewMode === 'provider'
              ? 'bg-accent-500/20 text-accent-300'
              : 'text-slate-400 hover:text-slate-200'}"
          >
            By Provider
          </button>
        </div>
      {:else}
        <div class="flex items-center justify-between gap-2 rounded-lg border border-surface-800 bg-surface-950/70 px-2.5 py-1.5 text-[10px]">
          <span class="font-medium text-slate-400">By Provider · Unification off</span>
          <button
            type="button"
            onclick={() => handleToggleCategoryUnification(true)}
            class="font-semibold text-accent-400 hover:text-accent-300"
          >
            Enable
          </button>
        </div>
      {/if}

      <div class="flex items-center gap-1.5">
        <div class="relative flex-1">
          <Search class="pointer-events-none absolute left-2.5 top-2.5 h-3.5 w-3.5 text-slate-500" />
          <input
            type="text"
            bind:value={categoryFilter}
            placeholder="Filter categories..."
            class="w-full rounded-lg border border-surface-700 bg-surface-850 py-1.5 pl-8 pr-2.5 text-xs text-white placeholder-slate-500 focus:border-accent-500 focus:outline-none"
          />
        </div>
        <button
          type="button"
          onclick={() => {
            if (categoryViewMode === 'unified') {
              unifiedCatManagerOpen = true;
            } else {
              catManagerOpen = true;
            }
          }}
          title="Manage Categories"
          class="rounded-lg border border-surface-700 bg-surface-850 p-1.5 text-slate-400 hover:text-white"
        >
          <SlidersHorizontal class="h-3.5 w-3.5" />
        </button>
        <button
          type="button"
          onclick={() => (dupReviewOpen = true)}
          title="Review Possible Duplicates"
          class="relative rounded-lg border border-surface-700 bg-surface-850 p-1.5 text-slate-400 hover:border-accent-500/50 hover:text-white"
        >
          <GitMerge class="h-3.5 w-3.5" />
          {#if channelMergingEnabled && pendingDupCount > 0}
            <span
              class="absolute -right-1.5 -top-1.5 flex h-4 min-w-4 items-center justify-center rounded-full bg-amber-500 px-1 font-mono text-[9px] font-bold text-surface-950"
            >
              {pendingDupCount > 99 ? '99+' : pendingDupCount}
            </span>
          {/if}
        </button>
        {#if pinEnabled && pinUnlocked}
          <button
            type="button"
            onclick={() => {
              pinUnlocked = false;
              const cur = categories.find((c) => c.id === selectedCategoryId);
              if (cur && isCategoryPinProtected(cur, categoryPrefs, pinEnabled)) {
                selectCategory('*');
              }
              onNotify('Parental lock enabled');
            }}
            title="Lock Parental Categories"
            class="rounded-lg border border-amber-500/40 bg-amber-500/15 p-1.5 text-amber-300 hover:bg-amber-500/25"
          >
            <Unlock class="h-3.5 w-3.5" />
          </button>
        {/if}
      </div>

      <button
        type="button"
        onclick={toggleFavoritesFilter}
        class="flex w-full items-center justify-between rounded-lg border px-2.5 py-1.5 text-xs font-semibold transition-colors {favoritesOnly
          ? 'border-amber-500/50 bg-amber-500/15 text-amber-300'
          : 'border-surface-700 bg-surface-850 text-slate-300 hover:text-white'}"
      >
        <span class="flex items-center gap-1.5">
          <Star class="h-3.5 w-3.5 {favoritesOnly ? 'fill-amber-400 text-amber-400' : 'text-amber-400'}" />
          Favorites
        </span>
        <span class="font-mono text-[10px]">{favoriteIds.size}</span>
      </button>

      {#if smartCollections.length > 0}
        <div class="pt-1 space-y-1">
          <div class="flex items-center gap-1 px-0.5 text-[10px] font-semibold uppercase tracking-wider text-slate-500">
            <Sparkles class="h-3 w-3 text-accent-400" />
            Smart Collections
          </div>
          <div class="flex flex-wrap gap-1">
            {#each smartCollections as col (col.id)}
              {@const scActive = activeSmartCollectionId === col.id}
              <button
                type="button"
                onclick={() => selectSmartCollection(col)}
                class="rounded-md border px-2 py-0.5 text-[10px] font-medium transition-colors {scActive
                  ? 'border-accent-500/60 bg-accent-500/20 text-accent-200'
                  : 'border-surface-700 bg-surface-850 text-slate-300 hover:border-surface-600 hover:text-white'}"
              >
                {col.name}
              </button>
            {/each}
          </div>
        </div>
      {/if}
    </div>

    <div class="flex-1 h-full min-h-0 overflow-y-auto overscroll-contain p-2 space-y-0.5">
      {#if categoryError}
        <div class="mx-1 my-1.5 rounded-lg border border-rose-500/40 bg-rose-500/10 px-2.5 py-2 text-[11px] text-rose-200">
          {categoryError}
        </div>
      {/if}
      {#if categoryViewMode === 'unified'}
        {#if loadingUnifiedCategories && unifiedCategories.length === 0}
          <div class="px-2.5 py-6 text-center text-[11px] text-slate-500">
            Loading unified categories...
          </div>
        {:else if filteredUnifiedCategories.length === 0}
          <div class="px-2.5 py-6 text-center text-[11px] text-slate-500">
            No unified categories found.
          </div>
        {:else}
          {#each filteredUnifiedCategories as cat (cat.id)}
            {@const active = !favoritesOnly && !activeSmartCollectionId && !debouncedSearch && cat.id === selectedUnifiedCategoryId}
            <button
              onclick={() => selectUnifiedCategory(cat)}
              class="flex h-[40px] w-full shrink-0 items-center justify-between gap-1.5 rounded-lg px-2.5 text-left text-xs {active
                ? 'bg-accent-500/20 font-semibold text-accent-300'
                : 'text-slate-300 hover:bg-surface-800'}"
            >
              <span class="min-w-0 flex-1 truncate">{cat.display_name}</span>
              <span class="flex shrink-0 items-center gap-1">
                {#if cat.raw_group_count > 1}
                  <span class="rounded bg-surface-800/90 px-1.5 py-0.5 text-[10px] font-medium text-slate-400">
                    {cat.raw_group_count} groups
                  </span>
                {/if}
                <span
                  class="rounded bg-surface-800 px-1.5 py-0.5 font-mono text-[10px] text-slate-400"
                >
                  {cat.canonical_channel_count}
                </span>
              </span>
            </button>
          {/each}
        {/if}
      {:else if loadingCategories && filteredCategories.length === 0}
        <div class="px-2.5 py-6 text-center text-[11px] text-slate-500">
          Loading provider categories...
        </div>
      {:else}
        {#each filteredCategories as cat (cat.id)}
          {@const active = !favoritesOnly && !activeSmartCollectionId && !debouncedSearch && cat.id === selectedCategoryId}
          {@const locked = isCategoryPinProtected(cat, categoryPrefs, pinEnabled) && !pinUnlocked}
          <button
            onclick={() => selectCategory(cat.id)}
            class="flex h-[40px] w-full shrink-0 items-center justify-between rounded-lg px-2.5 text-left text-xs {active
              ? 'bg-accent-500/20 font-semibold text-accent-300'
              : 'text-slate-300 hover:bg-surface-800'}"
          >
            <span class="flex min-w-0 items-center gap-1.5 pr-2">
              {#if locked}
                <Lock class="h-3 w-3 shrink-0 text-amber-400" />
              {/if}
              <span class="truncate">{cat.title}</span>
            </span>
            {#if cat.count !== null}
              <span
                class="shrink-0 rounded bg-surface-800 px-1.5 py-0.5 font-mono text-[10px] text-slate-400"
              >
                {cat.count}
              </span>
            {/if}
          </button>
        {/each}
      {/if}
    </div>
  </div>

  <div
    class="col-span-4 flex h-full min-h-0 flex-col overflow-hidden border-r border-surface-700/70 bg-surface-950"
    style="contain: content;"
  >
    <div class="shrink-0 border-b border-surface-700/70 p-3">
      <div class="relative">
        <Search class="pointer-events-none absolute left-2.5 top-2.5 h-3.5 w-3.5 text-slate-500" />
        <input
          type="text"
          value={channelSearch}
          oninput={handleSearchInput}
          placeholder={debouncedSearch
            ? `Searching all channels (${totalChannels || loadedCount})...`
            : `Search all ${totalChannels || loadedCount} channels...`}
          class="w-full rounded-lg border border-surface-700 bg-surface-850 py-1.5 pl-8 pr-7 text-xs text-white placeholder-slate-500 focus:border-accent-500 focus:outline-none"
        />
        {#if channelSearch}
          <button
            type="button"
            onclick={clearSearch}
            title="Clear search"
            class="absolute right-2 top-2 rounded p-0.5 text-slate-400 hover:text-white"
          >
            <X class="h-3.5 w-3.5" />
          </button>
        {/if}
      </div>
    </div>

    <div class="flex-1 h-full min-h-0 overflow-hidden">
      {#if searchError}
        <div class="m-3 rounded-lg border border-rose-500/40 bg-rose-500/10 px-3 py-2 text-xs text-rose-200">
          Search failed: {searchError}
        </div>
      {:else if debouncedSearch && !loadingPage && loadedCount === 0}
        <div class="flex h-full flex-col items-center justify-center gap-2 px-6 text-center text-xs text-slate-400">
          <Search class="h-5 w-5 text-slate-600" />
          <p>No channels matched <span class="font-semibold text-slate-200">"{debouncedSearch}"</span>.</p>
          <button
            type="button"
            onclick={clearSearch}
            class="mt-1 rounded-lg border border-surface-700 bg-surface-850 px-3 py-1 text-[11px] font-medium text-slate-200 hover:bg-surface-800"
          >
            Clear search
          </button>
        </div>
      {:else}
      <VirtualList
        bind:this={virtualListRef}
        totalCount={loadingPage && loadedCount === 0 ? 10 : loadedCount}
        itemHeight={64}
        overscan={4}
        getItem={(idx) => channelSlots[idx]}
        getKey={(item, idx) =>
          item ? channelIdentityKey(item, portal.id, channelMergingEnabled) : `__skeleton-${idx}`
        }
        onRangeChange={handleRangeChange}
        onNearEnd={loadMore}
      >
        {#snippet row(ch, _idx)}
          {#if ch}
            {@const isSelected = isChannelRowSelected(ch, selectedChannel, portal.id, channelMergingEnabled)}
            {@const isPlaying = isChannelRowActive(
              ch,
              {
                canonicalId: activeCanonicalId,
                providerChannelId: activeFeedProviderChannelId,
                providerId: activeLiveProviderId,
                remoteId: activeLiveChannel?.id ?? null,
              },
              portal.id,
              channelMergingEnabled
            )}
            {@const summary = batchEpg[ch.id]}
            {@const logoUrl = getDisplayLogoUrl(ch.logo)}
            {@const resBadge = rowResBadgeFor(ch)}
            {@const feedCount = feedCountFor(ch)}
            <div
              role="button"
              tabindex="0"
              onclick={() => selectChannel(ch)}
              onmouseenter={() => scheduleHoverEpg(ch)}
              ondblclick={() => handlePlayChannel(ch)}
              onkeydown={(e) => e.key === 'Enter' && selectChannel(ch)}
              class="flex h-[64px] shrink-0 cursor-pointer items-center gap-2.5 border-b border-surface-800/70 px-3 {isSelected
                ? 'bg-accent-500/15'
                : 'hover:bg-surface-900'}"
            >
              <span class="w-8 shrink-0 font-mono text-[11px] {isPlaying ? 'font-bold text-accent-400' : 'text-slate-500'}">
                {ch.number}
              </span>

              <div
                class="flex h-10 w-10 shrink-0 items-center justify-center overflow-hidden rounded-lg bg-surface-800"
              >
                {#if logoUrl}
                  <img
                    src={logoUrl}
                    alt=""
                    width="40"
                    height="40"
                    loading="lazy"
                    decoding="async"
                    referrerpolicy="no-referrer"
                    class="h-10 w-10 object-contain p-1"
                    onerror={() => handleLogoError(ch.logo)}
                  />
                {:else}
                  <Tv class="h-4 w-4 text-slate-500" />
                {/if}
              </div>

              <div class="min-w-0 flex-1">
                <div class="flex items-center gap-1.5">
                  {#if isPlaying}
                    <span
                      class="h-1.5 w-1.5 shrink-0 animate-pulse rounded-full bg-emerald-400"
                      title="Currently playing"
                    ></span>
                  {/if}
                  <span class="truncate line-clamp-1 text-xs font-semibold text-slate-100">{ch.name}</span>
                  {#if resBadge}
                    <span
                      class="shrink-0 rounded px-1.5 py-0.5 font-mono text-[9px] font-semibold uppercase {resBadge.isFake4k
                        ? 'bg-rose-500/20 text-rose-300'
                        : 'bg-emerald-500/15 text-emerald-300'}"
                    >
                      {resBadge.label}
                    </span>
                  {/if}
                  {#if channelMergingEnabled && feedCount > 1}
                    <span
                      class="shrink-0 rounded bg-accent-500/15 px-1.5 py-0.5 font-mono text-[9px] font-semibold uppercase text-accent-300"
                    >
                      {feedCount} FEEDS
                    </span>
                  {/if}
                  {#if ch.has_archive}
                    <span class="shrink-0 rounded bg-sky-500/15 px-1.5 py-0.5 text-[9px] font-semibold uppercase text-sky-300">
                      Catch-Up
                    </span>
                  {/if}
                </div>
                {#if summary?.now_playing}
                  <div class="truncate line-clamp-1 text-[11px] text-slate-400">
                    {summary.now_playing.title}
                  </div>
                  <div class="mt-1 h-1 w-full overflow-hidden rounded-full bg-surface-800">
                    <div
                      class="h-full bg-accent-500"
                      style="width: {computeEpgProgress(summary.now_playing, nowTick)}%"
                    ></div>
                  </div>
                {:else}
                  <div class="truncate line-clamp-1 text-[11px] text-slate-600">Select for EPG</div>
                {/if}
              </div>

              <button
                onclick={(e) => {
                  e.stopPropagation();
                  handlePlayChannel(ch);
                }}
                title="Play channel"
                class="shrink-0 rounded-lg p-1.5 text-slate-400 hover:bg-accent-500 hover:text-white"
              >
                <Play class="h-3.5 w-3.5" />
              </button>
            </div>
          {:else}
            <div class="flex h-[64px] shrink-0 items-center gap-3 border-b border-surface-800/50 px-3">
              <div class="h-4 w-8 rounded bg-surface-800"></div>
              <div class="h-10 w-10 rounded-lg bg-surface-800"></div>
              <div class="flex-1 space-y-1.5">
                <div class="h-3 w-32 rounded bg-surface-800"></div>
                <div class="h-2.5 w-24 rounded bg-surface-800"></div>
              </div>
            </div>
          {/if}
        {/snippet}
      </VirtualList>
      {/if}
    </div>
  </div>

  <div
    class="col-span-5 flex h-full min-h-0 flex-col gap-3 overflow-y-auto overscroll-contain p-4 {miniPlayerStreamUrl
      ? 'bg-transparent'
      : 'bg-surface-900/40'}"
  >
    <div
      class="flex shrink-0 flex-wrap items-center justify-between gap-2 rounded-xl border border-surface-700/80 bg-surface-900 px-3.5 py-2.5"
    >
      <div class="flex items-center gap-2 text-xs text-slate-300">
        <Clock class="h-4 w-4 text-accent-400" />
        <span class="font-medium">EPG Time-Shift:</span>
        <span class="rounded bg-surface-800 px-2 py-0.5 font-mono font-semibold text-accent-300">
          {formatOffsetLabel(portal.epg_offset_minutes)}
        </span>
      </div>

      <div class="flex items-center gap-1">
        <button
          onclick={() => adjustEpgOffset(-60)}
          title="Shift EPG -1 hour"
          class="flex items-center gap-0.5 rounded-lg border border-surface-700 bg-surface-850 px-2 py-1 text-[11px] font-medium text-slate-200 hover:border-accent-500/50"
        >
          <Minus class="h-3 w-3" /> 1h
        </button>
        <button
          onclick={() => adjustEpgOffset(-30)}
          title="Shift EPG -30 min"
          class="rounded-lg border border-surface-700 bg-surface-850 px-2 py-1 text-[11px] font-medium text-slate-200 hover:border-accent-500/50"
        >
          -30m
        </button>
        <button
          onclick={() => adjustEpgOffset(30)}
          title="Shift EPG +30 min"
          class="rounded-lg border border-surface-700 bg-surface-850 px-2 py-1 text-[11px] font-medium text-slate-200 hover:border-accent-500/50"
        >
          +30m
        </button>
        <button
          onclick={() => adjustEpgOffset(60)}
          title="Shift EPG +1 hour"
          class="flex items-center gap-0.5 rounded-lg border border-surface-700 bg-surface-850 px-2 py-1 text-[11px] font-medium text-slate-200 hover:border-accent-500/50"
        >
          <Plus class="h-3 w-3" /> 1h
        </button>
      </div>
    </div>

    {#if miniPlayerStreamUrl}
      <div class="shrink-0 bg-transparent">
        <MiniPlayer
          bind:this={miniPlayerRef}
          streamUrl={miniPlayerStreamUrl}
          backupUrls={miniPlayerBackupUrls}
          isLive={true}
          canonicalId={activeCanonicalId}
          title={miniPlayerTitle}
          feeds={channelMergingEnabled ? activeFeeds : []}
          activeFeedId={activeFeedProviderChannelId}
          {switchingFeed}
          onSelectFeed={handleSelectFeed}
          onPinFeed={handlePinFeed}
          onRefreshStreamUrl={async () => {
            if (!activeLiveChannel) return null;
            const currentPid = activeLiveProviderId || portal.id;
            const activeFeed = activeFeeds.find((f) => f.provider_channel_id === activeFeedProviderChannelId);
            const targetCmd = activeFeed?.cmd ?? activeLiveChannel.cmd;
            const targetRid = activeFeed?.remote_id ?? activeLiveChannel.id;
            try {
              const res = await api.switchChannelFeed({
                providerId: currentPid,
                remoteId: targetRid,
                cmd: targetCmd,
                title: miniPlayerTitle,
                forceVlc: false,
              });
              return {
                url: res.proxy_url,
                backupUrls:
                  res.direct_url && res.direct_url !== res.proxy_url ? [res.direct_url] : [],
              };
            } catch {
              return null;
            }
          }}
          onAttemptFailover={async (errorMsg) => {
            if (!activeLiveChannel) return null;
            const currentPid = activeLiveProviderId || portal.id;
            const currentKey = `${currentPid}::${activeLiveChannel.id}`;
            if (!activeFailoverTriedIds.includes(currentKey)) {
              activeFailoverTriedIds = [...activeFailoverTriedIds, currentKey];
            }
            const switched = await api.failoverSwitchChannel({
              providerId: currentPid,
              remoteId: activeLiveChannel.id,
              triedProviderChannelIds: activeFailoverTriedIds,
              errorMsg,
            });
            if (!switched) return null;
            activeFailoverTriedIds = [
              ...activeFailoverTriedIds,
              switched.to_provider_channel_id,
            ];
            activeLiveProviderId = switched.to_provider_id;
            activeFeedProviderChannelId = switched.to_provider_channel_id;
            activeLiveChannel = {
              ...activeLiveChannel,
              id: switched.to_remote_id,
              cmd: switched.to_cmd,
            };
            miniPlayerTitle = formatPlayerHeader(
              activeCanonicalName || switched.to_raw_name,
              activeFeeds,
              switched.to_provider_channel_id
            );
            return {
              url: switched.to_proxy_url,
              backupUrls:
                switched.to_direct_url && switched.to_direct_url !== switched.to_proxy_url
                  ? [switched.to_direct_url]
                  : [],
              title: miniPlayerTitle,
              providerId: switched.to_provider_id,
              remoteId: switched.to_remote_id,
              stopFirst: switched.same_provider,
              delayMs: switched.delay_applied_ms,
            };
          }}
          onOpenInVlc={handleOpenActiveFeedInVlc}
          onClose={() => {
            miniPlayerStreamUrl = null;
            miniPlayerBackupUrls = [];
            activeLiveChannel = null;
            activeLiveProviderId = '';
            activeCanonicalId = null;
            activeCanonicalName = '';
            activeFeeds = [];
            activeFeedProviderChannelId = null;
            activeFailoverTriedIds = [];
          }}
        />
      </div>
    {/if}

    {#if selectedChannel}
      {@const detailLogo = getDisplayLogoUrl(selectedChannel.logo)}
      {@const detailResBadge = rowResBadgeFor(selectedChannel)}
      {@const detailFeedCount = feedCountFor(selectedChannel)}
      <!-- Separate Live TV Channel Action Toolbar Container -->
      <div class="shrink-0 rounded-xl border border-surface-700/80 bg-surface-900 p-3.5">
        <div class="flex items-start justify-between gap-3">
          <div class="flex items-center gap-3 min-w-0">
            {#if detailLogo}
              <img
                src={detailLogo}
                alt=""
                width="48"
                height="48"
                loading="lazy"
                decoding="async"
                referrerpolicy="no-referrer"
                class="h-12 w-12 shrink-0 rounded-xl bg-surface-800 object-contain p-1.5"
                onerror={() => handleLogoError(selectedChannel?.logo)}
              />
            {:else}
              <div
                class="flex h-12 w-12 shrink-0 items-center justify-center rounded-xl bg-surface-800"
              >
                <Tv class="h-5 w-5 text-slate-500" />
              </div>
            {/if}
            <div class="min-w-0">
              <div class="flex items-center gap-2 text-xs font-mono text-accent-400">
                <span>Channel {selectedChannel.number}</span>
                {#if detailResBadge}
                  <span
                    class="rounded px-1.5 py-0.5 text-[10px] font-semibold uppercase {detailResBadge.isFake4k
                      ? 'bg-rose-500/20 text-rose-300'
                      : 'bg-emerald-500/15 text-emerald-300'}"
                  >
                    {detailResBadge.label}
                  </span>
                {/if}
                {#if channelMergingEnabled && detailFeedCount > 1}
                  <span
                    class="rounded bg-accent-500/15 px-1.5 py-0.5 text-[10px] font-semibold uppercase text-accent-300"
                  >
                    {detailFeedCount} FEEDS
                  </span>
                {/if}
                {#if selectedChannel.has_archive}
                  <span class="rounded bg-sky-500/15 px-1.5 py-0.5 text-[10px] font-semibold uppercase text-sky-300">
                    Catch-Up
                  </span>
                {/if}
              </div>
              <h3 class="truncate text-base font-bold text-white">{selectedChannel.name}</h3>
            </div>
          </div>

          <button
            onclick={() => selectedChannel && handleFav(selectedChannel)}
            title="Toggle Favorite"
            class="rounded-xl border border-surface-700 p-2 {isChannelFavorite(selectedChannel)
              ? 'border-amber-400/50 bg-amber-400/15 text-amber-300'
              : 'text-slate-400 hover:text-white'}"
          >
            <Star class="h-4 w-4" />
          </button>
        </div>

        <div class="mt-4 flex flex-wrap gap-2">
          <button
            onclick={() => selectedChannel && handlePlayChannel(selectedChannel)}
            disabled={playbackBusy}
            class="flex items-center gap-1.5 rounded-xl bg-accent-500 px-4 py-2 text-xs font-semibold text-white hover:bg-accent-400 disabled:opacity-50"
          >
            <Play class="h-3.5 w-3.5" /> Play
          </button>
          <button
            onclick={() => selectedChannel && handlePlayChannel(selectedChannel, true)}
            disabled={playbackBusy}
            class="flex items-center gap-1.5 rounded-xl border border-surface-700 bg-surface-850 px-3.5 py-2 text-xs font-medium text-slate-200 hover:bg-surface-800 disabled:opacity-50"
          >
            <ExternalLink class="h-3.5 w-3.5" /> Play in VLC
          </button>
          <button
            onclick={() => selectedChannel && handleCopyStreamUrl(selectedChannel)}
            disabled={copyingUrl || playbackBusy}
            title="Resolve create_link and copy sanitized stream URL"
            class="flex items-center gap-1.5 rounded-xl border border-surface-700 bg-surface-850 px-3 py-2 text-xs font-medium text-slate-200 hover:bg-surface-800 disabled:opacity-50"
          >
            <Copy class="h-3.5 w-3.5" /> {copyingUrl ? 'Resolving...' : 'Copy Stream URL'}
          </button>
          <button
            onclick={() => selectedChannel && handlePlayChannel(selectedChannel, false)}
            disabled={playbackBusy}
            class="flex items-center gap-1.5 rounded-xl border border-surface-700 bg-surface-850 px-3.5 py-2 text-xs font-medium text-slate-200 hover:bg-surface-800 disabled:opacity-50"
          >
            <Play class="h-3.5 w-3.5" /> Built-in Player
          </button>
          <button
            onclick={() => selectedChannel && handleToggleRecord(selectedChannel)}
            disabled={recBusy}
            class="flex items-center gap-1.5 rounded-xl border px-3 py-2 text-xs font-semibold transition-colors {activeRecording && activeRecording.channel_name === selectedChannel.name
              ? 'border-rose-500/60 bg-rose-500/20 text-rose-200 hover:bg-rose-500/30'
              : 'border-surface-700 bg-surface-850 text-slate-200 hover:border-rose-500/40 hover:text-rose-200'}"
          >
            {#if activeRecording && activeRecording.channel_name === selectedChannel.name}
              <span class="h-2 w-2 animate-pulse rounded-full bg-rose-400"></span>
              <Square class="h-3 w-3 fill-current" />
              <span>Stop Rec ({formatRecDuration(activeRecording.duration_secs)} · {(activeRecording.bytes_written / (1024 * 1024)).toFixed(1)}MB)</span>
            {:else}
              <Disc class="h-3.5 w-3.5 text-rose-400" />
              <span>Record</span>
            {/if}
          </button>
          <button
            onclick={async () => {
              if (!selectedChannel) return;
              loadingEpg = true;
              try {
                selectedEpg = await api.getChannelEpg(selectedChannel.id, true);
              } finally {
                loadingEpg = false;
              }
            }}
            title="Refresh EPG"
            class="ml-auto rounded-xl border border-surface-700 p-2 text-slate-400 hover:text-white"
          >
            <RefreshCw class="h-3.5 w-3.5 {loadingEpg ? 'animate-spin' : ''}" />
          </button>
        </div>
      </div>

      <div class="min-h-[160px] flex-1 overflow-y-auto overscroll-contain rounded-xl border border-surface-700/80 bg-surface-900 p-4">
        <h4 class="mb-3 text-xs font-semibold uppercase tracking-wider text-slate-400">
          Program Guide
        </h4>

        {#if selectedEpg?.now_playing}
          {@const now = selectedEpg.now_playing}
          <div class="mb-4 rounded-xl border border-accent-500/40 bg-accent-500/10 p-3.5">
            <div class="flex items-center justify-between text-[11px] font-semibold text-accent-300">
              <span>NOW PLAYING</span>
              <span class="font-mono">{now.start_formatted} – {now.end_formatted}</span>
            </div>
            <div class="mt-1 text-sm font-bold text-white">{now.title}</div>
            {#if now.description}
              <p class="mt-1.5 line-clamp-3 text-xs leading-relaxed text-slate-300">
                {now.description}
              </p>
            {/if}
            <div class="mt-2.5 h-1.5 w-full overflow-hidden rounded-full bg-surface-800">
              <div
                class="h-full bg-accent-500"
                style="width: {computeEpgProgress(now, nowTick)}%"
              ></div>
            </div>
          </div>
        {/if}

        {#if selectedEpg && selectedEpg.up_next.length > 0}
          <div class="space-y-2">
            <div class="text-[11px] font-semibold uppercase tracking-wider text-slate-500">
              Up Next
            </div>
            {#each selectedEpg.up_next as prog (prog.id)}
              {@const canCatchup = selectedChannel ? isProgramInArchive(selectedChannel, prog) : false}
              <div
                class="flex items-start justify-between gap-3 rounded-lg border border-surface-800 bg-surface-850/70 px-3 py-2"
              >
                <div class="min-w-0 flex-1">
                  <div class="truncate text-xs font-medium text-slate-100">{prog.title}</div>
                  {#if prog.description}
                    <div class="truncate text-[11px] text-slate-500">{prog.description}</div>
                  {/if}
                </div>
                <div class="flex shrink-0 items-center gap-2">
                  {#if canCatchup && selectedChannel}
                    <button
                      onclick={() => selectedChannel && handlePlayCatchup(selectedChannel, prog)}
                      class="flex items-center gap-1 rounded-md bg-sky-500/20 px-2 py-0.5 text-[10px] font-semibold text-sky-300 hover:bg-sky-500 hover:text-white"
                    >
                      <History class="h-3 w-3" /> Watch Catch-Up
                    </button>
                  {/if}
                  <span class="font-mono text-[11px] text-slate-400">
                    {prog.start_formatted}
                  </span>
                </div>
              </div>
            {/each}
          </div>
        {:else if !selectedEpg?.now_playing}
          <p class="text-xs text-slate-500">
            No EPG schedule available for this channel.
          </p>
        {/if}
      </div>
    {/if}
  </div>
</div>

<CategoryManagerModal
  open={catManagerOpen}
  portalId={portal.id}
  section="live"
  {categories}
  prefs={categoryPrefs}
  {pinEnabled}
  onClose={() => (catManagerOpen = false)}
  onSaved={(next) => (categoryPrefs = next)}
/>

<UnifiedCategoryManagerModal
  open={unifiedCatManagerOpen}
  providerId={portal.id}
  scope="live"
  portals={allPortals}
  {categoryUnificationEnabled}
  onToggleCategoryUnification={handleToggleCategoryUnification}
  onUnmergeAll={handleUnmergeAllCategories}
  onClose={() => (unifiedCatManagerOpen = false)}
  onChanged={() => {
    void loadUnifiedCategories(categoryViewMode === 'unified' && !favoritesOnly && !activeSmartCollectionId);
  }}
  {onNotify}
/>

<DuplicateReviewModal
  open={dupReviewOpen}
  providerId={portal.id}
  providerName={portal.name}
  {channelMergingEnabled}
  onToggleChannelMerging={handleToggleChannelMerging}
  onUnmergeAll={handleUnmergeAllChannels}
  onClose={() => {
    dupReviewOpen = false;
    if (skipNextDupCloseReload) {
      skipNextDupCloseReload = false;
      return;
    }
    if (activeSmartCollectionId) {
      const col = smartCollections.find((c) => c.id === activeSmartCollectionId);
      if (col) {
        activeSmartCollectionId = null;
        void selectSmartCollection(col);
      }
    } else if (!favoritesOnly) {
      if (categoryViewMode === 'unified') {
        void loadUnifiedCategories(true);
      } else {
        void resetAndLoad(selectedCategoryId, debouncedSearch);
      }
    }
  }}
  {onNotify}
  onPendingCountChange={(count) => (pendingDupCount = count)}
/>

<PinModal
  open={pinModalOpen}
  mode="verify"
  onClose={() => {
    pinModalOpen = false;
    pendingUnlockCatId = null;
  }}
  onSubmit={async (pin) => {
    const ok = await api.verifyParentalPin(pin);
    if (!ok) return false;
    pinUnlocked = true;
    const targetCat = pendingUnlockCatId;
    pendingUnlockCatId = null;
    if (targetCat) {
      await selectCategory(targetCat);
    }
    return true;
  }}
/>
