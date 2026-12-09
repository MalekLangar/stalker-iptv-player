<script lang="ts">
  import { onMount } from 'svelte';
  import { CheckCircle2, AlertCircle, RefreshCw, Clock, Tv } from 'lucide-svelte';
  import { api, formatOffsetLabel } from '../api';
  import type { AppSettings, PortalProfile, VlcStatus } from '../types';

  interface Props {
    settings: AppSettings;
    activePortal: PortalProfile | null;
    onSettingsUpdated: (s: AppSettings) => void;
    onOffsetUpdated: (mins: number) => void;
    onNotify: (msg: string, isError?: boolean) => void;
  }

  let {
    settings,
    activePortal,
    onSettingsUpdated,
    onOffsetUpdated,
    onNotify,
  }: Props = $props();

  let defaultToVlc = $state(settings.default_to_vlc);
  let proxyVlcStreams = $state(settings.proxy_vlc_streams ?? true);
  let vlcCustomPath = $state(settings.vlc_custom_path ?? '');
  let vlcStatus: VlcStatus | null = $state(null);
  let saving = $state(false);

  onMount(async () => {
    vlcStatus = await api.checkVlcStatus();
  });

  async function saveSettings() {
    saving = true;
    try {
      const updated = await api.updateAppSettings({
        default_to_vlc: defaultToVlc,
        vlc_custom_path: vlcCustomPath.trim() ? vlcCustomPath.trim() : null,
        auto_refresh_epg_secs: settings.auto_refresh_epg_secs,
        proxy_vlc_streams: proxyVlcStreams,
      });
      onSettingsUpdated(updated);
      vlcStatus = await api.checkVlcStatus();
      onNotify('Settings saved');
    } catch (err) {
      onNotify(String(err), true);
    } finally {
      saving = false;
    }
  }

  async function updatePortalOffset(mins: number) {
    if (!activePortal) return;
    try {
      const saved = await api.updateEpgOffset(activePortal.id, mins);
      onOffsetUpdated(saved);
      onNotify(`EPG offset updated to ${formatOffsetLabel(saved)}`);
    } catch (err) {
      onNotify(String(err), true);
    }
  }
</script>

<div class="h-full overflow-y-auto p-6">
  <div class="mx-auto max-w-2xl space-y-6">
    <section class="rounded-2xl border border-surface-700 bg-surface-900 p-5 space-y-4">
      <div class="flex items-center justify-between">
        <div class="flex items-center gap-2">
          <Tv class="h-4 w-4 text-accent-400" />
          <h2 class="text-sm font-bold text-white">VLC External Player Integration</h2>
        </div>

        {#if vlcStatus}
          <span
            class="inline-flex items-center gap-1 rounded-full px-2.5 py-0.5 text-[11px] font-medium {vlcStatus.available
              ? 'bg-emerald-500/15 text-emerald-300'
              : 'bg-amber-500/15 text-amber-300'}"
          >
            {#if vlcStatus.available}
              <CheckCircle2 class="h-3.5 w-3.5" /> VLC Ready
            {:else}
              <AlertCircle class="h-3.5 w-3.5" /> VLC Not Found
            {/if}
          </span>
        {/if}
      </div>

      <label class="flex cursor-pointer items-center justify-between rounded-xl border border-surface-800 bg-surface-850 p-3.5">
        <div>
          <div class="text-xs font-semibold text-white">Default to External VLC Player</div>
          <div class="text-[11px] text-slate-400">
            Offloads all video decoding and buffering out of the WebView process to minimize RAM.
          </div>
        </div>
        <input
          type="checkbox"
          bind:checked={defaultToVlc}
          class="h-4 w-4 accent-accent-500"
        />
      </label>

      <label class="flex cursor-pointer items-center justify-between rounded-xl border border-surface-800 bg-surface-850 p-3.5">
        <div>
          <div class="text-xs font-semibold text-white">Proxy VLC Streams through Local Relay</div>
          <div class="text-[11px] text-slate-400">
            On (recommended): injects MAG STB Cookie, Referer, and User-Agent headers on every stream and .m3u8 segment. Turn Off for direct VLC connections.
          </div>
        </div>
        <input
          type="checkbox"
          bind:checked={proxyVlcStreams}
          class="h-4 w-4 accent-accent-500"
        />
      </label>

      <div>
        <label for="vlc-path" class="mb-1 block text-xs font-medium text-slate-300">
          Custom VLC Executable Path (Optional)
        </label>
        <div class="flex gap-2">
          <input
            id="vlc-path"
            type="text"
            bind:value={vlcCustomPath}
            placeholder={vlcStatus?.detected_path ?? 'C:\Program Files\VideoLAN\VLC\vlc.exe'}
            class="flex-1 rounded-xl border border-surface-700 bg-surface-850 px-3 py-2 font-mono text-xs text-white placeholder-slate-500 focus:border-accent-500 focus:outline-none"
          />
          <button
            type="button"
            onclick={async () => (vlcStatus = await api.checkVlcStatus())}
            title="Re-detect VLC"
            class="rounded-xl border border-surface-700 bg-surface-850 px-3 text-slate-300 hover:text-white"
          >
            <RefreshCw class="h-4 w-4" />
          </button>
        </div>
        {#if vlcStatus?.detected_path}
          <p class="mt-1 font-mono text-[11px] text-slate-500">
            Auto-detected: {vlcStatus.detected_path}
          </p>
        {/if}
      </div>

      <div class="flex justify-end">
        <button
          onclick={saveSettings}
          disabled={saving}
          class="rounded-xl bg-accent-500 px-4 py-2 text-xs font-semibold text-white hover:bg-accent-400 disabled:opacity-50"
        >
          {saving ? 'Saving...' : 'Save Playback Settings'}
        </button>
      </div>
    </section>

    {#if activePortal}
      <section class="rounded-2xl border border-surface-700 bg-surface-900 p-5 space-y-3">
        <div class="flex items-center justify-between">
          <div class="flex items-center gap-2">
            <Clock class="h-4 w-4 text-accent-400" />
            <h2 class="text-sm font-bold text-white">
              EPG Time-Shift ({activePortal.name})
            </h2>
          </div>
          <span class="rounded bg-surface-800 px-2 py-0.5 font-mono text-xs font-semibold text-accent-300">
            {formatOffsetLabel(activePortal.epg_offset_minutes)}
          </span>
        </div>

        <input
          type="range"
          min="-720"
          max="720"
          step="30"
          value={activePortal.epg_offset_minutes}
          onchange={(e) =>
            updatePortalOffset(Number((e.currentTarget as HTMLInputElement).value))}
          class="w-full accent-accent-500"
        />
        <div class="flex justify-between text-[11px] text-slate-500">
          <span>-12 hours</span>
          <span>0 hours (UTC)</span>
          <span>+12 hours</span>
        </div>
      </section>
    {/if}
  </div>
</div>