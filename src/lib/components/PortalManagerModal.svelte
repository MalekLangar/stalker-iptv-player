<script lang="ts">
  import {
    X,
    Plus,
    Trash2,
    CheckCircle2,
    AlertCircle,
    Loader2,
    Server,
    Pencil,
    ChevronDown,
    ChevronRight,
    Terminal,
  } from 'lucide-svelte';
  import { api, formatExpiryDisplay, formatOffsetLabel } from '../api';
  import type { ConnectionDiagnostic, PortalProfile, ProviderType } from '../types';

  interface Props {
    open: boolean;
    portals: PortalProfile[];
    activePortalId: string | null;
    connectingId: string | null;
    connectionError: ConnectionDiagnostic | null;
    onClose: () => void;
    onConnect: (portalId: string) => void;
    onPortalsUpdated: (portals: PortalProfile[]) => void;
  }

  let {
    open,
    portals,
    activePortalId,
    connectingId,
    connectionError,
    onClose,
    onConnect,
    onPortalsUpdated,
  }: Props = $props();

  let editingId: string | null = $state(null);
  let providerType: ProviderType = $state('stalker');
  let name = $state('');
  let portalUrl = $state('');
  let macAddress = $state('00:1A:79:');
  let username = $state('');
  let password = $state('');
  let m3uSource = $state('');
  let xmltvUrl = $state('');
  let epgOffsetMinutes = $state(0);
  let allowInsecureTls = $state(false);

  let editingHasPassword = $state(false);
  let editingHasSn = $state(false);
  let editingHasDeviceId = $state(false);
  let editingHasDeviceId2 = $state(false);
  let editingHasSignature = $state(false);

  let showAdvancedStb = $state(false);
  let stbModel = $state('MAG250');
  let sn = $state('');
  let deviceId = $state('');
  let deviceId2 = $state('');
  let signature = $state('');

  let showRawDiagnostics = $state(false);
  let formError: string | null = $state(null);
  let saving = $state(false);

  const MAC_REGEX = /^([0-9A-Fa-f]{2}:){5}[0-9A-Fa-f]{2}$/;

  $effect(() => {
    if (connectionError) {
      showRawDiagnostics = false;
    }
  });

  function startNew() {
    editingId = null;
    providerType = 'stalker';
    name = '';
    portalUrl = '';
    macAddress = '00:1A:79:';
    username = '';
    password = '';
    m3uSource = '';
    xmltvUrl = '';
    epgOffsetMinutes = 0;
    allowInsecureTls = false;
    editingHasPassword = false;
    editingHasSn = false;
    editingHasDeviceId = false;
    editingHasDeviceId2 = false;
    editingHasSignature = false;
    stbModel = 'MAG250';
    sn = '';
    deviceId = '';
    deviceId2 = '';
    signature = '';
    showAdvancedStb = false;
    formError = null;
  }

  function startEdit(p: PortalProfile) {
    editingId = p.id;
    providerType = p.provider_type ?? 'stalker';
    name = p.name;
    portalUrl = p.portal_url;
    macAddress = p.mac_address || '00:1A:79:';
    username = p.username ?? '';
    // Credentials are stored in the OS keyring and never returned to the WebView.
    // Leaving inputs blank preserves the existing saved credential on update.
    password = '';
    m3uSource = p.m3u_source ?? p.portal_url;
    xmltvUrl = p.xmltv_url ?? '';
    epgOffsetMinutes = p.epg_offset_minutes;
    allowInsecureTls = p.allow_insecure_tls ?? false;
    editingHasPassword = Boolean(p.has_password);
    editingHasSn = Boolean(p.has_sn);
    editingHasDeviceId = Boolean(p.has_device_id);
    editingHasDeviceId2 = Boolean(p.has_device_id2);
    editingHasSignature = Boolean(p.has_signature);
    stbModel = p.stb_model ?? 'MAG250';
    sn = '';
    deviceId = '';
    deviceId2 = '';
    signature = '';
    showAdvancedStb = Boolean(
      p.has_sn ||
        p.has_device_id ||
        p.has_device_id2 ||
        p.has_signature ||
        (p.stb_model && p.stb_model !== 'MAG250')
    );
    formError = null;
  }

  function handleMacInput(e: Event) {
    const raw = (e.currentTarget as HTMLInputElement).value
      .toUpperCase()
      .replace(/[^0-9A-F]/g, '')
      .slice(0, 12);
    const pairs = raw.match(/.{1,2}/g) || [];
    macAddress = pairs.join(':');
  }

  async function handleSave(e: Event) {
    e.preventDefault();
    formError = null;

    if (providerType === 'stalker') {
      if (!portalUrl.trim()) {
        formError = 'Enter a valid Stalker / Ministra portal URL.';
        return;
      }
      if (!MAC_REGEX.test(macAddress.trim())) {
        formError = 'MAC address must match XX:XX:XX:XX:XX:XX (hexadecimal).';
        return;
      }
    } else if (providerType === 'xtream') {
      const passwordMissing = !password.trim() && !(editingId && editingHasPassword);
      if (!portalUrl.trim() || !username.trim() || passwordMissing) {
        formError = 'Server URL, Username, and Password are required for Xtream Codes.';
        return;
      }
    } else if (providerType === 'm3u') {
      if (!m3uSource.trim()) {
        formError = 'Enter an M3U/M3U8 URL or local file path.';
        return;
      }
    }

    saving = true;
    try {
      const saved = await api.savePortalProfile({
        id: editingId,
        name,
        providerType,
        portalUrl: providerType === 'm3u' ? m3uSource : portalUrl,
        macAddress: providerType === 'stalker' ? macAddress : '',
        username: providerType === 'xtream' ? username : null,
        password: providerType === 'xtream' && password.trim() ? password : null,
        m3uSource: providerType === 'm3u' ? m3uSource : null,
        xmltvUrl: providerType === 'm3u' ? xmltvUrl : null,
        epgOffsetMinutes,
        allowInsecureTls,
        stbModel,
        sn: sn.trim() ? sn : null,
        deviceId: deviceId.trim() ? deviceId : null,
        deviceId2: deviceId2.trim() ? deviceId2 : null,
        signature: signature.trim() ? signature : null,
      });

      const nextList = editingId
        ? portals.map((p) => (p.id === saved.id ? saved : p))
        : [...portals, saved];

      onPortalsUpdated(nextList);
      startNew();
      onConnect(saved.id);
    } catch (err) {
      formError = String(err);
    } finally {
      saving = false;
    }
  }

  async function handleDelete(id: string) {
    try {
      await api.deletePortalProfile(id);
      onPortalsUpdated(portals.filter((p) => p.id !== id));
      if (editingId === id) startNew();
    } catch (err) {
      formError = String(err);
    }
  }

  function categoryBadgeLabel(category: ConnectionDiagnostic['category']): string {
    if (category === 'handshake') return 'Handshake Failed (Token Not Issued)';
    if (category === 'profile') return 'Profile Rejected / Blocked / Expired';
    return 'Network / Endpoint Unreachable';
  }
