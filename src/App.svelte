<script lang="ts">
  import { onMount } from 'svelte';
  import { Server, Loader2 } from 'lucide-svelte';
  import { api, normalizeConnectionError } from './lib/api';
  import type {
    ActiveTab,
    AppSettings,
    ConnectionDiagnostic,
    FavoriteItem,
    PersistedStore,
    PortalProfile,
  } from './lib/types';
  import NavRail from './lib/components/NavRail.svelte';
  import PortalManagerModal from './lib/components/PortalManagerModal.svelte';
  import LiveTvView from './lib/components/LiveTvView.svelte';
  import VodView from './lib/components/VodView.svelte';
  import SeriesView from './lib/components/SeriesView.svelte';
  import FavoritesView from './lib/components/FavoritesView.svelte';
  import SettingsView from './lib/components/SettingsView.svelte';

  let store: PersistedStore = $state({
    portals: [],
    active_portal_id: null,
    settings: {
      default_to_vlc: true,
      vlc_custom_path: null,
      auto_refresh_epg_secs: 300,
      proxy_vlc_streams: true,
    },
    favorites: [],
    history: [],
  });

  let activeTab: ActiveTab = $state('live');
  let isConnected = $state(false);
  let connectingId: string | null = $state(null);
  let connectionError: ConnectionDiagnostic | null = $state(null);
  let portalModalOpen = $state(false);
  let initializing = $state(true);

  let toast: { message: string; isError: boolean } | null = $state(null);
  let toastTimer: ReturnType<typeof setTimeout> | null = null;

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
</script>

<div class="flex h-screen w-screen min-h-0 overflow-hidden bg-surface-950 text-slate-100">
  <NavRail
    {activeTab}
    {activePortal}
    {isConnected}
    onSelectTab={(tab) => (activeTab = tab)}
    onOpenPortalManager={() => (portalModalOpen = true)}
  />

  <main class="relative flex-1 h-full min-h-0 overflow-hidden">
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
      <LiveTvView
        portal={activePortal}
        favorites={store.favorites}
        defaultToVlc={store.settings.default_to_vlc}
        onToggleFavorite={handleToggleFavorite}
        onOffsetUpdated={handleOffsetUpdated}
        onNotify={notify}
      />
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
</div>