<script lang="ts">
  import {
    X,
    Eye,
    EyeOff,
    Pencil,
    Check,
    Plus,
    RefreshCw,
    GitMerge,
    ChevronDown,
    ChevronRight,
    Search,
    Layers,
    Unlink2,
  } from 'lucide-svelte';
  import { api } from '../api';
  import type {
    CategoryScope,
    PortalProfile,
    ProviderCategoryRow,
    UnifiedCategorySummary,
    UnmergeSummary,
  } from '../types';
  import ConfirmDialog from './ConfirmDialog.svelte';

  interface Props {
    open: boolean;
    providerId: string;
    scope: CategoryScope;
    portals: PortalProfile[];
    categoryUnificationEnabled?: boolean;
    onToggleCategoryUnification?: (enabled: boolean) => Promise<void> | void;
    onUnmergeAll?: (summary: UnmergeSummary) => Promise<void> | void;
    onClose: () => void;
    onChanged: () => void;
    onNotify: (msg: string, isError?: boolean) => void;
  }

  let {
    open,
    providerId,
    scope,
    portals,
    categoryUnificationEnabled = true,
    onToggleCategoryUnification,
    onUnmergeAll,
    onClose,
    onChanged,
    onNotify,
  }: Props = $props();

  let unifiedCategories: UnifiedCategorySummary[] = $state([]);
  let rawByCanonicalId: Record<number, ProviderCategoryRow[]> = $state({});
  let expandedIds: Set<number> = $state(new Set());
  let selectedRawIds: Set<number> = $state(new Set());

  let loading = $state(false);
  let busy = $state(false);
  let resyncing = $state(false);
  let errorMsg: string | null = $state(null);

  let filterText = $state('');
  let showHidden = $state(true);

  let newCategoryName = $state('');
  let editingId: number | null = $state(null);
  let editingName = $state('');
  let mergeTargetId: string = $state('');
  let confirmUnmergeAllOpen = $state(false);
  let unmergingAll = $state(false);
  let togglingUnify = $state(false);

  let providerNameMap = $derived(new Map(portals.map((p) => [p.id, p.name])));
  let activeProviderName = $derived(providerNameMap.get(providerId) ?? providerId);

  let filteredCategories = $derived.by(() => {
    const q = filterText.trim().toLowerCase();
    return unifiedCategories.filter((cat) => {
      if (!showHidden && cat.hidden) return false;
      if (!q) return true;
      if (cat.display_name.toLowerCase().includes(q)) return true;
      const mapped = rawByCanonicalId[cat.id] ?? [];
      return mapped.some((r) => r.raw_group.toLowerCase().includes(q));
    });
  });

  let mergeTargets = $derived(
    unifiedCategories.filter((c) => !c.hidden || String(c.id) === mergeTargetId)
  );

  let selectedRawCount = $derived(selectedRawIds.size);

  $effect(() => {
    if (open) {
      filterText = '';
      newCategoryName = '';
      editingId = null;
      editingName = '';
      selectedRawIds = new Set();
      mergeTargetId = '';
      errorMsg = null;
      void refreshAll();
    }
  });

  function providerLabel(providerId: string): string {
    return providerNameMap.get(providerId) ?? providerId;
  }

  function formatOrigin(origin: string): string {
    switch (origin) {
      case 'manual':
        return 'Manual';
      case 'auto_exact':
        return 'Exact';
      case 'auto_fuzzy':
        return 'Fuzzy';
      case 'auto_region_genre':
        return 'Region/Genre';
      default:
        return origin.replace(/_/g, ' ');
    }
  }

  async function refreshAll() {
    loading = true;
    errorMsg = null;
    try {
      const [rawCats, rawRows] = await Promise.all([
        api.listUnifiedCategories(providerId, scope, true),
        api.listProviderCategories(providerId, scope).catch(() => []),
      ]);
      // Single-provider UI safety: only keep entries belonging to active provider
      const cats = rawCats.filter((c) => c.provider_id === providerId);
      const rows = rawRows.filter((r) => r.provider_id === providerId);
      unifiedCategories = cats;

      const grouped: Record<number, ProviderCategoryRow[]> = {};
      for (const r of rows) {
        if (r.canonical_category_id === null) continue;
        if (!grouped[r.canonical_category_id]) {
          grouped[r.canonical_category_id] = [];
        }
        grouped[r.canonical_category_id].push(r);
      }
      for (const key of Object.keys(grouped)) {
        grouped[Number(key)].sort((a, b) => a.raw_group.localeCompare(b.raw_group));
      }
      rawByCanonicalId = grouped;

      // Clear any selected raw IDs that no longer exist
      const validIds = new Set<number>();
      for (const rows of Object.values(grouped)) {
        for (const r of rows) validIds.add(r.id);
      }
      const nextSel = new Set<number>();
      for (const id of selectedRawIds) {
        if (validIds.has(id)) nextSel.add(id);
      }
      selectedRawIds = nextSel;

      if (mergeTargetId && !cats.some((c) => String(c.id) === mergeTargetId)) {
        mergeTargetId = '';
      }
    } catch (err) {
      errorMsg = String(err);
    } finally {
      loading = false;
    }
  }

  function toggleExpand(catId: number) {
    const next = new Set(expandedIds);
    if (next.has(catId)) {
      next.delete(catId);
    } else {
      next.add(catId);
    }
    expandedIds = next;
  }

  function categorySelectionState(catId: number): 'none' | 'partial' | 'all' {
    const mapped = rawByCanonicalId[catId] ?? [];
    if (mapped.length === 0) return 'none';
    let hits = 0;
    for (const r of mapped) {
      if (selectedRawIds.has(r.id)) hits += 1;
    }
    if (hits === 0) return 'none';
    return hits === mapped.length ? 'all' : 'partial';
  }

  function toggleSelectCategory(catId: number) {
    const mapped = rawByCanonicalId[catId] ?? [];
    if (mapped.length === 0) return;
    const state = categorySelectionState(catId);
    const next = new Set(selectedRawIds);
    if (state === 'all') {
      for (const r of mapped) next.delete(r.id);
    } else {
      for (const r of mapped) next.add(r.id);
      if (!mergeTargetId) {
        mergeTargetId = String(catId);
      }
    }
    selectedRawIds = next;
  }

  function toggleSelectRaw(raw: ProviderCategoryRow) {
    const next = new Set(selectedRawIds);
    if (next.has(raw.id)) {
      next.delete(raw.id);
    } else {
      next.add(raw.id);
      if (!mergeTargetId && raw.canonical_category_id !== null) {
        mergeTargetId = String(raw.canonical_category_id);
      }
    }
    selectedRawIds = next;
  }

  async function handleMerge() {
    const targetId = Number(mergeTargetId);
    if (!targetId || Number.isNaN(targetId)) {
      errorMsg = 'Choose a target unified category to merge into.';
      return;
    }
    const sourceIds = Array.from(selectedRawIds);
    if (sourceIds.length === 0) {
      errorMsg = 'Select at least one category or raw group to merge.';
      return;
    }
    busy = true;
    errorMsg = null;
    try {
      const updatedCount = await api.mergeCategories(sourceIds, targetId);
      const targetName =
        unifiedCategories.find((c) => c.id === targetId)?.display_name ?? `#${targetId}`;
      onNotify(`Merged ${updatedCount} group${updatedCount === 1 ? '' : 's'} into "${targetName}"`);
      selectedRawIds = new Set();
      await refreshAll();
      onChanged();
    } catch (err) {
      errorMsg = String(err);
    } finally {
      busy = false;
    }
  }

  function startRename(cat: UnifiedCategorySummary) {
    editingId = cat.id;
    editingName = cat.display_name;
    errorMsg = null;
  }

  async function commitRename(cat: UnifiedCategorySummary) {
    const trimmed = editingName.trim();
    if (!trimmed) {
      errorMsg = 'Category name cannot be blank.';
      return;
    }
    if (trimmed === cat.display_name) {
      editingId = null;
      return;
    }
    busy = true;
    errorMsg = null;
    try {
      await api.renameCanonicalCategory(cat.id, trimmed);
      editingId = null;
      onNotify(`Renamed category to "${trimmed}"`);
      await refreshAll();
      onChanged();
    } catch (err) {
      errorMsg = String(err);
    } finally {
      busy = false;
    }
  }

  async function handleToggleCategoryHidden(cat: UnifiedCategorySummary) {
    busy = true;
    errorMsg = null;
    try {
      await api.setCategoryHidden(cat.id, true, !cat.hidden);
      await refreshAll();
      onChanged();
    } catch (err) {
      errorMsg = String(err);
    } finally {
      busy = false;
    }
  }

  async function handleToggleRawHidden(raw: ProviderCategoryRow) {
    busy = true;
    errorMsg = null;
    try {
      await api.setCategoryHidden(raw.id, false, !raw.hidden);
      await refreshAll();
      onChanged();
    } catch (err) {
      errorMsg = String(err);
    } finally {
      busy = false;
    }
  }

  async function handleCreateCustom() {
    const trimmed = newCategoryName.trim();
    if (!trimmed) {
      errorMsg = 'Enter a name for the custom category.';
      return;
    }
    busy = true;
    errorMsg = null;
    try {
      const created = await api.createCustomCategory(providerId, scope, trimmed);
      newCategoryName = '';
      mergeTargetId = String(created.id);
      onNotify(`Created custom category "${created.display_name}"`);
      await refreshAll();
      onChanged();
    } catch (err) {
      errorMsg = String(err);
    } finally {
      busy = false;
    }
  }

  async function handleResync() {
    resyncing = true;
    errorMsg = null;
    try {
      const updated = await api.resyncAutoCategories(providerId, scope);
      onNotify(
        `Auto-resync complete: ${updated} group${updated === 1 ? '' : 's'} re-evaluated (manual merges & hidden states kept)`
      );
      await refreshAll();
      onChanged();
    } catch (err) {
      errorMsg = String(err);
    } finally {
      resyncing = false;
    }
  }

  async function handleToggleUnification(next: boolean) {
    if (!onToggleCategoryUnification) return;
    togglingUnify = true;
    errorMsg = null;
    try {
      await onToggleCategoryUnification(next);
    } catch (err) {
      errorMsg = String(err);
    } finally {
      togglingUnify = false;
    }
  }

  async function handleConfirmUnmergeAll() {
    unmergingAll = true;
    errorMsg = null;
    try {
      const summary = await api.unmergeAllCategories(providerId, scope);
      confirmUnmergeAllOpen = false;
      selectedRawIds = new Set();
      mergeTargetId = '';
      onNotify(
        summary.affected_groups > 0
          ? `Split ${summary.affected_groups} unified categor${summary.affected_groups === 1 ? 'y' : 'ies'} into ${summary.affected_feeds} raw categor${summary.affected_feeds === 1 ? 'y' : 'ies'}`
          : 'No unified categories found. Category unification turned off.'
      );
      await onUnmergeAll?.(summary);
      onClose();
    } catch (err) {
      errorMsg = String(err);
    } finally {
      unmergingAll = false;
    }
  }
