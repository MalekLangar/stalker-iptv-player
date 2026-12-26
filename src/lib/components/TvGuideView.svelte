<script lang="ts">
  import { onDestroy, onMount, untrack } from 'svelte';
  import {
    Search,
    ChevronLeft,
    ChevronRight,
    Clock,
    Play,
    Link2,
    X,
    Loader2,
    CalendarClock,
    Tv,
    SlidersHorizontal,
    Unlink2,
    AlertCircle,
    RefreshCw,
  } from 'lucide-svelte';
  import { api, markImageFailed, trackThumbnailUrl } from '../api';
  import type {
    CategoryItem,
    EpgChannelSearchHit,
    EpgGridChannelMeta,
    EpgGridProgram,
    EpgGridResponse,
    EpgGridRow,
    EpgProgramDetail,
    EpgSourceDto,
    PortalProfile,
    UnifiedCategorySummary,
  } from '../types';

  interface Props {
    portal: PortalProfile;
    channelMergingEnabled: boolean;
    categoryUnificationEnabled: boolean;
    onWatchLive: (channel: EpgGridChannelMeta) => void;
    onManageEpgSources: () => void;
    onNotify: (msg: string, isError?: boolean) => void;
  }

  let {
    portal,
    channelMergingEnabled,
    categoryUnificationEnabled,
    onWatchLive,
    onManageEpgSources,
    onNotify,
  }: Props = $props();

  const WINDOW_SECS = 3 * 3600; // 3-hour visible window
  const STEP_SECS = 3 * 3600; // 3-hour navigation step
  const PAGE_SIZE = 50; // Lean DOM: 50 rows per page
  const TICKS = [0, 1800, 3600, 5400, 7200, 9000]; // 6 x 30-min ticks

  function floorToHalfHour(unixSecs: number): number {
    return Math.floor(unixSecs / 1800) * 1800;
  }

  function startOfLocalDay(offsetDays: number): number {
    const d = new Date();
    d.setHours(0, 0, 0, 0);
    d.setDate(d.getDate() + offsetDays);
    return Math.floor(d.getTime() / 1000);
  }

  function dayLabel(offsetDays: number): string {
    if (offsetDays === -1) return 'Yesterday';
    if (offsetDays === 0) return 'Today';
    if (offsetDays === 1) return 'Tomorrow';
    const d = new Date();
    d.setHours(12, 0, 0, 0);
    d.setDate(d.getDate() + offsetDays);
    return d.toLocaleDateString(undefined, { weekday: 'short', month: 'short', day: 'numeric' });
  }

  const dayOptions = [
    { offset: -1, label: dayLabel(-1) },
    { offset: 0, label: dayLabel(0) },
    { offset: 1, label: dayLabel(1) },
    { offset: 2, label: dayLabel(2) },
    { offset: 3, label: dayLabel(3) },
    { offset: 4, label: dayLabel(4) },
  ];

  // Lean raw state — no deep Proxy wrapping for the large grid payload
  let gridData = $state.raw<EpgGridResponse | null>(null);
  let epgSources = $state.raw<EpgSourceDto[]>([]);
  let unifiedCategories = $state.raw<UnifiedCategorySummary[]>([]);
  let providerCategories = $state.raw<CategoryItem[]>([]);
  let brokenLogoUrls: Record<string, boolean> = $state({});

  let windowStartUtc = $state(floorToHalfHour(Math.floor(Date.now() / 1000)));
  let windowEndUtc = $derived(windowStartUtc + WINDOW_SECS);
  let nowUtc = $state(Math.floor(Date.now() / 1000));

  let selectedDayOffset = $state(0);
  let scopeSelection = $state('all'); // 'all' | 'unified:<id>' | 'provider:<group>'
  let sportsOnly = $state(false);
  let searchInput = $state('');
  let debouncedSearch = $state('');
  let page = $state(0);

  let loadingGrid = $state(false);
  let gridError: string | null = $state(null);

  // Selected programme / row detail dock
  let selectedRow: EpgGridRow | null = $state(null);
  let selectedProgram: EpgGridProgram | null = $state(null);
  let programDetail: EpgProgramDetail | null = $state(null);
  let loadingDetail = $state(false);
  let detailError: string | null = $state(null);

  // Inline Map EPG picker state
  let mappingRow: EpgGridRow | null = $state(null);
  let mapSearchInput = $state('');
  let mapHits = $state.raw<EpgChannelSearchHit[]>([]);
  let searchingMap = $state(false);
  let savingMap = $state(false);
  let mapError: string | null = $state(null);

  // Monotonic guards & timers
  let gridRequestId = 0;
  let detailRequestId = 0;
  let mapSearchRequestId = 0;
  let searchTimer: ReturnType<typeof setTimeout> | null = null;
  let mapSearchTimer: ReturnType<typeof setTimeout> | null = null;
  let nowInterval: ReturnType<typeof setInterval> | null = null;
  let mounted = false;

  let rows = $derived(gridData?.rows ?? []);
  let totalChannels = $derived(gridData?.total_channels ?? 0);
  let totalPages = $derived(Math.max(1, Math.ceil(totalChannels / PAGE_SIZE)));
  let hasEnabledSources = $derived(epgSources.some((s) => s.enabled && s.programme_count > 0));
  let hasAnyGridPrograms = $derived(rows.some((r) => r.programs.length > 0));

  let nowLinePct = $derived.by(() => {
    if (nowUtc < windowStartUtc || nowUtc > windowEndUtc) return null;
    return ((nowUtc - windowStartUtc) / WINDOW_SECS) * 100;
  });

  function formatTimeShort(unixSecs: number): string {
    try {
      return new Date(unixSecs * 1000).toLocaleTimeString(undefined, {
        hour: '2-digit',
        minute: '2-digit',
        hour12: false,
      });
    } catch {
      return '--:--';
    }
  }

  function formatTimeRange(startUtc: number, stopUtc: number): string {
    return `${formatTimeShort(startUtc)} – ${formatTimeShort(stopUtc)}`;
  }

  function rowKey(row: EpgGridRow): string {
    if (channelMergingEnabled && row.channel_meta.canonical_id) {
      return row.channel_meta.canonical_id;
    }
    return row.channel_meta.id;
  }

  function channelKeyForOverride(meta: EpgGridChannelMeta): string {
    if (channelMergingEnabled && meta.canonical_id) {
      return meta.canonical_id;
    }
    return meta.id;
  }

  function splitProviderPrefix(name: string): { prefix: string | null; label: string } {
    const m = /^([A-Za-z0-9]{2,5})\s*[:|]\s*(.+)$/.exec(name.trim());
    if (m) {
      return { prefix: m[1].toUpperCase(), label: m[2].trim() };
    }
    return { prefix: null, label: name };
  }

  function getDisplayLogo(url: string | null | undefined): string | null {
    if (!url || brokenLogoUrls[url]) return null;
    return trackThumbnailUrl(url);
  }

  function handleLogoError(url: string | null | undefined) {
    if (!url) return;
    markImageFailed(url);
    brokenLogoUrls = { ...brokenLogoUrls, [url]: true };
  }

  function programStyle(prog: EpgGridProgram): { leftPct: number; widthPct: number } {
    const clampedStart = Math.max(prog.start_utc, windowStartUtc);
    const clampedEnd = Math.min(prog.stop_utc, windowEndUtc);
    const leftPct = ((clampedStart - windowStartUtc) / WINDOW_SECS) * 100;
    const widthPct = Math.max(0.6, ((clampedEnd - clampedStart) / WINDOW_SECS) * 100);
    return { leftPct, widthPct };
  }

  function programProgressPct(prog: EpgGridProgram): number | null {
    if (nowUtc < prog.start_utc || nowUtc >= prog.stop_utc) return null;
    const dur = prog.stop_utc - prog.start_utc;
    if (dur <= 0) return null;
    return Math.max(0, Math.min(100, ((nowUtc - prog.start_utc) / dur) * 100));
  }

  function syncDayOffsetFromWindow(startUtc: number) {
    const targetDay = new Date(startUtc * 1000);
    targetDay.setHours(0, 0, 0, 0);
    const today = new Date();
    today.setHours(0, 0, 0, 0);
    const diffDays = Math.round((targetDay.getTime() - today.getTime()) / (86400 * 1000));
    selectedDayOffset = diffDays;
  }

  function parseScope(): { scope_type: 'all' | 'unified' | 'provider'; scope_value: string | null } {
    if (scopeSelection.startsWith('unified:')) {
      return { scope_type: 'unified', scope_value: scopeSelection.slice('unified:'.length) };
    }
    if (scopeSelection.startsWith('provider:')) {
      return { scope_type: 'provider', scope_value: scopeSelection.slice('provider:'.length) };
    }
    return { scope_type: 'all', scope_value: null };
  }

  async function loadMetadata() {
    try {
      const [sourcesRes, unifiedRes, provRes] = await Promise.all([
        api.listEpgSources().catch(() => [] as EpgSourceDto[]),
        categoryUnificationEnabled
          ? api.listUnifiedCategories(portal.id, 'live', false).catch(() => [] as UnifiedCategorySummary[])
          : Promise.resolve([] as UnifiedCategorySummary[]),
        api.getLiveCategories().catch(() => [] as CategoryItem[]),
      ]);
      epgSources = sourcesRes;
      unifiedCategories = unifiedRes;
      providerCategories = provRes.filter((c) => c.id !== '*');
    } catch {
      // Keep UI usable even if optional metadata fails
    }
  }

  async function loadGrid() {
    const myReq = ++gridRequestId;
    loadingGrid = true;
    gridError = null;
    const { scope_type, scope_value } = parseScope();
    try {
      const res = await api.getEpgGrid(
        {
          limit: PAGE_SIZE,
          offset: page * PAGE_SIZE,
          scope_type,
          scope_value,
          channel_merging_enabled: channelMergingEnabled,
          search: debouncedSearch.trim() ? debouncedSearch.trim() : null,
          category_hint: sportsOnly ? 'sport' : null,
          window_start_utc: windowStartUtc,
          window_end_utc: windowEndUtc,
        },
        portal.id
      );
      if (myReq !== gridRequestId) return;
      gridData = res;
    } catch (err) {
      if (myReq !== gridRequestId) return;
      gridError = String(err);
    } finally {
      if (myReq === gridRequestId) {
        loadingGrid = false;
      }
    }
  }

  function jumpToNow() {
    const now = Math.floor(Date.now() / 1000);
    nowUtc = now;
    windowStartUtc = floorToHalfHour(now);
    selectedDayOffset = 0;
  }

  function shiftWindow(deltaSecs: number) {
    windowStartUtc += deltaSecs;
    syncDayOffsetFromWindow(windowStartUtc);
  }

  function selectDay(offset: number) {
    selectedDayOffset = offset;
    if (offset === 0) {
      windowStartUtc = floorToHalfHour(Math.floor(Date.now() / 1000));
    } else {
      windowStartUtc = startOfLocalDay(offset) + 18 * 3600; // Prime-time 18:00 local start
    }
  }

  function handleSearchInput(val: string) {
    searchInput = val;
    if (searchTimer) clearTimeout(searchTimer);
    searchTimer = setTimeout(() => {
      debouncedSearch = val;
      page = 0;
    }, 150);
  }

  async function selectProgram(row: EpgGridRow, prog: EpgGridProgram) {
    selectedRow = row;
    selectedProgram = prog;
    programDetail = null;
    detailError = null;
    mappingRow = null;

    if (!row.epg_source_id) {
      loadingDetail = false;
      return;
    }

    const myReq = ++detailRequestId;
    loadingDetail = true;
    try {
      const detail = await api.getEpgProgramDetail(row.epg_source_id, prog.id);
      if (myReq !== detailRequestId) return;
      programDetail = detail;
    } catch (err) {
      if (myReq !== detailRequestId) return;
      detailError = String(err);
    } finally {
      if (myReq === detailRequestId) {
        loadingDetail = false;
      }
    }
  }

  function openMapEpg(row: EpgGridRow) {
    selectedRow = row;
    selectedProgram = null;
    programDetail = null;
    detailError = null;
    mappingRow = row;
    mapError = null;
    const initial = splitProviderPrefix(row.channel_meta.name).label;
    mapSearchInput = initial;
    void runMapSearch(initial);
  }

  function handleMapSearchInput(val: string) {
    mapSearchInput = val;
    if (mapSearchTimer) clearTimeout(mapSearchTimer);
    mapSearchTimer = setTimeout(() => {
      void runMapSearch(val);
    }, 150);
  }

  async function runMapSearch(query: string) {
    const q = query.trim();
    const myReq = ++mapSearchRequestId;
    if (!q) {
      mapHits = [];
      searchingMap = false;
      return;
    }
    searchingMap = true;
    mapError = null;
    try {
      const hits = await api.searchEpgChannels(q, null, 30);
      if (myReq !== mapSearchRequestId) return;
      mapHits = hits;
    } catch (err) {
      if (myReq !== mapSearchRequestId) return;
      mapError = String(err);
    } finally {
      if (myReq === mapSearchRequestId) {
        searchingMap = false;
      }
    }
  }

  async function applyMapOverride(hit: EpgChannelSearchHit) {
    if (!mappingRow) return;
    savingMap = true;
    mapError = null;
    const targetKey = channelKeyForOverride(mappingRow.channel_meta);
    const channelName = mappingRow.channel_meta.name;
    try {
      await api.setChannelEpgOverride(portal.id, targetKey, hit.source_id, hit.xmltv_id);
      onNotify(`Mapped "${channelName}" to "${hit.display_name}" (${hit.source_name})`);
      mappingRow = null;
      await loadGrid();
      if (selectedRow && rowKey(selectedRow) === channelKeyForOverride(selectedRow.channel_meta)) {
        const refreshed = (gridData?.rows ?? []).find(
          (r) => channelKeyForOverride(r.channel_meta) === targetKey
        );
        if (refreshed) selectedRow = refreshed;
      }
    } catch (err) {
      mapError = String(err);
    } finally {
      savingMap = false;
    }
  }

  async function clearMapOverride(row: EpgGridRow) {
    savingMap = true;
    mapError = null;
    const targetKey = channelKeyForOverride(row.channel_meta);
    try {
      const removed = await api.clearChannelEpgOverride(portal.id, targetKey);
      onNotify(
        removed
          ? `Cleared manual EPG mapping for "${row.channel_meta.name}".`
          : `No manual EPG override was set for "${row.channel_meta.name}".`
      );
      await loadGrid();
    } catch (err) {
      mapError = String(err);
    } finally {
      savingMap = false;
    }
  }

  function refreshGuide() {
    void loadMetadata();
    void loadGrid();
  }

  onMount(() => {
    mounted = true;
    nowInterval = setInterval(() => {
      nowUtc = Math.floor(Date.now() / 1000);
    }, 60_000);
    void loadMetadata();
    void loadGrid();
  });

  onDestroy(() => {
    mounted = false;
    if (nowInterval) {
      clearInterval(nowInterval);
      nowInterval = null;
    }
    if (searchTimer) {
      clearTimeout(searchTimer);
      searchTimer = null;
    }
    if (mapSearchTimer) {
      clearTimeout(mapSearchTimer);
      mapSearchTimer = null;
    }
  });

  // Reload metadata & reset page when active portal changes
  let prevPortalId = untrack(() => portal.id);
  $effect(() => {
    const pid = portal.id;
    if (pid !== prevPortalId) {
      prevPortalId = pid;
      untrack(() => {
        page = 0;
        scopeSelection = 'all';
        selectedRow = null;
        selectedProgram = null;
        programDetail = null;
        mappingRow = null;
        void loadMetadata();
        void loadGrid();
      });
    }
  });

  // Reload grid whenever query parameters change (after initial mount)
  $effect(() => {
    const _w = windowStartUtc;
    const _s = scopeSelection;
    const _sp = sportsOnly;
    const _q = debouncedSearch;
    const _p = page;
    const _m = channelMergingEnabled;
    if (!mounted) return;
    untrack(() => {
      void loadGrid();
    });
  });
