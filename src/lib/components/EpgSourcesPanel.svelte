<script lang="ts">
  import { onMount } from 'svelte';
  import { open as openDialog } from '@tauri-apps/plugin-dialog';
  import {
    CalendarClock,
    Plus,
    RefreshCw,
    Trash2,
    FolderOpen,
    Globe,
    FileCode2,
    AlertCircle,
    CheckCircle2,
    Loader2,
  } from 'lucide-svelte';
  import { api, formatOffsetLabel } from '../api';
  import type { EpgSourceDto, EpgSourceType } from '../types';

  interface Props {
    onNotify: (msg: string, isError?: boolean) => void;
    onSourcesChanged?: () => void;
  }

  let { onNotify, onSourcesChanged }: Props = $props();

  const TZ_OPTIONS: { value: number; label: string }[] = [
    { value: -720, label: 'UTC-12:00' },
    { value: -660, label: 'UTC-11:00' },
    { value: -600, label: 'UTC-10:00' },
    { value: -540, label: 'UTC-09:00' },
    { value: -480, label: 'UTC-08:00' },
    { value: -420, label: 'UTC-07:00' },
    { value: -360, label: 'UTC-06:00' },
    { value: -300, label: 'UTC-05:00' },
    { value: -240, label: 'UTC-04:00' },
    { value: -210, label: 'UTC-03:30' },
    { value: -180, label: 'UTC-03:00' },
    { value: -120, label: 'UTC-02:00' },
    { value: -60, label: 'UTC-01:00' },
    { value: 0, label: 'UTC+00:00 (Default)' },
    { value: 60, label: 'UTC+01:00' },
    { value: 120, label: 'UTC+02:00' },
    { value: 180, label: 'UTC+03:00' },
    { value: 210, label: 'UTC+03:30' },
    { value: 240, label: 'UTC+04:00' },
    { value: 300, label: 'UTC+05:00' },
    { value: 330, label: 'UTC+05:30' },
    { value: 360, label: 'UTC+06:00' },
    { value: 420, label: 'UTC+07:00' },
    { value: 480, label: 'UTC+08:00' },
    { value: 540, label: 'UTC+09:00' },
    { value: 570, label: 'UTC+09:30' },
    { value: 600, label: 'UTC+10:00' },
    { value: 660, label: 'UTC+11:00' },
    { value: 720, label: 'UTC+12:00' },
  ];

  let sources: EpgSourceDto[] = $state([]);
  let loading = $state(false);
  let adding = $state(false);
  let refreshingAll = $state(false);
  let refreshingIds: Record<string, boolean> = $state({});
  let busyIds: Record<string, boolean> = $state({});
  let confirmDeleteId: string | null = $state(null);

  let formOpen = $state(false);
  let newName = $state('');
  let newType: EpgSourceType = $state('url');
  let newLocation = $state('');
  let newPriority = $state(100);
  let newTzOffsetMin = $state(0);
  let formError: string | null = $state(null);

  async function loadSources() {
    loading = true;
    try {
      sources = await api.listEpgSources();
    } catch (err) {
      onNotify(`Failed to load EPG sources: ${err}`, true);
    } finally {
      loading = false;
    }
  }

  onMount(() => {
    void loadSources();
  });

  function formatRefreshed(ts: number | null): string {
    if (!ts) return 'Never refreshed';
    try {
      return new Date(ts * 1000).toLocaleString(undefined, {
        month: 'short',
        day: 'numeric',
        hour: '2-digit',
        minute: '2-digit',
      });
    } catch {
      return 'Unknown';
    }
  }

  function resetForm() {
    newName = '';
    newType = 'url';
    newLocation = '';
    newPriority = 100;
    newTzOffsetMin = 0;
    formError = null;
  }

  async function browseEpgFile() {
    try {
      const selected = await openDialog({
        multiple: false,
        directory: false,
        title: 'Select XMLTV File (.xml or .xml.gz)',
        filters: [{ name: 'XMLTV Guide', extensions: ['xml', 'gz'] }],
      });
      if (typeof selected === 'string' && selected.trim()) {
        newLocation = selected.trim();
        if (!newName.trim()) {
          const base = selected.split(/[/\\]/).pop() ?? '';
          newName = base.replace(/\.(xml\.gz|xml|gz)$/i, '').replace(/[_-]+/g, ' ').trim();
        }
        formError = null;
      }
    } catch (err) {
      formError = String(err);
    }
  }

  async function handleAddSource(e: SubmitEvent) {
    e.preventDefault();
    const name = newName.trim();
    const location = newLocation.trim();
    if (!name) {
      formError = 'Please enter a friendly name for this EPG source.';
      return;
    }
    if (!location) {
      formError = newType === 'url' ? 'Please enter an XMLTV URL.' : 'Please choose or enter a local XMLTV file path.';
      return;
    }
    adding = true;
    formError = null;
    try {
      const created = await api.addEpgSource({
        name,
        sourceType: newType,
        location,
        priority: Number.isFinite(Number(newPriority)) ? Number(newPriority) : 100,
        tzOffsetMin: Number(newTzOffsetMin) || 0,
      });
      sources = [...sources, created].sort((a, b) => a.priority - b.priority || a.name.localeCompare(b.name));
      resetForm();
      formOpen = false;
      onNotify(`Added EPG source "${created.name}". Refresh to import guide data.`);
      onSourcesChanged?.();
    } catch (err) {
      formError = String(err);
    } finally {
      adding = false;
    }
  }

  async function handleToggleEnabled(src: EpgSourceDto, enabled: boolean) {
    busyIds = { ...busyIds, [src.id]: true };
    try {
      const updated = await api.updateEpgSource({ id: src.id, enabled });
      sources = sources.map((s) => (s.id === src.id ? updated : s));
      onSourcesChanged?.();
    } catch (err) {
      onNotify(`Failed to update "${src.name}": ${err}`, true);
    } finally {
      busyIds = { ...busyIds, [src.id]: false };
    }
  }

  async function handleUpdatePriority(src: EpgSourceDto, value: string) {
    const parsed = parseInt(value, 10);
    if (!Number.isFinite(parsed) || parsed === src.priority) return;
    busyIds = { ...busyIds, [src.id]: true };
    try {
      const updated = await api.updateEpgSource({ id: src.id, priority: parsed });
      sources = sources
        .map((s) => (s.id === src.id ? updated : s))
        .sort((a, b) => a.priority - b.priority || a.name.localeCompare(b.name));
      onSourcesChanged?.();
    } catch (err) {
      onNotify(`Failed to update priority: ${err}`, true);
    } finally {
      busyIds = { ...busyIds, [src.id]: false };
    }
  }

  async function handleUpdateTz(src: EpgSourceDto, value: string) {
    const parsed = parseInt(value, 10);
    if (!Number.isFinite(parsed) || parsed === src.tz_offset_min) return;
    busyIds = { ...busyIds, [src.id]: true };
    try {
      const updated = await api.updateEpgSource({ id: src.id, tzOffsetMin: parsed });
      sources = sources.map((s) => (s.id === src.id ? updated : s));
      onNotify(`Timezone offset updated for "${src.name}" (${formatOffsetLabel(parsed)})`);
      onSourcesChanged?.();
    } catch (err) {
      onNotify(`Failed to update timezone offset: ${err}`, true);
    } finally {
      busyIds = { ...busyIds, [src.id]: false };
    }
  }

  async function handleRefreshOne(src: EpgSourceDto) {
    refreshingIds = { ...refreshingIds, [src.id]: true };
    try {
      const stats = await api.refreshEpgSource(src.id);
      await loadSources();
      onNotify(
        `Refreshed "${src.name}": ${stats.channel_count.toLocaleString()} channels, ${stats.programme_count.toLocaleString()} programmes (${stats.auto_matched_count.toLocaleString()} matched).`
      );
      onSourcesChanged?.();
    } catch (err) {
      await loadSources();
      onNotify(`Refresh failed for "${src.name}": ${err}`, true);
    } finally {
      refreshingIds = { ...refreshingIds, [src.id]: false };
    }
  }

  async function handleRefreshAll() {
    if (sources.length === 0) return;
    refreshingAll = true;
    try {
      const results = await api.refreshAllEpgSources();
      await loadSources();
      const totalProgs = results.reduce((sum, r) => sum + r.programme_count, 0);
      onNotify(
        `Refreshed ${results.length} enabled source${results.length === 1 ? '' : 's'} (${totalProgs.toLocaleString()} programmes).`
      );
      onSourcesChanged?.();
    } catch (err) {
      await loadSources();
      onNotify(`Refresh All failed: ${err}`, true);
    } finally {
      refreshingAll = false;
    }
  }

  async function handleDeleteSource(src: EpgSourceDto) {
    busyIds = { ...busyIds, [src.id]: true };
    try {
      await api.deleteEpgSource(src.id);
      sources = sources.filter((s) => s.id !== src.id);
      confirmDeleteId = null;
      onNotify(`Deleted EPG source "${src.name}".`);
      onSourcesChanged?.();
    } catch (err) {
      onNotify(`Failed to delete "${src.name}": ${err}`, true);
    } finally {
      busyIds = { ...busyIds, [src.id]: false };
    }
  }
