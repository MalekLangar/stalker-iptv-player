<script lang="ts">
  import { Download, RefreshCw, X } from 'lucide-svelte';
  import type { Update } from '@tauri-apps/plugin-updater';
  import { relaunch } from '@tauri-apps/plugin-process';

  interface Props {
    open: boolean;
    update: Update | null;
    onClose: () => void;
    onNotify: (msg: string, isError?: boolean) => void;
  }

  let { open, update, onClose, onNotify }: Props = $props();

  let installing = $state(false);
  let downloadedBytes = $state(0);
  let totalBytes = $state(0);

  let progressPercent = $derived(
    totalBytes > 0 ? Math.min(100, Math.round((downloadedBytes / totalBytes) * 100)) : 0
  );

  async function installAndRestart() {
    if (!update || installing) return;
    installing = true;
    downloadedBytes = 0;
    totalBytes = 0;
    try {
      await update.downloadAndInstall((event) => {
        if (event.event === 'Started') {
          totalBytes = event.data.contentLength ?? 0;
        } else if (event.event === 'Progress') {
          downloadedBytes += event.data.chunkLength;
        } else if (event.event === 'Finished') {
          downloadedBytes = totalBytes || downloadedBytes;
        }
      });
      await relaunch();
    } catch (err) {
      installing = false;
      onNotify(`Update failed: ${err}`, true);
    }
  }
</script>

{#if open && update}
  <div class="fixed inset-0 z-50 flex items-center justify-center bg-black/75 p-4 backdrop-blur-sm">
    <div class="w-full max-w-md overflow-hidden rounded-2xl border border-surface-700 bg-surface-900 shadow-2xl">
      <div class="flex items-center justify-between border-b border-surface-700 px-5 py-4">
        <div class="flex items-center gap-2">
          <Download class="h-5 w-5 text-accent-400" />
          <h2 class="text-sm font-bold text-white">Update Available: v{update.version}</h2>
        </div>
        <button
          onclick={onClose}
          disabled={installing}
          class="rounded-lg p-1 text-slate-400 hover:bg-surface-800 hover:text-white disabled:opacity-50"
        >
          <X class="h-4 w-4" />
        </button>
      </div>

      <div class="p-5 space-y-4">
        {#if update.body}
          <div class="max-h-48 overflow-y-auto rounded-xl border border-surface-800 bg-surface-850 p-3 text-xs leading-relaxed text-slate-300 whitespace-pre-wrap">
            {update.body}
          </div>
        {:else}
          <p class="text-xs text-slate-300">
            A new version of StalkerPulse (v{update.version}) is ready to install.
          </p>
        {/if}

        {#if installing}
          <div class="space-y-1.5">
            <div class="flex justify-between font-mono text-[11px] text-slate-400">
              <span>Downloading update...</span>
              <span>{progressPercent}%</span>
            </div>
            <div class="h-2 w-full overflow-hidden rounded-full bg-surface-800">
              <div
                class="h-full bg-accent-500 transition-all"
                style="width: {progressPercent}%"
              ></div>
            </div>
          </div>
        {/if}

        <div class="flex items-center justify-end gap-2">
          <button
            onclick={onClose}
            disabled={installing}
            class="rounded-xl border border-surface-700 px-3.5 py-2 text-xs font-medium text-slate-300 hover:bg-surface-800 disabled:opacity-50"
          >
            Later
          </button>
          <button
            onclick={installAndRestart}
            disabled={installing}
            class="flex items-center gap-1.5 rounded-xl bg-accent-500 px-4 py-2 text-xs font-semibold text-white hover:bg-accent-400 disabled:opacity-50"
          >
            <RefreshCw class="h-3.5 w-3.5 {installing ? 'animate-spin' : ''}" />
            {installing ? 'Installing...' : 'Install & Restart'}
          </button>
        </div>
      </div>
    </div>
  </div>
{/if}