</script>

<div class="epg-guide flex h-full w-full flex-col overflow-hidden bg-surface-950 text-slate-100">
  <!-- Top Toolbar -->
  <div class="flex shrink-0 flex-wrap items-center justify-between gap-2 border-b border-surface-800 bg-surface-900 px-3 py-2">
    <div class="flex flex-wrap items-center gap-1.5">
      <!-- Day Selector -->
      <div class="flex items-center rounded-lg border border-surface-700 bg-surface-950 p-0.5">
        {#each dayOptions as day (day.offset)}
          <button
            type="button"
            onclick={() => selectDay(day.offset)}
            class="rounded-md px-2 py-1 text-[11px] font-medium transition-colors {selectedDayOffset === day.offset
              ? 'bg-accent-500/20 text-accent-400'
              : 'text-slate-400 hover:bg-surface-850 hover:text-slate-200'}"
          >
            {day.label}
          </button>
        {/each}
      </div>

      <!-- Time navigation -->
      <div class="flex items-center gap-1">
        <button
          type="button"
          onclick={() => shiftWindow(-STEP_SECS)}
          title="Previous 3 hours"
          class="flex items-center gap-0.5 rounded-lg border border-surface-700 bg-surface-850 px-2 py-1 text-[11px] font-medium text-slate-300 hover:border-surface-600 hover:text-white"
        >
          <ChevronLeft class="h-3.5 w-3.5" />
          <span>3h</span>
        </button>

        <button
          type="button"
          onclick={jumpToNow}
          class="flex items-center gap-1 rounded-lg border border-surface-700 bg-surface-850 px-2.5 py-1 text-[11px] font-medium text-slate-200 hover:border-accent-500/50 hover:text-white"
        >
          <Clock class="h-3 w-3 text-accent-400" />
          <span>Now</span>
        </button>

        <button
          type="button"
          onclick={() => shiftWindow(STEP_SECS)}
          title="Next 3 hours"
          class="flex items-center gap-0.5 rounded-lg border border-surface-700 bg-surface-850 px-2 py-1 text-[11px] font-medium text-slate-300 hover:border-surface-600 hover:text-white"
        >
          <span>3h</span>
          <ChevronRight class="h-3.5 w-3.5" />
        </button>
      </div>
    </div>

    <div class="flex flex-wrap items-center gap-1.5">
      <!-- Scope / Category selector -->
      <div class="relative flex items-center">
        <SlidersHorizontal class="pointer-events-none absolute left-2 h-3 w-3 text-slate-500" />
        <select
          aria-label="Filter guide by category"
          value={scopeSelection}
          onchange={(e) => {
            scopeSelection = (e.currentTarget as HTMLSelectElement).value;
            page = 0;
          }}
          class="max-w-44 rounded-lg border border-surface-700 bg-surface-850 py-1 pl-6 pr-2 text-[11px] text-slate-200 focus:border-accent-500 focus:outline-none"
        >
          <option value="all">All Channels</option>
          {#if categoryUnificationEnabled && unifiedCategories.length > 0}
            <optgroup label="Unified Categories">
              {#each unifiedCategories as uc (uc.id)}
                <option value="unified:{uc.id}">{uc.display_name}</option>
              {/each}
            </optgroup>
          {/if}
          {#if providerCategories.length > 0}
            <optgroup label="By Provider">
              {#each providerCategories as pc (pc.id)}
                <option value="provider:{pc.title}">{pc.title}</option>
              {/each}
            </optgroup>
          {/if}
        </select>
      </div>

      <!-- Quick Sports chip -->
      <button
        type="button"
        onclick={() => {
          sportsOnly = !sportsOnly;
          page = 0;
        }}
        class="rounded-lg border px-2.5 py-1 text-[11px] font-medium transition-colors {sportsOnly
          ? 'border-accent-500/50 bg-accent-500/20 text-accent-300'
          : 'border-surface-700 bg-surface-850 text-slate-400 hover:text-slate-200'}"
      >
        Sports
      </button>

      <!-- Lightweight search -->
      <div class="relative">
        <Search class="pointer-events-none absolute left-2 top-1/2 h-3 w-3 -translate-y-1/2 text-slate-500" />
        <input
          type="text"
          value={searchInput}
          oninput={(e) => handleSearchInput((e.currentTarget as HTMLInputElement).value)}
          placeholder="Search channels..."
          class="w-40 rounded-lg border border-surface-700 bg-surface-950 py-1 pl-6 pr-6 text-[11px] text-white placeholder-slate-500 focus:border-accent-500 focus:outline-none"
        />
        {#if searchInput}
          <button
            type="button"
            onclick={() => handleSearchInput('')}
            aria-label="Clear search"
            class="absolute right-1.5 top-1/2 -translate-y-1/2 text-slate-500 hover:text-slate-300"
          >
            <X class="h-3 w-3" />
          </button>
        {/if}
      </div>

      <button
        type="button"
        onclick={refreshGuide}
        title="Refresh TV Guide"
        class="rounded-lg border border-surface-700 bg-surface-850 p-1.5 text-slate-400 hover:text-white"
      >
        <RefreshCw class="h-3.5 w-3.5 {loadingGrid ? 'animate-spin' : ''}" />
      </button>

      <button
        type="button"
        onclick={onManageEpgSources}
        class="flex items-center gap-1 rounded-lg border border-surface-700 bg-surface-850 px-2.5 py-1 text-[11px] font-medium text-slate-300 hover:border-accent-500/50 hover:text-white"
      >
        <CalendarClock class="h-3 w-3 text-accent-400" />
        <span>Sources</span>
      </button>
    </div>
  </div>

  <!-- Error banner -->
  {#if gridError}
    <div class="flex shrink-0 items-center justify-between gap-2 border-b border-rose-500/30 bg-rose-950/40 px-4 py-2 text-xs text-rose-200">
      <div class="flex items-center gap-2">
        <AlertCircle class="h-4 w-4 shrink-0 text-rose-400" />
        <span>{gridError}</span>
      </div>
      <button
        type="button"
        onclick={() => void loadGrid()}
        class="rounded-md border border-rose-500/40 px-2 py-0.5 text-[11px] font-medium hover:bg-rose-500/20"
      >
        Retry
      </button>
    </div>
  {/if}

  <!-- Subtle BYOP empty-guide banner if no Custom EPG sources are synced yet -->
  {#if !loadingGrid && !hasEnabledSources && !hasAnyGridPrograms && rows.length > 0}
    <div class="flex shrink-0 flex-wrap items-center justify-between gap-2 border-b border-surface-800 bg-surface-900/90 px-4 py-2">
      <div class="flex items-center gap-2 text-xs text-slate-300">
        <CalendarClock class="h-4 w-4 shrink-0 text-accent-400" />
        <span>No Custom EPG XMLTV guide loaded yet. Add your own XMLTV link or local file to populate programme listings.</span>
      </div>
      <button
        type="button"
        onclick={onManageEpgSources}
        class="rounded-lg bg-accent-500 px-3 py-1 text-[11px] font-semibold text-white hover:bg-accent-400"
      >
        Manage EPG Sources
      </button>
    </div>
  {/if}

  <!-- Main Grid Container -->
  <div class="relative flex-1 min-h-0 overflow-auto bg-surface-950">
    {#if loadingGrid && rows.length === 0}
      <div class="flex h-full items-center justify-center gap-2 text-xs text-slate-400">
        <Loader2 class="h-5 w-5 animate-spin text-accent-400" />
        <span>Loading TV Guide...</span>
      </div>
    {:else if rows.length === 0}
      <div class="flex h-full flex-col items-center justify-center gap-3 p-6 text-center">
        <div class="rounded-2xl border border-surface-700 bg-surface-900 p-3.5 text-slate-400">
          <CalendarClock class="h-7 w-7" />
        </div>
        <h2 class="text-sm font-semibold text-white">No Channels Found</h2>
        <p class="max-w-sm text-xs text-slate-400">
          {#if debouncedSearch || scopeSelection !== 'all' || sportsOnly}
            Try clearing your search or category filter to see channels in the guide.
          {:else}
            Add a Custom EPG XMLTV source or connect a portal with live channels to get started.
          {/if}
        </p>
        <div class="flex items-center gap-2">
          {#if debouncedSearch || scopeSelection !== 'all' || sportsOnly}
            <button
              type="button"
              onclick={() => {
                searchInput = '';
                debouncedSearch = '';
                scopeSelection = 'all';
                sportsOnly = false;
                page = 0;
              }}
              class="rounded-lg border border-surface-700 bg-surface-850 px-3 py-1.5 text-xs font-medium text-slate-200 hover:text-white"
            >
              Reset Filters
            </button>
          {/if}
          <button
            type="button"
            onclick={onManageEpgSources}
            class="rounded-lg bg-accent-500 px-3 py-1.5 text-xs font-semibold text-white hover:bg-accent-400"
          >
            Manage EPG Sources
          </button>
        </div>
      </div>
    {:else}
      <div class="min-w-[820px]">
        <!-- Sticky Top Time Ruler -->
        <div class="sticky top-0 z-20 flex h-8 border-b border-surface-700 bg-surface-900">
          <div class="sticky left-0 z-30 flex w-60 shrink-0 items-center justify-between border-r border-surface-700 bg-surface-900 px-3 text-[10px] font-semibold uppercase tracking-wide text-slate-400">
            <span>Channel</span>
            <span class="font-mono text-slate-500">{formatTimeShort(windowStartUtc)}</span>
          </div>

          <div class="relative flex-1 overflow-hidden">
            {#each TICKS as offsetSec (offsetSec)}
              <div
                class="absolute top-0 bottom-0 flex items-center border-l border-surface-800 pl-2 font-mono text-[11px] font-medium text-slate-400"
                style="left: {(offsetSec / WINDOW_SECS) * 100}%;"
              >
                {formatTimeShort(windowStartUtc + offsetSec)}
              </div>
            {/each}

            {#if nowLinePct !== null}
              <div
                class="pointer-events-none absolute top-0 bottom-0 w-px bg-accent-400"
                style="left: {nowLinePct}%;"
              >
                <span class="absolute top-0.5 -translate-x-1/2 rounded bg-accent-500 px-1 py-px font-mono text-[9px] font-bold text-white">
                  NOW
                </span>
              </div>
            {/if}
          </div>
        </div>

        <!-- Channel Rows -->
        {#each rows as row (rowKey(row))}
          {@const meta = row.channel_meta}
          {@const parsedName = splitProviderPrefix(meta.name)}
          {@const logoUrl = getDisplayLogo(meta.logo)}
          {@const rowSelected = selectedRow !== null && rowKey(selectedRow) === rowKey(row)}
          <div
            class="group flex h-12 border-b border-surface-800/80 transition-colors {rowSelected
              ? 'bg-surface-900'
              : 'hover:bg-surface-900/50'}"
          >
            <!-- Sticky Left Channel Column -->
            <div
              class="sticky left-0 z-10 flex w-60 shrink-0 items-center justify-between gap-2 border-r border-surface-800 bg-surface-900 px-2.5"
            >
              <button
                type="button"
                onclick={() => {
                  selectedRow = row;
                  selectedProgram = null;
                  programDetail = null;
                  mappingRow = null;
                }}
                class="flex min-w-0 flex-1 items-center gap-2 text-left"
              >
                <span class="w-7 shrink-0 text-right font-mono text-[10px] text-slate-500">
                  {meta.number}
                </span>

                <div class="flex h-7 w-7 shrink-0 items-center justify-center overflow-hidden rounded-md border border-surface-800 bg-surface-950">
                  {#if logoUrl}
                    <img
                      src={logoUrl}
                      alt=""
                      loading="lazy"
                      class="h-full w-full object-contain"
                      onerror={() => handleLogoError(meta.logo)}
                    />
                  {:else}
                    <Tv class="h-3.5 w-3.5 text-slate-600" />
                  {/if}
                </div>

                <div class="min-w-0 flex-1">
                  <div class="flex items-center gap-1">
                    {#if parsedName.prefix}
                      <span class="shrink-0 text-[10px] font-medium text-slate-500">{parsedName.prefix}</span>
                    {/if}
                    <span class="truncate text-xs font-medium text-slate-100" title={meta.name}>
                      {parsedName.label}
                    </span>
                  </div>
                  <div class="flex items-center gap-1.5">
                    {#if channelMergingEnabled && meta.feed_count > 1}
                      <span class="rounded bg-surface-800 px-1 py-px text-[9px] font-semibold uppercase tracking-wide text-slate-400">
                        {meta.feed_count} FEEDS
                      </span>
                    {/if}
                    {#if row.programs.length === 0}
                      <span class="text-[10px] text-slate-500">No guide</span>
                    {/if}
                  </div>
                </div>
              </button>

              {#if row.programs.length === 0}
                <button
                  type="button"
                  onclick={() => openMapEpg(row)}
                  title="Map EPG channel"
                  class="shrink-0 rounded border border-surface-700 bg-surface-850 px-1.5 py-0.5 text-[10px] font-medium text-slate-400 opacity-0 transition-opacity hover:border-accent-500/50 hover:text-accent-300 group-hover:opacity-100 focus:opacity-100"
                >
                  Map EPG
                </button>
              {/if}
            </div>

            <!-- Horizontal Programme Timeline -->
            <div class="relative flex-1 overflow-hidden">
              <!-- Subtle 30-min vertical gridlines -->
              {#each TICKS as offsetSec (offsetSec)}
                <div
                  class="pointer-events-none absolute top-0 bottom-0 border-l border-surface-800/50"
                  style="left: {(offsetSec / WINDOW_SECS) * 100}%;"
                ></div>
              {/each}

              {#if row.programs.length > 0}
                {#each row.programs as prog (prog.id)}
                  {@const pos = programStyle(prog)}
                  {@const progress = programProgressPct(prog)}
                  {@const isSelected = selectedProgram?.id === prog.id && selectedRow !== null && rowKey(selectedRow) === rowKey(row)}
                  <button
                    type="button"
                    onclick={() => void selectProgram(row, prog)}
                    style="left: {pos.leftPct}%; width: {pos.widthPct}%;"
                    title="{prog.title} ({formatTimeRange(prog.start_utc, prog.stop_utc)})"
                    class="absolute top-1 bottom-1 flex flex-col justify-center overflow-hidden rounded-md border px-2 text-left transition-colors {isSelected
                      ? 'z-[5] border-accent-500 bg-accent-500/20 text-white'
                      : progress !== null
                        ? 'border-surface-600 bg-surface-800/95 text-slate-100 hover:border-accent-500/50'
                        : 'border-surface-800 bg-surface-850/90 text-slate-300 hover:border-surface-700 hover:bg-surface-800'}"
                  >
                    <span class="block w-full truncate text-[11px] font-medium leading-tight">
                      {prog.title}
                    </span>
                    <span class="block w-full truncate font-mono text-[10px] leading-tight text-slate-400">
                      {formatTimeShort(prog.start_utc)}–{formatTimeShort(prog.stop_utc)}
                    </span>
                    {#if progress !== null}
                      <span class="absolute bottom-0 left-0 right-0 h-0.5 bg-surface-700">
                        <span
                          class="block h-full bg-accent-400"
                          style="width: {progress}%;"
                        ></span>
                      </span>
                    {/if}
                  </button>
                {/each}
              {:else}
                <button
                  type="button"
                  onclick={() => openMapEpg(row)}
                  class="flex h-full w-full items-center px-3 text-left text-[11px] text-slate-600 hover:text-slate-400"
                >
                  <span>No guide data</span>
                </button>
              {/if}

              {#if nowLinePct !== null}
                <div
                  class="pointer-events-none absolute top-0 bottom-0 z-[6] w-px bg-accent-400/70"
                  style="left: {nowLinePct}%;"
                ></div>
              {/if}
            </div>
          </div>
        {/each}
      </div>
    {/if}
  </div>

  <!-- Pagination Footer -->
  {#if totalChannels > PAGE_SIZE}
    <div class="flex shrink-0 items-center justify-between border-t border-surface-800 bg-surface-900 px-3 py-1.5 text-[11px] text-slate-400">
      <span>
        Showing <span class="font-mono text-slate-200">{page * PAGE_SIZE + 1}</span>–<span class="font-mono text-slate-200">{Math.min((page + 1) * PAGE_SIZE, totalChannels)}</span> of <span class="font-mono text-slate-200">{totalChannels.toLocaleString()}</span> channels
      </span>
      <div class="flex items-center gap-1.5">
        <button
          type="button"
          disabled={page <= 0 || loadingGrid}
          onclick={() => (page = Math.max(0, page - 1))}
          class="flex items-center gap-1 rounded-md border border-surface-700 bg-surface-850 px-2.5 py-1 text-[11px] font-medium text-slate-200 hover:text-white disabled:opacity-40"
        >
          <ChevronLeft class="h-3 w-3" /> Prev Page
        </button>
        <span class="px-1.5 font-mono text-[11px] text-slate-400">
          {page + 1} / {totalPages}
        </span>
        <button
          type="button"
          disabled={page + 1 >= totalPages || loadingGrid}
          onclick={() => (page = Math.min(totalPages - 1, page + 1))}
          class="flex items-center gap-1 rounded-md border border-surface-700 bg-surface-850 px-2.5 py-1 text-[11px] font-medium text-slate-200 hover:text-white disabled:opacity-40"
        >
          Next Page <ChevronRight class="h-3 w-3" />
        </button>
      </div>
    </div>
  {/if}

  <!-- Docked Detail / Map EPG Panel (always outside any video canvas) -->
  {#if selectedRow}
    <div class="shrink-0 border-t border-surface-700 bg-surface-900 px-4 py-3">
      {#if mappingRow}
        <!-- Inline Map EPG Picker -->
        <div class="space-y-2.5">
          <div class="flex flex-wrap items-center justify-between gap-2">
            <div class="flex items-center gap-2">
              <Link2 class="h-4 w-4 text-accent-400" />
              <h3 class="text-xs font-bold text-white">
                Map EPG for "{mappingRow.channel_meta.name}"
              </h3>
              {#if mappingRow.epg_source_label}
                <span class="rounded bg-surface-800 px-1.5 py-0.5 text-[10px] text-slate-400">
                  Current: {mappingRow.epg_source_label}
                </span>
              {/if}
            </div>
            <div class="flex items-center gap-1.5">
              <button
                type="button"
                disabled={savingMap}
                onclick={() => mappingRow && void clearMapOverride(mappingRow)}
                class="flex items-center gap-1 rounded-lg border border-surface-700 bg-surface-850 px-2.5 py-1 text-[11px] text-slate-300 hover:border-rose-500/40 hover:text-rose-200 disabled:opacity-50"
              >
                <Unlink2 class="h-3 w-3" />
                <span>Clear Override</span>
              </button>
              <button
                type="button"
                onclick={() => (mappingRow = null)}
                aria-label="Close EPG mapper"
                class="rounded-lg border border-surface-700 bg-surface-850 p-1 text-slate-400 hover:text-white"
              >
                <X class="h-3.5 w-3.5" />
              </button>
            </div>
          </div>

          <div class="relative max-w-md">
            <Search class="pointer-events-none absolute left-2.5 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-slate-500" />
            <input
              type="text"
              value={mapSearchInput}
              oninput={(e) => handleMapSearchInput((e.currentTarget as HTMLInputElement).value)}
              placeholder="Search XMLTV channels by name or id..."
              class="w-full rounded-lg border border-surface-700 bg-surface-950 py-1.5 pl-8 pr-3 text-xs text-white placeholder-slate-500 focus:border-accent-500 focus:outline-none"
            />
          </div>

          {#if mapError}
            <div class="text-[11px] text-rose-300">{mapError}</div>
          {/if}

          <div class="max-h-36 overflow-y-auto rounded-lg border border-surface-800 bg-surface-950">
            {#if searchingMap}
              <div class="flex items-center justify-center gap-2 py-4 text-xs text-slate-400">
                <Loader2 class="h-3.5 w-3.5 animate-spin text-accent-400" /> Searching XMLTV channels...
              </div>
            {:else if mapHits.length === 0}
              <div class="py-4 text-center text-[11px] text-slate-500">
                {mapSearchInput.trim() ? 'No matching XMLTV channels found.' : 'Type a channel name to search imported EPG sources.'}
              </div>
            {:else}
              {#each mapHits as hit (`${hit.source_id}:${hit.xmltv_id}`)}
                <button
                  type="button"
                  disabled={savingMap}
                  onclick={() => void applyMapOverride(hit)}
                  class="flex w-full items-center justify-between gap-2 border-b border-surface-800/70 px-3 py-1.5 text-left text-xs last:border-b-0 hover:bg-surface-850 disabled:opacity-50"
                >
                  <div class="min-w-0 flex-1">
                    <span class="truncate font-medium text-slate-100">{hit.display_name}</span>
                    {#if hit.region_tag}
                      <span class="ml-1.5 rounded bg-surface-800 px-1 py-px text-[9px] uppercase text-slate-400">
                        {hit.region_tag}
                      </span>
                    {/if}
                    <span class="ml-2 font-mono text-[10px] text-slate-500">{hit.xmltv_id}</span>
                  </div>
                  <span class="shrink-0 text-[10px] text-slate-400">{hit.source_name}</span>
                </button>
              {/each}
            {/if}
          </div>
        </div>
      {:else}
        <!-- Programme / Channel Detail Dock -->
        <div class="flex flex-wrap items-start justify-between gap-4">
          <div class="min-w-0 flex-1 space-y-1">
            <div class="flex flex-wrap items-center gap-2">
              <span class="text-xs font-bold text-white">
                {selectedProgram ? selectedProgram.title : selectedRow.channel_meta.name}
              </span>
              {#if selectedProgram}
                <span class="rounded bg-surface-800 px-1.5 py-0.5 font-mono text-[10px] text-slate-300">
                  {formatTimeRange(selectedProgram.start_utc, selectedProgram.stop_utc)}
                </span>
                {#if selectedProgram.category}
                  <span class="rounded bg-surface-800 px-1.5 py-0.5 text-[10px] text-slate-400">
                    {selectedProgram.category}
                  </span>
                {/if}
              {/if}
              {#if selectedRow.epg_source_label}
                <span class="text-[10px] text-slate-500">· {selectedRow.epg_source_label}</span>
              {/if}
            </div>

            {#if selectedProgram}
              <div class="text-[11px] text-slate-400">
                {selectedRow.channel_meta.name}
                {#if programDetail?.subtitle}
                  <span class="text-slate-300"> — {programDetail.subtitle}</span>
                {/if}
              </div>

              {#if loadingDetail}
                <div class="flex items-center gap-1.5 pt-0.5 text-[11px] text-slate-500">
                  <Loader2 class="h-3 w-3 animate-spin" /> Loading description...
                </div>
              {:else if detailError}
                <div class="text-[11px] text-rose-300">{detailError}</div>
              {:else if programDetail?.description}
                <p class="max-w-4xl text-xs leading-relaxed text-slate-300 line-clamp-3">
                  {programDetail.description}
                </p>
              {:else}
                <p class="text-[11px] text-slate-500">No description available for this programme.</p>
              {/if}
            {:else}
              <p class="text-[11px] text-slate-400">
                Click any programme block for details, watch live, or map an XMLTV channel.
              </p>
            {/if}
          </div>

          <div class="flex shrink-0 items-center gap-2">
            <button
              type="button"
              onclick={() => selectedRow && openMapEpg(selectedRow)}
              class="flex items-center gap-1.5 rounded-xl border border-surface-700 bg-surface-850 px-3 py-1.5 text-xs font-medium text-slate-200 hover:border-accent-500/50 hover:text-white"
            >
              <Link2 class="h-3.5 w-3.5 text-accent-400" />
              <span>Map EPG</span>
            </button>

            <button
              type="button"
              onclick={() => selectedRow && onWatchLive(selectedRow.channel_meta)}
              class="flex items-center gap-1.5 rounded-xl bg-accent-500 px-3.5 py-1.5 text-xs font-semibold text-white hover:bg-accent-400"
            >
              <Play class="h-3.5 w-3.5 fill-current" />
              <span>Watch Live</span>
            </button>

            <button
              type="button"
              onclick={() => {
                selectedRow = null;
                selectedProgram = null;
                programDetail = null;
                mappingRow = null;
              }}
              aria-label="Close detail panel"
              class="rounded-xl border border-surface-700 bg-surface-850 p-1.5 text-slate-400 hover:text-white"
            >
              <X class="h-3.5 w-3.5" />
            </button>
          </div>
        </div>
      {/if}
    </div>
  {/if}
</div>

<style>
  @media (prefers-reduced-motion: reduce) {
    .epg-guide * {
      transition-duration: 0.01ms !important;
      animation-duration: 0.01ms !important;
    }
  }
</style>
