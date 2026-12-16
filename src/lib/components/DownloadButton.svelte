<script lang="ts">
  import { Download, CheckCircle2, Pause, AlertCircle } from 'lucide-svelte';
  import { downloadPct } from '../downloads.svelte';
  import type { DownloadItem } from '../types';

  interface Props {
    item: DownloadItem | undefined;
    compact?: boolean;
    onDownload: () => void;
    onPause?: (id: string) => void;
    onResume?: (id: string) => void;
    onPlayOffline?: (item: DownloadItem) => void;
  }

  let { item, compact = false, onDownload, onPause, onResume, onPlayOffline }: Props = $props();

  const pct = $derived(item ? downloadPct(item) : 0);
  const circumference = 2 * Math.PI * 6;
  const dashOffset = $derived(circumference - (pct / 100) * circumference);

  function handleClick(e: MouseEvent) {
    e.stopPropagation();
    if (!item) {
      onDownload();
      return;
    }
    if (item.status === 'completed') {
      onPlayOffline?.(item);
    } else if (
      item.status === 'downloading' ||
      item.status === 'queued' ||
      item.status === 'waiting_for_playback'
    ) {
      onPause?.(item.id);
    } else if (item.status === 'paused' || item.status === 'failed') {
      onResume?.(item.id);
    }
  }
</script>

{#if !item}
  <button
    type="button"
    onclick={handleClick}
    title="Download for Offline Playback"
    class="flex shrink-0 items-center gap-1.5 rounded-lg border border-surface-700 bg-surface-850 {compact
      ? 'px-2.5 py-1.5 text-xs'
      : 'rounded-xl px-3 py-2 text-xs'} font-medium text-slate-200 hover:border-accent-500/50 hover:text-white"
  >
    <Download class="h-3.5 w-3.5 text-accent-400" />
    <span>Download</span>
  </button>
{:else if item.status === 'completed'}
  <button
    type="button"
    onclick={handleClick}
    title="Downloaded — Click to Play Offline"
    class="flex shrink-0 items-center gap-1.5 rounded-lg border border-emerald-500/40 bg-emerald-500/15 {compact
      ? 'px-2.5 py-1.5 text-xs'
      : 'rounded-xl px-3 py-2 text-xs'} font-semibold text-emerald-300 hover:bg-emerald-500/25"
  >
    <CheckCircle2 class="h-3.5 w-3.5" />
    <span>Downloaded</span>
  </button>
{:else if item.status === 'downloading' || item.status === 'queued' || item.status === 'waiting_for_playback'}
  <button
    type="button"
    onclick={handleClick}
    title={item.status === 'waiting_for_playback'
      ? 'Waiting for playback to stop — Click to Pause'
      : item.status === 'queued'
        ? 'Queued — Click to Pause'
        : `Downloading ${pct}% — Click to Pause`}
    class="flex shrink-0 items-center gap-1.5 rounded-lg border border-accent-500/40 bg-accent-500/15 {compact
      ? 'px-2.5 py-1.5 text-xs'
      : 'rounded-xl px-3 py-2 text-xs'} font-semibold text-accent-300 hover:bg-accent-500/25"
  >
    <svg class="h-4 w-4 -rotate-90" viewBox="0 0 16 16" aria-hidden="true">
      <circle
        cx="8"
        cy="8"
        r="6"
        fill="none"
        stroke="currentColor"
        stroke-opacity="0.25"
        stroke-width="2"
      />
      <circle
        cx="8"
        cy="8"
        r="6"
        fill="none"
        stroke="currentColor"
        stroke-width="2"
        stroke-linecap="round"
        stroke-dasharray={circumference}
        stroke-dashoffset={dashOffset}
      />
    </svg>
    <span class="font-mono tabular-nums">
      {item.status === 'waiting_for_playback'
        ? 'Wait'
        : item.status === 'queued'
          ? 'Queued'
          : `${pct}%`}
    </span>
  </button>
{:else if item.status === 'paused'}
  <button
    type="button"
    onclick={handleClick}
    title="Paused — Click to Resume"
    class="flex shrink-0 items-center gap-1.5 rounded-lg border border-amber-500/40 bg-amber-500/15 {compact
      ? 'px-2.5 py-1.5 text-xs'
      : 'rounded-xl px-3 py-2 text-xs'} font-semibold text-amber-300 hover:bg-amber-500/25"
  >
    <Pause class="h-3.5 w-3.5" />
    <span class="font-mono tabular-nums">{pct}%</span>
  </button>
{:else}
  <button
    type="button"
    onclick={handleClick}
    title={item.errorMessage ?? 'Download Failed — Click to Retry'}
    class="flex shrink-0 items-center gap-1.5 rounded-lg border border-rose-500/40 bg-rose-500/15 {compact
      ? 'px-2.5 py-1.5 text-xs'
      : 'rounded-xl px-3 py-2 text-xs'} font-semibold text-rose-300 hover:bg-rose-500/25"
  >
    <AlertCircle class="h-3.5 w-3.5" />
    <span>Retry</span>
  </button>
{/if}
