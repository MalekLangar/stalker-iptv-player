<script lang="ts">
  import { onDestroy, untrack } from 'svelte';
  import {
    Search,
    Film,
    Star,
    ExternalLink,
    Play,
    X,
    Loader2,
    SlidersHorizontal,
    Lock,
    Unlock,
    CheckCircle2,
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
    FavoriteItem,
    MediaItem,
    PortalProfile,
    WatchProgressEntry,
  } from '../types';
  import VirtualGrid from './VirtualGrid.svelte';
  import MiniPlayer from './MiniPlayer.svelte';
  import CategoryManagerModal from './CategoryManagerModal.svelte';
  import PinModal from './PinModal.svelte';
  import DownloadButton from './DownloadButton.svelte';
  import { downloadsStore, downloadPct } from '../downloads.svelte';
  import ContinueWatchingShelf from './ContinueWatchingShelf.svelte';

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

  let selectedMovie: MediaItem | null = $state(null);
  let miniPlayerUrl: string | null = $state(null);
  let miniPlayerTitle = $state('');
  let miniPlayerStartSecs = $state(0);
  let miniPlayerRef: ReturnType<typeof MiniPlayer> | undefined = $state();
  let gridRef: ReturnType<typeof VirtualGrid<MediaItem>> | undefined = $state();

  let favoriteIds = $derived(
    new Set(
      favorites
        .filter((f) => f.portal_id === portal.id && f.kind === 'vod')
        .map((f) => f.item_id)
    )
  );

  let visibleCategories = $derived(applyCategoryPrefsFrontend(categories, categoryPrefs));
  let vodContinueItems = $derived(
    watchProgress.filter((w) => w.media_type === 'vod' && !w.completed)
  );
  let watchedVodIds = $derived(
    new Set(watchProgress.filter((w) => w.media_type === 'vod' && w.completed).map((w) => w.item_id))
  );

  $effect(() => {
    const _pid = portal.id;
    untrack(() => {
      void downloadsStore.init();
      initVod();
    });
  });

  onDestroy(() => {
    if (searchTimer) clearTimeout(searchTimer);
    miniPlayerRef?.destroyPlayer();
    miniPlayerUrl = null;
    api.cancelCatalogRequests('vod').catch(() => {});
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

  async function initVod() {
    if (searchTimer) {
      clearTimeout(searchTimer);
      searchTimer = null;
    }
    selectedCategoryId = '*';
    search = '';
    debouncedSearch = '';
    const seq = ++requestId;
    resetListState();
    await Promise.all([
      api
        .getVodCategories()
        .then((cats) => {
          if (seq === requestId) categories = cats;
        })
        .catch((err) => {
          if (seq === requestId) onNotify(String(err), true);
        }),
      api.getCategoryPrefs(portal.id, 'vod').then((prefs) => {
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
      const favMovies: MediaItem[] = favorites
        .filter((f) => f.portal_id === portal.id && f.kind === 'vod')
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
          is_series: false,
        }));
      resetListState();
      const nextSlots: Record<number, MediaItem> = {};
      favMovies.forEach((m, idx) => {
        nextSlots[idx] = m;
      });
      slots = nextSlots;
      loadedCount = favMovies.length;
      totalItems = favMovies.length;
      hasMore = false;
    } else {
      resetAndLoad(selectedCategoryId, debouncedSearch);
    }
  }

  async function recordVodProgress(movie: MediaItem, positionSecs: number, durationSecs: number, completed = false) {
    try {
      watchProgress = await api.upsertWatchProgress({
        portal_id: portal.id,
        item_id: movie.id,
        media_type: 'vod',
        title: movie.name,
        poster: movie.poster,
        cmd: movie.cmd,
        position_secs: positionSecs,
        duration_secs: durationSecs,
        completed,
        updated_at: Math.floor(Date.now() / 1000),
      });
    } catch {}
  }

  async function handleResumeVod(entry: WatchProgressEntry) {
    const movie: MediaItem = {
      id: entry.item_id,
      name: entry.title,
      original_name: null,
      description: '',
      poster: entry.poster ?? null,
      year: null,
      rating: null,
      genres: null,
      director: null,
      actors: null,
      duration: null,
      cmd: entry.cmd,
      category_id: '*',
      is_series: false,
    };
    selectedMovie = movie;
    void playMovie(movie);
  }

  async function handleRemoveVodProgress(entry: WatchProgressEntry) {
    try {
      watchProgress = await api.removeWatchProgress(portal.id, entry.item_id, 'vod');
    } catch {}
  }

  async function handleToggleVodWatched(movie: MediaItem) {
    const currentlyWatched = watchedVodIds.has(movie.id);
    try {
      watchProgress = await api.toggleWatchedStatus({
        portalId: portal.id,
        itemId: movie.id,
        mediaType: 'vod',
        title: movie.name,
        poster: movie.poster,
        cmd: movie.cmd,
        completed: !currentlyWatched,
      });
    } catch (err) {
      onNotify(String(err), true);
    }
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
      const res = await api.getVodList(catId, targetPage, query, isReset);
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
        const res = await api.getVodList(cat, p, q, false);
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

  let playbackBusy = $state(false);

  async function playMovie(movie: MediaItem, forceVlc?: boolean) {
    if (playbackBusy) return;
    playbackBusy = true;
    const wasPlaying = Boolean(miniPlayerUrl);
    miniPlayerRef?.destroyPlayer();
    miniPlayerUrl = null;
    if (wasPlaying) {
      await new Promise((resolve) => setTimeout(resolve, 40));
    }
    try {
      const existingProgress = watchProgress.find(
        (w) => w.media_type === 'vod' && w.item_id === movie.id
      );
      const savedResume =
        existingProgress && !existingProgress.completed && existingProgress.position_secs > 5
          ? existingProgress.position_secs
          : undefined;
      const downloaded = downloadsStore.findForMedia(portal.id, 'movie', movie.id);

      let res = null;
      if (downloaded?.status === 'completed' && downloaded.filePath) {
        try {
          res = await api.playLocalMedia({
            filePath: downloaded.filePath,
            title: movie.name,
            forceVlc,
            resumeSecs: savedResume,
          });
        } catch {
          res = null;
        }
      }

      if (!res) {
        res = await api.playMedia({
          mediaType: 'vod',
          itemId: movie.id,
          title: movie.name,
          poster: movie.poster,
          cmd: movie.cmd,
          forceVlc,
        });
      }

      if (res.launched_vlc) {
        onNotify(`Playing "${movie.name}" in external player`);
        if (!existingProgress || existingProgress.position_secs <= 5) {
          recordVodProgress(movie, 1, 0, false);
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

  async function enqueueMovieDownload(movie: MediaItem) {
    try {
      await downloadsStore.enqueue({
        mediaType: 'movie',
        mediaId: movie.id,
        title: movie.name,
        posterUrl: movie.poster,
        sourceId: portal.id,
        streamCmdOrUrl: movie.cmd,
      });
      onNotify(`Queued "${movie.name}" for offline download`);
    } catch (err) {
      onNotify(String(err), true);
    }
  }

  function toggleFav(movie: MediaItem) {
    onToggleFavorite({
      portal_id: portal.id,
      kind: 'vod',
      item_id: movie.id,
      title: movie.name,
      poster: movie.poster,
      cmd: movie.cmd,
      category_id: movie.category_id,
      extra: movie.year,
    });
  }
</script>

<div class="flex h-full min-h-0 flex-col overflow-hidden">
  <div class="shrink-0 border-b border-surface-700/70 bg-surface-900/70 px-5 py-3 space-y-2.5">
    <div class="flex items-center justify-between gap-4">
      <div class="flex items-center gap-2">
        <h2 class="text-sm font-bold text-white">Movies (VOD)</h2>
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
          placeholder="Search all movies..."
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
    items={vodContinueItems}
    onResume={handleResumeVod}
    onRemove={handleRemoveVodProgress}
  />

  <div class="flex-1 h-full min-h-0 overflow-hidden p-4">
    <VirtualGrid
      bind:this={gridRef}
      totalCount={loading && loadedCount === 0 ? 12 : loadedCount}
      getItem={(idx) => slots[idx]}
      minColumnWidth={165}
      rowHeight={285}
      overscanRows={1}
      onRangeChange={handleRangeChange}
      onNearEnd={loadMore}
    >
      {#snippet card(movie)}
        {#if movie}
          {@const poster = trackThumbnailUrl(movie.poster)}
          {@const dl = downloadsStore.findForMedia(portal.id, 'movie', movie.id)}
          <button
            onclick={() => (selectedMovie = movie)}
            class="group flex h-full w-full flex-col overflow-hidden rounded-xl border border-surface-800 bg-surface-900 text-left hover:border-accent-500/60"
          >
            <div class="relative flex-1 w-full overflow-hidden bg-surface-850">
              {#if poster}
                <img
                  src={poster}
                  alt={movie.name}
                  width="165"
                  height="225"
                  loading="lazy"
                  decoding="async"
                  referrerpolicy="no-referrer"
                  class="h-full w-full object-cover"
                  onerror={(e) => {
                    markImageFailed(movie.poster);
                    (e.currentTarget as HTMLImageElement).style.display = 'none';
                  }}
                />
              {:else}
                <div class="flex h-full w-full items-center justify-center">
                  <Film class="h-8 w-8 text-slate-600" />
                </div>
              {/if}
              {#if movie.rating}
                <span
                  class="absolute right-2 top-2 rounded-md bg-black/80 px-1.5 py-0.5 font-mono text-[10px] font-bold text-amber-300"
                >
                  ★ {movie.rating}
                </span>
              {/if}
              {#if dl?.status === 'completed'}
                <span
                  class="absolute left-2 top-2 flex items-center gap-1 rounded-md bg-emerald-500/90 px-1.5 py-0.5 text-[10px] font-bold text-white shadow"
                >
                  <CheckCircle2 class="h-3 w-3" /> Offline
                </span>
              {:else if dl && (dl.status === 'downloading' || dl.status === 'queued')}
                <span
                  class="absolute left-2 top-2 flex items-center gap-1 rounded-md bg-accent-500/90 px-1.5 py-0.5 font-mono text-[10px] font-bold text-white shadow"
                >
                  <Download class="h-3 w-3" /> {downloadPct(dl)}%
                </span>
              {/if}
            </div>
            <div class="p-2.5">
              <div class="truncate text-xs font-semibold text-slate-100">{movie.name}</div>
              <div class="mt-0.5 flex items-center justify-between text-[11px] text-slate-500">
                <span>{movie.year ?? ''}</span>
                <span class="truncate max-w-[100px]">{movie.genres ?? ''}</span>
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
        <Loader2 class="h-3.5 w-3.5 animate-spin text-accent-400" /> Loading titles...
      </div>
    {/if}
  </div>
</div>

{#if selectedMovie}
  {@const detailPoster = trackThumbnailUrl(selectedMovie.poster)}
  <div class="fixed inset-0 z-40 flex items-center justify-center bg-black/80 p-4">
    <div
      class="flex max-h-[88vh] w-full max-w-3xl flex-col overflow-hidden rounded-2xl border border-surface-700 bg-surface-900"
    >
      <div class="flex shrink-0 items-center justify-between border-b border-surface-700 px-5 py-3.5">
        <h3 class="truncate text-base font-bold text-white">{selectedMovie.name}</h3>
        <button
          onclick={() => {
            miniPlayerRef?.destroyPlayer();
            miniPlayerUrl = null;
            selectedMovie = null;
          }}
          class="rounded-lg p-1 text-slate-400 hover:bg-surface-800 hover:text-white"
        >
          <X class="h-5 w-5" />
        </button>
      </div>

      <div class="min-h-0 overflow-y-auto overscroll-contain p-5 space-y-4">
        <MiniPlayer
          bind:this={miniPlayerRef}
          streamUrl={miniPlayerUrl}
          title={miniPlayerTitle}
          startSecs={miniPlayerStartSecs}
          onOpenInVlc={() => selectedMovie && playMovie(selectedMovie, true)}
          onClose={() => (miniPlayerUrl = null)}
          onProgress={(pos, dur) => selectedMovie && recordVodProgress(selectedMovie, pos, dur)}
        />

        <div class="flex flex-col gap-5 sm:flex-row">
          {#if detailPoster}
            <img
              src={detailPoster}
              alt={selectedMovie.name}
              width="176"
              height="256"
              loading="lazy"
              decoding="async"
              referrerpolicy="no-referrer"
              class="h-64 w-44 shrink-0 rounded-xl bg-surface-850 object-cover"
              onerror={(e) => {
                markImageFailed(selectedMovie?.poster);
                (e.currentTarget as HTMLImageElement).style.display = 'none';
              }}
            />
          {/if}

          <div class="flex-1 space-y-3">
            <div class="flex flex-wrap gap-2 text-xs text-slate-300">
              {#if selectedMovie.year}
                <span class="rounded bg-surface-800 px-2 py-0.5">{selectedMovie.year}</span>
              {/if}
              {#if selectedMovie.rating}
                <span class="rounded bg-amber-500/15 px-2 py-0.5 text-amber-300">
                  ★ {selectedMovie.rating}
                </span>
              {/if}
              {#if selectedMovie.duration}
                <span class="rounded bg-surface-800 px-2 py-0.5">{selectedMovie.duration} min</span>
              {/if}
              {#if selectedMovie.genres}
                <span class="rounded bg-surface-800 px-2 py-0.5">{selectedMovie.genres}</span>
              {/if}
            </div>

            <p class="text-xs leading-relaxed text-slate-300">
              {selectedMovie.description || 'No plot synopsis provided.'}
            </p>

            {#if selectedMovie.director}
              <div class="text-xs text-slate-400">
                <strong class="text-slate-200">Director:</strong> {selectedMovie.director}
              </div>
            {/if}
            {#if selectedMovie.actors}
              <div class="text-xs text-slate-400">
                <strong class="text-slate-200">Cast:</strong> {selectedMovie.actors}
              </div>
            {/if}

            <div class="flex flex-wrap items-center gap-2 pt-2">
              <button
                onclick={() => selectedMovie && playMovie(selectedMovie)}
                class="flex items-center gap-1.5 rounded-xl bg-accent-500 px-4 py-2 text-xs font-semibold text-white hover:bg-accent-400"
              >
                <Play class="h-3.5 w-3.5" /> Play
              </button>
              <button
                onclick={() => selectedMovie && playMovie(selectedMovie, true)}
                class="flex items-center gap-1.5 rounded-xl border border-surface-700 bg-surface-850 px-3.5 py-2 text-xs font-medium text-slate-200 hover:bg-surface-800"
              >
                <ExternalLink class="h-3.5 w-3.5" /> Play in VLC
              </button>
              <button
                onclick={() => selectedMovie && playMovie(selectedMovie, false)}
                class="flex items-center gap-1.5 rounded-xl border border-surface-700 bg-surface-850 px-3.5 py-2 text-xs font-medium text-slate-200 hover:bg-surface-800"
              >
                <Play class="h-3.5 w-3.5" /> Play Built-in
              </button>
              <DownloadButton
                item={downloadsStore.findForMedia(portal.id, 'movie', selectedMovie.id)}
                onDownload={() => selectedMovie && enqueueMovieDownload(selectedMovie)}
                onPause={(id) => downloadsStore.pause(id)}
                onResume={(id) => downloadsStore.resume(id)}
                onPlayOffline={() => selectedMovie && playMovie(selectedMovie)}
              />
              <button
                onclick={() => selectedMovie && toggleFav(selectedMovie)}
                class="flex items-center gap-1.5 rounded-xl border border-surface-700 px-3 py-2 text-xs font-medium {favoriteIds.has(
                  selectedMovie.id
                )
                  ? 'border-amber-400/50 bg-amber-400/15 text-amber-300'
                  : 'text-slate-300 hover:bg-surface-800'}"
              >
                <Star class="h-3.5 w-3.5" />
                {favoriteIds.has(selectedMovie.id) ? 'Favorited' : 'Favorite'}
              </button>
              <button
                onclick={() => selectedMovie && handleToggleVodWatched(selectedMovie)}
                class="flex items-center gap-1.5 rounded-xl border border-surface-700 px-3 py-2 text-xs font-medium {watchedVodIds.has(
                  selectedMovie.id
                )
                  ? 'border-emerald-500/50 bg-emerald-500/15 text-emerald-300'
                  : 'text-slate-300 hover:bg-surface-800'}"
              >
                <CheckCircle2 class="h-3.5 w-3.5" />
                {watchedVodIds.has(selectedMovie.id) ? 'Watched' : 'Mark Watched'}
              </button>
            </div>
          </div>
        </div>
      </div>
    </div>
  </div>
{/if}

<CategoryManagerModal
  open={catManagerOpen}
  portalId={portal.id}
  section="vod"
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
