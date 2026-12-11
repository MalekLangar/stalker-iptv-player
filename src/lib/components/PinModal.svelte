<script lang="ts">
  import { Lock, X, Delete } from 'lucide-svelte';

  interface Props {
    open: boolean;
    mode: 'verify' | 'set' | 'clear';
    title?: string;
    subtitle?: string;
    onClose: () => void;
    onSubmit: (pin: string) => Promise<boolean | void>;
  }

  let {
    open,
    mode,
    title = 'Parental PIN Required',
    subtitle = 'Enter your 4-digit PIN to continue.',
    onClose,
    onSubmit,
  }: Props = $props();

  let pin = $state('');
  let errorMsg: string | null = $state(null);
  let busy = $state(false);

  $effect(() => {
    if (open) {
      pin = '';
      errorMsg = null;
      busy = false;
    }
  });

  function pressDigit(d: string) {
    if (busy || pin.length >= 4) return;
    errorMsg = null;
    pin += d;
    if (pin.length === 4) {
      submitPin();
    }
  }

  function backspace() {
    if (busy || pin.length === 0) return;
    pin = pin.slice(0, -1);
    errorMsg = null;
  }

  async function submitPin() {
    if (pin.length !== 4 || busy) return;
    busy = true;
    errorMsg = null;
    try {
      const res = await onSubmit(pin);
      if (res === false) {
        errorMsg = 'Incorrect PIN. Try again.';
        pin = '';
      } else {
        onClose();
      }
    } catch (err) {
      errorMsg = String(err);
      pin = '';
    } finally {
      busy = false;
    }
  }

  function handleKeydown(e: KeyboardEvent) {
    if (!open) return;
    if (e.key >= '0' && e.key <= '9') {
      pressDigit(e.key);
    } else if (e.key === 'Backspace') {
      backspace();
    } else if (e.key === 'Escape') {
      onClose();
    }
  }
</script>

<svelte:window onkeydown={handleKeydown} />

{#if open}
  <div class="fixed inset-0 z-50 flex items-center justify-center bg-black/75 p-4 backdrop-blur-sm">
    <div class="w-full max-w-xs overflow-hidden rounded-2xl border border-surface-700 bg-surface-900 shadow-2xl">
      <div class="flex items-center justify-between border-b border-surface-700 px-5 py-3.5">
        <div class="flex items-center gap-2">
          <Lock class="h-4 w-4 text-accent-400" />
          <h3 class="text-sm font-bold text-white">{title}</h3>
        </div>
        <button
          onclick={onClose}
          class="rounded-lg p-1 text-slate-400 hover:bg-surface-800 hover:text-white"
        >
          <X class="h-4 w-4" />
        </button>
      </div>

      <div class="p-5 text-center">
        <p class="text-xs text-slate-400">
          {mode === 'set' ? 'Choose a 4-digit Parental PIN.' : mode === 'clear' ? 'Enter current PIN to disable lock.' : subtitle}
        </p>

        <div class="my-5 flex justify-center gap-3">
          {#each [0, 1, 2, 3] as idx (idx)}
            <div
              class="flex h-11 w-11 items-center justify-center rounded-xl border text-lg font-bold transition-colors {pin.length > idx
                ? 'border-accent-500 bg-accent-500/20 text-white'
                : 'border-surface-700 bg-surface-850 text-slate-600'}"
            >
              {pin.length > idx ? '•' : ''}
            </div>
          {/each}
        </div>

        {#if errorMsg}
          <p class="mb-3 text-xs font-medium text-rose-400">{errorMsg}</p>
        {/if}

        <div class="grid grid-cols-3 gap-2">
          {#each ['1', '2', '3', '4', '5', '6', '7', '8', '9'] as digit (digit)}
            <button
              type="button"
              onclick={() => pressDigit(digit)}
              disabled={busy}
              class="rounded-xl border border-surface-700 bg-surface-850 py-3 text-sm font-semibold text-white hover:bg-surface-800 active:scale-95"
            >
              {digit}
            </button>
          {/each}
          <div></div>
          <button
            type="button"
            onclick={() => pressDigit('0')}
            disabled={busy}
            class="rounded-xl border border-surface-700 bg-surface-850 py-3 text-sm font-semibold text-white hover:bg-surface-800 active:scale-95"
          >
            0
          </button>
          <button
            type="button"
            onclick={backspace}
            disabled={busy}
            class="flex items-center justify-center rounded-xl border border-surface-700 bg-surface-850 py-3 text-slate-300 hover:bg-surface-800 hover:text-white active:scale-95"
          >
            <Delete class="h-4 w-4" />
          </button>
        </div>
      </div>
    </div>
  </div>
{/if}
