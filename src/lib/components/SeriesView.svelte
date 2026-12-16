<script lang="ts">
  import { onDestroy, tick, untrack } from 'svelte';
  import {
    Search,
    Clapperboard,
    Star,
    ExternalLink,
    Play,
    X,
    Loader2,
    ArrowLeft,
    Copy,
    AlertCircle,
    Film,
    SlidersHorizontal,
    Lock,
    Unlock,
    CheckCircle2,
    SkipForward,
    Download,
  } from 'lucide-svelte';
  import {
    api,
    applyCategoryPrefsFrontend,
    isCategoryPinProtected,
    markImageFailed,
    pruneSlotMap,
    trackThumbnailUrl,
  } from '../api';
  import type {
    CategoryItem,
    CategoryPref,
    EpisodeItem,
    FavoriteItem,
    MediaItem,
    PortalProfile,
    SeasonItem,
    WatchProgressEntry,
  } from '../types';
  import VirtualGrid from './VirtualGrid.svelte';
  import MiniPlayer from './MiniPlayer.svelte';
  import CategoryManagerModal from './CategoryManagerModal.svelte';
  import PinModal from './PinModal.svelte';
  import ContinueWatchingShelf from './ContinueWatchingShelf.svelte';
  import DownloadButton from './DownloadButton.svelte';
  import { downloadsStore } from '../downloads.svelte';

  interface Props {
    portal: PortalProfile;
    favorites: FavoriteItem[];
    onToggleFavorite: (item: FavoriteItem) => void;
    onNotify: (msg: string, isError?: boolean) => void;
  }

  let { portal, favorites, onToggleFavorite, onNotify }: Props = $props();

  let categories: CategoryItem[] = $state([]);
  let categoryPrefs: CategoryPref[] = $state([]);
  let pinEnabled = $state(false);
  let pinUnlocked = $state(false);
  let pendingUnlockCatId: string | null = $state(null);
  let pinModalOpen = $state(false);
  let catManagerOpen = $state(false);
  let favoritesOnly = $state(false);
  let watchProgress: WatchProgressEntry[] = $state([]);
  let selectedCategoryId = $state('*');
  let search = $state('');
  let debouncedSearch = $state('');

  let slots: Record<number, MediaItem> = $state({});
  let pageRanges: Array<{ page: number; start: number; end: number }> = [];
  let loadedCount = $state(0);
  let page = $state(0);
  let totalItems = $state(0);
  let hasMore = $state(true);
  let loading = $state(false);
  let requestId = 0;
  let searchTimer: ReturnType<typeof setTimeout> | null = null;
  const hydratingPages = new Set<number>();

  let selectedSeries: MediaItem | null = $state(null);
  let savedGridScrollTop = $state(0);
  let seasons: SeasonItem[] = $state([]);
  let activeSeason: SeasonItem | null = $state(null);
  let episodes: EpisodeItem[] = $state([]);
  let loadingSeasons = $state(false);
  let loadingEpisodes = $state(false);
  let seasonsError: string | null = $state(null);
  let episodesError: string | null = $state(null);
  let detailSeq = 0;
  let seasonSeq = 0;

  let miniPlayerUrl: string | null = $state(null);
  let miniPlayerTitle = $state('');
  let miniPlayerStartSecs = $state(0);
  let playingEpisode: EpisodeItem | null = $state(null);
  let resumeEntryContext: WatchProgressEntry | null = $state(null);
  let playbackBusy = $state(false);
  let copyingEpisodeId: string | null = $state(null);
  let miniPlayerRef: ReturnType<typeof MiniPlayer> | undefined = $state();
  let gridRef: ReturnType<typeof VirtualGrid<MediaItem>> | undefined = $state();

  let favoriteIds = $derived(
    new Set(
      favorites
        .filter((f) => f.portal_id === portal.id && f.kind === 'series')
        .map((f) => f.item_id)
    )
  );

  let visibleCategories = $derived(applyCategoryPrefsFrontend(categories, categoryPrefs));
  let seriesContinueItems = $derived(
    watchProgress.filter((w) => w.media_type === 'episode' && !w.completed)
  );
  let watchedEpisodeIds = $derived(
    new Set(
      watchProgress
        .filter((w) => w.media_type === 'episode' && w.completed)
        .map((w) => w.item_id)
    )
  );
  let nextUnwatchedEpisode = $derived(
    episodes.find((ep) => !watchedEpisodeIds.has(ep.id)) ?? episodes[0] ?? null
  );

  let seasonDownloadSummary = $derived.by(() => {
    const total = episodes.length;
    if (total === 0) return { total: 0, completed: 0, active: 0 };
    let completed = 0;
    let active = 0;
    for (const ep of episodes) {
      const dl = downloadsStore.findForMedia(portal.id, 'episode', ep.id);
      if (!dl) continue;
      if (dl.status === 'completed') completed += 1;
      else if (
        dl.status === 'downloading' ||
        dl.status === 'queued' ||
        dl.status === 'waiting_for_playback'
      ) {
        active += 1;
      }
    }
    return { total, completed, active };
  });

  $effect(() => {
    const _pid = portal.id;
    untrack(() => {
      void downloadsStore.init();
      initSeries();
    });
  });

  onDestroy(() => {
    if (searchTimer) clearTimeout(searchTimer);
    miniPlayerRef?.destroyPlayer();
    miniPlayerUrl = null;
    api.cancelCatalogRequests('series').catch(() => {});
  });

  function effectiveCategory(): string {
    return debouncedSearch ? '*' : selectedCategoryId;
  }

  function handleSearchInput(e: Event) {
    const q = (e.currentTarget as HTMLInputElement).value;
    search = q;
    if (searchTimer) {
      clearTimeout(searchTimer);
      searchTimer = null;
    }

    const trimmed = q.trim();
    if (!trimmed) {
      if (debouncedSearch !== '') {
        debouncedSearch = '';
        resetAndLoad(selectedCategoryId, '');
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
    search = '';
    if (debouncedSearch !== '') {
      debouncedSearch = '';
      resetAndLoad(selectedCategoryId, '');
    }
  }

  async function initSeries() {
    if (searchTimer) {
      clearTimeout(searchTimer);
      searchTimer = null;
    }
    selectedSeries = null;
    savedGridScrollTop = 0;
    selectedCategoryId = '*';
    search = '';
    debouncedSearch = '';
    const seq = ++requestId;
    resetListState();
    await Promise.all([
      api
        .getSeriesCategories()
        .then((cats) => {
          if (seq === requestId) categories = cats;
        })
        .catch((err) => {
          if (seq === requestId) onNotify(String(err), true);
        }),
      api.getCategoryPrefs(portal.id, 'series').then((prefs) => {
        if (seq === requestId) categoryPrefs = prefs;
      }),
      api.hasParentalPin().then((has) => {
        if (seq === requestId) pinEnabled = has;
      }),
      api.getWatchProgress(portal.id).then((wp) => {
        if (seq === requestId) watchProgress = wp;
      }),
      loadPage(1, true, seq, '*', ''),
    ]);
  }

  function resetListState() {
    slots = {};
    pageRanges = [];
    hydratingPages.clear();
    loadedCount = 0;
    page = 0;
    totalItems = 0;
    hasMore = true;
  }

  async function resetAndLoad(catId: string, query: string) {
    const seq = ++requestId;
    resetListState();
    savedGridScrollTop = 0;
    loading = false;
    gridRef?.scrollToTop();
    await loadPage(1, true, seq, catId, query);
  }

  async function selectCategory(catId: string) {
    const catObj = categories.find((c) => c.id === catId);
    if (catObj && isCategoryPinProtected(catObj, categoryPrefs, pinEnabled) && !pinUnlocked) {
      pendingUnlockCatId = catId;
      pinModalOpen = true;
      return;
    }
    favoritesOnly = false;
    if (searchTimer) {
      clearTimeout(searchTimer);
      searchTimer = null;
    }
    selectedCategoryId = catId;
    search = '';
    debouncedSearch = '';
    await resetAndLoad(catId, '');
  }

  function toggleFavoritesFilter() {
    favoritesOnly = !favoritesOnly;
    if (favoritesOnly) {
      const favSeries: MediaItem[] = favorites
        .filter((f) => f.portal_id === portal.id && f.kind === 'series')
        .map((f) => ({
          id: f.item_id,
          name: f.title,
          original_name: null,
          description: '',
          poster: f.poster,
          year: null,
          rating: null,
          genres: null,
          director: null,
          actors: null,
          duration: null,
          cmd: f.cmd ?? '',
          category_id: f.category_id ?? '*',
          is_series: true,
        }));
      resetListState();
      const nextSlots: Record<number, MediaItem> = {};
      favSeries.forEach((s, idx) => {
        nextSlots[idx] = s;
      });
      slots = nextSlots;
      loadedCount = favSeries.length;
      totalItems = favSeries.length;
      hasMore = false;
    } else {
      resetAndLoad(selectedCategoryId, debouncedSearch);
    }
  }

  function parseSeasonNum(season: SeasonItem | null): number | null {
    if (!season) return null;
    const n = Number.parseInt(season.season_number, 10);
    return Number.isNaN(n) ? null : n;
  }

  async function recordEpisodeProgress(
    ep: EpisodeItem,
    positionSecs: number,
    durationSecs: number,
    completed = false
  ) {
    const seriesId = selectedSeries?.id ?? ep.series_id ?? resumeEntryContext?.series_id;
    if (!seriesId) return;
    const seasonLabel = activeSeason?.name ? `${activeSeason.name} ` : '';
    const fullTitle = selectedSeries
      ? `${selectedSeries.name} - ${seasonLabel}E${ep.episode_number}`
      : (resumeEntryContext?.title ?? ep.title);
    const poster = selectedSeries?.poster ?? resumeEntryContext?.poster ?? null;
    try {
      watchProgress = await api.upsertWatchProgress({
        portal_id: portal.id,
        item_id: ep.id,
        media_type: 'episode',
        series_id: seriesId,
        season_id: ep.season_id || activeSeason?.id || resumeEntryContext?.season_id || null,
        season_num: parseSeasonNum(activeSeason) ?? resumeEntryContext?.season_num ?? null,
        episode_num: ep.episode_number,
        is_episode: ep.is_episode,
        uses_inline_series: ep.uses_inline_series,
        episode_media_type: ep.media_type || resumeEntryContext?.episode_media_type || null,
        title: fullTitle,
        poster,
        cmd: ep.cmd,
        position_secs: positionSecs,
        duration_secs: durationSecs,
        completed,
        updated_at: Math.floor(Date.now() / 1000),
      });
    } catch {}
  }

  async function handleToggleEpisodeWatched(ep: EpisodeItem) {
    if (!selectedSeries) return;
    const currentlyWatched = watchedEpisodeIds.has(ep.id);
    const seasonLabel = activeSeason?.name ? `${activeSeason.name} ` : '';
    const fullTitle = `${selectedSeries.name} - ${seasonLabel}E${ep.episode_number}`;
    try {
      watchProgress = await api.toggleWatchedStatus({
        portalId: portal.id,
        itemId: ep.id,
        mediaType: 'episode',
        seriesId: selectedSeries.id,
        seasonNum: parseSeasonNum(activeSeason),
        episodeNum: ep.episode_number,
        title: fullTitle,
        poster: selectedSeries.poster,
        cmd: ep.cmd,
        completed: !currentlyWatched,
      });
    } catch (err) {
      onNotify(String(err), true);
    }
  }

  async function handleResumeEpisode(entry: WatchProgressEntry) {
    if (playbackBusy) return;
    const ep: EpisodeItem = {
      id: entry.item_id,
      series_id: entry.series_id ?? '',
      season_id: entry.season_id ?? (entry.season_num != null ? String(entry.season_num) : ''),
      episode_number: entry.episode_num ?? 1,
      title: entry.title,
      cmd: entry.cmd,
      is_episode: entry.is_episode ?? !entry.cmd?.trim(),
      uses_inline_series: entry.uses_inline_series ?? false,
      media_type: entry.episode_media_type ?? 'series',
    };
    playbackBusy = true;
    try {
      await stopActiveMiniPlayer();
      const res = await api.playEpisode({
        episode: ep,
        title: entry.title,
        poster: entry.poster ?? null,
      });
      if (res.launched_vlc) {
        onNotify(`Playing "${entry.title}" in external player`);
      } else {
        if (res.vlc_error) onNotify(res.vlc_error, true);
        playingEpisode = ep;
        resumeEntryContext = entry;
        miniPlayerStartSecs =
          res.resume_position_secs ?? (entry.position_secs > 5 ? entry.position_secs : 0);
        miniPlayerTitle = res.title;
        miniPlayerUrl = res.proxy_url;
      }
    } catch (err) {
      onNotify(String(err), true);
    } finally {
      playbackBusy = false;
    }
  }

  async function handleRemoveEpisodeProgress(entry: WatchProgressEntry) {
    try {
      watchProgress = await api.removeWatchProgress(portal.id, entry.item_id, 'episode');
    } catch {}
  }

  async function loadPage(
    targetPage: number,
    isReset: boolean,
    seq: number,
    catId = effectiveCategory(),
    query = debouncedSearch
  ) {
    if (!isReset && (loading || !hasMore)) return;
    loading = true;
    try {
      const res = await api.getSeriesList(catId, targetPage, query, isReset);
      if (res.cancelled || seq !== requestId) return;

      totalItems = res.total_items;
      page = res.page;
      const totalPages = Math.max(1, Math.ceil(res.total_items / Math.max(1, res.page_size)));
      hasMore = res.items.length > 0 && res.page < totalPages;

      const startOffset = isReset ? 0 : loadedCount;
      const nextSlots = isReset ? {} : { ...slots };
      res.items.forEach((item, idx) => {
        nextSlots[startOffset + idx] = item;
      });
      const endOffset = startOffset + res.items.length;
      pageRanges = isReset
        ? [{ page: res.page, start: startOffset, end: endOffset }]
        : [...pageRanges, { page: res.page, start: startOffset, end: endOffset }];
      loadedCount = endOffset;
      slots = pruneSlotMap(nextSlots, Math.max(0, endOffset - 1), 240);
    } catch (err) {
      if (seq === requestId) onNotify(String(err), true);
    } finally {
      if (seq === requestId) loading = false;
    }
  }

  function loadMore() {
    if (!loading && hasMore && loadedCount > 0) {
      loadPage(page + 1, false, requestId);
    }
  }

  function handleRangeChange(startIdx: number, endIdx: number) {
    if (loadedCount === 0) return;
    const missingPages = new Set<number>();
    const clampedEnd = Math.min(endIdx, loadedCount);
    for (let i = startIdx; i < clampedEnd; i++) {
      if (!slots[i]) {
        const range = pageRanges.find((r) => i >= r.start && i < r.end);
        if (range && !hydratingPages.has(range.page)) {
          missingPages.add(range.page);
        }
      }
    }
    if (missingPages.size > 0) {
      hydratePages(Array.from(missingPages), startIdx, requestId);
    }
  }

  async function hydratePages(pages: number[], anchorIdx: number, seq: number) {
    const cat = effectiveCategory();
    const q = debouncedSearch;
    for (const p of pages) {
      hydratingPages.add(p);
      try {
        const res = await api.getSeriesList(cat, p, q, false);
        if (res.cancelled || seq !== requestId) return;
        const range = pageRanges.find((r) => r.page === p);
        if (range) {
          const nextSlots = { ...slots };
          res.items.forEach((item, idx) => {
            if (range.start + idx < range.end) {
              nextSlots[range.start + idx] = item;
            }
          });
          slots = pruneSlotMap(nextSlots, anchorIdx, 240);
        }
      } catch {
      } finally {
        hydratingPages.delete(p);
      }
    }
  }

  async function openSeriesDetail(series: MediaItem) {
    savedGridScrollTop = gridRef?.getScrollTop() ?? 0;
    const seq = ++detailSeq;
    seasonSeq += 1;
    selectedSeries = series;
    seasons = [];
    episodes = [];
    activeSeason = null;
    seasonsError = null;
    episodesError = null;
    loadingSeasons = true;
    loadingEpisodes = false;

    try {
      const fetchedSeasons = await api.getSeriesSeasons(series.id);
      if (seq !== detailSeq) return;
      seasons = fetchedSeasons;
      if (fetchedSeasons.length > 0) {
        const seasonOne =
          fetchedSeasons.find((s) => s.season_number.trim() === '1') ?? fetchedSeasons[0];
        await chooseSeason(series.id, seasonOne);
      }
    } catch (err) {
      if (seq === detailSeq) {
        seasonsError = String(err);
        onNotify(seasonsError, true);
      }
    } finally {
      if (seq === detailSeq) {
        loadingSeasons = false;
      }
    }
  }

  async function backToSeriesGrid() {
    detailSeq += 1;
    seasonSeq += 1;
    miniPlayerRef?.destroyPlayer();
    miniPlayerUrl = null;
    miniPlayerStartSecs = 0;
    playingEpisode = null;
    resumeEntryContext = null;
    selectedSeries = null;
    await tick();
    requestAnimationFrame(() => {
      gridRef?.setScrollTop(savedGridScrollTop);
    });
  }

  async function chooseSeason(seriesId: string, season: SeasonItem) {
    const seq = ++seasonSeq;
    activeSeason = season;
    episodes = [];
    episodesError = null;
    loadingEpisodes = true;
    try {
      const fetched = await api.getSeriesEpisodes(seriesId, season);
      if (seq !== seasonSeq) return;
      episodes = fetched;
    } catch (err) {
      if (seq === seasonSeq) {
        episodesError = String(err);
        onNotify(episodesError, true);
      }
    } finally {
      if (seq === seasonSeq) {
        loadingEpisodes = false;
      }
    }
  }

  async function stopActiveMiniPlayer() {
    const wasPlaying = Boolean(miniPlayerUrl);
    miniPlayerRef?.destroyPlayer();
    miniPlayerUrl = null;
    await tick();
    if (wasPlaying) {
      await new Promise((resolve) => setTimeout(resolve, 40));
    }
  }

  async function playEpisode(ep: EpisodeItem, forceVlc?: boolean) {
    if (!selectedSeries || playbackBusy) return;
    playbackBusy = true;
    playingEpisode = ep;
    resumeEntryContext = null;
    const seasonLabel = activeSeason?.name ? `${activeSeason.name} ` : '';
    const fullTitle = `${selectedSeries.name} - ${seasonLabel}E${ep.episode_number}`;
    try {
      await stopActiveMiniPlayer();
      const existingProgress = watchProgress.find(
        (w) => w.media_type === 'episode' && w.item_id === ep.id
      );
      const savedResume =
        existingProgress && !existingProgress.completed && existingProgress.position_secs > 5
          ? existingProgress.position_secs
          : undefined;
      const downloaded = downloadsStore.findForMedia(portal.id, 'episode', ep.id);

      let res = null;
      if (downloaded?.status === 'completed' && downloaded.filePath) {
        try {
          res = await api.playLocalMedia({
            filePath: downloaded.filePath,
            title: fullTitle,
            forceVlc,
            resumeSecs: savedResume,
          });
        } catch {
          res = null;
        }
      }

      if (!res) {
        res = await api.playEpisode({
          episode: ep,
          title: fullTitle,
          poster: selectedSeries.poster,
          forceVlc,
        });
      }

      if (res.launched_vlc) {
        onNotify(`Playing "${fullTitle}" in external player`);
        if (!existingProgress || existingProgress.position_secs <= 5) {
          recordEpisodeProgress(ep, 1, 0, false);
        }
      } else {
        if (res.vlc_error) onNotify(res.vlc_error, true);
        miniPlayerStartSecs = res.resume_position_secs ?? savedResume ?? 0;
        miniPlayerTitle = res.title;
        miniPlayerUrl = res.proxy_url;
      }
    } catch (err) {
      onNotify(String(err), true);
    } finally {
      playbackBusy = false;
    }
  }

  async function enqueueEpisodeDownload(ep: EpisodeItem) {
    if (!selectedSeries) return;
    const seasonNum = parseSeasonNum(activeSeason) ?? 1;
    try {
      await downloadsStore.enqueue({
        mediaType: 'episode',
        mediaId: ep.id,
        title: ep.title,
        seriesName: selectedSeries.name,
        seasonNumber: seasonNum,
        episodeNumber: ep.episode_number,
        posterUrl: selectedSeries.poster,
        sourceId: portal.id,
        streamCmdOrUrl: ep.cmd,
        episodeMeta: ep,
      });
      onNotify(`Queued "${selectedSeries.name} - E${ep.episode_number}" for offline download`);
    } catch (err) {
      onNotify(String(err), true);
    }
  }

  async function enqueueSeasonDownload() {
    if (!selectedSeries || episodes.length === 0) return;
    const seasonNum = parseSeasonNum(activeSeason) ?? 1;
    try {
      const descriptors = episodes.map((ep) => ({
        episodeId: ep.id,
        sourceId: portal.id,
        seriesId: selectedSeries!.id,
        seriesName: selectedSeries!.name,
        seasonNumber: seasonNum,
        episodeNumber: ep.episode_number,
        episodeTitle: ep.title,
        posterUrl: selectedSeries!.poster,
        streamCmdOrUrl: ep.cmd,
        episodeMeta: ep,
      }));
      const res = await downloadsStore.enqueueSeason(descriptors);
      if (res.queuedCount > 0) {
        onNotify(
          `Queued ${res.queuedCount} episode${res.queuedCount === 1 ? '' : 's'} for offline download${
            res.skippedCount > 0 ? ` (${res.skippedCount} skipped)` : ''
          }`
        );
      } else {
        onNotify('All episodes in this season are already downloaded or queued.');
      }
    } catch (err) {
      onNotify(String(err), true);
    }
  }

  async function handleCopyEpisodeUrl(ep: EpisodeItem) {
    if (copyingEpisodeId || playbackBusy) return;
    copyingEpisodeId = ep.id;
    try {
      await stopActiveMiniPlayer();
      const url = await api.createEpisodeLink(ep);
      await navigator.clipboard.writeText(url);
      onNotify(`Copied stream URL for "${ep.title}"`);
    } catch (err) {
      onNotify(String(err), true);
    } finally {
      copyingEpisodeId = null;
    }
  }

  function toggleFav(series: MediaItem) {
    onToggleFavorite({
      portal_id: portal.id,
      kind: 'series',
      item_id: series.id,
      title: series.name,
      poster: series.poster,
      cmd: series.cmd,
      category_id: series.category_id,
      extra: series.year,
    });
  }
</script>

{#if selectedSeries}
  {@const detailPoster = trackThumbnailUrl(selectedSeries.poster)}
  <div class="flex h-full min-h-0 flex-col overflow-hidden {miniPlayerUrl ? 'bg-transparent' : 'bg-surface-950'}">
    <!-- Top Back Bar -->
    <div class="z-10 flex shrink-0 items-center justify-between gap-3 border-b border-surface-700/70 bg-surface-900/90 px-5 py-3">
      <div class="flex min-w-0 items-center gap-3">
        <button
          type="button"
          onclick={backToSeriesGrid}
          class="flex shrink-0 items-center gap-1.5 rounded-xl border border-surface-700 bg-surface-850 px-3 py-1.5 text-xs font-semibold text-slate-200 hover:border-accent-500/60 hover:bg-surface-800 hover:text-white"
        >
          <ArrowLeft class="h-3.5 w-3.5" /> Back to Series
        </button>
        <h2 class="truncate text-sm font-bold text-white">{selectedSeries.name}</h2>
      </div>

      <button
        type="button"
        onclick={() => selectedSeries && toggleFav(selectedSeries)}
        class="flex shrink-0 items-center gap-1.5 rounded-xl border border-surface-700 px-3 py-1.5 text-xs font-medium {favoriteIds.has(
          selectedSeries.id
        )
          ? 'border-amber-400/50 bg-amber-400/15 text-amber-300'
          : 'text-slate-300 hover:bg-surface-800'}"
      >
        <Star class="h-3.5 w-3.5" />
        {favoriteIds.has(selectedSeries.id) ? 'Favorited' : 'Favorite'}
      </button>
    </div>

    <div class="flex flex-1 min-h-0 flex-col lg:flex-row overflow-hidden">
      <!-- Left Column: Series Metadata, Season Selector, and Scrollable Episodes -->
      <div class="flex min-h-0 flex-1 min-w-0 flex-col overflow-hidden">
        <!-- Series Metadata + Season Selector -->
        <div class="shrink-0 border-b border-surface-800 bg-surface-900/40 px-5 py-4 space-y-3">
          <div class="flex flex-col gap-4 sm:flex-row">
            <div class="h-32 w-22 shrink-0 overflow-hidden rounded-xl border border-surface-800 bg-surface-850 flex items-center justify-center">
              {#if detailPoster}
                <img
                  src={detailPoster}
                  alt={selectedSeries.name}
                  width="88"
                  height="128"
                  loading="lazy"
                  decoding="async"
                  referrerpolicy="no-referrer"
                  class="h-full w-full object-cover"
                  onerror={(e) => {
                    markImageFailed(selectedSeries?.poster);
                    (e.currentTarget as HTMLImageElement).style.display = 'none';
                  }}
                />
              {:else}
                <Clapperboard class="h-7 w-7 text-slate-600" />
              {/if}
            </div>

            <div class="min-w-0 flex-1 space-y-2">
              <div class="flex flex-wrap items-center gap-2 text-xs text-slate-300">
                {#if selectedSeries.year}
                  <span class="rounded bg-surface-800 px-2 py-0.5 font-mono">{selectedSeries.year}</span>
                {/if}
                {#if selectedSeries.rating}
                  <span class="rounded bg-amber-500/15 px-2 py-0.5 font-mono text-amber-300">
                    ★ {selectedSeries.rating}
                  </span>
                {/if}
                {#if selectedSeries.genres}
                  <span class="rounded bg-surface-800 px-2 py-0.5">{selectedSeries.genres}</span>
                {/if}
              </div>

              <p class="line-clamp-3 text-xs leading-relaxed text-slate-300">
                {selectedSeries.description || 'No synopsis available for this series.'}
              </p>

              {#if selectedSeries.director || selectedSeries.actors}
                <div class="flex flex-wrap gap-x-4 gap-y-1 text-[11px] text-slate-400">
                  {#if selectedSeries.director}
                    <span class="truncate max-w-sm">
                      <strong class="text-slate-300">Director:</strong> {selectedSeries.director}
                    </span>
                  {/if}
                  {#if selectedSeries.actors}
                    <span class="truncate max-w-md">
                      <strong class="text-slate-300">Cast:</strong> {selectedSeries.actors}
                    </span>
                  {/if}
                </div>
              {/if}
            </div>
          </div>

          <!-- Season Selector -->
          {#if loadingSeasons}
            <div class="flex items-center gap-2 py-1 text-xs text-slate-400">
              <Loader2 class="h-4 w-4 animate-spin text-accent-400" /> Loading seasons...
            </div>
          {:else if seasonsError}
            <div class="flex items-center gap-2 rounded-xl border border-rose-500/40 bg-rose-950/40 px-3.5 py-2 text-xs text-rose-200">
              <AlertCircle class="h-4 w-4 shrink-0 text-rose-400" />
              <span class="truncate">{seasonsError}</span>
            </div>
          {:else if seasons.length === 0}
            <div class="rounded-xl border border-dashed border-surface-700 px-4 py-3 text-xs text-slate-400">
              No seasons were returned by this portal for this series.
            </div>
          {:else}
            <div class="flex items-center gap-1.5 overflow-x-auto pb-0.5">
              {#each seasons as season (season.id)}
                {@const active = activeSeason?.id === season.id}
                <button
                  type="button"
                  onclick={() => selectedSeries && chooseSeason(selectedSeries.id, season)}
                  class="shrink-0 rounded-xl px-3 py-1.5 text-xs font-semibold transition-colors {active
                    ? 'bg-accent-500 text-white'
                    : 'bg-surface-850 text-slate-300 hover:bg-surface-800 hover:text-white'}"
                >
                  {season.name}
                </button>
              {/each}
            </div>
          {/if}
        </div>

        <!-- Scrollable Episodes List -->
        <div class="flex flex-1 min-h-0 flex-col overflow-hidden px-5 py-3">
          <div class="mb-2 flex shrink-0 items-center justify-between">
            <span class="text-xs font-semibold uppercase tracking-wider text-slate-400">
              {activeSeason ? `${activeSeason.name} Episodes` : 'Episodes'}
              {#if !loadingEpisodes && episodes.length > 0}
                <span class="ml-1.5 rounded bg-surface-800 px-1.5 py-0.5 font-mono text-[10px] text-slate-300">
                  {episodes.length}
                </span>
              {/if}
            </span>

            <div class="flex items-center gap-2">
              {#if !loadingEpisodes && episodes.length > 0}
                {#if seasonDownloadSummary.completed === seasonDownloadSummary.total}
                  <span class="flex items-center gap-1.5 rounded-lg border border-emerald-500/40 bg-emerald-500/15 px-3 py-1 text-xs font-semibold text-emerald-300">
                    <CheckCircle2 class="h-3.5 w-3.5" />
                    Season Downloaded
                  </span>
                {:else if seasonDownloadSummary.active > 0}
                  <button
                    type="button"
                    onclick={enqueueSeasonDownload}
                    title="Download remaining episodes in this season"
                    class="flex items-center gap-1.5 rounded-lg border border-accent-500/40 bg-accent-500/15 px-3 py-1 text-xs font-semibold text-accent-300 hover:bg-accent-500/25"
                  >
                    <Loader2 class="h-3.5 w-3.5 animate-spin" />
                    Downloading Season ({seasonDownloadSummary.completed}/{seasonDownloadSummary.total})
                  </button>
                {:else}
                  <button
                    type="button"
                    onclick={enqueueSeasonDownload}
                    class="flex items-center gap-1.5 rounded-lg border border-surface-700 bg-surface-850 px-3 py-1 text-xs font-semibold text-slate-200 hover:border-accent-500/50 hover:text-white"
                  >
                    <Download class="h-3.5 w-3.5 text-accent-400" />
                    Download Season ({seasonDownloadSummary.total})
                  </button>
                {/if}
              {/if}

              {#if nextUnwatchedEpisode}
                <button
                  type="button"
                  onclick={() => nextUnwatchedEpisode && playEpisode(nextUnwatchedEpisode)}
                  class="flex items-center gap-1.5 rounded-lg bg-accent-500/20 px-3 py-1 text-xs font-semibold text-accent-300 hover:bg-accent-500 hover:text-white"
                >
                  <SkipForward class="h-3.5 w-3.5" />
                  Next Episode (E{nextUnwatchedEpisode.episode_number})
                </button>
              {/if}
            </div>
          </div>

          <div class="flex-1 min-h-0 overflow-y-auto overscroll-contain space-y-1.5 pr-1">
            {#if loadingEpisodes}
              <div class="flex items-center gap-2 py-8 text-xs text-slate-400">
                <Loader2 class="h-4 w-4 animate-spin text-accent-400" /> Loading episodes...
              </div>
            {:else if episodesError}
              <div class="flex items-center gap-2 rounded-xl border border-rose-500/40 bg-rose-950/40 px-4 py-3 text-xs text-rose-200">
                <AlertCircle class="h-4 w-4 shrink-0 text-rose-400" />
                <span>{episodesError}</span>
              </div>
            {:else if !loadingSeasons && seasons.length > 0 && episodes.length === 0}
              <div class="flex flex-col items-center justify-center gap-2 rounded-xl border border-dashed border-surface-700 py-10 text-center text-xs text-slate-400">
                <Film class="h-6 w-6 text-slate-600" />
                <span>No episodes found for {activeSeason?.name ?? 'this season'}.</span>
              </div>
            {:else}
              {#each episodes as ep (ep.id)}
                {@const isWatched = watchedEpisodeIds.has(ep.id)}
                <div
                  class="flex h-[56px] shrink-0 items-center justify-between gap-3 rounded-xl border px-3.5 {isWatched
                    ? 'border-emerald-500/30 bg-surface-900/70'
                    : 'border-surface-800 bg-surface-900 hover:border-surface-700'}"
                >
                  <div class="flex min-w-0 items-center gap-3">
                    <span
                      class="flex h-7 w-9 shrink-0 items-center justify-center rounded-lg bg-surface-800 font-mono text-xs font-bold text-accent-300"
                    >
                      E{ep.episode_number}
                    </span>
                    <span class="truncate text-xs font-medium text-white" title={ep.title}>
                      {ep.title}
                    </span>
                    {#if isWatched}
                      <span class="inline-flex shrink-0 items-center gap-1 rounded-full bg-emerald-500/15 px-2 py-0.5 text-[10px] font-semibold text-emerald-300">
                        <CheckCircle2 class="h-3 w-3" /> Watched
                      </span>
                    {/if}
                  </div>

                  <div class="flex shrink-0 items-center gap-1.5">
                    <button
                      type="button"
                      onclick={() => handleToggleEpisodeWatched(ep)}
                      title={isWatched ? 'Mark Unwatched' : 'Mark Watched'}
                      class="rounded-lg border p-1.5 {isWatched
                        ? 'border-emerald-500/40 bg-emerald-500/15 text-emerald-300'
                        : 'border-surface-700 bg-surface-850 text-slate-400 hover:text-white'}"
                    >
                      <CheckCircle2 class="h-3.5 w-3.5" />
                    </button>
                    <button
                      type="button"
                      onclick={() => playEpisode(ep)}
                      disabled={playbackBusy}
                      class="flex items-center gap-1 rounded-lg bg-accent-500 px-3 py-1.5 text-xs font-semibold text-white hover:bg-accent-400 disabled:opacity-50"
                    >
                      <Play class="h-3 w-3" /> Play
                    </button>
                    <button
                      type="button"
                      onclick={() => playEpisode(ep, true)}
                      disabled={playbackBusy}
                      title="Play in external VLC"
                      class="flex items-center gap-1 rounded-lg border border-surface-700 bg-surface-850 px-2.5 py-1.5 text-xs font-medium text-slate-200 hover:bg-surface-800 disabled:opacity-50"
                    >
                      <ExternalLink class="h-3 w-3" /> VLC
                    </button>
                    <button
                      type="button"
                      onclick={() => handleCopyEpisodeUrl(ep)}
                      disabled={copyingEpisodeId === ep.id || playbackBusy}
                      title="Resolve and copy episode stream URL"
                      class="flex items-center gap-1 rounded-lg border border-surface-700 bg-surface-850 px-2.5 py-1.5 text-xs font-medium text-slate-200 hover:bg-surface-800 disabled:opacity-50"
                    >
                      <Copy class="h-3 w-3" />
                      {copyingEpisodeId === ep.id ? 'Copying...' : 'Copy'}
                    </button>
                    <button
                      type="button"
                      onclick={() => playEpisode(ep, false)}
                      disabled={playbackBusy}
                      title="Play in Built-in Player"
                      class="flex items-center gap-1 rounded-lg border border-surface-700 bg-surface-850 px-2.5 py-1.5 text-xs font-medium text-slate-200 hover:bg-surface-800 disabled:opacity-50"
                    >
                      <Play class="h-3 w-3" /> Built-in
                    </button>
                    <DownloadButton
                      compact={true}
                      item={downloadsStore.findForMedia(portal.id, 'episode', ep.id)}
                      onDownload={() => enqueueEpisodeDownload(ep)}
                      onPause={(id) => downloadsStore.pause(id)}
                      onResume={(id) => downloadsStore.resume(id)}
                      onPlayOffline={() => playEpisode(ep)}
                    />
                  </div>
                </div>
              {/each}
            {/if}
          </div>
        </div>
      </div>

      <!-- Right Pinned Player Pane (transparent over native libmpv surface, never overlaps episodes) -->
      {#if miniPlayerUrl}
        <div
          class="z-10 flex w-full shrink-0 flex-col justify-start border-b border-surface-800 bg-transparent p-4 lg:w-[460px] lg:border-b-0 lg:border-l xl:w-[540px]"
        >
          <MiniPlayer
            bind:this={miniPlayerRef}
            streamUrl={miniPlayerUrl}
            title={miniPlayerTitle}
            isLive={false}
            startSecs={miniPlayerStartSecs}
            onOpenInVlc={() => playingEpisode && playEpisode(playingEpisode, true)}
            onClose={() => {
              miniPlayerUrl = null;
              miniPlayerStartSecs = 0;
              playingEpisode = null;
            }}
            onProgress={(pos, dur) => playingEpisode && recordEpisodeProgress(playingEpisode, pos, dur)}
          />
        </div>
      {/if}
    </div>
  </div>
{:else}
  <div class="flex h-full min-h-0 flex-col overflow-hidden {miniPlayerUrl ? 'bg-transparent' : ''}">
    {#if miniPlayerUrl}
      <div class="z-10 shrink-0 border-b border-surface-800 bg-transparent px-5 py-3">
        <div class="mx-auto w-full max-w-3xl bg-transparent">
          <MiniPlayer
            bind:this={miniPlayerRef}
            streamUrl={miniPlayerUrl}
            title={miniPlayerTitle}
            isLive={false}
            startSecs={miniPlayerStartSecs}
            onOpenInVlc={() => playingEpisode && playEpisode(playingEpisode, true)}
            onClose={() => {
              miniPlayerUrl = null;
              miniPlayerStartSecs = 0;
              playingEpisode = null;
              resumeEntryContext = null;
            }}
            onProgress={(pos, dur) => playingEpisode && recordEpisodeProgress(playingEpisode, pos, dur)}
          />
        </div>
      </div>
    {/if}
    <div class="shrink-0 border-b border-surface-700/70 bg-surface-900/70 px-5 py-3 space-y-2.5">
      <div class="flex items-center justify-between gap-4">
        <div class="flex items-center gap-2">
          <h2 class="text-sm font-bold text-white">TV Series</h2>
          <span class="rounded-full bg-surface-800 px-2 py-0.5 font-mono text-[11px] text-slate-400">
            {totalItems}
          </span>
        </div>

        <div class="relative w-72">
          <Search class="pointer-events-none absolute left-3 top-2.5 h-3.5 w-3.5 text-slate-500" />
          <input
            type="text"
            value={search}
            oninput={handleSearchInput}
            placeholder="Search all TV series..."
            class="w-full rounded-xl border border-surface-700 bg-surface-850 py-1.5 pl-8 pr-8 text-xs text-white placeholder-slate-500 focus:border-accent-500 focus:outline-none"
          />
          {#if search}
            <button
              type="button"
              onclick={clearSearch}
              title="Clear search"
              class="absolute right-2.5 top-2 rounded p-0.5 text-slate-400 hover:text-white"
            >
              <X class="h-3.5 w-3.5" />
            </button>
          {/if}
        </div>
      </div>

      <div class="flex items-center gap-1.5 overflow-x-auto pb-1">
        <button
          type="button"
          onclick={toggleFavoritesFilter}
          class="flex shrink-0 items-center gap-1 rounded-full px-3 py-1 text-xs font-medium {favoritesOnly
            ? 'bg-amber-500 text-white'
            : 'bg-surface-850 text-amber-300 hover:bg-surface-800'}"
        >
          <Star class="h-3 w-3 {favoritesOnly ? 'fill-current' : ''}" /> Favorites ({favoriteIds.size})
        </button>

        {#each visibleCategories as cat (cat.id)}
          {@const active = !favoritesOnly && !debouncedSearch && cat.id === selectedCategoryId}
          {@const locked = isCategoryPinProtected(cat, categoryPrefs, pinEnabled) && !pinUnlocked}
          <button
            onclick={() => selectCategory(cat.id)}
            class="flex shrink-0 items-center gap-1 rounded-full px-3 py-1 text-xs font-medium {active
              ? 'bg-accent-500 text-white'
              : 'bg-surface-850 text-slate-300 hover:bg-surface-800'}"
          >
            {#if locked}
              <Lock class="h-3 w-3 text-amber-400" />
            {/if}
            <span>{cat.title}</span>
          </button>
        {/each}

        <button
          type="button"
          onclick={() => (catManagerOpen = true)}
          title="Manage Categories"
          class="ml-auto shrink-0 rounded-full border border-surface-700 bg-surface-850 p-1.5 text-slate-400 hover:text-white"
        >
          <SlidersHorizontal class="h-3.5 w-3.5" />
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
            class="shrink-0 rounded-full border border-amber-500/40 bg-amber-500/15 p-1.5 text-amber-300"
          >
            <Unlock class="h-3.5 w-3.5" />
          </button>
        {/if}
      </div>
    </div>

    <ContinueWatchingShelf
      items={seriesContinueItems}
      onResume={handleResumeEpisode}
      onRemove={handleRemoveEpisodeProgress}
    />

    <div class="flex-1 h-full min-h-0 overflow-hidden p-4">
      <VirtualGrid
        bind:this={gridRef}
        totalCount={loading && loadedCount === 0 ? 12 : loadedCount}
        getItem={(idx) => slots[idx]}
        minColumnWidth={165}
        rowHeight={285}
        overscanRows={1}
        initialScrollTop={savedGridScrollTop}
        onRangeChange={handleRangeChange}
        onNearEnd={loadMore}
      >
        {#snippet card(series)}
          {#if series}
            {@const poster = trackThumbnailUrl(series.poster)}
            <button
              onclick={() => openSeriesDetail(series)}
              class="group flex h-full w-full flex-col overflow-hidden rounded-xl border border-surface-800 bg-surface-900 text-left hover:border-accent-500/60"
            >
              <div class="relative flex-1 w-full overflow-hidden bg-surface-850">
                {#if poster}
                  <img
                    src={poster}
                    alt={series.name}
                    width="165"
                    height="225"
                    loading="lazy"
                    decoding="async"
                    referrerpolicy="no-referrer"
                    class="h-full w-full object-cover"
                    onerror={(e) => {
                      markImageFailed(series.poster);
                      (e.currentTarget as HTMLImageElement).style.display = 'none';
                    }}
                  />
                {:else}
                  <div class="flex h-full w-full items-center justify-center">
                    <Clapperboard class="h-8 w-8 text-slate-600" />
                  </div>
                {/if}
                {#if series.rating}
                  <span
                    class="absolute right-2 top-2 rounded-md bg-black/80 px-1.5 py-0.5 font-mono text-[10px] font-bold text-amber-300"
                  >
                    ★ {series.rating}
                  </span>
                {/if}
              </div>
              <div class="p-2.5">
                <div class="truncate text-xs font-semibold text-slate-100">{series.name}</div>
                <div class="mt-0.5 flex items-center justify-between text-[11px] text-slate-500">
                  <span>{series.year ?? ''}</span>
                  <span class="truncate max-w-[100px]">{series.genres ?? ''}</span>
                </div>
              </div>
            </button>
          {:else}
            <div class="flex h-full w-full flex-col overflow-hidden rounded-xl border border-surface-800 bg-surface-900">
              <div class="flex-1 bg-surface-850"></div>
              <div class="p-2.5 space-y-1.5">
                <div class="h-3 w-3/4 rounded bg-surface-800"></div>
                <div class="h-2.5 w-1/2 rounded bg-surface-800"></div>
              </div>
            </div>
          {/if}
        {/snippet}
      </VirtualGrid>

      {#if loading}
        <div class="pointer-events-none fixed bottom-4 right-6 flex items-center gap-2 rounded-full border border-surface-700 bg-surface-800 px-3 py-1.5 text-xs text-slate-300">
          <Loader2 class="h-3.5 w-3.5 animate-spin text-accent-400" /> Loading series...
        </div>
      {/if}
    </div>
  </div>
{/if}

<CategoryManagerModal
  open={catManagerOpen}
  portalId={portal.id}
  section="series"
  {categories}
  prefs={categoryPrefs}
  {pinEnabled}
  onClose={() => (catManagerOpen = false)}
  onSaved={(next) => (categoryPrefs = next)}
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
