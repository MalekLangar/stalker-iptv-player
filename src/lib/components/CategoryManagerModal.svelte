<script lang="ts">
  import { X, Eye, EyeOff, ArrowUp, ArrowDown, Lock, Unlock } from 'lucide-svelte';
  import { api } from '../api';
  import type { CategoryItem, CategoryPref } from '../types';
  import PinModal from './PinModal.svelte';

  interface Props {
    open: boolean;
    portalId: string;
    section: 'live' | 'vod' | 'series';
    categories: CategoryItem[];
    prefs: CategoryPref[];
    pinEnabled: boolean;
    onClose: () => void;
    onSaved: (nextPrefs: CategoryPref[]) => void;
  }

  let {
    open,
    portalId,
    section,
    categories,
    prefs,
    pinEnabled,
    onClose,
    onSaved,
  }: Props = $props();

  interface EditableRow {
    category_id: string;
    title: string;
    hidden: boolean;
    pin_protected: boolean;
  }

  let rows: EditableRow[] = $state([]);
  let saving = $state(false);
  let errorMsg: string | null = $state(null);
  let pinModalOpen = $state(false);
  let pendingPrefs: CategoryPref[] | null = $state(null);

  const ADULT_RE = /\b(adult|xxx|18\+|erotic|porn)\b/i;

  $effect(() => {
    if (open) {
      errorMsg = null;
      pinModalOpen = false;
      pendingPrefs = null;
      const prefMap = new Map(prefs.map((p) => [p.category_id, p]));
      const nonAll = categories.filter((c) => c.id !== '*');
      const ordered = [...nonAll].sort((a, b) => {
        const oa = prefMap.get(a.id)?.sort_order ?? 99999;
        const ob = prefMap.get(b.id)?.sort_order ?? 99999;
        return oa - ob;
      });
      rows = ordered.map((c) => {
        const p = prefMap.get(c.id);
        return {
          category_id: c.id,
          title: c.title,
          hidden: p?.hidden ?? false,
          pin_protected: p?.pin_protected ?? (pinEnabled && ADULT_RE.test(c.title)),
        };
      });
    }
  });

  function move(index: number, delta: -1 | 1) {
    const target = index + delta;
    if (target < 0 || target >= rows.length) return;
    const copy = [...rows];
    const [item] = copy.splice(index, 1);
    copy.splice(target, 0, item);
    rows = copy;
  }

  async function commitSave(nextPrefs: CategoryPref[], currentPin?: string | null) {
    saving = true;
    errorMsg = null;
    try {
      const saved = await api.saveCategoryPrefs(portalId, section, nextPrefs, currentPin);
      onSaved(saved);
      onClose();
    } catch (err) {
      errorMsg = String(err);
      throw err;
    } finally {
      saving = false;
    }
  }

  async function save() {
    errorMsg = null;
    const nextPrefs: CategoryPref[] = rows.map((r, idx) => ({
      portal_id: portalId,
      section,
      category_id: r.category_id,
      hidden: r.hidden,
      sort_order: idx,
      pin_protected: r.pin_protected,
    }));

    const nextMap = new Map(nextPrefs.map((p) => [p.category_id, p.pin_protected]));
    const removesOrDisablesPin = prefs.some(
      (existing) => existing.pin_protected && nextMap.get(existing.category_id) !== true
    );

    if (pinEnabled && removesOrDisablesPin) {
      pendingPrefs = nextPrefs;
      pinModalOpen = true;
      return;
    }

    try {
      await commitSave(nextPrefs, null);
    } catch {}
  }
</script>