</script>

<section
  id="epg-sources-section"
  class="rounded-2xl border border-surface-700 bg-surface-900 p-5 space-y-4 scroll-mt-4"
>
  <div class="flex flex-wrap items-start justify-between gap-3">
    <div class="flex items-start gap-2.5">
      <CalendarClock class="mt-0.5 h-4 w-4 shrink-0 text-accent-400" />
      <div>
        <h2 class="text-sm font-bold text-white">Custom EPG Sources (XMLTV)</h2>
        <p class="text-[11px] text-slate-400">
          Bring your own guide: supply any XMLTV <code class="font-mono text-slate-300">.xml</code> or
          <code class="font-mono text-slate-300">.xml.gz</code> link or local file. Stalker Pulse does not bundle third-party EPG feeds.
        </p>
      </div>
    </div>

    <div class="flex items-center gap-2">
      {#if sources.length > 0}
        <button
          type="button"
          onclick={handleRefreshAll}
          disabled={refreshingAll || loading}
          class="flex items-center gap-1.5 rounded-xl border border-surface-700 bg-surface-850 px-3 py-1.5 text-xs font-medium text-slate-200 hover:border-surface-600 hover:text-white disabled:opacity-50"
        >
          <RefreshCw class="h-3.5 w-3.5 {refreshingAll ? 'animate-spin' : ''}" />
          <span>{refreshingAll ? 'Refreshing...' : 'Refresh All'}</span>
        </button>
      {/if}
      <button
        type="button"
        onclick={() => {
          formOpen = !formOpen;
          if (!formOpen) resetForm();
        }}
        class="flex items-center gap-1.5 rounded-xl bg-accent-500 px-3 py-1.5 text-xs font-semibold text-white hover:bg-accent-400"
      >
        <Plus class="h-3.5 w-3.5" />
        <span>{formOpen ? 'Cancel' : 'Add Source'}</span>
      </button>
    </div>
  </div>

  {#if formOpen}
    <form
      onsubmit={handleAddSource}
      class="rounded-xl border border-surface-700 bg-surface-850 p-4 space-y-3"
    >
      <div class="grid grid-cols-1 gap-3 sm:grid-cols-2">
        <div>
          <label for="epg-src-name" class="mb-1 block text-[11px] font-medium text-slate-300">
            Friendly Name
          </label>
          <input
            id="epg-src-name"
            type="text"
            bind:value={newName}
            placeholder="e.g. UK Freeview XMLTV"
            class="w-full rounded-lg border border-surface-700 bg-surface-900 px-3 py-1.5 text-xs text-white placeholder-slate-500 focus:border-accent-500 focus:outline-none"
          />
        </div>

        <div>
          <span class="mb-1 block text-[11px] font-medium text-slate-300">Source Type</span>
          <div class="grid grid-cols-2 gap-1.5">
            <button
              type="button"
              onclick={() => {
                newType = 'url';
                formError = null;
              }}
              class="flex items-center justify-center gap-1.5 rounded-lg border px-2.5 py-1.5 text-xs font-medium transition-colors {newType === 'url'
                ? 'border-accent-500 bg-accent-500/15 text-accent-300'
                : 'border-surface-700 bg-surface-900 text-slate-400 hover:text-slate-200'}"
            >
              <Globe class="h-3.5 w-3.5" /> URL
            </button>
            <button
              type="button"
              onclick={() => {
                newType = 'file';
                formError = null;
              }}
              class="flex items-center justify-center gap-1.5 rounded-lg border px-2.5 py-1.5 text-xs font-medium transition-colors {newType === 'file'
                ? 'border-accent-500 bg-accent-500/15 text-accent-300'
                : 'border-surface-700 bg-surface-900 text-slate-400 hover:text-slate-200'}"
            >
              <FileCode2 class="h-3.5 w-3.5" /> Local File
            </button>
          </div>
        </div>
      </div>

      <div>
        <label for="epg-src-loc" class="mb-1 block text-[11px] font-medium text-slate-300">
          {newType === 'url' ? 'XMLTV Feed URL (.xml or .xml.gz)' : 'Local File Path (.xml or .xml.gz)'}
        </label>
        <div class="flex gap-2">
          <input
            id="epg-src-loc"
            type="text"
            bind:value={newLocation}
            placeholder={newType === 'url' ? 'https://example.com/guide.xml.gz' : 'C:\\epg\\guide.xml.gz'}
            class="flex-1 rounded-lg border border-surface-700 bg-surface-900 px-3 py-1.5 font-mono text-xs text-white placeholder-slate-500 focus:border-accent-500 focus:outline-none"
          />
          {#if newType === 'file'}
            <button
              type="button"
              onclick={browseEpgFile}
              class="flex items-center gap-1 rounded-lg border border-surface-700 bg-surface-900 px-3 text-xs font-medium text-slate-300 hover:text-white"
            >
              <FolderOpen class="h-3.5 w-3.5" />
              <span>Browse</span>
            </button>
          {/if}
        </div>
      </div>

      <div class="grid grid-cols-1 gap-3 sm:grid-cols-2">
        <div>
          <label for="epg-src-prio" class="mb-1 block text-[11px] font-medium text-slate-300">
            Priority (lower wins)
          </label>
          <input
            id="epg-src-prio"
            type="number"
            min="1"
            max="9999"
            bind:value={newPriority}
            class="w-full rounded-lg border border-surface-700 bg-surface-900 px-3 py-1.5 font-mono text-xs text-white focus:border-accent-500 focus:outline-none"
          />
        </div>
        <div>
          <label for="epg-src-tz" class="mb-1 block text-[11px] font-medium text-slate-300">
            Timezone Offset
          </label>
          <select
            id="epg-src-tz"
            bind:value={newTzOffsetMin}
            class="w-full rounded-lg border border-surface-700 bg-surface-900 px-3 py-1.5 text-xs text-slate-200 focus:border-accent-500 focus:outline-none"
          >
            {#each TZ_OPTIONS as opt (opt.value)}
              <option value={opt.value}>{opt.label}</option>
            {/each}
          </select>
        </div>
      </div>

      {#if formError}
        <div class="flex items-start gap-2 rounded-lg border border-rose-500/40 bg-rose-950/50 px-3 py-2 text-[11px] text-rose-200">
          <AlertCircle class="mt-0.5 h-3.5 w-3.5 shrink-0 text-rose-400" />
          <span>{formError}</span>
        </div>
      {/if}

      <div class="flex items-center justify-end gap-2 pt-1">
        <button
          type="button"
          onclick={() => {
            formOpen = false;
            resetForm();
          }}
          class="rounded-lg border border-surface-700 bg-surface-900 px-3 py-1.5 text-xs font-medium text-slate-300 hover:text-white"
        >
          Cancel
        </button>
        <button
          type="submit"
          disabled={adding}
          class="flex items-center gap-1.5 rounded-lg bg-accent-500 px-3.5 py-1.5 text-xs font-semibold text-white hover:bg-accent-400 disabled:opacity-50"
        >
          {#if adding}
            <Loader2 class="h-3.5 w-3.5 animate-spin" />
          {/if}
          <span>{adding ? 'Adding...' : 'Save Source'}</span>
        </button>
      </div>
    </form>
  {/if}

  {#if loading && sources.length === 0}
    <div class="flex items-center justify-center gap-2 py-6 text-xs text-slate-400">
      <Loader2 class="h-4 w-4 animate-spin text-accent-400" /> Loading EPG sources...
    </div>
  {:else if sources.length === 0}
    <div class="rounded-xl border border-dashed border-surface-700 bg-surface-850/50 px-4 py-6 text-center">
      <p class="text-xs font-medium text-slate-300">No Custom EPG sources configured yet.</p>
      <p class="mt-1 text-[11px] text-slate-500">
        Add your own XMLTV URL or local <code class="font-mono">.xml</code> / <code class="font-mono">.xml.gz</code> file to populate the TV Guide grid.
      </p>
    </div>
  {:else}
    <div class="space-y-2.5">
      {#each sources as src (src.id)}
        {@const isRefreshing = Boolean(refreshingIds[src.id]) || (refreshingAll && src.enabled)}
        {@const isBusy = Boolean(busyIds[src.id])}
        <div
          class="rounded-xl border bg-surface-850 p-3.5 space-y-2.5 transition-colors {src.enabled
            ? 'border-surface-700'
            : 'border-surface-800 opacity-75'}"
        >
          <div class="flex flex-wrap items-start justify-between gap-2">
            <div class="min-w-0 flex-1">
              <div class="flex flex-wrap items-center gap-2">
                <label class="flex cursor-pointer items-center gap-2">
                  <input
                    type="checkbox"
                    checked={src.enabled}
                    disabled={isBusy}
                    onchange={(e) => handleToggleEnabled(src, (e.currentTarget as HTMLInputElement).checked)}
                    class="h-3.5 w-3.5 accent-accent-500"
                  />
                  <span class="truncate text-xs font-semibold text-white">{src.name}</span>
                </label>

                <span class="rounded bg-surface-800 px-1.5 py-0.5 text-[10px] font-medium uppercase text-slate-400">
                  {src.source_type}
                </span>

                {#if isRefreshing}
                  <span class="inline-flex items-center gap-1 rounded-full bg-accent-500/15 px-2 py-0.5 text-[10px] font-medium text-accent-300">
                    <Loader2 class="h-3 w-3 animate-spin" /> Syncing
                  </span>
                {:else if src.last_status === 'ok'}
                  <span class="inline-flex items-center gap-1 rounded-full bg-emerald-500/15 px-2 py-0.5 text-[10px] font-medium text-emerald-300">
                    <CheckCircle2 class="h-3 w-3" /> OK
                  </span>
                {:else if src.last_status === 'error'}
                  <span class="inline-flex items-center gap-1 rounded-full bg-rose-500/15 px-2 py-0.5 text-[10px] font-medium text-rose-300">
                    <AlertCircle class="h-3 w-3" /> Error
                  </span>
                {:else}
                  <span class="rounded-full bg-surface-800 px-2 py-0.5 text-[10px] text-slate-400">
                    Not refreshed
                  </span>
                {/if}
              </div>

              <div class="mt-1 truncate font-mono text-[10px] text-slate-500" title={src.location}>
                {src.location}
              </div>
            </div>

            <div class="flex items-center gap-1.5">
              <button
                type="button"
                onclick={() => handleRefreshOne(src)}
                disabled={isRefreshing || isBusy}
                title="Refresh this EPG source"
                class="flex items-center gap-1 rounded-lg border border-surface-700 bg-surface-900 px-2.5 py-1 text-[11px] font-medium text-slate-200 hover:border-accent-500/50 hover:text-white disabled:opacity-50"
              >
                <RefreshCw class="h-3 w-3 {isRefreshing ? 'animate-spin' : ''}" />
                <span>Refresh</span>
              </button>

              {#if confirmDeleteId === src.id}
                <div class="flex items-center gap-1 rounded-lg border border-rose-500/40 bg-rose-950/60 px-2 py-0.5">
                  <span class="text-[10px] text-rose-200">Delete?</span>
                  <button
                    type="button"
                    disabled={isBusy}
                    onclick={() => handleDeleteSource(src)}
                    class="rounded bg-rose-500 px-1.5 py-0.5 text-[10px] font-semibold text-white hover:bg-rose-400 disabled:opacity-50"
                  >
                    Yes
                  </button>
                  <button
                    type="button"
                    onclick={() => (confirmDeleteId = null)}
                    class="rounded px-1 py-0.5 text-[10px] text-slate-300 hover:text-white"
                  >
                    No
                  </button>
                </div>
              {:else}
                <button
                  type="button"
                  onclick={() => (confirmDeleteId = src.id)}
                  disabled={isBusy || isRefreshing}
                  title="Delete source"
                  class="rounded-lg border border-surface-700 bg-surface-900 p-1.5 text-slate-400 hover:border-rose-500/40 hover:text-rose-300 disabled:opacity-50"
                >
                  <Trash2 class="h-3.5 w-3.5" />
                </button>
              {/if}
            </div>
          </div>

          <div class="flex flex-wrap items-center justify-between gap-2 border-t border-surface-800 pt-2 text-[11px] text-slate-400">
            <div class="flex flex-wrap items-center gap-3">
              <span>
                <span class="font-mono text-slate-200">{src.channel_count.toLocaleString()}</span> ch
              </span>
              <span>
                <span class="font-mono text-slate-200">{src.programme_count.toLocaleString()}</span> progs
              </span>
              <span class="text-slate-500">Updated: {formatRefreshed(src.last_refreshed_at)}</span>
            </div>

            <div class="flex flex-wrap items-center gap-2">
              <label class="flex items-center gap-1 text-[10px] text-slate-400">
                <span>Prio</span>
                <input
                  type="number"
                  min="1"
                  max="9999"
                  value={src.priority}
                  disabled={isBusy}
                  onchange={(e) => handleUpdatePriority(src, (e.currentTarget as HTMLInputElement).value)}
                  class="w-16 rounded border border-surface-700 bg-surface-900 px-1.5 py-0.5 font-mono text-[11px] text-slate-200 focus:border-accent-500 focus:outline-none"
                />
              </label>

              <label class="flex items-center gap-1 text-[10px] text-slate-400">
                <span>TZ</span>
                <select
                  value={src.tz_offset_min}
                  disabled={isBusy}
                  onchange={(e) => handleUpdateTz(src, (e.currentTarget as HTMLSelectElement).value)}
                  class="rounded border border-surface-700 bg-surface-900 px-1.5 py-0.5 text-[11px] text-slate-200 focus:border-accent-500 focus:outline-none"
                >
                  {#each TZ_OPTIONS as opt (opt.value)}
                    <option value={opt.value}>{opt.label}</option>
                  {/each}
                </select>
              </label>
            </div>
          </div>

          {#if src.last_error}
            <div class="flex items-start gap-2 rounded-lg border border-rose-500/30 bg-rose-950/40 px-2.5 py-1.5 text-[11px] text-rose-200">
              <AlertCircle class="mt-0.5 h-3.5 w-3.5 shrink-0 text-rose-400" />
              <span class="break-all">{src.last_error}</span>
            </div>
          {/if}
        </div>
      {/each}
    </div>
  {/if}
</section>
