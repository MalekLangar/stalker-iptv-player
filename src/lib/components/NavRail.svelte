<script lang="ts">
  import {
    Tv,
    Film,
    Clapperboard,
    Star,
    Settings,
    Server,
    Radio,
  } from 'lucide-svelte';
  import type { ActiveTab, PortalProfile } from '../types';

  interface Props {
    activeTab: ActiveTab;
    activePortal: PortalProfile | null;
    isConnected: boolean;
    onSelectTab: (tab: ActiveTab) => void;
    onOpenPortalManager: () => void;
  }

  let {
    activeTab,
    activePortal,
    isConnected,
    onSelectTab,
    onOpenPortalManager,
  }: Props = $props();

  const navItems: { id: ActiveTab; label: string; icon: typeof Tv }[] = [
    { id: 'live', label: 'Live TV', icon: Tv },
    { id: 'vod', label: 'Movies', icon: Film },
    { id: 'series', label: 'Series', icon: Clapperboard },
    { id: 'favorites', label: 'Favorites', icon: Star },
    { id: 'settings', label: 'Settings', icon: Settings },
  ];
</script>

<aside
  class="flex h-full w-20 shrink-0 flex-col items-center justify-between border-r border-surface-700/70 bg-surface-900 py-3 select-none"
>
  <div class="flex w-full flex-col items-center gap-2">
    <div
      class="mb-2 flex h-10 w-10 items-center justify-center rounded-xl bg-accent-500/15 text-accent-400 border border-accent-500/30"
      title="StalkerPulse IPTV"
    >
      <Radio class="h-5 w-5" />
    </div>

    {#each navItems as item (item.id)}
      {@const Icon = item.icon}
      {@const active = activeTab === item.id}
      <button
        onclick={() => onSelectTab(item.id)}
        class="group flex w-16 flex-col items-center gap-1 rounded-xl py-2.5 text-[11px] font-medium transition-colors {active
          ? 'bg-accent-500/20 text-accent-400 border border-accent-500/30'
          : 'text-slate-400 hover:bg-surface-800 hover:text-slate-200'}"
      >
        <Icon class="h-5 w-5" />
        <span>{item.label}</span>
      </button>
    {/each}
  </div>

  <button
    onclick={onOpenPortalManager}
    title={activePortal ? `${activePortal.name} (${activePortal.mac_address})` : 'Manage Portals'}
    class="flex w-16 flex-col items-center gap-1 rounded-xl border border-surface-700 bg-surface-850 px-1.5 py-2 text-[10px] text-slate-300 hover:border-accent-500/50 hover:text-white transition-colors"
  >
    <div class="relative">
      <Server class="h-4 w-4 text-slate-300" />
      <span
        class="absolute -right-1 -top-1 h-2 w-2 rounded-full {isConnected
          ? 'bg-emerald-400'
          : 'bg-amber-400'}"
      ></span>
    </div>
    <span class="w-full truncate text-center font-medium">
      {activePortal ? activePortal.name : 'Portals'}
    </span>
  </button>
</aside>