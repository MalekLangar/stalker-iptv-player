<script lang="ts">
  import { onDestroy } from 'svelte';
  import {
    X,
    Disc,
    Square,
    Trash2,
    FolderOpen,
    ExternalLink,
    Download,
    Pause,
    Play,
    HardDrive,
    Tv,
    Film,
    ChevronDown,
    ChevronRight,
  } from 'lucide-svelte';
  import { api } from '../api';
  import {
    downloadsStore,
    downloadPct,
    formatBytes,
    formatSpeed,
  } from '../downloads.svelte';
  import MiniPlayer from './MiniPlayer.svelte';
  import type { DownloadItem, RecordingEntry } from '../types';

  interface Props {
    open: boolean;
    onClose: () => void;
    onNotify: (msg: string, isError?: boolean) => void;
  }

  let { open, onClose, onNotify }: Props = $props();

  let activeTab: 'recordings' | 'downloads' = $state('recordings');
  let recordings: RecordingEntry[] = $state([]);
  let loading = $state(false);
  let pollTimer: ReturnType<typeof setInterval> | null = null;

  let offlinePlayerUrl: string | null = $state(null);
  let offlinePlayerTitle = $state('');
  let offlinePlayerItem: DownloadItem | null = $state(null);
  let miniPlayerRef: ReturnType<typeof MiniPlayer> | undefined = $state();
  let collapsedSeasons = $state<Record<string, boolean>>({});

  function toggleSeasonCollapse(key: string) {
    collapsedSeasons = { ...collapsedSeasons, [key]: !collapsedSeasons[key] };
  }

  async function refresh() {
    try {
      recordings = await api.listRecordings();
    } catch (err) {
      onNotify(String(err), true);
    }
  }

  $effect(() => {
    if (open) {
      loading = true;
      void downloadsStore.init();
      refresh().finally(() => (loading = false));
      pollTimer = setInterval(refresh, 2000);
    } else {
      if (pollTimer) {
        clearInterval(pollTimer);
        pollTimer = null;
      }
      miniPlayerRef?.destroyPlayer();
      offlinePlayerUrl = null;
      offlinePlayerItem = null;
    }
  });

  onDestroy(() => {
    if (pollTimer) clearInterval(pollTimer);
    miniPlayerRef?.destroyPlayer();
  });

  function formatDuration(secs: number): string {
    const h = Math.floor(secs / 3600);
    const m = Math.floor((secs % 3600) / 60);
    const s = secs % 60;
    return h > 0
      ? `${h}:${String(m).padStart(2, '0')}:${String(s).padStart(2, '0')}`
      : `${String(m).padStart(2, '0')}:${String(s).padStart(2, '0')}`;
  }

  function formatMb(bytes: number): string {
    return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
  }

  async function handleStop(id: string) {
    try {
      await api.stopRecording(id);
      await refresh();
      onNotify('Recording stopped and saved');
    } catch (err) {
      onNotify(String(err), true);
    }
  }

  async function handlePlay(rec: RecordingEntry) {
    try {
      await api.playRecording(rec.file_path, rec.channel_name);
      onNotify(`Playing "${rec.channel_name}" in VLC`);
    } catch (err) {
      onNotify(String(err), true);
    }
  }

  async function handleDelete(id: string) {
    try {
      await api.deleteRecording(id);
      await refresh();
      onNotify('Recording deleted');
    } catch (err) {
      onNotify(String(err), true);
    }
  }

  async function handleOpenFolder() {
    try {
      if (activeTab === 'downloads') {
        await api.openDownloadsFolder();
      } else {
        await api.openRecordingsFolder();
      }
    } catch (err) {
      onNotify(String(err), true);
    }
  }

  async function handlePlayOffline(item: DownloadItem, forceVlc?: boolean) {
    const label =
      item.mediaType === 'episode' && item.seriesName
        ? `${item.seriesName} - S${String(item.seasonNumber ?? 1).padStart(2, '0')}E${String(item.episodeNumber ?? 1).padStart(2, '0')}`
        : item.title;
    try {
      miniPlayerRef?.destroyPlayer();
      offlinePlayerUrl = null;
      const res = await api.playLocalMedia({
        filePath: item.filePath,
        title: label,
        forceVlc,
      });
      if (res.launched_vlc) {
        onNotify(`Playing "${label}" offline`);
      } else {
        if (res.vlc_error) onNotify(res.vlc_error, true);
        offlinePlayerItem = item;
        offlinePlayerTitle = res.title;
        offlinePlayerUrl = res.proxy_url;
      }
    } catch (err) {
      onNotify(String(err), true);
    }
  }

  const activeDownloads = $derived(
    downloadsStore.items.filter((i) => i.status !== 'completed')
  );
  const activeMovieDownloads = $derived(
    activeDownloads.filter((i) => i.mediaType === 'movie')
  );
  const activeSeasonGroups = $derived.by(() => {
    const groups: Record<
      string,
      {
        key: string;
        sourceId: string;
        seriesName: string;
        seasonNumber: number;
        items: DownloadItem[];
      }
    > = {};
    for (const ep of activeDownloads.filter((i) => i.mediaType === 'episode')) {
      const seriesName = ep.seriesName?.trim() || 'Series';
      const seasonNumber = ep.seasonNumber ?? 1;
      const key = `${ep.sourceId}::${seriesName}::S${seasonNumber}`;
      if (!groups[key]) {
        groups[key] = { key, sourceId: ep.sourceId, seriesName, seasonNumber, items: [] };
      }
      groups[key].items.push(ep);
    }
    for (const g of Object.values(groups)) {
      g.items.sort((a, b) => (a.episodeNumber ?? 0) - (b.episodeNumber ?? 0));
    }
    return Object.values(groups);
  });
  const completedDownloads = $derived(
    downloadsStore.items.filter((i) => i.status === 'completed')
  );
  const completedMovies = $derived(
    completedDownloads.filter((i) => i.mediaType === 'movie')
  );
  const completedSeriesGroups = $derived.by(() => {
    const groups: Record<
      string,
      { key: string; seriesName: string; seasonNumber: number; items: DownloadItem[] }
    > = {};
    for (const ep of completedDownloads.filter((i) => i.mediaType === 'episode')) {
      const seriesName = ep.seriesName?.trim() || 'Series Episodes';
      const seasonNumber = ep.seasonNumber ?? 1;
      const key = `done::${seriesName}::S${seasonNumber}`;
      if (!groups[key]) {
        groups[key] = { key, seriesName, seasonNumber, items: [] };
      }
      groups[key].items.push(ep);
    }
    for (const g of Object.values(groups)) {
      g.items.sort((a, b) => (a.episodeNumber ?? 0) - (b.episodeNumber ?? 0));
    }
    return Object.values(groups);
  });
  const totalDownloadedBytes = $derived(
    downloadsStore.items.reduce((sum, i) => sum + (i.bytesDownloaded || 0), 0)
  );
