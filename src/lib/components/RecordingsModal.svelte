<script lang="ts">
  import { onDestroy } from 'svelte';
  import { X, Disc, Square, Trash2, FolderOpen, ExternalLink } from 'lucide-svelte';
  import { api } from '../api';
  import type { RecordingEntry } from '../types';

  interface Props {
    open: boolean;
    onClose: () => void;
    onNotify: (msg: string, isError?: boolean) => void;
  }

  let { open, onClose, onNotify }: Props = $props();

  let recordings: RecordingEntry[] = $state([]);
  let loading = $state(false);
  let pollTimer: ReturnType<typeof setInterval> | null = null;

  async function refresh() {
    try {
      recordings = await api.listRecordings();
    } catch (err) {
      onNotify(String(err), true);
    }
  }

  $effect(() => {
    if (open) {
      loading = true;
      refresh().finally(() => (loading = false));
      pollTimer = setInterval(refresh, 2000);
    } else if (pollTimer) {
      clearInterval(pollTimer);
      pollTimer = null;
    }
  });

  onDestroy(() => {
    if (pollTimer) clearInterval(pollTimer);
  });

  function formatDuration(secs: number): string {
    const h = Math.floor(secs / 3600);
    const m = Math.floor((secs % 3600) / 60);
    const s = secs % 60;
    return h > 0
      ? `${h}:${String(m).padStart(2, '0')}:${String(s).padStart(2, '0')}`
      : `${String(m).padStart(2, '0')}:${String(s).padStart(2, '0')}`;
  }

  function formatMb(bytes: number): string {
    return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
  }

  async function handleStop(id: string) {
    try {
      await api.stopRecording(id);
      await refresh();
      onNotify('Recording stopped and saved');
    } catch (err) {
      onNotify(String(err), true);
    }
  }

  async function handlePlay(rec: RecordingEntry) {
    try {
      await api.playRecording(rec.file_path, rec.channel_name);
      onNotify(`Playing "${rec.channel_name}" in VLC`);
    } catch (err) {
      onNotify(String(err), true);
    }
  }

  async function handleDelete(id: string) {
    try {
      await api.deleteRecording(id);
      await refresh();
      onNotify('Recording deleted');
    } catch (err) {
      onNotify(String(err), true);
    }
  }

  async function handleOpenFolder() {
    try {
      await api.openRecordingsFolder();
    } catch (err) {
      onNotify(String(err), true);
    }
  }
</script>

{#if open}
  <div class="fixed inset-0 z-50 flex items-center justify-center bg-black/75 p-4 backdrop-blur-sm">
    <div class="flex max-h-[85vh] w-full max-w-2xl flex-col overflow-hidden rounded-2xl border border-surface-700 bg-surface-900 shadow-2xl">
      <div class="flex items-center justify-between border-b border-surface-700 px-5 py-4">
        <div class="flex items-center gap-2.5">
          <Disc class="h-5 w-5 text-rose-400" />
          <h2 class="text-sm font-bold text-white">DVR Recordings ({recordings.length})</h2>
        </div>
        <div class="flex items-center gap-2">
          <button
            onclick={handleOpenFolder}
            class="flex items-center gap-1.5 rounded-lg border border-surface-700 bg-surface-850 px-2.5 py-1.5 text-xs font-medium text-slate-200 hover:text-white"
          >
            <FolderOpen class="h-3.5 w-3.5 text-accent-400" /> Open Folder
          </button>
          <button
            onclick={onClose}
            class="rounded-lg p-1.5 text-slate-400 hover:bg-surface-800 hover:text-white"
          >
            <X class="h-5 w-5" />
          </button>
        </div>
      </div>

      <div class="flex-1 overflow-y-auto p-5 space-y-2.5">
        {#if loading}
          <div class="py-8 text-center text-xs text-slate-400">Loading recordings...</div>
        {:else if recordings.length === 0}
          <div class="rounded-xl border border-dashed border-surface-700 p-8 text-center text-xs text-slate-500">
            No recordings yet. Click Record on any Live TV channel to capture a `.ts` recording.
          </div>
        {:else}
          {#each recordings as rec (rec.id)}
            <div class="flex items-center justify-between gap-3 rounded-xl border border-surface-800 bg-surface-850 p-3.5">
              <div class="min-w-0 flex-1">
                <div class="flex items-center gap-2">
                  {#if rec.is_recording}
                    <span class="inline-flex items-center gap-1 rounded-full bg-rose-500/20 px-2 py-0.5 text-[10px] font-bold text-rose-300">
                      <span class="h-1.5 w-1.5 animate-pulse rounded-full bg-rose-400"></span>
                      REC
                    </span>
                  {/if}
                  <span class="truncate text-xs font-semibold text-white">{rec.channel_name}</span>
                </div>
                <div class="mt-1 flex flex-wrap items-center gap-2 font-mono text-[11px] text-slate-400">
                  <span>{formatDuration(rec.duration_secs)}</span>
                  <span>·</span>
                  <span>{formatMb(rec.bytes_written)}</span>
                  <span>·</span>
                  <span>{new Date(rec.started_at * 1000).toLocaleString()}</span>
                </div>
              </div>

              <div class="flex shrink-0 items-center gap-1.5">
                {#if rec.is_recording}
                  <button
                    onclick={() => handleStop(rec.id)}
                    class="flex items-center gap-1 rounded-lg bg-rose-500 px-2.5 py-1.5 text-xs font-semibold text-white hover:bg-rose-400"
                  >
                    <Square class="h-3 w-3 fill-current" /> Stop
                  </button>
                {:else}
                  <button
                    onclick={() => handlePlay(rec)}
                    title="Play in VLC"
                    class="flex items-center gap-1 rounded-lg bg-accent-500/20 px-2.5 py-1.5 text-xs font-semibold text-accent-300 hover:bg-accent-500 hover:text-white"
                  >
                    <ExternalLink class="h-3.5 w-3.5" /> VLC
                  </button>
                {/if}
                <button
                  onclick={() => handleDelete(rec.id)}
                  title="Delete Recording"
                  class="rounded-lg p-1.5 text-slate-400 hover:bg-rose-500/20 hover:text-rose-300"
                >
                  <Trash2 class="h-4 w-4" />
                </button>
              </div>
            </div>
          {/each}
        {/if}
      </div>
    </div>
  </div>
{/if}