</script>

{#if open}
  <div class="fixed inset-0 z-50 flex items-center justify-center bg-black/75 p-4 backdrop-blur-sm">
    <div class="flex max-h-[88vh] w-full max-w-3xl flex-col overflow-hidden rounded-2xl border border-surface-700 bg-surface-900 shadow-2xl">
      <!-- Header -->
      <div class="flex items-center justify-between gap-3 border-b border-surface-700 px-5 py-4">
        <div class="flex items-center gap-2.5 min-w-0">
          <div class="rounded-lg bg-accent-500/15 p-2 text-accent-400">
            <Layers class="h-4 w-4" />
          </div>
          <div class="min-w-0">
            <div class="flex flex-wrap items-center gap-2">
              <h2 class="text-sm font-bold text-white">
                Manage Unified Categories ({scope.toUpperCase()})
              </h2>
              <span
                class="rounded-md border border-accent-500/30 bg-accent-500/10 px-2 py-0.5 text-[10px] font-semibold text-accent-300"
              >
                Merging within: {activeProviderName} only
              </span>
            </div>
            <p class="text-[11px] text-slate-400">
              Inspect mapped provider groups, merge categories, rename, hide, or create custom groups.
            </p>
          </div>
        </div>

        <div class="flex shrink-0 items-center gap-2">
          <button
            type="button"
            onclick={handleResync}
            disabled={resyncing || busy || !categoryUnificationEnabled}
            title={categoryUnificationEnabled
              ? 'Re-run automatic category grouping while keeping manual merges and hidden states'
              : 'Enable Category Unification first to run Auto-Resync'}
            class="flex items-center gap-1.5 rounded-lg border border-surface-700 bg-surface-850 px-3 py-1.5 text-xs font-medium text-slate-200 hover:border-accent-500/50 hover:text-white disabled:opacity-50"
          >
            <RefreshCw class="h-3.5 w-3.5 {resyncing ? 'animate-spin text-accent-400' : ''}" />
            Auto-Resync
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

      <!-- Toolbar: Search + Create Custom -->
      <div class="shrink-0 space-y-2.5 border-b border-surface-800 bg-surface-900/80 px-5 py-3">
        <div class="flex flex-wrap items-center gap-2">
          <div class="relative flex-1 min-w-[200px]">
            <Search class="pointer-events-none absolute left-2.5 top-2 h-3.5 w-3.5 text-slate-500" />
            <input
              type="text"
              bind:value={filterText}
              placeholder="Filter unified or raw group names..."
              class="w-full rounded-lg border border-surface-700 bg-surface-850 py-1.5 pl-8 pr-3 text-xs text-white placeholder-slate-500 focus:border-accent-500 focus:outline-none"
            />
          </div>
          <label class="flex cursor-pointer items-center gap-1.5 rounded-lg border border-surface-700 bg-surface-850 px-2.5 py-1.5 text-[11px] text-slate-300 select-none">
            <input
              type="checkbox"
              bind:checked={showHidden}
              class="h-3.5 w-3.5 rounded border-surface-600 bg-surface-900 text-accent-500 focus:ring-0"
            />
            Show hidden
          </label>
          {#if onToggleCategoryUnification}
            <label
              class="flex cursor-pointer items-center gap-1.5 rounded-lg border border-surface-700 bg-surface-850 px-2.5 py-1.5 text-[11px] text-slate-300 select-none"
              title="Turning off pauses unification and uses raw categories without deleting saved merges"
            >
              <input
                type="checkbox"
                checked={categoryUnificationEnabled}
                disabled={togglingUnify}
                onchange={(e) => handleToggleUnification((e.currentTarget as HTMLInputElement).checked)}
                class="h-3.5 w-3.5 accent-accent-500"
              />
              <span>Unify</span>
            </label>
          {/if}
        </div>

        <form
          class="flex items-center gap-2"
          onsubmit={(e) => {
            e.preventDefault();
            void handleCreateCustom();
          }}
        >
          <input
            type="text"
            bind:value={newCategoryName}
            placeholder="New custom category name..."
            class="flex-1 rounded-lg border border-surface-700 bg-surface-850 px-3 py-1.5 text-xs text-white placeholder-slate-500 focus:border-accent-500 focus:outline-none"
          />
          <button
            type="submit"
            disabled={busy || !newCategoryName.trim()}
            class="flex shrink-0 items-center gap-1.5 rounded-lg bg-accent-500 px-3 py-1.5 text-xs font-semibold text-white hover:bg-accent-400 disabled:opacity-50"
          >
            <Plus class="h-3.5 w-3.5" />
            Create Custom Category
          </button>
        </form>

        {#if selectedRawCount > 0}
          <div class="flex flex-wrap items-center gap-2 rounded-xl border border-accent-500/40 bg-accent-500/10 px-3 py-2">
            <GitMerge class="h-3.5 w-3.5 shrink-0 text-accent-400" />
            <span class="text-xs font-medium text-accent-200">
              {selectedRawCount} raw group{selectedRawCount === 1 ? '' : 's'} selected
            </span>
            <select
              bind:value={mergeTargetId}
              class="min-w-[180px] flex-1 rounded-lg border border-surface-700 bg-surface-900 px-2.5 py-1 text-xs text-white focus:border-accent-500 focus:outline-none"
            >
              <option value="">Select target category ({scope})...</option>
              {#each mergeTargets as target (target.id)}
                <option value={String(target.id)}>
                  {target.display_name}{target.hidden ? ' (hidden)' : ''}
                </option>
              {/each}
            </select>
            <button
              type="button"
              onclick={handleMerge}
              disabled={busy || !mergeTargetId}
              class="rounded-lg bg-accent-500 px-3 py-1 text-xs font-semibold text-white hover:bg-accent-400 disabled:opacity-50"
            >
              Merge
            </button>
            <button
              type="button"
              onclick={() => (selectedRawIds = new Set())}
              class="rounded-lg border border-surface-700 px-2.5 py-1 text-xs text-slate-300 hover:bg-surface-800"
            >
              Clear
            </button>
          </div>
        {/if}

        {#if errorMsg}
          <div class="rounded-xl border border-rose-500/40 bg-rose-500/10 px-3 py-2 text-xs text-rose-200">
            {errorMsg}
          </div>
        {/if}
      </div>

      <!-- Category list -->
      <div class="flex-1 overflow-y-auto p-4 space-y-1.5">
        {#if loading && unifiedCategories.length === 0}
          <div class="py-12 text-center text-xs text-slate-400">
            Loading unified categories...
          </div>
        {:else if filteredCategories.length === 0}
          <div class="py-12 text-center text-xs text-slate-400">
            No unified categories found for {scope.toUpperCase()}.
          </div>
        {:else}
          {#each filteredCategories as cat (cat.id)}
            {@const mapped = rawByCanonicalId[cat.id] ?? []}
            {@const isExpanded = expandedIds.has(cat.id)}
            {@const selState = categorySelectionState(cat.id)}
            {@const isEditing = editingId === cat.id}
            <div
              class="rounded-xl border border-surface-800 bg-surface-850 overflow-hidden {cat.hidden
                ? 'opacity-60'
                : ''}"
            >
              <div class="flex items-center gap-2 px-3 py-2">
                <input
                  type="checkbox"
                  checked={selState === 'all'}
                  indeterminate={selState === 'partial'}
                  disabled={mapped.length === 0}
                  onchange={() => toggleSelectCategory(cat.id)}
                  title={mapped.length === 0
                    ? 'No raw groups mapped to select'
                    : 'Select all raw groups in this category for merge'}
                  class="h-3.5 w-3.5 shrink-0 rounded border-surface-600 bg-surface-900 text-accent-500 focus:ring-0 disabled:opacity-30"
                />

                <button
                  type="button"
                  onclick={() => toggleExpand(cat.id)}
                  class="rounded p-0.5 text-slate-400 hover:bg-surface-700 hover:text-white"
                  title={isExpanded ? 'Collapse raw groups' : 'Inspect raw groups'}
                >
                  {#if isExpanded}
                    <ChevronDown class="h-4 w-4" />
                  {:else}
                    <ChevronRight class="h-4 w-4" />
                  {/if}
                </button>

                <div class="flex min-w-0 flex-1 items-center gap-2">
                  {#if isEditing}
                    <input
                      type="text"
                      bind:value={editingName}
                      onkeydown={(e) => {
                        if (e.key === 'Enter') {
                          e.preventDefault();
                          void commitRename(cat);
                        } else if (e.key === 'Escape') {
                          editingId = null;
                        }
                      }}
                      class="flex-1 rounded border border-accent-500 bg-surface-900 px-2 py-0.5 text-xs text-white focus:outline-none"
                    />
                    <button
                      type="button"
                      onclick={() => commitRename(cat)}
                      disabled={busy}
                      title="Save name"
                      class="rounded p-1 text-emerald-400 hover:bg-emerald-500/15"
                    >
                      <Check class="h-3.5 w-3.5" />
                    </button>
                    <button
                      type="button"
                      onclick={() => (editingId = null)}
                      title="Cancel rename"
                      class="rounded p-1 text-slate-400 hover:bg-surface-700"
                    >
                      <X class="h-3.5 w-3.5" />
                    </button>
                  {:else}
                    <span class="truncate text-xs font-semibold text-slate-100">
                      {cat.display_name}
                    </span>
                    {#if cat.is_custom}
                      <span class="shrink-0 rounded bg-accent-500/20 px-1.5 py-0.5 text-[10px] font-medium text-accent-300">
                        Custom
                      </span>
                    {/if}
                    {#if cat.hidden}
                      <span class="shrink-0 rounded bg-rose-500/20 px-1.5 py-0.5 text-[10px] font-medium text-rose-300">
                        Hidden
                      </span>
                    {:else if scope === 'live' && cat.canonical_channel_count === 0}
                      <span class="shrink-0 rounded bg-surface-800 px-1.5 py-0.5 text-[10px] font-medium text-slate-400">
                        Empty (auto-hidden)
                      </span>
                    {/if}
                    {#if cat.raw_group_count > 1}
                      <span class="shrink-0 rounded bg-surface-800 px-1.5 py-0.5 text-[10px] text-slate-300">
                        {cat.raw_group_count} groups
                      </span>
                    {/if}
                    {#if scope === 'live'}
                      <span class="shrink-0 rounded bg-surface-900 px-1.5 py-0.5 font-mono text-[10px] text-slate-400">
                        {cat.canonical_channel_count} ch
                      </span>
                    {/if}
                  {/if}
                </div>

                {#if !isEditing}
                  <div class="flex shrink-0 items-center gap-1">
                    <button
                      type="button"
                      onclick={() => startRename(cat)}
                      disabled={busy}
                      title="Rename category"
                      class="rounded-lg p-1.5 text-slate-400 hover:bg-surface-700 hover:text-white"
                    >
                      <Pencil class="h-3.5 w-3.5" />
                    </button>
                    <button
                      type="button"
                      onclick={() => handleToggleCategoryHidden(cat)}
                      disabled={busy}
                      title={cat.hidden ? 'Unhide category' : 'Hide category'}
                      class="rounded-lg p-1.5 {cat.hidden
                        ? 'bg-rose-500/20 text-rose-300 hover:bg-rose-500/30'
                        : 'text-slate-400 hover:bg-surface-700 hover:text-white'}"
                    >
                      {#if cat.hidden}
                        <EyeOff class="h-3.5 w-3.5" />
                      {:else}
                        <Eye class="h-3.5 w-3.5" />
                      {/if}
                    </button>
                  </div>
                {/if}
              </div>

              {#if isExpanded}
                <div class="border-t border-surface-800 bg-surface-900/70 px-4 py-2 space-y-1">
                  {#if mapped.length === 0}
                    <p class="py-1 text-[11px] italic text-slate-500">
                      No raw provider groups mapped to this category yet.
                    </p>
                  {:else}
                    {#each mapped as raw (raw.id)}
                      <div
                        class="flex items-center justify-between gap-2 rounded-lg border border-surface-800/80 bg-surface-950/60 px-2.5 py-1.5 {raw.hidden
                          ? 'opacity-50'
                          : ''}"
                      >
                        <div class="flex min-w-0 flex-1 items-center gap-2">
                          <input
                            type="checkbox"
                            checked={selectedRawIds.has(raw.id)}
                            onchange={() => toggleSelectRaw(raw)}
                            class="h-3.5 w-3.5 shrink-0 rounded border-surface-600 bg-surface-900 text-accent-500 focus:ring-0"
                          />
                          <span class="truncate text-[11px] text-slate-200">{raw.raw_group}</span>
                          <span class="shrink-0 rounded bg-surface-800 px-1.5 py-0.5 text-[10px] text-slate-400">
                            {providerLabel(raw.provider_id)}
                          </span>
                          <span
                            class="shrink-0 rounded px-1.5 py-0.5 text-[10px] font-medium {raw.link_origin === 'manual'
                              ? 'bg-amber-500/20 text-amber-300'
                              : 'bg-surface-800 text-slate-400'}"
                          >
                            {formatOrigin(raw.link_origin)}
                          </span>
                        </div>
                        <button
                          type="button"
                          onclick={() => handleToggleRawHidden(raw)}
                          disabled={busy}
                          title={raw.hidden ? 'Unhide raw group' : 'Hide raw group'}
                          class="shrink-0 rounded p-1 {raw.hidden
                            ? 'bg-rose-500/20 text-rose-300'
                            : 'text-slate-400 hover:bg-surface-800 hover:text-white'}"
                        >
                          {#if raw.hidden}
                            <EyeOff class="h-3 w-3" />
                          {:else}
                            <Eye class="h-3 w-3" />
                          {/if}
                        </button>
                      </div>
                    {/each}
                  {/if}
                </div>
              {/if}
            </div>
          {/each}
        {/if}
      </div>

      <!-- Footer -->
      <div class="flex flex-wrap items-center justify-between gap-2 border-t border-surface-700 px-5 py-3 text-[11px] text-slate-400">
        <div class="flex items-center gap-3">
          <button
            type="button"
            disabled={loading || unmergingAll}
            onclick={() => (confirmUnmergeAllOpen = true)}
            class="flex items-center gap-1.5 rounded-xl border border-rose-500/40 bg-rose-500/10 px-3 py-1.5 text-xs font-semibold text-rose-200 hover:bg-rose-500/20 disabled:opacity-50"
          >
            <Unlink2 class="h-3.5 w-3.5" />
            Unmerge All Categories
          </button>
          <span class="hidden sm:inline">{unifiedCategories.length} unified categor{unifiedCategories.length === 1 ? 'y' : 'ies'} in {scope.toUpperCase()}</span>
        </div>
        <button
          type="button"
          onclick={onClose}
          class="rounded-xl border border-surface-700 px-3.5 py-1.5 text-xs font-medium text-slate-200 hover:bg-surface-800"
        >
          Done
        </button>
      </div>
    </div>
  </div>

  <ConfirmDialog
    open={confirmUnmergeAllOpen}
    title="Unmerge All Categories?"
    message={`This will split all unified ${scope.toUpperCase()} categories for "${activeProviderName}" back into original raw categories.`}
    details={[
      'Manual channel category overrides will be cleared.',
      'Category Unification will be turned off automatically so sync will not re-unify them.',
    ]}
    confirmLabel="Unmerge All Categories"
    busy={unmergingAll}
    onCancel={() => (confirmUnmergeAllOpen = false)}
    onConfirm={handleConfirmUnmergeAll}
  />
{/if}