</script>

{#if open}
  <div class="fixed inset-0 z-50 flex items-center justify-center bg-black/75 p-4 backdrop-blur-sm">
    <div
      class="flex max-h-[88vh] w-full max-w-3xl flex-col overflow-hidden rounded-2xl border border-surface-700 {offlinePlayerUrl
        ? 'bg-surface-900/95'
        : 'bg-surface-900'} shadow-2xl"
    >
      <!-- Header + Tabs -->
      <div class="flex flex-wrap items-center justify-between gap-3 border-b border-surface-700 px-5 py-3.5">
        <div class="flex items-center gap-2">
          <button
            type="button"
            onclick={() => (activeTab = 'recordings')}
            class="flex items-center gap-1.5 rounded-lg px-3 py-1.5 text-xs font-semibold transition-colors {activeTab === 'recordings'
              ? 'bg-rose-500/20 text-rose-200 border border-rose-500/40'
              : 'text-slate-400 hover:bg-surface-800 hover:text-white'}"
          >
            <Disc class="h-3.5 w-3.5 text-rose-400" />
            <span>Live Recordings ({recordings.length})</span>
          </button>

          <button
            type="button"
            onclick={() => (activeTab = 'downloads')}
            class="flex items-center gap-1.5 rounded-lg px-3 py-1.5 text-xs font-semibold transition-colors {activeTab === 'downloads'
              ? 'bg-accent-500/20 text-accent-200 border border-accent-500/40'
              : 'text-slate-400 hover:bg-surface-800 hover:text-white'}"
          >
            <Download class="h-3.5 w-3.5 text-accent-400" />
            <span>Downloads ({downloadsStore.items.length})</span>
          </button>

          {#if activeTab === 'downloads'}
            <span
              class="inline-flex items-center gap-1 rounded-full border border-surface-700 bg-surface-850 px-2.5 py-0.5 font-mono text-[11px] text-slate-300"
              title="Total offline storage used"
            >
              <HardDrive class="h-3 w-3 text-emerald-400" />
              {formatBytes(totalDownloadedBytes)}
            </span>
          {/if}
        </div>

        <div class="flex items-center gap-2">
          <button
            type="button"
            onclick={handleOpenFolder}
            class="flex items-center gap-1.5 rounded-lg border border-surface-700 bg-surface-850 px-2.5 py-1.5 text-xs font-medium text-slate-200 hover:text-white"
          >
            <FolderOpen class="h-3.5 w-3.5 text-accent-400" /> Open Folder
          </button>
          <button
            type="button"
            onclick={onClose}
            class="rounded-lg p-1.5 text-slate-400 hover:bg-surface-800 hover:text-white"
          >
            <X class="h-5 w-5" />
          </button>
        </div>
      </div>

      <!-- Body -->
      <div class="flex-1 overflow-y-auto p-5 space-y-4">
        {#if activeTab === 'recordings'}
          {#if loading}
            <div class="py-8 text-center text-xs text-slate-400">Loading recordings...</div>
          {:else if recordings.length === 0}
            <div class="rounded-xl border border-dashed border-surface-700 p-8 text-center text-xs text-slate-500">
              No recordings yet. Click Record on any Live TV channel to capture a `.ts` recording.
            </div>
          {:else}
            {#each recordings as rec (rec.id)}
              <div class="flex items-center justify-between gap-3 rounded-xl border border-surface-800 bg-surface-850 p-3.5">
                <div class="min-w-0 flex-1">
                  <div class="flex items-center gap-2">
                    {#if rec.is_recording}
                      <span class="inline-flex items-center gap-1 rounded-full bg-rose-500/20 px-2 py-0.5 text-[10px] font-bold text-rose-300">
                        <span class="h-1.5 w-1.5 animate-pulse rounded-full bg-rose-400"></span>
                        REC
                      </span>
                    {/if}
                    <span class="truncate text-xs font-semibold text-white">{rec.channel_name}</span>
                  </div>
                  <div class="mt-1 flex flex-wrap items-center gap-2 font-mono text-[11px] text-slate-400">
                    <span>{formatDuration(rec.duration_secs)}</span>
                    <span>·</span>
                    <span>{formatMb(rec.bytes_written)}</span>
                    <span>·</span>
                    <span>{new Date(rec.started_at * 1000).toLocaleString()}</span>
                  </div>
                </div>

                <div class="flex shrink-0 items-center gap-1.5">
                  {#if rec.is_recording}
                    <button
                      type="button"
                      onclick={() => handleStop(rec.id)}
                      class="flex items-center gap-1 rounded-lg bg-rose-500 px-2.5 py-1.5 text-xs font-semibold text-white hover:bg-rose-400"
                    >
                      <Square class="h-3 w-3 fill-current" /> Stop
                    </button>
                  {:else}
                    <button
                      type="button"
                      onclick={() => handlePlay(rec)}
                      title="Play in VLC"
                      class="flex items-center gap-1 rounded-lg bg-accent-500/20 px-2.5 py-1.5 text-xs font-semibold text-accent-300 hover:bg-accent-500 hover:text-white"
                    >
                      <ExternalLink class="h-3.5 w-3.5" /> VLC
                    </button>
                  {/if}
                  <button
                    type="button"
                    onclick={() => handleDelete(rec.id)}
                    title="Delete Recording"
                    class="rounded-lg p-1.5 text-slate-400 hover:bg-rose-500/20 hover:text-rose-300"
                  >
                    <Trash2 class="h-4 w-4" />
                  </button>
                </div>
              </div>
            {/each}
          {/if}
        {:else}
          {#if offlinePlayerUrl}
            <div class="bg-transparent">
              <MiniPlayer
                bind:this={miniPlayerRef}
                streamUrl={offlinePlayerUrl}
                title={offlinePlayerTitle}
                isLive={false}
                onOpenInVlc={() => offlinePlayerItem && handlePlayOffline(offlinePlayerItem, true)}
                onClose={() => {
                  offlinePlayerUrl = null;
                  offlinePlayerItem = null;
                }}
              />
            </div>
          {/if}

          {#if downloadsStore.items.length === 0}
            <div class="rounded-xl border border-dashed border-surface-700 p-8 text-center text-xs text-slate-500">
              No offline downloads yet. Click Download on any Movie or Series episode to save it for offline playback.
            </div>
          {:else}
            {#if activeDownloads.length > 0}
              <section class="space-y-3">
                <div class="text-[11px] font-semibold uppercase tracking-wider text-slate-400">
                  Active & Queued ({activeDownloads.length})
                </div>

                {#each activeSeasonGroups as grp (grp.key)}
                  {@const isCollapsed = Boolean(collapsedSeasons[grp.key])}
                  {@const hasActive = grp.items.some(
                    (i) =>
                      i.status === 'downloading' ||
                      i.status === 'queued' ||
                      i.status === 'waiting_for_playback'
                  )}
                  {@const hasPausedOrFailed = grp.items.some(
                    (i) => i.status === 'paused' || i.status === 'failed'
                  )}
                  {@const hasRemaining = grp.items.some((i) => i.status !== 'completed')}
                  <div class="rounded-xl border border-surface-800 bg-surface-850/70 overflow-hidden">
                    <div class="flex flex-wrap items-center justify-between gap-2 border-b border-surface-800/80 bg-surface-900/60 px-3.5 py-2.5">
                      <button
                        type="button"
                        onclick={() => toggleSeasonCollapse(grp.key)}
                        class="flex min-w-0 items-center gap-2 text-left text-xs font-bold text-white hover:text-accent-300"
                      >
                        {#if isCollapsed}
                          <ChevronRight class="h-4 w-4 shrink-0 text-slate-400" />
                        {:else}
                          <ChevronDown class="h-4 w-4 shrink-0 text-slate-400" />
                        {/if}
                        <Tv class="h-3.5 w-3.5 shrink-0 text-accent-400" />
                        <span class="truncate">{grp.seriesName} — Season {grp.seasonNumber}</span>
                        <span class="rounded bg-surface-800 px-1.5 py-0.5 font-mono text-[10px] text-slate-300">
                          {grp.items.length}
                        </span>
                      </button>

                      <div class="flex shrink-0 items-center gap-1.5">
                        {#if hasActive}
                          <button
                            type="button"
                            onclick={() =>
                              downloadsStore.pauseSeason(grp.sourceId, grp.seriesName, grp.seasonNumber)}
                            class="flex items-center gap-1 rounded-lg border border-surface-700 bg-surface-900 px-2.5 py-1 text-[11px] font-medium text-slate-200 hover:text-white"
                          >
                            <Pause class="h-3 w-3" /> Pause All
                          </button>
                        {:else if hasPausedOrFailed}
                          <button
                            type="button"
                            onclick={() =>
                              downloadsStore.resumeSeason(grp.sourceId, grp.seriesName, grp.seasonNumber)}
                            class="flex items-center gap-1 rounded-lg bg-accent-500/20 px-2.5 py-1 text-[11px] font-semibold text-accent-300 hover:bg-accent-500 hover:text-white"
                          >
                            <Play class="h-3 w-3" /> Resume All
                          </button>
                        {/if}
                        {#if hasRemaining}
                          <button
                            type="button"
                            onclick={() =>
                              downloadsStore.cancelSeason(grp.sourceId, grp.seriesName, grp.seasonNumber)}
                            class="flex items-center gap-1 rounded-lg border border-rose-500/30 bg-rose-500/10 px-2.5 py-1 text-[11px] font-medium text-rose-300 hover:bg-rose-500/25"
                          >
                            <X class="h-3 w-3" /> Cancel Remaining
                          </button>
                        {/if}
                      </div>
                    </div>

                    {#if !isCollapsed}
                      <div class="divide-y divide-surface-800/60 p-2.5 space-y-2">
                        {#each grp.items as dl (dl.id)}
                          {@const pct = downloadPct(dl)}
                          {@const speed = downloadsStore.speeds[dl.id] ?? 0}
                          <div class="pt-2 first:pt-0 space-y-1.5">
                            <div class="flex items-center justify-between gap-3">
                              <div class="min-w-0 flex-1">
                                <div class="flex items-center gap-2">
                                  <span class="rounded bg-surface-800 px-1.5 py-0.5 font-mono text-[10px] font-bold text-accent-300">
                                    S{String(dl.seasonNumber ?? 1).padStart(2, '0')}E{String(dl.episodeNumber ?? 1).padStart(2, '0')}
                                  </span>
                                  <span class="truncate text-xs font-semibold text-white">{dl.title}</span>
                                </div>
                                <div class="mt-0.5 flex flex-wrap items-center gap-2 font-mono text-[11px] text-slate-400">
                                  <span>
                                    {formatBytes(dl.bytesDownloaded)}{dl.totalBytes > 0 ? ` / ${formatBytes(dl.totalBytes)}` : ''}
                                  </span>
                                  {#if dl.status === 'downloading'}
                                    <span>·</span>
                                    <span class="text-accent-300">{formatSpeed(speed)}</span>
                                  {:else if dl.status === 'waiting_for_playback'}
                                    <span>·</span>
                                    <span class="text-sky-300">Waiting for playback to stop</span>
                                  {:else if dl.status === 'queued'}
                                    <span>·</span>
                                    <span class="text-slate-400">Queued</span>
                                  {:else if dl.status === 'paused'}
                                    <span>·</span>
                                    <span class="text-amber-300">Paused</span>
                                  {:else if dl.status === 'failed'}
                                    <span>·</span>
                                    <span class="text-rose-300">{dl.errorMessage ?? 'Failed'}</span>
                                  {/if}
                                </div>
                              </div>

                              <div class="flex shrink-0 items-center gap-1.5">
                                {#if dl.status === 'downloading' || dl.status === 'queued' || dl.status === 'waiting_for_playback'}
                                  <button
                                    type="button"
                                    onclick={() => downloadsStore.pause(dl.id)}
                                    title="Pause"
                                    class="flex items-center gap-1 rounded-lg border border-surface-700 bg-surface-900 px-2 py-1 text-[11px] font-medium text-slate-200 hover:text-white"
                                  >
                                    <Pause class="h-3 w-3" /> Pause
                                  </button>
                                {:else}
                                  <button
                                    type="button"
                                    onclick={() => downloadsStore.resume(dl.id)}
                                    title="Resume"
                                    class="flex items-center gap-1 rounded-lg bg-accent-500/20 px-2 py-1 text-[11px] font-semibold text-accent-300 hover:bg-accent-500 hover:text-white"
                                  >
                                    <Play class="h-3 w-3" /> Resume
                                  </button>
                                {/if}
                                <button
                                  type="button"
                                  onclick={() => downloadsStore.cancel(dl.id)}
                                  title="Cancel"
                                  class="rounded-lg p-1 text-slate-400 hover:bg-rose-500/20 hover:text-rose-300"
                                >
                                  <X class="h-3.5 w-3.5" />
                                </button>
                              </div>
                            </div>

                            <div class="h-1.5 w-full overflow-hidden rounded-full bg-surface-900">
                              <div
                                class="h-full transition-all {dl.status === 'failed'
                                  ? 'bg-rose-500'
                                  : dl.status === 'paused' || dl.status === 'waiting_for_playback'
                                    ? 'bg-amber-400'
                                    : 'bg-accent-500'}"
                                style="width: {pct}%"
                              ></div>
                            </div>
                          </div>
                        {/each}
                      </div>
                    {/if}
                  </div>
                {/each}

                {#each activeMovieDownloads as dl (dl.id)}
                  {@const pct = downloadPct(dl)}
                  {@const speed = downloadsStore.speeds[dl.id] ?? 0}
                  <div class="rounded-xl border border-surface-800 bg-surface-850 p-3.5 space-y-2">
                    <div class="flex items-center justify-between gap-3">
                      <div class="min-w-0 flex-1">
                        <div class="flex items-center gap-2">
                          <span class="rounded bg-surface-800 px-1.5 py-0.5 text-[10px] font-semibold uppercase text-accent-300">
                            Movie
                          </span>
                          <span class="truncate text-xs font-semibold text-white">{dl.title}</span>
                        </div>
                        <div class="mt-1 flex flex-wrap items-center gap-2 font-mono text-[11px] text-slate-400">
                          <span>
                            {formatBytes(dl.bytesDownloaded)}{dl.totalBytes > 0 ? ` / ${formatBytes(dl.totalBytes)}` : ''}
                          </span>
                          {#if dl.status === 'downloading'}
                            <span>·</span>
                            <span class="text-accent-300">{formatSpeed(speed)}</span>
                          {:else if dl.status === 'waiting_for_playback'}
                            <span>·</span>
                            <span class="text-sky-300">Waiting for playback to stop</span>
                          {:else if dl.status === 'queued'}
                            <span>·</span>
                            <span class="text-slate-400">Queued</span>
                          {:else if dl.status === 'paused'}
                            <span>·</span>
                            <span class="text-amber-300">Paused</span>
                          {:else if dl.status === 'failed'}
                            <span>·</span>
                            <span class="text-rose-300">{dl.errorMessage ?? 'Failed'}</span>
                          {/if}
                        </div>
                      </div>

                      <div class="flex shrink-0 items-center gap-1.5">
                        {#if dl.status === 'downloading' || dl.status === 'queued' || dl.status === 'waiting_for_playback'}
                          <button
                            type="button"
                            onclick={() => downloadsStore.pause(dl.id)}
                            title="Pause Download"
                            class="flex items-center gap-1 rounded-lg border border-surface-700 bg-surface-900 px-2.5 py-1.5 text-xs font-medium text-slate-200 hover:text-white"
                          >
                            <Pause class="h-3.5 w-3.5" /> Pause
                          </button>
                        {:else}
                          <button
                            type="button"
                            onclick={() => downloadsStore.resume(dl.id)}
                            title="Resume Download"
                            class="flex items-center gap-1 rounded-lg bg-accent-500/20 px-2.5 py-1.5 text-xs font-semibold text-accent-300 hover:bg-accent-500 hover:text-white"
                          >
                            <Play class="h-3.5 w-3.5" /> Resume
                          </button>
                        {/if}
                        <button
                          type="button"
                          onclick={() => downloadsStore.cancel(dl.id)}
                          title="Cancel Download"
                          class="rounded-lg p-1.5 text-slate-400 hover:bg-rose-500/20 hover:text-rose-300"
                        >
                          <X class="h-4 w-4" />
                        </button>
                      </div>
                    </div>

                    <div class="h-1.5 w-full overflow-hidden rounded-full bg-surface-900">
                      <div
                        class="h-full transition-all {dl.status === 'failed'
                          ? 'bg-rose-500'
                          : dl.status === 'paused' || dl.status === 'waiting_for_playback'
                            ? 'bg-amber-400'
                            : 'bg-accent-500'}"
                        style="width: {pct}%"
                      ></div>
                    </div>
                  </div>
                {/each}
              </section>
            {/if}

            {#if completedDownloads.length > 0}
              <section class="space-y-3">
                <div class="text-[11px] font-semibold uppercase tracking-wider text-slate-400">
                  Completed Offline Library ({completedDownloads.length})
                </div>

                {#if completedMovies.length > 0}
                  <div class="space-y-2">
                    <div class="flex items-center gap-1.5 text-xs font-semibold text-slate-300">
                      <Film class="h-3.5 w-3.5 text-accent-400" /> Movies
                    </div>
                    {#each completedMovies as dl (dl.id)}
                      <div class="flex items-center justify-between gap-3 rounded-xl border border-surface-800 bg-surface-850 p-3">
                        <div class="min-w-0 flex-1">
                          <div class="truncate text-xs font-semibold text-white">{dl.title}</div>
                          <div class="mt-0.5 font-mono text-[11px] text-slate-400">
                            {formatBytes(dl.bytesDownloaded || dl.totalBytes)}
                          </div>
                        </div>
                        <div class="flex shrink-0 items-center gap-1.5">
                          <button
                            type="button"
                            onclick={() => handlePlayOffline(dl)}
                            class="flex items-center gap-1 rounded-lg bg-emerald-500/20 px-2.5 py-1.5 text-xs font-semibold text-emerald-300 hover:bg-emerald-500 hover:text-white"
                          >
                            <Play class="h-3.5 w-3.5" /> Play Offline
                          </button>
                          <button
                            type="button"
                            onclick={handleOpenFolder}
                            title="Open Downloads Folder"
                            class="rounded-lg border border-surface-700 bg-surface-900 p-1.5 text-slate-300 hover:text-white"
                          >
                            <FolderOpen class="h-3.5 w-3.5" />
                          </button>
                          <button
                            type="button"
                            onclick={() => downloadsStore.remove(dl.id)}
                            title="Delete File & Entry"
                            class="rounded-lg p-1.5 text-slate-400 hover:bg-rose-500/20 hover:text-rose-300"
                          >
                            <Trash2 class="h-4 w-4" />
                          </button>
                        </div>
                      </div>
                    {/each}
                  </div>
                {/if}

                {#each completedSeriesGroups as grp (grp.key)}
                  {@const isCollapsed = Boolean(collapsedSeasons[grp.key])}
                  <div class="rounded-xl border border-surface-800 bg-surface-850/60 overflow-hidden">
                    <div class="flex items-center justify-between px-3 py-2.5 bg-surface-900/50 border-b border-surface-800/70">
                      <button
                        type="button"
                        onclick={() => toggleSeasonCollapse(grp.key)}
                        class="flex items-center gap-1.5 text-xs font-bold text-white hover:text-accent-300"
                      >
                        {#if isCollapsed}
                          <ChevronRight class="h-3.5 w-3.5 text-slate-400" />
                        {:else}
                          <ChevronDown class="h-3.5 w-3.5 text-slate-400" />
                        {/if}
                        <Tv class="h-3.5 w-3.5 text-accent-400" />
                        <span>{grp.seriesName} — Season {grp.seasonNumber}</span>
                        <span class="rounded bg-surface-800 px-1.5 py-0.5 font-mono text-[10px] text-slate-400">
                          {grp.items.length}
                        </span>
                      </button>
                      <button
                        type="button"
                        onclick={handleOpenFolder}
                        title="Open Downloads Folder"
                        class="flex items-center gap-1 rounded-lg border border-surface-700 bg-surface-900 px-2 py-1 text-[11px] text-slate-300 hover:text-white"
                      >
                        <FolderOpen class="h-3 w-3" /> Open Folder
                      </button>
                    </div>

                    {#if !isCollapsed}
                      <div class="space-y-1.5 p-2.5">
                        {#each grp.items as ep (ep.id)}
                          <div class="flex items-center justify-between gap-2 rounded-lg border border-surface-800 bg-surface-900/70 px-3 py-2">
                            <div class="flex min-w-0 items-center gap-2">
                              <span class="rounded bg-surface-800 px-1.5 py-0.5 font-mono text-[10px] font-bold text-accent-300">
                                S{String(ep.seasonNumber ?? 1).padStart(2, '0')}E{String(ep.episodeNumber ?? 1).padStart(2, '0')}
                              </span>
                              <span class="truncate text-xs text-slate-200">{ep.title}</span>
                              <span class="shrink-0 font-mono text-[10px] text-slate-500">
                                {formatBytes(ep.bytesDownloaded || ep.totalBytes)}
                              </span>
                            </div>
                            <div class="flex shrink-0 items-center gap-1">
                              <button
                                type="button"
                                onclick={() => handlePlayOffline(ep)}
                                class="flex items-center gap-1 rounded-lg bg-emerald-500/20 px-2.5 py-1 text-[11px] font-semibold text-emerald-300 hover:bg-emerald-500 hover:text-white"
                              >
                                <Play class="h-3 w-3" /> Play Offline
                              </button>
                              <button
                                type="button"
                                onclick={() => downloadsStore.remove(ep.id)}
                                title="Delete File & Entry"
                                class="rounded-lg p-1 text-slate-400 hover:bg-rose-500/20 hover:text-rose-300"
                              >
                                <Trash2 class="h-3.5 w-3.5" />
                              </button>
                            </div>
                          </div>
                        {/each}
                      </div>
                    {/if}
                  </div>
                {/each}
              </section>
            {/if}
          {/if}
        {/if}
      </div>
    </div>
  </div>
{/if}
