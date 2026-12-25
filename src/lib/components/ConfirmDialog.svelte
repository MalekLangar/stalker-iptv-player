<script lang="ts">
  import { AlertTriangle, Loader2, X } from 'lucide-svelte';

  interface Props {
    open: boolean;
    title: string;
    message: string;
    details?: string[];
    confirmLabel?: string;
    cancelLabel?: string;
    destructive?: boolean;
    busy?: boolean;
    onConfirm: () => void | Promise<void>;
    onCancel: () => void;
  }

  let {
    open,
    title,
    message,
    details = [],
    confirmLabel = 'Confirm',
    cancelLabel = 'Cancel',
    destructive = true,
    busy = false,
    onConfirm,
    onCancel,
  }: Props = $props();

  function handleBackdropKeydown(e: KeyboardEvent) {
    if (e.key === 'Escape' && !busy) {
      onCancel();
    }
  }
</script>

{#if open}
  <div
    class="fixed inset-0 z-[60] flex items-center justify-center bg-black/75 p-4 backdrop-blur-sm"
    role="dialog"
    aria-modal="true"
    aria-labelledby="confirm-dialog-title"
    tabindex="-1"
    onkeydown={handleBackdropKeydown}
  >
    <div
      class="w-full max-w-md overflow-hidden rounded-2xl border border-surface-700 bg-surface-900 shadow-2xl"
    >
      <div class="flex items-start justify-between gap-3 border-b border-surface-800 px-5 py-4">
        <div class="flex items-center gap-2.5">
          <div
            class="flex h-8 w-8 shrink-0 items-center justify-center rounded-lg {destructive
              ? 'bg-rose-500/15 text-rose-400'
              : 'bg-amber-500/15 text-amber-400'}"
          >
            <AlertTriangle class="h-4 w-4" />
          </div>
          <h3 id="confirm-dialog-title" class="text-sm font-bold text-white">{title}</h3>
        </div>
        <button
          type="button"
          onclick={onCancel}
          disabled={busy}
          class="rounded-lg p-1 text-slate-400 hover:bg-surface-800 hover:text-white disabled:opacity-50"
        >
          <X class="h-4 w-4" />
        </button>
      </div>

      <div class="space-y-3 px-5 py-4 text-xs leading-relaxed text-slate-300">
        <p>{message}</p>
        {#if details.length > 0}
          <ul
            class="space-y-1.5 rounded-xl border border-surface-800 bg-surface-850/80 px-3.5 py-2.5 text-[11px] text-slate-300"
          >
            {#each details as line}
              <li class="flex items-start gap-2">
                <span class="mt-1 h-1.5 w-1.5 shrink-0 rounded-full {destructive ? 'bg-rose-400' : 'bg-amber-400'}"></span>
                <span>{line}</span>
              </li>
            {/each}
          </ul>
        {/if}
      </div>

      <div class="flex items-center justify-end gap-2 border-t border-surface-800 px-5 py-3">
        <button
          type="button"
          onclick={onCancel}
          disabled={busy}
          class="rounded-xl border border-surface-700 bg-surface-850 px-3.5 py-1.5 text-xs font-medium text-slate-300 hover:bg-surface-800 hover:text-white disabled:opacity-50"
        >
          {cancelLabel}
        </button>
        <button
          type="button"
          onclick={onConfirm}
          disabled={busy}
          class="flex items-center gap-1.5 rounded-xl px-4 py-1.5 text-xs font-semibold text-white disabled:opacity-50 {destructive
            ? 'bg-rose-600 hover:bg-rose-500'
            : 'bg-accent-500 hover:bg-accent-400'}"
        >
          {#if busy}
            <Loader2 class="h-3.5 w-3.5 animate-spin" />
          {/if}
          <span>{confirmLabel}</span>
        </button>
      </div>
    </div>
  </div>
{/if}
