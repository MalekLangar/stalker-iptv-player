<script lang="ts">
  import { onDestroy } from 'svelte';
  import { Star, Trash2, Play, Clock } from 'lucide-svelte';
  import { api } from '../api';
  import type { FavoriteItem, PortalProfile, WatchHistoryItem } from '../types';
  import MiniPlayer from './MiniPlayer.svelte';

  interface Props {
    portal: PortalProfile;
    favorites: FavoriteItem[];
    history: WatchHistoryItem[];
    onToggleFavorite: (item: FavoriteItem) => void;
    onNotify: (msg: string, isError?: boolean) => void;
  }

  let { portal, favorites, history, onToggleFavorite, onNotify }: Props = $props();

  let portalFavorites = $derived(favorites.filter((f) => f.portal_id === portal.id));
  let portalHistory = $derived(history.filter((h) => h.portal_id === portal.id));

  let miniPlayerUrl: string | null = $state(null);
  let miniPlayerTitle = $state('');
  let miniPlayerIsLive = $state(false);
  let miniPlayerStartSecs = $state(0);
  let activeFav: FavoriteItem | null = $state(null);
  let miniPlayerRef: ReturnType<typeof MiniPlayer> | undefined = $state();

  onDestroy(() => {
    miniPlayerRef?.destroyPlayer();
    miniPlayerUrl = null;
  });

  async function playFav(fav: FavoriteItem, forceVlc?: boolean) {
    if (!fav.cmd) {
      onNotify('Open this series in the Series tab to pick an episode.', false);
      return;
    }
    miniPlayerRef?.destroyPlayer();
    miniPlayerUrl = null;
    try {
      const res = await api.playMedia({
        mediaType: fav.kind === 'live' ? 'itv' : 'vod',
        itemId: fav.item_id,
        title: fav.title,
        poster: fav.poster,
        cmd: fav.cmd,
        forceVlc,
      });
      if (res.launched_vlc) {
        onNotify(`Launched "${fav.title}" in external player`);
      } else {
        if (res.vlc_error) onNotify(res.vlc_error, true);
        activeFav = fav;
        miniPlayerIsLive = fav.kind === 'live';
        miniPlayerStartSecs = res.resume_position_secs ?? 0;
        miniPlayerTitle = res.title;
        miniPlayerUrl = res.proxy_url;
      }
    } catch (err) {
      onNotify(String(err), true);
    }
  }
</script>

<div class="h-full overflow-y-auto p-6 space-y-8">
  {#if miniPlayerUrl}
    <div class="mx-auto max-w-3xl bg-transparent">
      <MiniPlayer
        bind:this={miniPlayerRef}
        streamUrl={miniPlayerUrl}
        title={miniPlayerTitle}
        isLive={miniPlayerIsLive}
        startSecs={miniPlayerStartSecs}
        onOpenInVlc={() => activeFav && playFav(activeFav, true)}
        onClose={() => {
          miniPlayerUrl = null;
          activeFav = null;
        }}
      />
    </div>
  {/if}

  <section>
    <div class="mb-4 flex items-center gap-2">
      <Star class="h-4 w-4 text-amber-400" />
      <h2 class="text-sm font-bold text-white">
        Favorites for {portal.name} ({portalFavorites.length})
      </h2>
    </div>

    {#if portalFavorites.length === 0}
      <div class="rounded-xl border border-dashed border-surface-700 p-8 text-center text-xs text-slate-500">
        No favorites saved yet. Star any Live channel, Movie, or Series to pin it here.
      </div>
    {:else}
      <div class="grid grid-cols-1 gap-3 sm:grid-cols-2 lg:grid-cols-3">
        {#each portalFavorites as fav (`${fav.kind}_${fav.item_id}`)}
          <div
            class="flex items-center justify-between gap-3 rounded-xl border border-surface-800 bg-surface-900 p-3"
          >
            <div class="min-w-0">
              <span
                class="inline-block rounded bg-surface-800 px-1.5 py-0.5 text-[10px] font-semibold uppercase text-accent-300"
              >
                {fav.kind}
              </span>
              <div class="mt-1 truncate text-xs font-semibold text-white">{fav.title}</div>
            </div>

            <div class="flex shrink-0 items-center gap-1">
              {#if fav.cmd}
                <button
                  onclick={() => playFav(fav)}
                  title="Play"
                  class="rounded-lg bg-accent-500/20 p-2 text-accent-300 hover:bg-accent-500 hover:text-white"
                >
                  <Play class="h-3.5 w-3.5" />
                </button>
              {/if}
              <button
                onclick={() => onToggleFavorite(fav)}
                title="Remove"
                class="rounded-lg p-2 text-slate-400 hover:bg-rose-500/20 hover:text-rose-300"
              >
                <Trash2 class="h-3.5 w-3.5" />
              </button>
            </div>
          </div>
        {/each}
      </div>
    {/if}
  </section>

  <section>
    <div class="mb-4 flex items-center gap-2">
      <Clock class="h-4 w-4 text-slate-400" />
      <h2 class="text-sm font-bold text-white">Recent Watch History</h2>
    </div>

    {#if portalHistory.length === 0}
      <p class="text-xs text-slate-500">No playback history recorded yet.</p>
    {:else}
      <div class="space-y-1.5">
        {#each portalHistory.slice(0, 20) as item (`${item.kind}_${item.item_id}_${item.watched_at}`)}
          <div
            class="flex items-center justify-between rounded-xl border border-surface-800/80 bg-surface-900/60 px-3.5 py-2 text-xs"
          >
            <div class="flex items-center gap-2.5 min-w-0">
              <span class="rounded bg-surface-800 px-1.5 py-0.5 text-[10px] uppercase text-slate-400">
                {item.kind}
              </span>
              <span class="truncate font-medium text-slate-200">{item.title}</span>
            </div>
            <span class="shrink-0 font-mono text-[11px] text-slate-500">
              {new Date(item.watched_at * 1000).toLocaleString()}
            </span>
          </div>
        {/each}
      </div>
    {/if}
  </section>
</div>