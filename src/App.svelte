<script lang="ts">
  import { onDestroy, onMount, tick } from 'svelte';
  import { listen, type UnlistenFn } from '@tauri-apps/api/event';
  import { Server, Loader2, Activity, Disc, Download, Tv, CalendarRange } from 'lucide-svelte';
  import { check, type Update } from '@tauri-apps/plugin-updater';
  import { api, formatDaysRemaining, formatExpiryDisplay, normalizeConnectionError } from './lib/api';
  import type {
    ActiveTab,
    AppSettings,
    ChannelItem,
    ConnectionDiagnostic,
    EpgGridChannelMeta,
    FailoverSwitchedPayload,
    FavoriteItem,
    PersistedStore,
    PortalProfile,
  } from './lib/types';
  import NavRail from './lib/components/NavRail.svelte';
  import PortalManagerModal from './lib/components/PortalManagerModal.svelte';
  import AccountHealthDrawer from './lib/components/AccountHealthDrawer.svelte';
  import RecordingsModal from './lib/components/RecordingsModal.svelte';
  import UpdateModal from './lib/components/UpdateModal.svelte';
  import LiveTvView from './lib/components/LiveTvView.svelte';
  import TvGuideView from './lib/components/TvGuideView.svelte';
  import VodView from './lib/components/VodView.svelte';
  import SeriesView from './lib/components/SeriesView.svelte';
  import FavoritesView from './lib/components/FavoritesView.svelte';
  import SettingsView from './lib/components/SettingsView.svelte';

  let store: PersistedStore = $state({
    portals: [],
    active_portal_id: null,
    settings: {
      default_to_vlc: false,
      default_player: 'built-in',
      vlc_custom_path: null,
      auto_refresh_epg_secs: 300,
      proxy_vlc_streams: true,
      channel_merging_enabled: true,
      category_unification_enabled: true,
    },
    favorites: [],
    history: [],
  });

  let activeTab: ActiveTab = $state('live');
  let liveSubView: 'channels' | 'guide' = $state('channels');
  let liveTvViewRef: ReturnType<typeof LiveTvView> | undefined = $state();
  let isConnected = $state(false);
  let connectingId: string | null = $state(null);
  let connectionError: ConnectionDiagnostic | null = $state(null);
  let portalModalOpen = $state(false);
  let healthDrawerOpen = $state(false);
  let recordingsModalOpen = $state(false);
  let updateModalOpen = $state(false);
  let availableUpdate: Update | null = $state(null);
  let initializing = $state(true);

  let toast: { message: string; isError: boolean } | null = $state(null);
  let toastTimer: ReturnType<typeof setTimeout> | null = null;
  let unlistenFailover: UnlistenFn | null = null;

  let activePortal = $derived(
    store.portals.find((p) => p.id === store.active_portal_id) ?? null
  );

  function notify(message: string, isError = false) {
    toast = { message, isError };
    if (toastTimer) clearTimeout(toastTimer);
    toastTimer = setTimeout(() => {
      toast = null;
    }, 4000);
  }

  onMount(async () => {
    void listen<FailoverSwitchedPayload>('channel://failover-switched', (event) => {
      const p = event.payload;
      if (p) {
        notify(
          `Failover: switched to "${p.to_raw_name}" (${p.to_provider_name}) · ${p.attempt}/${p.max_attempts}`
        );
      }
    }).then((fn) => {
      unlistenFailover = fn;
    });

    try {
      store = await api.getPersistedState();
      if (store.active_portal_id) {
        await connectToPortal(store.active_portal_id);
      } else {
        portalModalOpen = true;
      }
    } catch (err) {
      notify(String(err), true);
    } finally {
      initializing = false;
    }

    // Non-blocking startup update check (silently ignore offline/network errors)
    if (import.meta.env.VITE_STORE_BUILD === 'true') return;
    check()
      .then((upd) => {
        if (upd) {
          availableUpdate = upd;
          updateModalOpen = true;
        }
      })
      .catch(() => {});
  });

  onDestroy(() => {
    unlistenFailover?.();
    unlistenFailover = null;
    if (toastTimer) clearTimeout(toastTimer);
  });

  async function connectToPortal(portalId: string) {
    connectingId = portalId;
    connectionError = null;
    try {
      const connected = await api.connectPortal(portalId);
      store = {
        ...store,
        active_portal_id: connected.id,
        portals: store.portals.map((p) => (p.id === connected.id ? connected : p)),
      };
      isConnected = true;
      portalModalOpen = false;
      notify(`Connected to ${connected.name}`);
    } catch (err) {
      isConnected = false;
      connectionError = normalizeConnectionError(err);
      portalModalOpen = true;
    } finally {
      connectingId = null;
    }
  }

  function handlePortalsUpdated(portals: PortalProfile[]) {
    store = { ...store, portals };
  }

  function handleOffsetUpdated(newMinutes: number) {
    if (!store.active_portal_id) return;
    store = {
      ...store,
      portals: store.portals.map((p) =>
        p.id === store.active_portal_id ? { ...p, epg_offset_minutes: newMinutes } : p
      ),
    };
  }

  async function handleToggleFavorite(item: FavoriteItem) {
    try {
      const updated = await api.toggleFavorite(item);
      store = { ...store, favorites: updated };
    } catch (err) {
      notify(String(err), true);
    }
  }

  function handleSettingsUpdated(settings: AppSettings) {
    store = { ...store, settings };
  }

  async function switchLiveSubView(next: 'channels' | 'guide') {
    activeTab = 'live';
    liveSubView = next;
    if (next === 'guide') {
      // Hide native libmpv child window immediately to guarantee airspace safety on Windows
      void api.mpvSetVisible(false).catch(() => {});
    } else {
      await tick();
      window.dispatchEvent(new Event('resize'));
    }
  }

  async function handleWatchLiveFromGuide(meta: EpgGridChannelMeta) {
    let channelItem: ChannelItem = {
      id: meta.id,
      number: meta.number,
      name: meta.name,
      logo: meta.logo,
      category_id: meta.category_id,
      cmd: meta.cmd,
      has_archive: meta.has_archive,
      archive_duration_hours: meta.archive_duration_hours,
      canonical_id: meta.canonical_id,
      epg_id: meta.epg_id,
      feed_count: meta.feed_count,
    };
    if (activePortal) {
      const resolved = await api.getCanonicalChannel(activePortal.id, meta.id).catch(() => null);
      if (resolved) {
        channelItem = resolved;
      }
    }
    await switchLiveSubView('channels');
    await tick();
    if (liveTvViewRef) {
      await liveTvViewRef.playChannelFromGuide(channelItem);
    }
  }

  async function handleManageEpgSources() {
    activeTab = 'settings';
    await tick();
    const el = document.getElementById('epg-sources-section');
    if (el) {
      const reduced = window.matchMedia('(prefers-reduced-motion: reduce)').matches;
      el.scrollIntoView({ behavior: reduced ? 'auto' : 'smooth', block: 'start' });
    }
  }
