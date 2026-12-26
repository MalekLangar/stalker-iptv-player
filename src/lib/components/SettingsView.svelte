<script lang="ts">
  import { onMount } from 'svelte';
  import { getVersion } from '@tauri-apps/api/app';
  import { open as openDialog } from '@tauri-apps/plugin-dialog';
  import { check, type Update } from '@tauri-apps/plugin-updater';
  import { CheckCircle2, AlertCircle, RefreshCw, Clock, Tv, Lock, Disc, Download, FolderOpen, Layers, GitMerge, Unlink2, Volume2 } from 'lucide-svelte';
  import { api, formatOffsetLabel } from '../api';
  import type { AppSettings, AudioNormPreset, DefaultPlayer, PortalProfile, VlcStatus } from '../types';
  import PinModal from './PinModal.svelte';
  import ConfirmDialog from './ConfirmDialog.svelte';
  import EpgSourcesPanel from './EpgSourcesPanel.svelte';

  interface Props {
    settings: AppSettings;
    activePortal: PortalProfile | null;
    onSettingsUpdated: (s: AppSettings) => void;
    onOffsetUpdated: (mins: number) => void;
    onUpdateAvailable?: (update: Update) => void;
    onNotify: (msg: string, isError?: boolean) => void;
  }

  let {
    settings,
    activePortal,
    onSettingsUpdated,
    onOffsetUpdated,
    onUpdateAvailable,
    onNotify,
  }: Props = $props();

  function resolvePlayerSetting(s: AppSettings): DefaultPlayer {
    if (s.default_player === 'vlc' || s.default_player === 'mpv' || s.default_player === 'built-in') {
      return s.default_player;
    }
    return s.default_to_vlc ? 'vlc' : 'built-in';
  }

  let defaultPlayer: DefaultPlayer = $state('built-in');
  let proxyVlcStreams = $state(true);
  let vlcCustomPath = $state('');
  let recordingsDir = $state('');
  let audioNormPreset: AudioNormPreset = $state('off');
  let audioNormalizeDownmix = $state(false);
  let audioBusy = $state(false);
  let vlcStatus: VlcStatus | null = $state(null);
  let pinEnabled = $state(false);
  let pinModalOpen = $state(false);
  let pinModalMode: 'set' | 'clear' = $state('set');
  let verifyCurrentPinModalOpen = $state(false);
  let verifiedCurrentPin: string | null = $state(null);
  let appVersion = $state('1.0.0');
  let checkingUpdates = $state(false);
  let saving = $state(false);
  let groupingBusy = $state(false);
  let confirmUnmergeChannelsOpen = $state(false);
  let confirmUnmergeCategoriesOpen = $state(false);
  let unmergingChannels = $state(false);
  let unmergingCategories = $state(false);

  let categoryUnificationEnabled = $derived(settings.category_unification_enabled ?? true);
  let channelMergingEnabled = $derived(settings.channel_merging_enabled ?? true);

  $effect(() => {
    defaultPlayer = resolvePlayerSetting(settings);
    proxyVlcStreams = settings.proxy_vlc_streams ?? true;
    vlcCustomPath = settings.vlc_custom_path ?? '';
    recordingsDir = settings.recordings_dir ?? '';
    audioNormPreset = settings.audio_norm_preset ?? 'off';
    audioNormalizeDownmix = settings.audio_normalize_downmix ?? false;
  });

  onMount(async () => {
    const [vlc, hasPin, ver] = await Promise.all([
      api.checkVlcStatus(),
      api.hasParentalPin(),
      getVersion().catch(() => '1.0.0'),
    ]);
    vlcStatus = vlc;
    pinEnabled = hasPin;
    appVersion = ver;
  });

  async function checkForUpdates() {
    if (import.meta.env.VITE_STORE_BUILD === 'true') return;
    checkingUpdates = true;
    try {
      const upd = await check();
      if (upd) {
        onUpdateAvailable?.(upd);
      } else {
        onNotify(`StalkerPulse v${appVersion} is up to date.`);
      }
    } catch (err) {
      onNotify(`Update check unavailable: ${err}`, true);
    } finally {
      checkingUpdates = false;
    }
  }

  async function browseVlcExecutable() {
    const selected = await openDialog({
      multiple: false,
      directory: false,
      title: 'Select VLC Executable (vlc.exe / vlc)',
    });
    if (typeof selected === 'string' && selected.trim()) {
      vlcCustomPath = selected.trim();
    }
  }

  async function browseRecordingsDir() {
    const selected = await openDialog({
      multiple: false,
      directory: true,
      title: 'Select DVR Recordings Directory',
    });
    if (typeof selected === 'string' && selected.trim()) {
      recordingsDir = selected.trim();
    }
  }

  async function saveSettings() {
    saving = true;
    try {
      const updated = await api.updateAppSettings({
        default_to_vlc: defaultPlayer === 'vlc',
        default_player: defaultPlayer,
        vlc_custom_path: vlcCustomPath.trim() ? vlcCustomPath.trim() : null,
        auto_refresh_epg_secs: settings.auto_refresh_epg_secs,
        proxy_vlc_streams: proxyVlcStreams,
        recordings_dir: recordingsDir.trim() ? recordingsDir.trim() : null,
        channel_merging_enabled: settings.channel_merging_enabled ?? true,
        category_unification_enabled: settings.category_unification_enabled ?? true,
        audio_norm_preset: audioNormPreset,
        audio_normalize_downmix: audioNormalizeDownmix,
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

  async function updateAudioDefaults(nextPreset: AudioNormPreset, nextDownmix: boolean) {
    audioBusy = true;
    try {
      const saved = await api.setAudioSettings(nextPreset, nextDownmix);
      audioNormPreset = saved.audio_norm_preset;
      audioNormalizeDownmix = saved.audio_normalize_downmix;
      onSettingsUpdated({
        ...settings,
        audio_norm_preset: saved.audio_norm_preset,
        audio_normalize_downmix: saved.audio_normalize_downmix,
      });
      onNotify('Audio normalization settings updated');
    } catch (err) {
      onNotify(String(err), true);
    } finally {
      audioBusy = false;
    }
  }

  async function toggleCategoryUnification(next: boolean) {
    groupingBusy = true;
    try {
      const res = await api.setGroupingSettings({ categoryUnificationEnabled: next });
      onSettingsUpdated({
        ...settings,
        channel_merging_enabled: res.channel_merging_enabled,
        category_unification_enabled: res.category_unification_enabled,
      });
      onNotify(
        next
          ? 'Category Unification enabled'
          : 'Category Unification paused — using raw categories (saved merges kept)'
      );
    } catch (err) {
      onNotify(String(err), true);
    } finally {
      groupingBusy = false;
    }
  }

  async function toggleChannelMerging(next: boolean) {
    groupingBusy = true;
    try {
      const res = await api.setGroupingSettings({ channelMergingEnabled: next });
      onSettingsUpdated({
        ...settings,
        channel_merging_enabled: res.channel_merging_enabled,
        category_unification_enabled: res.category_unification_enabled,
      });
      onNotify(
        next
          ? 'Channel Merging enabled'
          : 'Channel Merging paused — showing 1 row per feed (saved merges kept)'
      );
    } catch (err) {
      onNotify(String(err), true);
    } finally {
      groupingBusy = false;
    }
  }

  async function handleUnmergeAllChannels() {
    if (!activePortal) return;
    unmergingChannels = true;
    try {
      const summary = await api.unmergeAllChannels(activePortal.id);
      onSettingsUpdated({
        ...settings,
        channel_merging_enabled: summary.setting_enabled,
      });
      confirmUnmergeChannelsOpen = false;
      onNotify(
        summary.affected_groups > 0
          ? `Split ${summary.affected_groups} merged group${summary.affected_groups === 1 ? '' : 's'} into ${summary.affected_feeds} individual channel${summary.affected_feeds === 1 ? '' : 's'}`
          : 'No merged channel groups found. Channel merging turned off.'
      );
    } catch (err) {
      onNotify(String(err), true);
    } finally {
      unmergingChannels = false;
    }
  }

  async function handleUnmergeAllCategories() {
    if (!activePortal) return;
    unmergingCategories = true;
    try {
      const summary = await api.unmergeAllCategories(activePortal.id, null);
      onSettingsUpdated({
        ...settings,
        category_unification_enabled: summary.setting_enabled,
      });
      confirmUnmergeCategoriesOpen = false;
      onNotify(
        summary.affected_groups > 0
          ? `Split ${summary.affected_groups} unified categor${summary.affected_groups === 1 ? 'y' : 'ies'} into ${summary.affected_feeds} raw categor${summary.affected_feeds === 1 ? 'y' : 'ies'}`
          : 'No unified categories found. Category unification turned off.'
      );
    } catch (err) {
      onNotify(String(err), true);
    } finally {
      unmergingCategories = false;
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

      <div class="rounded-xl border border-surface-800 bg-surface-850 p-3.5 space-y-2.5">
        <div>
          <div class="text-xs font-semibold text-white">Default Video Player</div>
          <div class="text-[11px] text-slate-400">
            Choose which player opens when clicking Play, Resume, or Next Episode across Live TV, Movies, Series, and Favorites.
          </div>
        </div>
        <div class="grid grid-cols-1 gap-2 sm:grid-cols-3">
          <button
            type="button"
            onclick={() => (defaultPlayer = 'built-in')}
            class="rounded-lg border px-3 py-2 text-left text-xs transition-colors {defaultPlayer === 'built-in'
              ? 'border-accent-500 bg-accent-500/15 text-white'
              : 'border-surface-700 bg-surface-900 text-slate-300 hover:border-surface-600'}"
          >
            <div class="font-semibold">Built-in (libmpv)</div>
            <div class="text-[10px] text-slate-400">Embedded HW decode + fallback</div>
          </button>
          <button
            type="button"
            onclick={() => (defaultPlayer = 'vlc')}
            class="rounded-lg border px-3 py-2 text-left text-xs transition-colors {defaultPlayer === 'vlc'
              ? 'border-accent-500 bg-accent-500/15 text-white'
              : 'border-surface-700 bg-surface-900 text-slate-300 hover:border-surface-600'}"
          >
            <div class="font-semibold">External VLC</div>
            <div class="text-[10px] text-slate-400">Low-RAM detached VLC</div>
          </button>
          <button
            type="button"
            onclick={() => (defaultPlayer = 'mpv')}
            class="rounded-lg border px-3 py-2 text-left text-xs transition-colors {defaultPlayer === 'mpv'
              ? 'border-accent-500 bg-accent-500/15 text-white'
              : 'border-surface-700 bg-surface-900 text-slate-300 hover:border-surface-600'}"
          >
            <div class="font-semibold">External MPV</div>
            <div class="text-[10px] text-slate-400">Standalone mpv in PATH</div>
          </button>
        </div>
      </div>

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
            onclick={browseVlcExecutable}
            title="Browse for VLC executable"
            class="flex items-center gap-1 rounded-xl border border-surface-700 bg-surface-850 px-3 text-xs font-medium text-slate-300 hover:text-white"
          >
            <FolderOpen class="h-4 w-4" />
            <span>Browse</span>
          </button>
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

      <div>
        <label for="rec-dir" class="mb-1 flex items-center gap-1.5 text-xs font-medium text-slate-300">
          <Disc class="h-3.5 w-3.5 text-rose-400" /> DVR Recordings Directory (Optional)
        </label>
        <div class="flex gap-2">
          <input
            id="rec-dir"
            type="text"
            bind:value={recordingsDir}
            placeholder="Default: OS Videos/StalkerPulse"
            class="flex-1 rounded-xl border border-surface-700 bg-surface-850 px-3 py-2 font-mono text-xs text-white placeholder-slate-500 focus:border-accent-500 focus:outline-none"
          />
          <button
            type="button"
            onclick={browseRecordingsDir}
            title="Browse for recordings folder"
            class="flex items-center gap-1 rounded-xl border border-surface-700 bg-surface-850 px-3 text-xs font-medium text-slate-300 hover:text-white"
          >
            <FolderOpen class="h-4 w-4" />
            <span>Browse</span>
          </button>
        </div>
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

    <section class="rounded-2xl border border-surface-700 bg-surface-900 p-5 space-y-4">
      <div class="flex items-center gap-2">
        <Volume2 class="h-4 w-4 text-accent-400" />
        <div>
          <h2 class="text-sm font-bold text-white">Audio Normalization & Downmix</h2>
          <p class="text-[11px] text-slate-400">
            Global defaults for the built-in libmpv player. Individual Live TV channels can override these from the player bar.
          </p>
        </div>
      </div>

      <div class="rounded-xl border border-surface-800 bg-surface-850 p-3.5 space-y-2.5">
        <label for="default-audio-norm" class="block text-xs font-semibold text-white">
          Default Audio Normalization
        </label>
        <select
          id="default-audio-norm"
          disabled={audioBusy}
          value={audioNormPreset}
          onchange={(e) =>
            updateAudioDefaults(
              (e.currentTarget as HTMLSelectElement).value as AudioNormPreset,
              audioNormalizeDownmix
            )}
          class="w-full rounded-lg border border-surface-700 bg-surface-900 px-3 py-2 text-xs text-slate-200 focus:border-accent-500 focus:outline-none disabled:opacity-50"
        >
          <option value="off">Off</option>
          <option value="night">Night (Smooth — dynaudnorm, recommended for Live TV)</option>
          <option value="dialogue">Dialogue Boost (speechnorm)</option>
          <option value="loudnorm">Loudnorm (single-pass EBU R128)</option>
        </select>
        <p class="text-[11px] text-slate-400">
          Night (dynaudnorm) is smoothest across movies and live sports. Single-pass Loudnorm can occasionally jump in loudness.
        </p>
      </div>

      <label class="flex cursor-pointer items-center justify-between gap-4 rounded-xl border border-surface-800 bg-surface-850 p-3.5">
        <div>
          <div class="text-xs font-semibold text-white">Normalize 5.1 Downmix</div>
          <div class="text-[11px] text-slate-400">
            Enables libmpv <code class="font-mono text-slate-300">audio-normalize-downmix</code> when downmixing surround audio to stereo.
          </div>
        </div>
        <input
          type="checkbox"
          checked={audioNormalizeDownmix}
          disabled={audioBusy}
          onchange={(e) =>
            updateAudioDefaults(
              audioNormPreset,
              (e.currentTarget as HTMLInputElement).checked
            )}
          class="h-4 w-4 shrink-0 accent-accent-500"
        />
      </label>
    </section>

    <EpgSourcesPanel {onNotify} />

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

    <section class="rounded-2xl border border-surface-700 bg-surface-900 p-5 space-y-4">
      <div class="flex items-center gap-2">
        <Layers class="h-4 w-4 text-accent-400" />
        <div>
          <h2 class="text-sm font-bold text-white">Grouping & Merging</h2>
          <p class="text-[11px] text-slate-400">
            Control optional category unification and duplicate channel merging. Turning a toggle off is non-destructive and pauses the feature without deleting saved merges.
          </p>
        </div>
      </div>

      <label class="flex cursor-pointer items-center justify-between gap-4 rounded-xl border border-surface-800 bg-surface-850 p-3.5">
        <div>
          <div class="text-xs font-semibold text-white">Enable Category Unification</div>
          <div class="text-[11px] text-slate-400">
            When off, pauses unification and uses raw categories in <span class="font-medium text-slate-300">By Provider</span> mode. Saved category merges are kept until you choose Unmerge All.
          </div>
        </div>
        <input
          type="checkbox"
          checked={categoryUnificationEnabled}
          disabled={groupingBusy}
          onchange={(e) => toggleCategoryUnification((e.currentTarget as HTMLInputElement).checked)}
          class="h-4 w-4 shrink-0 accent-accent-500"
        />
      </label>

      <label class="flex cursor-pointer items-center justify-between gap-4 rounded-xl border border-surface-800 bg-surface-850 p-3.5">
        <div>
          <div class="text-xs font-semibold text-white">Enable Channel Merging</div>
          <div class="text-[11px] text-slate-400">
            When off, shows 1 row per channel with resolution badges intact and hides the multi-feed switcher. Saved channel merges are kept until you choose Unmerge All.
          </div>
        </div>
        <input
          type="checkbox"
          checked={channelMergingEnabled}
          disabled={groupingBusy}
          onchange={(e) => toggleChannelMerging((e.currentTarget as HTMLInputElement).checked)}
          class="h-4 w-4 shrink-0 accent-accent-500"
        />
      </label>

      <div class="rounded-xl border border-surface-800 bg-surface-850/70 p-3.5 space-y-2.5">
        <div class="flex flex-wrap items-center justify-between gap-2">
          <div>
            <div class="text-xs font-semibold text-slate-200">Bulk Reset (Active Provider)</div>
            <div class="text-[11px] text-slate-400">
              {#if activePortal}
                Applies only to <span class="font-semibold text-slate-200">{activePortal.name}</span>.
              {:else}
                Connect a provider to unmerge its channels or categories.
              {/if}
            </div>
          </div>
        </div>
        <div class="flex flex-wrap gap-2">
          <button
            type="button"
            disabled={!activePortal || unmergingChannels}
            onclick={() => (confirmUnmergeChannelsOpen = true)}
            class="flex items-center gap-1.5 rounded-xl border border-rose-500/40 bg-rose-500/10 px-3 py-1.5 text-xs font-semibold text-rose-200 hover:bg-rose-500/20 disabled:opacity-50"
          >
            <Unlink2 class="h-3.5 w-3.5" />
            Unmerge All Channels...
          </button>
          <button
            type="button"
            disabled={!activePortal || unmergingCategories}
            onclick={() => (confirmUnmergeCategoriesOpen = true)}
            class="flex items-center gap-1.5 rounded-xl border border-rose-500/40 bg-rose-500/10 px-3 py-1.5 text-xs font-semibold text-rose-200 hover:bg-rose-500/20 disabled:opacity-50"
          >
            <GitMerge class="h-3.5 w-3.5" />
            Unmerge All Categories...
          </button>
        </div>
      </div>
    </section>

    <section class="rounded-2xl border border-surface-700 bg-surface-900 p-5 space-y-3">
      <div class="flex items-center justify-between">
        <div class="flex items-center gap-2">
          <Lock class="h-4 w-4 text-amber-400" />
          <div>
            <h2 class="text-sm font-bold text-white">Parental PIN Lock</h2>
            <p class="text-[11px] text-slate-400">
              Require a 4-digit PIN before opening adult or PIN-protected categories.
            </p>
          </div>
        </div>
        <span
          class="rounded-full px-2.5 py-0.5 text-[11px] font-medium {pinEnabled
            ? 'bg-emerald-500/15 text-emerald-300'
            : 'bg-surface-800 text-slate-400'}"
        >
          {pinEnabled ? 'PIN Enabled' : 'Disabled'}
        </span>
      </div>

      <div class="flex items-center gap-2">
        <button
          type="button"
          onclick={() => {
            if (pinEnabled) {
              verifiedCurrentPin = null;
              verifyCurrentPinModalOpen = true;
            } else {
              verifiedCurrentPin = null;
              pinModalMode = 'set';
              pinModalOpen = true;
            }
          }}
          class="rounded-xl bg-accent-500 px-3.5 py-2 text-xs font-semibold text-white hover:bg-accent-400"
        >
          {pinEnabled ? 'Change 4-Digit PIN' : 'Set 4-Digit PIN'}
        </button>
        {#if pinEnabled}
          <button
            type="button"
            onclick={() => {
              pinModalMode = 'clear';
              pinModalOpen = true;
            }}
            class="rounded-xl border border-rose-500/40 bg-rose-500/10 px-3.5 py-2 text-xs font-semibold text-rose-200 hover:bg-rose-500/20"
          >
            Remove PIN
          </button>
        {/if}
      </div>
    </section>

    <section class="rounded-2xl border border-surface-700 bg-surface-900 p-5 space-y-3">
      <div class="flex items-center justify-between">
        <div class="flex items-center gap-2">
          <Download class="h-4 w-4 text-accent-400" />
          <div>
            <h2 class="text-sm font-bold text-white">App Updates</h2>
            <p class="text-[11px] text-slate-400">
              Current version: <span class="font-mono text-slate-200">v{appVersion}</span>
            </p>
          </div>
        </div>
        {#if import.meta.env.VITE_STORE_BUILD !== 'true'}
          <button
            type="button"
            onclick={checkForUpdates}
            disabled={checkingUpdates}
            class="flex items-center gap-1.5 rounded-xl border border-surface-700 bg-surface-850 px-3.5 py-2 text-xs font-semibold text-slate-200 hover:text-white disabled:opacity-50"
          >
            <RefreshCw class="h-3.5 w-3.5 {checkingUpdates ? 'animate-spin' : ''}" />
            {checkingUpdates ? 'Checking...' : 'Check for Updates'}
          </button>
        {/if}
      </div>
    </section>
  </div>
</div>

<PinModal
  open={verifyCurrentPinModalOpen}
  mode="verify"
  title="Verify Current PIN"
  subtitle="Enter your current 4-digit PIN before setting a new one."
  onClose={() => (verifyCurrentPinModalOpen = false)}
  onSubmit={async (pin) => {
    const ok = await api.verifyParentalPin(pin);
    if (ok) {
      verifiedCurrentPin = pin;
      pinModalMode = 'set';
      pinModalOpen = true;
    }
    return ok;
  }}
/>

<PinModal
  open={pinModalOpen}
  mode={pinModalMode}
  title={pinModalMode === 'set' ? (pinEnabled ? 'Set New Parental PIN' : 'Set Parental PIN') : 'Remove Parental PIN'}
  onClose={() => {
    pinModalOpen = false;
    verifiedCurrentPin = null;
  }}
  onSubmit={async (pin) => {
    if (pinModalMode === 'set') {
      await api.setParentalPin(pin, verifiedCurrentPin);
      verifiedCurrentPin = null;
      pinEnabled = true;
      onNotify('Parental PIN updated');
      return true;
    } else {
      const ok = await api.clearParentalPin(pin);
      if (ok) {
        pinEnabled = false;
        onNotify('Parental PIN removed');
      }
      return ok;
    }
  }}
/>

<ConfirmDialog
  open={confirmUnmergeChannelsOpen}
  title="Unmerge All Channels?"
  message={`This will split all merged channel groups for "${activePortal?.name ?? 'the active provider'}" back into individual channels.`}
  details={[
    'Health and resolution stats (probe telemetry) will be kept intact.',
    'Channel Merging will be turned off automatically so sync will not re-merge them.',
  ]}
  confirmLabel="Unmerge All Channels"
  busy={unmergingChannels}
  onCancel={() => (confirmUnmergeChannelsOpen = false)}
  onConfirm={handleUnmergeAllChannels}
/>

<ConfirmDialog
  open={confirmUnmergeCategoriesOpen}
  title="Unmerge All Categories?"
  message={`This will split all unified categories for "${activePortal?.name ?? 'the active provider'}" back into original raw categories.`}
  details={[
    'Manual channel category overrides will be cleared.',
    'Category Unification will be turned off automatically so sync will not re-unify them.',
  ]}
  confirmLabel="Unmerge All Categories"
  busy={unmergingCategories}
  onCancel={() => (confirmUnmergeCategoriesOpen = false)}
  onConfirm={handleUnmergeAllCategories}
/>