</script>

{#if open}
  <div class="fixed inset-0 z-50 flex items-center justify-center bg-black/75 p-4 backdrop-blur-sm">
    <div
      class="flex max-h-[90vh] w-full max-w-4xl flex-col overflow-hidden rounded-2xl border border-surface-700 bg-surface-900 shadow-2xl"
    >
      <div class="flex items-center justify-between border-b border-surface-700 px-6 py-4">
        <div class="flex items-center gap-2.5">
          <Server class="h-5 w-5 text-accent-400" />
          <h2 class="text-base font-semibold text-white">Stalker / Ministra Portal Manager</h2>
        </div>
        <button
          onclick={onClose}
          class="rounded-lg p-1.5 text-slate-400 hover:bg-surface-800 hover:text-white"
        >
          <X class="h-5 w-5" />
        </button>
      </div>

      <div class="grid flex-1 grid-cols-1 overflow-y-auto md:grid-cols-12">
        <!-- Left Column: Saved Portals & Diagnostics -->
        <div class="border-b border-surface-700 p-5 md:col-span-6 md:border-b-0 md:border-r">
          <div class="mb-3 flex items-center justify-between">
            <span class="text-xs font-semibold uppercase tracking-wider text-slate-400">
              Saved Portals ({portals.length})
            </span>
            <button
              onclick={startNew}
              class="flex items-center gap-1 rounded-lg bg-surface-800 px-2.5 py-1 text-xs font-medium text-accent-400 hover:bg-surface-700"
            >
              <Plus class="h-3.5 w-3.5" /> New
            </button>
          </div>

          {#if connectionError}
            <div
              class="mb-4 rounded-xl border border-rose-500/50 bg-rose-950/50 p-3.5 text-xs text-rose-100 space-y-2.5"
            >
              <div class="flex items-start gap-2">
                <AlertCircle class="mt-0.5 h-4 w-4 shrink-0 text-rose-400" />
                <div class="min-w-0 flex-1">
                  <div class="flex flex-wrap items-center gap-1.5">
                    <span class="rounded bg-rose-500/25 px-1.5 py-0.5 text-[10px] font-bold uppercase tracking-wide text-rose-200">
                      {categoryBadgeLabel(connectionError.category)}
                    </span>
                    {#if connectionError.http_status !== null}
                      <span class="rounded bg-black/40 px-1.5 py-0.5 font-mono text-[10px] text-rose-300">
                        HTTP {connectionError.http_status}
                      </span>
                    {/if}
                  </div>
                  <p class="mt-1.5 leading-relaxed text-rose-100">
                    {connectionError.summary}
                  </p>

                  {#if connectionError.expire_billing_date || connectionError.server_status || connectionError.server_msg}
                    <div class="mt-2 flex flex-wrap gap-1.5 font-mono text-[10px] text-rose-200">
                      {#if connectionError.server_status}
                        <span class="rounded bg-black/40 px-1.5 py-0.5">
                          status: {connectionError.server_status}
                        </span>
                      {/if}
                      {#if connectionError.expire_billing_date}
                        <span class="rounded bg-black/40 px-1.5 py-0.5">
                          expires: {connectionError.expire_billing_date}
                        </span>
                      {/if}
                      {#if connectionError.server_msg}
                        <span class="rounded bg-black/40 px-1.5 py-0.5">
                          msg: {connectionError.server_msg}
                        </span>
                      {/if}
                    </div>
                  {/if}
                </div>
              </div>

              <!-- Expandable Raw Server Response -->
              <div class="border-t border-rose-500/30 pt-2">
                <button
                  type="button"
                  onclick={() => (showRawDiagnostics = !showRawDiagnostics)}
                  class="flex items-center gap-1.5 text-[11px] font-semibold text-rose-300 hover:text-white"
                >
                  <Terminal class="h-3.5 w-3.5" />
                  <span>View Raw Server Response</span>
                  {#if showRawDiagnostics}
                    <ChevronDown class="h-3.5 w-3.5" />
                  {:else}
                    <ChevronRight class="h-3.5 w-3.5" />
                  {/if}
                </button>

                {#if showRawDiagnostics}
                  <div class="mt-2 space-y-2 rounded-lg border border-rose-500/30 bg-black/60 p-2.5 font-mono text-[10px] text-slate-200">
                    {#if connectionError.endpoint_url}
                      <div>
                        <span class="text-rose-300">Endpoint:</span>
                        <span class="break-all text-slate-100">{connectionError.endpoint_url}</span>
                      </div>
                    {/if}
                    <div>
                      <span class="text-rose-300">HTTP Status:</span>
                      <span>{connectionError.http_status ?? 'N/A (Network Error)'}</span>
                    </div>
                    {#if connectionError.handshake_raw}
                      <div>
                        <div class="mb-1 text-rose-300">Handshake Response:</div>
                        <pre class="max-h-36 overflow-auto whitespace-pre-wrap break-all rounded bg-surface-950 p-2 text-[10px] text-slate-300">{connectionError.handshake_raw}</pre>
                      </div>
                    {/if}
                    {#if connectionError.profile_raw}
                      <div>
                        <div class="mb-1 text-rose-300">get_profile Response:</div>
                        <pre class="max-h-36 overflow-auto whitespace-pre-wrap break-all rounded bg-surface-950 p-2 text-[10px] text-slate-300">{connectionError.profile_raw}</pre>
                      </div>
                    {/if}
                  </div>
                {/if}
              </div>
            </div>
          {/if}

          {#if portals.length === 0}
            <div
              class="rounded-xl border border-dashed border-surface-700 p-6 text-center text-xs text-slate-400"
            >
              No portals configured yet. Add your Portal URL and MAG MAC address on the right.
            </div>
          {:else}
            <div class="space-y-2.5">
              {#each portals as portal (portal.id)}
                {@const isActive = portal.id === activePortalId}
                {@const isConnecting = portal.id === connectingId}
                <div
                  class="rounded-xl border p-3.5 transition-colors {isActive
                    ? 'border-accent-500/60 bg-accent-500/10'
                    : 'border-surface-700 bg-surface-850'}"
                >
                  <div class="flex items-start justify-between gap-2">
                    <div class="min-w-0">
                      <div class="flex items-center gap-2">
                        <span class="truncate text-sm font-semibold text-white">{portal.name}</span>
                        {#if isActive}
                          <span
                            class="inline-flex items-center gap-1 rounded-full bg-emerald-500/20 px-2 py-0.5 text-[10px] font-medium text-emerald-300"
                          >
                            <CheckCircle2 class="h-3 w-3" /> Active
                          </span>
                        {/if}
                      </div>
                      <p class="mt-0.5 truncate font-mono text-xs text-slate-400">
                        {portal.portal_url}
                      </p>
                      <div class="mt-1.5 flex flex-wrap items-center gap-2 text-[11px] text-slate-400">
                        <span class="rounded bg-accent-500/20 px-1.5 py-0.5 text-[10px] font-semibold uppercase text-accent-300">
                          {portal.provider_type === 'xtream' ? 'Xtream' : portal.provider_type === 'm3u' ? 'M3U' : 'Stalker'}
                        </span>
                        {#if (portal.provider_type ?? 'stalker') === 'stalker'}
                          <span class="rounded bg-surface-800 px-1.5 py-0.5 font-mono text-slate-200">
                            {portal.mac_address}
                          </span>
                          <span class="rounded bg-surface-800 px-1.5 py-0.5 font-mono text-slate-300">
                            {portal.stb_model ?? 'MAG250'}
                          </span>
                        {:else if portal.provider_type === 'xtream' && portal.username}
                          <span class="rounded bg-surface-800 px-1.5 py-0.5 font-mono text-slate-200">
                            {portal.username}
                          </span>
                        {/if}
                        <span>EPG {formatOffsetLabel(portal.epg_offset_minutes)}</span>
                        {#if portal.allow_insecure_tls}
                          <span class="rounded bg-amber-500/20 px-1.5 py-0.5 text-[10px] font-semibold text-amber-300">
                            Insecure TLS
                          </span>
                        {/if}
                        {#if portal.account_info?.expires_at}
                          <span class="text-emerald-400">
                            Exp: {formatExpiryDisplay(portal.account_info.expires_at)}
                          </span>
                        {/if}
                      </div>
                    </div>

                    <div class="flex shrink-0 items-center gap-1">
                      <button
                        onclick={() => startEdit(portal)}
                        title="Edit"
                        class="rounded-lg p-1.5 text-slate-400 hover:bg-surface-700 hover:text-white"
                      >
                        <Pencil class="h-3.5 w-3.5" />
                      </button>
                      <button
                        onclick={() => handleDelete(portal.id)}
                        title="Delete"
                        class="rounded-lg p-1.5 text-slate-400 hover:bg-rose-500/20 hover:text-rose-300"
                      >
                        <Trash2 class="h-3.5 w-3.5" />
                      </button>
                    </div>
                  </div>

                  <div class="mt-3 flex justify-end">
                    <button
                      disabled={isConnecting}
                      onclick={() => onConnect(portal.id)}
                      class="flex items-center gap-1.5 rounded-lg bg-accent-500 px-3 py-1.5 text-xs font-semibold text-white hover:bg-accent-400 disabled:opacity-50"
                    >
                      {#if isConnecting}
                        <Loader2 class="h-3.5 w-3.5 animate-spin" /> Handshaking...
                      {:else}
                        {isActive ? 'Reconnect' : 'Connect'}
                      {/if}
                    </button>
                  </div>
                </div>
              {/each}
            </div>
          {/if}
        </div>

        <!-- Right Column: Add / Edit Portal Form -->
        <form onsubmit={handleSave} class="space-y-3.5 p-5 md:col-span-6">
          <div class="text-xs font-semibold uppercase tracking-wider text-slate-400">
            {editingId ? 'Edit Portal Profile' : 'Add New Portal'}
          </div>

          {#if formError}
            <div
              class="flex items-start gap-2 rounded-xl border border-rose-500/40 bg-rose-500/10 p-3 text-xs text-rose-200"
            >
              <AlertCircle class="mt-0.5 h-4 w-4 shrink-0 text-rose-400" />
              <span>{formError}</span>
            </div>
          {/if}

          <div>
            <span class="mb-1.5 block text-xs font-medium text-slate-300">Source Type</span>
            <div class="grid grid-cols-3 gap-1.5 rounded-xl border border-surface-700 bg-surface-850 p-1">
              <button
                type="button"
                onclick={() => (providerType = 'stalker')}
                class="rounded-lg px-2 py-1.5 text-xs font-semibold transition-colors {providerType === 'stalker'
                  ? 'bg-accent-500 text-white'
                  : 'text-slate-400 hover:text-white'}"
              >
                Stalker / Ministra
              </button>
              <button
                type="button"
                onclick={() => (providerType = 'xtream')}
                class="rounded-lg px-2 py-1.5 text-xs font-semibold transition-colors {providerType === 'xtream'
                  ? 'bg-accent-500 text-white'
                  : 'text-slate-400 hover:text-white'}"
              >
                Xtream Codes
              </button>
              <button
                type="button"
                onclick={() => (providerType = 'm3u')}
                class="rounded-lg px-2 py-1.5 text-xs font-semibold transition-colors {providerType === 'm3u'
                  ? 'bg-accent-500 text-white'
                  : 'text-slate-400 hover:text-white'}"
              >
                M3U Playlist
              </button>
            </div>
          </div>

          <div>
            <label for="p-name" class="mb-1 block text-xs font-medium text-slate-300">
              Profile Name
            </label>
            <input
              id="p-name"
              type="text"
              bind:value={name}
              placeholder="Living Room IPTV"
              class="w-full rounded-xl border border-surface-700 bg-surface-850 px-3 py-2 text-sm text-white placeholder-slate-500 focus:border-accent-500 focus:outline-none"
            />
          </div>

          {#if providerType === 'stalker'}
            <div>
              <label for="p-url" class="mb-1 block text-xs font-medium text-slate-300">
                Portal URL
              </label>
              <input
                id="p-url"
                type="text"
                bind:value={portalUrl}
                placeholder="http://portal.example.com:8080/c/"
                required
                class="w-full rounded-xl border border-surface-700 bg-surface-850 px-3 py-2 font-mono text-sm text-white placeholder-slate-500 focus:border-accent-500 focus:outline-none"
              />
              <p class="mt-1 text-[11px] text-slate-500">
                Tests /portal.php first, then /server/load.php and /stalker_portal/server/load.php.
              </p>
            </div>

            <div>
              <label for="p-mac" class="mb-1 block text-xs font-medium text-slate-300">
                MAG Device MAC Address
              </label>
              <input
                id="p-mac"
                type="text"
                value={macAddress}
                oninput={handleMacInput}
                placeholder="00:1A:79:XX:XX:XX"
                maxlength={17}
                required
                class="w-full rounded-xl border border-surface-700 bg-surface-850 px-3 py-2 font-mono text-sm uppercase text-white placeholder-slate-500 focus:border-accent-500 focus:outline-none"
              />
            </div>
          {:else if providerType === 'xtream'}
            <div>
              <label for="p-xtream-url" class="mb-1 block text-xs font-medium text-slate-300">
                Server URL
              </label>
              <input
                id="p-xtream-url"
                type="text"
                bind:value={portalUrl}
                placeholder="http://line.example.com:8080"
                required
                class="w-full rounded-xl border border-surface-700 bg-surface-850 px-3 py-2 font-mono text-sm text-white placeholder-slate-500 focus:border-accent-500 focus:outline-none"
              />
            </div>

            <div class="grid grid-cols-2 gap-3">
              <div>
                <label for="p-user" class="mb-1 block text-xs font-medium text-slate-300">
                  Username
                </label>
                <input
                  id="p-user"
                  type="text"
                  bind:value={username}
                  placeholder="username"
                  required
                  class="w-full rounded-xl border border-surface-700 bg-surface-850 px-3 py-2 font-mono text-sm text-white placeholder-slate-500 focus:border-accent-500 focus:outline-none"
                />
              </div>
              <div>
                <label for="p-pass" class="mb-1 block text-xs font-medium text-slate-300">
                  Password
                </label>
                <input
                  id="p-pass"
                  type="password"
                  bind:value={password}
                  placeholder={editingId && editingHasPassword ? 'Saved (leave blank to keep)' : 'password'}
                  required={!(editingId && editingHasPassword)}
                  class="w-full rounded-xl border border-surface-700 bg-surface-850 px-3 py-2 font-mono text-sm text-white placeholder-slate-500 focus:border-accent-500 focus:outline-none"
                />
              </div>
            </div>
          {:else}
            <div>
              <label for="p-m3u" class="mb-1 block text-xs font-medium text-slate-300">
                M3U / M3U8 URL or Local File Path
              </label>
              <input
                id="p-m3u"
                type="text"
                bind:value={m3uSource}
                placeholder="https://example.com/playlist.m3u8 or C:\playlists\tv.m3u"
                required
                class="w-full rounded-xl border border-surface-700 bg-surface-850 px-3 py-2 font-mono text-sm text-white placeholder-slate-500 focus:border-accent-500 focus:outline-none"
              />
            </div>

            <div>
              <label for="p-xmltv" class="mb-1 block text-xs font-medium text-slate-300">
                XMLTV EPG URL (Optional)
              </label>
              <input
                id="p-xmltv"
                type="text"
                bind:value={xmltvUrl}
                placeholder="https://example.com/epg.xml"
                class="w-full rounded-xl border border-surface-700 bg-surface-850 px-3 py-2 font-mono text-sm text-white placeholder-slate-500 focus:border-accent-500 focus:outline-none"
              />
            </div>
          {/if}

          <div>
            <label for="p-epg" class="mb-1 block text-xs font-medium text-slate-300">
              EPG Time-Shift Offset ({formatOffsetLabel(epgOffsetMinutes)})
            </label>
            <input
              id="p-epg"
              type="range"
              min="-720"
              max="720"
              step="30"
              bind:value={epgOffsetMinutes}
              class="w-full accent-accent-500"
            />
            <div class="flex justify-between text-[10px] text-slate-500">
              <span>-12h</span>
              <span>0h</span>
              <span>+12h</span>
            </div>
          </div>

          {#if providerType === 'stalker'}
          <!-- Collapsible Advanced STB Settings -->
          <div class="rounded-xl border border-surface-700/80 bg-surface-850/60">
            <button
              type="button"
              onclick={() => (showAdvancedStb = !showAdvancedStb)}
              class="flex w-full items-center justify-between px-3.5 py-2.5 text-left text-xs font-semibold text-slate-300 hover:text-white"
            >
              <span>Advanced STB Settings (Optional)</span>
              {#if showAdvancedStb}
                <ChevronDown class="h-4 w-4 text-slate-400" />
              {:else}
                <ChevronRight class="h-4 w-4 text-slate-400" />
              {/if}
            </button>

            {#if showAdvancedStb}
              <div class="space-y-3 border-t border-surface-700/80 p-3.5">
                <div>
                  <label for="p-model" class="mb-1 block text-[11px] font-medium text-slate-300">
                    STB Model
                  </label>
                  <select
                    id="p-model"
                    bind:value={stbModel}
                    class="w-full rounded-lg border border-surface-700 bg-surface-900 px-2.5 py-1.5 font-mono text-xs text-white focus:border-accent-500 focus:outline-none"
                  >
                    <option value="MAG250">MAG250</option>
                    <option value="MAG254">MAG254</option>
                    <option value="MAG322">MAG322</option>
                  </select>
                </div>

                <div>
                  <label for="p-sn" class="mb-1 block text-[11px] font-medium text-slate-300">
                    Serial Number (sn)
                  </label>
                  <input
                    id="p-sn"
                    type="text"
                    bind:value={sn}
                    placeholder={editingId && editingHasSn ? 'Saved (leave blank to keep)' : 'e.g. 092014N012345'}
                    class="w-full rounded-lg border border-surface-700 bg-surface-900 px-2.5 py-1.5 font-mono text-xs text-white placeholder-slate-600 focus:border-accent-500 focus:outline-none"
                  />
                </div>

                <div class="grid grid-cols-1 gap-2.5 sm:grid-cols-2">
                  <div>
                    <label for="p-dev1" class="mb-1 block text-[11px] font-medium text-slate-300">
                      Device ID (device_id)
                    </label>
                    <input
                      id="p-dev1"
                      type="text"
                      bind:value={deviceId}
                      placeholder={editingId && editingHasDeviceId ? 'Saved (leave blank to keep)' : '64-char hex ID'}
                      class="w-full rounded-lg border border-surface-700 bg-surface-900 px-2.5 py-1.5 font-mono text-xs text-white placeholder-slate-600 focus:border-accent-500 focus:outline-none"
                    />
                  </div>
                  <div>
                    <label for="p-dev2" class="mb-1 block text-[11px] font-medium text-slate-300">
                      Device ID 2 (device_id2)
                    </label>
                    <input
                      id="p-dev2"
                      type="text"
                      bind:value={deviceId2}
                      placeholder={editingId && editingHasDeviceId2 ? 'Saved (leave blank to keep)' : '64-char hex ID 2'}
                      class="w-full rounded-lg border border-surface-700 bg-surface-900 px-2.5 py-1.5 font-mono text-xs text-white placeholder-slate-600 focus:border-accent-500 focus:outline-none"
                    />
                  </div>
                </div>

                <div>
                  <label for="p-sig" class="mb-1 block text-[11px] font-medium text-slate-300">
                    Signature (signature)
                  </label>
                  <input
                    id="p-sig"
                    type="password"
                    bind:value={signature}
                    placeholder={editingId && editingHasSignature ? 'Saved (leave blank to keep)' : 'Hardware signature string'}
                    class="w-full rounded-lg border border-surface-700 bg-surface-900 px-2.5 py-1.5 font-mono text-xs text-white placeholder-slate-600 focus:border-accent-500 focus:outline-none"
                  />
                </div>
              </div>
            {/if}
          </div>
          {/if}

          <div class="rounded-xl border border-surface-700/80 bg-surface-850/60 p-3">
            <label class="flex cursor-pointer items-start gap-2.5">
              <input
                type="checkbox"
                bind:checked={allowInsecureTls}
                class="mt-0.5 h-4 w-4 accent-amber-500"
              />
              <span class="min-w-0 flex-1">
                <span class="block text-xs font-semibold text-slate-200">
                  Allow insecure HTTPS certificates (not recommended)
                </span>
                <span class="mt-0.5 block text-[11px] text-slate-400">
                  Only enable for self-signed IPTV portals you explicitly trust. Disables TLS certificate verification for this portal only.
                </span>
              </span>
            </label>
            {#if allowInsecureTls}
              <div class="mt-2 flex items-start gap-2 rounded-lg border border-amber-500/40 bg-amber-500/10 p-2 text-[11px] text-amber-200">
                <AlertCircle class="mt-0.5 h-3.5 w-3.5 shrink-0 text-amber-400" />
                <span>
                  Warning: HTTPS connections to this portal are vulnerable to interception or spoofing on untrusted networks.
                </span>
              </div>
            {/if}
          </div>

          <div class="flex items-center justify-end gap-2 pt-1">
            {#if editingId}
              <button
                type="button"
                onclick={startNew}
                class="rounded-xl border border-surface-700 px-3.5 py-2 text-xs font-medium text-slate-300 hover:bg-surface-800"
              >
                Cancel Edit
              </button>
            {/if}
            <button
              type="submit"
              disabled={saving}
              class="rounded-xl bg-accent-500 px-4 py-2 text-xs font-semibold text-white hover:bg-accent-400 disabled:opacity-50"
            >
              {saving ? 'Saving...' : editingId ? 'Update & Connect' : 'Save & Connect'}
            </button>
          </div>
        </form>
      </div>
    </div>
  </div>
{/if}