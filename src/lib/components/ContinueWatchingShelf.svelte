<script lang="ts">
  import { Play, X, Clock } from 'lucide-svelte';
  import type { WatchProgressEntry } from '../types';

  interface Props {
    items: WatchProgressEntry[];
    onResume: (item: WatchProgressEntry) => void;
    onRemove: (item: WatchProgressEntry) => void;
  }

  let { items, onResume, onRemove }: Props = $props();

  function progressPct(item: WatchProgressEntry): number {
    if (item.completed) return 100;
    if (!item.duration_secs || item.duration_secs <= 0) return 15;
    return Math.min(100, Math.max(5, Math.round((item.position_secs / item.duration_secs) * 100)));
  }

  function episodeBadge(item: WatchProgressEntry): string | null {
    if (item.media_type !== 'episode') return null;
    if (item.season_num != null && item.episode_num != null) {
      const s = String(item.season_num).padStart(2, '0');
      const e = String(item.episode_num).padStart(2, '0');
      return `S${s}E${e}`;
    }
    return 'EP';
  }
</script>

{#if items.length > 0}
  <div class="shrink-0 border-b border-surface-800 bg-surface-900/50 px-4 py-3">
    <div class="mb-2 flex items-center gap-1.5 text-[11px] font-semibold uppercase tracking-wider text-slate-400">
      <Clock class="h-3.5 w-3.5 text-accent-400" />
      <span>Continue Watching</span>
    </div>

    <div class="flex gap-2.5 overflow-x-auto pb-1">
      {#each items as item (`${item.media_type}_${item.item_id}`)}
        {@const epBadge = episodeBadge(item)}
        <div
          class="group relative flex w-56 shrink-0 flex-col justify-between rounded-xl border border-surface-700/80 bg-surface-850 p-2.5 hover:border-accent-500/50"
        >
          <div class="flex items-start justify-between gap-2">
            <div class="min-w-0 flex-1">
              {#if epBadge}
                <span class="inline-block rounded bg-accent-500/20 px-1.5 py-0.5 font-mono text-[10px] font-bold text-accent-300">
                  {epBadge}
                </span>
              {/if}
              <div class="mt-0.5 truncate text-xs font-semibold text-white" title={item.title}>
                {item.title}
              </div>
            </div>
            <button
              type="button"
              onclick={() => onRemove(item)}
              title="Remove from Continue Watching"
              class="rounded p-1 text-slate-500 hover:bg-surface-700 hover:text-rose-300"
            >
              <X class="h-3.5 w-3.5" />
            </button>
          </div>

          <div class="mt-2.5 space-y-1.5">
            <div class="h-1 w-full overflow-hidden rounded-full bg-surface-700">
              <div
                class="h-full bg-accent-500"
                style="width: {progressPct(item)}%"
              ></div>
            </div>
            <button
              type="button"
              onclick={() => onResume(item)}
              class="flex w-full items-center justify-center gap-1 rounded-lg bg-accent-500/20 py-1 text-[11px] font-semibold text-accent-300 hover:bg-accent-500 hover:text-white"
            >
              <Play class="h-3 w-3 fill-current" /> Resume
            </button>
          </div>
        </div>
      {/each}
    </div>
  </div>
{/if}