{#if open}
  <div class="fixed inset-0 z-50 flex items-center justify-center bg-black/75 p-4 backdrop-blur-sm">
    <div class="flex max-h-[85vh] w-full max-w-lg flex-col overflow-hidden rounded-2xl border border-surface-700 bg-surface-900 shadow-2xl">
      <div class="flex items-center justify-between border-b border-surface-700 px-5 py-4">
        <h2 class="text-sm font-bold text-white">Manage Categories ({section.toUpperCase()})</h2>
        <button
          onclick={onClose}
          class="rounded-lg p-1.5 text-slate-400 hover:bg-surface-800 hover:text-white"
        >
          <X class="h-5 w-5" />
        </button>
      </div>

      <div class="flex-1 overflow-y-auto p-4 space-y-1.5">
        {#if errorMsg}
          <div class="mb-2 rounded-xl border border-rose-500/40 bg-rose-500/10 px-3 py-2 text-xs text-rose-200">
            {errorMsg}
          </div>
        {/if}
        {#each rows as row, idx (row.category_id)}
          <div
            class="flex items-center justify-between gap-2 rounded-xl border border-surface-800 bg-surface-850 px-3 py-2 {row.hidden
              ? 'opacity-50'
              : ''}"
          >
            <span class="min-w-0 flex-1 truncate text-xs font-medium text-slate-100">
              {row.title}
            </span>

            <div class="flex shrink-0 items-center gap-1">
              <button
                type="button"
                onclick={() => move(idx, -1)}
                disabled={idx === 0}
                title="Move Up"
                class="rounded-lg p-1.5 text-slate-400 hover:bg-surface-700 hover:text-white disabled:opacity-30"
              >
                <ArrowUp class="h-3.5 w-3.5" />
              </button>
              <button
                type="button"
                onclick={() => move(idx, 1)}
                disabled={idx === rows.length - 1}
                title="Move Down"
                class="rounded-lg p-1.5 text-slate-400 hover:bg-surface-700 hover:text-white disabled:opacity-30"
              >
                <ArrowDown class="h-3.5 w-3.5" />
              </button>
              <button
                type="button"
                onclick={() => (row.pin_protected = !row.pin_protected)}
                title={row.pin_protected ? 'PIN Protected' : 'No PIN Lock'}
                class="rounded-lg p-1.5 {row.pin_protected
                  ? 'bg-amber-500/20 text-amber-300'
                  : 'text-slate-500 hover:bg-surface-700 hover:text-white'}"
              >
                {#if row.pin_protected}
                  <Lock class="h-3.5 w-3.5" />
                {:else}
                  <Unlock class="h-3.5 w-3.5" />
                {/if}
              </button>
              <button
                type="button"
                onclick={() => (row.hidden = !row.hidden)}
                title={row.hidden ? 'Show Category' : 'Hide Category'}
                class="rounded-lg p-1.5 {row.hidden
                  ? 'bg-rose-500/20 text-rose-300'
                  : 'text-slate-400 hover:bg-surface-700 hover:text-white'}"
              >
                {#if row.hidden}
                  <EyeOff class="h-3.5 w-3.5" />
                {:else}
                  <Eye class="h-3.5 w-3.5" />
                {/if}
              </button>
            </div>
          </div>
        {/each}
      </div>

      <div class="flex items-center justify-end gap-2 border-t border-surface-700 px-5 py-3">
        <button
          onclick={onClose}
          class="rounded-xl border border-surface-700 px-3.5 py-1.5 text-xs font-medium text-slate-300 hover:bg-surface-800"
        >
          Cancel
        </button>
        <button
          onclick={save}
          disabled={saving}
          class="rounded-xl bg-accent-500 px-4 py-1.5 text-xs font-semibold text-white hover:bg-accent-400 disabled:opacity-50"
        >
          {saving ? 'Saving...' : 'Save Order & Visibility'}
        </button>
      </div>
    </div>
  </div>
{/if}

<PinModal
  open={pinModalOpen}
  mode="verify"
  title="Verify Parental PIN"
  subtitle="Enter your current 4-digit PIN to unlock or remove a PIN-protected category."
  onClose={() => {
    pinModalOpen = false;
    pendingPrefs = null;
  }}
  onSubmit={async (pin) => {
    if (!pendingPrefs) return false;
    const toSave = pendingPrefs;
    await commitSave(toSave, pin);
    pendingPrefs = null;
    return true;
  }}
/>