</script>

<div class="flex h-screen w-screen min-h-0 overflow-hidden bg-surface-950 text-slate-100">
  <NavRail
    {activeTab}
    {activePortal}
    {isConnected}
    onSelectTab={(tab) => (activeTab = tab)}
    onOpenPortalManager={() => (portalModalOpen = true)}
  />

  <div class="flex flex-1 flex-col h-full min-h-0 overflow-hidden">
    <header class="flex h-11 shrink-0 items-center justify-between border-b border-surface-800 bg-surface-900/80 px-4">
      <div class="flex items-center gap-2 min-w-0">
        <button
          onclick={() => (portalModalOpen = true)}
          class="flex items-center gap-2 rounded-lg border border-surface-700 bg-surface-850 px-2.5 py-1 text-xs text-slate-200 hover:border-accent-500/50 hover:text-white"
        >
          <Server class="h-3.5 w-3.5 text-accent-400" />
          <span class="max-w-44 truncate font-semibold">
            {activePortal ? activePortal.name : 'Select Source'}
          </span>
          {#if activePortal}
            <span class="rounded bg-surface-800 px-1.5 py-0.5 text-[10px] uppercase text-slate-400">
              {activePortal.provider_type ?? 'stalker'}
            </span>
          {/if}
        </button>

        {#if activePortal && isConnected}
          <div
            class="flex items-center rounded-lg border border-surface-700 bg-surface-950 p-0.5"
            role="tablist"
            aria-label="Live TV View Switch"
          >
            <button
              type="button"
              role="tab"
              aria-selected={activeTab === 'live' && liveSubView === 'channels'}
              onclick={() => void switchLiveSubView('channels')}
              class="flex items-center gap-1.5 rounded-md px-2.5 py-1 text-[11px] font-medium transition-colors {activeTab === 'live' && liveSubView === 'channels'
                ? 'bg-accent-500/20 text-accent-400'
                : 'text-slate-400 hover:bg-surface-850 hover:text-slate-200'}"
            >
              <Tv class="h-3.5 w-3.5" />
              <span>Channels</span>
            </button>
            <button
              type="button"
              role="tab"
              aria-selected={activeTab === 'live' && liveSubView === 'guide'}
              onclick={() => void switchLiveSubView('guide')}
              class="flex items-center gap-1.5 rounded-md px-2.5 py-1 text-[11px] font-medium transition-colors {activeTab === 'live' && liveSubView === 'guide'
                ? 'bg-accent-500/20 text-accent-400'
                : 'text-slate-400 hover:bg-surface-850 hover:text-slate-200'}"
            >
              <CalendarRange class="h-3.5 w-3.5" />
              <span>TV Guide</span>
            </button>
          </div>
        {/if}
      </div>

      <div class="flex items-center gap-2">
        {#if availableUpdate}
          <button
            onclick={() => (updateModalOpen = true)}
            class="flex items-center gap-1.5 rounded-full border border-accent-500/50 bg-accent-500/15 px-3 py-1 text-[11px] font-semibold text-accent-300 hover:bg-accent-500/25"
          >
            <Download class="h-3 w-3" />
            <span>Update v{availableUpdate.version}</span>
          </button>
        {/if}

        <button
          onclick={() => (recordingsModalOpen = true)}
          class="flex items-center gap-1.5 rounded-full border border-surface-700 bg-surface-850 px-3 py-1 text-[11px] font-medium text-slate-200 hover:border-rose-500/50 hover:text-white"
        >
          <Disc class="h-3 w-3 text-rose-400" />
          <span>Recordings</span>
        </button>

        {#if activePortal}
          {@const expDate = formatExpiryDisplay(activePortal.account_info?.expires_at)}
          {@const rem = formatDaysRemaining(activePortal.account_info?.expires_at)}
          <button
            onclick={() => (healthDrawerOpen = true)}
            class="flex items-center gap-1.5 rounded-full border border-surface-700 bg-surface-850 px-3 py-1 text-[11px] font-medium text-slate-200 hover:border-accent-500/50 hover:text-white"
          >
            <span
              class="h-2 w-2 rounded-full {isConnected ? 'bg-emerald-400' : 'bg-amber-400'}"
            ></span>
            <Activity class="h-3 w-3 text-accent-400" />
            <span>{isConnected ? (activePortal.account_info?.status_label ?? 'Active') : 'Disconnected'}</span>
            <span class="text-slate-400">· Exp: {expDate}{rem ? ` (${rem})` : ''}</span>
          </button>
        {/if}
      </div>
    </header>

    <main class="relative flex-1 min-h-0 overflow-hidden">
    {#if initializing}
      <div class="flex h-full items-center justify-center gap-2 text-xs text-slate-400">
        <Loader2 class="h-5 w-5 animate-spin text-accent-400" /> Initializing StalkerPulse...
      </div>
    {:else if activeTab === 'settings'}
      <SettingsView
        settings={store.settings}
        {activePortal}
        onSettingsUpdated={handleSettingsUpdated}
        onOffsetUpdated={handleOffsetUpdated}
        onUpdateAvailable={(upd) => {
          availableUpdate = upd;
          updateModalOpen = true;
        }}
        onNotify={notify}
      />
    {:else if !activePortal || !isConnected}
      <div class="flex h-full flex-col items-center justify-center gap-4 p-6 text-center">
        <div class="rounded-2xl border border-surface-700 bg-surface-900 p-4 text-accent-400">
          <Server class="h-8 w-8" />
        </div>
        <h1 class="text-base font-bold text-white">No Active Stalker Portal Connected</h1>
        <p class="max-w-md text-xs text-slate-400">
          Add or select a Stalker / Ministra portal profile with your MAG MAC address to browse Live TV, Movies, and Series.
        </p>
        <button
          onclick={() => (portalModalOpen = true)}
          class="rounded-xl bg-accent-500 px-4 py-2 text-xs font-semibold text-white hover:bg-accent-400"
        >
          Open Portal Manager
        </button>
      </div>
    {:else if activeTab === 'live'}
      <div class="h-full w-full" class:hidden={liveSubView === 'guide'}>
        <LiveTvView
          bind:this={liveTvViewRef}
          portal={activePortal}
          portals={store.portals}
          favorites={store.favorites}
          defaultToVlc={store.settings.default_to_vlc}
          channelMergingEnabled={store.settings.channel_merging_enabled ?? true}
          categoryUnificationEnabled={store.settings.category_unification_enabled ?? true}
          onSettingsUpdated={handleSettingsUpdated}
          onToggleFavorite={handleToggleFavorite}
          onOffsetUpdated={handleOffsetUpdated}
          onNotify={notify}
        />
      </div>
      {#if liveSubView === 'guide'}
        <TvGuideView
          portal={activePortal}
          channelMergingEnabled={store.settings.channel_merging_enabled ?? true}
          categoryUnificationEnabled={store.settings.category_unification_enabled ?? true}
          onWatchLive={handleWatchLiveFromGuide}
          onManageEpgSources={handleManageEpgSources}
          onNotify={notify}
        />
      {/if}
    {:else if activeTab === 'vod'}
      <VodView
        portal={activePortal}
        favorites={store.favorites}
        onToggleFavorite={handleToggleFavorite}
        onNotify={notify}
      />
    {:else if activeTab === 'series'}
      <SeriesView
        portal={activePortal}
        favorites={store.favorites}
        onToggleFavorite={handleToggleFavorite}
        onNotify={notify}
      />
    {:else if activeTab === 'favorites'}
      <FavoritesView
        portal={activePortal}
        favorites={store.favorites}
        history={store.history}
        onToggleFavorite={handleToggleFavorite}
        onNotify={notify}
      />
    {/if}

    {#if toast}
      <div
        class="fixed bottom-4 left-24 z-50 rounded-xl border px-4 py-2.5 text-xs font-medium shadow-xl {toast.isError
          ? 'border-rose-500/50 bg-rose-950/90 text-rose-200'
          : 'border-surface-700 bg-surface-900/95 text-slate-100'}"
      >
        {toast.message}
      </div>
    {/if}
  </main>
  </div>

  <PortalManagerModal
    open={portalModalOpen}
    portals={store.portals}
    activePortalId={store.active_portal_id}
    {connectingId}
    {connectionError}
    onClose={() => (portalModalOpen = false)}
    onConnect={connectToPortal}
    onPortalsUpdated={handlePortalsUpdated}
  />

  <AccountHealthDrawer
    open={healthDrawerOpen}
    portal={activePortal}
    {isConnected}
    onClose={() => (healthDrawerOpen = false)}
    onOpenPortalManager={() => (portalModalOpen = true)}
  />

  <RecordingsModal
    open={recordingsModalOpen}
    onClose={() => (recordingsModalOpen = false)}
    onNotify={notify}
  />

  {#if import.meta.env.VITE_STORE_BUILD !== 'true'}
    <UpdateModal
      open={updateModalOpen}
      update={availableUpdate}
      onClose={() => (updateModalOpen = false)}
      onNotify={notify}
    />
  {/if}
</div>