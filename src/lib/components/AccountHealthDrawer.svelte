<script lang="ts">
  import {
    X,
    Activity,
    CheckCircle2,
    XCircle,
    Loader2,
    Clock,
    Users,
    Globe,
    ShieldCheck,
  } from 'lucide-svelte';
  import { api } from '../api';
  import type { PortalDiagnosticsReport, PortalProfile } from '../types';

  interface Props {
    open: boolean;
    portal: PortalProfile | null;
    isConnected: boolean;
    onClose: () => void;
    onOpenPortalManager: () => void;
  }

  let { open, portal, isConnected, onClose, onOpenPortalManager }: Props = $props();

  let running = $state(false);
  let report: PortalDiagnosticsReport | null = $state(null);
  let errorMsg: string | null = $state(null);

  async function runTest() {
    running = true;
    errorMsg = null;
    try {
      report = await api.runPortalDiagnostics();
    } catch (err) {
      errorMsg = String(err);
    } finally {
      running = false;
    }
  }

  function daysRemaining(expiresAt: string | null | undefined): string | null {
    if (!expiresAt) return null;
    if (expiresAt.toLowerCase().includes('unlimited')) return 'Unlimited';
    const ts = Date.parse(expiresAt.replace(' UTC', 'Z'));
    if (Number.isNaN(ts)) return null;
    const diffDays = Math.ceil((ts - Date.now()) / (1000 * 60 * 60 * 24));
    if (diffDays < 0) return 'Expired';
    return `${diffDays}d left`;
  }

  let acct = $derived.by(() => report?.account_info ?? portal?.account_info ?? null);
  let remaining = $derived(daysRemaining(acct?.expires_at));
</script>

{#if open}
  <div class="fixed inset-0 z-50 flex justify-end bg-black/60 backdrop-blur-xs">
    <div
      class="flex h-full w-full max-w-md flex-col border-l border-surface-700 bg-surface-900 shadow-2xl"
    >
      <div class="flex items-center justify-between border-b border-surface-700 px-5 py-4">
        <div class="flex items-center gap-2.5">
          <Activity class="h-5 w-5 text-accent-400" />
          <div>
            <h2 class="text-sm font-bold text-white">Account & Portal Health</h2>
            <p class="text-[11px] text-slate-400">
              {portal ? portal.name : 'No active source'}
            </p>
          </div>
        </div>
        <button
          onclick={onClose}
          class="rounded-lg p-1.5 text-slate-400 hover:bg-surface-800 hover:text-white"
        >
          <X class="h-5 w-5" />
        </button>
      </div>

      <div class="flex-1 space-y-5 overflow-y-auto p-5">
        {#if !portal || !isConnected}
          <div class="rounded-xl border border-surface-700 bg-surface-850 p-4 text-center text-xs text-slate-400">
            <p class="mb-3">Connect to a portal or playlist to inspect account info and run diagnostics.</p>
            <button
              onclick={() => {
                onClose();
                onOpenPortalManager();
              }}
              class="rounded-lg bg-accent-500 px-3 py-1.5 font-semibold text-white hover:bg-accent-400"
            >
              Open Source Manager
            </button>
          </div>
        {:else}
          <!-- Account Info Card -->
          <div class="rounded-xl border border-surface-700 bg-surface-850 p-4 space-y-3">
            <div class="flex items-center justify-between">
              <span class="text-xs font-semibold uppercase tracking-wider text-slate-400">
                Subscription & Source
              </span>
              <span
                class="inline-flex items-center gap-1 rounded-full px-2 py-0.5 text-[10px] font-semibold {acct?.valid
                  ? 'bg-emerald-500/20 text-emerald-300'
                  : 'bg-amber-500/20 text-amber-300'}"
              >
                <ShieldCheck class="h-3 w-3" />
                {acct?.status_label ?? 'Connected'}
              </span>
            </div>

            <div class="grid grid-cols-2 gap-3 text-xs">
              <div class="rounded-lg bg-surface-900/70 p-2.5">
                <div class="flex items-center gap-1 text-[10px] text-slate-500">
                  <Clock class="h-3 w-3" /> Expires
                </div>
                <div class="mt-0.5 font-medium text-white">
                  {acct?.expires_at ?? 'N/A'}
                </div>
                {#if remaining}
                  <div class="mt-0.5 text-[10px] text-emerald-400">{remaining}</div>
                {/if}
              </div>

              <div class="rounded-lg bg-surface-900/70 p-2.5">
                <div class="flex items-center gap-1 text-[10px] text-slate-500">
                  <Users class="h-3 w-3" /> Connections
                </div>
                <div class="mt-0.5 font-medium text-white">
                  {#if acct?.max_connections}
                    {acct.active_connections ?? '0'} / {acct.max_connections}
                  {:else}
                    N/A
                  {/if}
                </div>
              </div>

              <div class="rounded-lg bg-surface-900/70 p-2.5">
                <div class="flex items-center gap-1 text-[10px] text-slate-500">
                  <Globe class="h-3 w-3" /> Timezone
                </div>
                <div class="mt-0.5 truncate font-medium text-white">
                  {acct?.timezone ?? 'Server Default'}
                </div>
              </div>

              <div class="rounded-lg bg-surface-900/70 p-2.5">
                <div class="text-[10px] text-slate-500">Plan / Type</div>
                <div class="mt-0.5 truncate font-medium text-white">
                  {acct?.tariff_plan ?? (portal.provider_type ?? 'stalker').toUpperCase()}
                </div>
              </div>
            </div>

            {#if acct?.channel_count !== null && acct?.channel_count !== undefined}
              <div class="flex items-center justify-between rounded-lg bg-surface-900/70 px-3 py-2 text-xs">
                <span class="text-slate-400">Playlist Stats</span>
                <span class="font-mono text-slate-200">
                  {acct.channel_count} channels · {acct.group_count ?? 0} groups
                  {#if acct.http_status}· HTTP {acct.http_status}{/if}
                </span>
              </div>
            {/if}
          </div>

          <!-- Diagnostics Section -->
          <div class="space-y-3">
            <div class="flex items-center justify-between">
              <span class="text-xs font-semibold uppercase tracking-wider text-slate-400">
                Connection Diagnostics
              </span>
              <button
                onclick={runTest}
                disabled={running}
                class="flex items-center gap-1.5 rounded-lg bg-accent-500 px-3 py-1.5 text-xs font-semibold text-white hover:bg-accent-400 disabled:opacity-50"
              >
                {#if running}
                  <Loader2 class="h-3.5 w-3.5 animate-spin" /> Testing...
                {:else}
                  Run Connection Test
                {/if}
              </button>
            </div>

            {#if errorMsg}
              <div class="rounded-xl border border-rose-500/40 bg-rose-500/10 p-3 text-xs text-rose-200">
                {errorMsg}
              </div>
            {/if}

            {#if report}
              <div class="space-y-2">
                {#each report.checks as check (check.name)}
                  <div
                    class="flex items-start gap-2.5 rounded-xl border p-3 {check.passed
                      ? 'border-emerald-500/30 bg-emerald-500/5'
                      : 'border-rose-500/40 bg-rose-500/10'}"
                  >
                    {#if check.passed}
                      <CheckCircle2 class="mt-0.5 h-4 w-4 shrink-0 text-emerald-400" />
                    {:else}
                      <XCircle class="mt-0.5 h-4 w-4 shrink-0 text-rose-400" />
                    {/if}
                    <div class="min-w-0 flex-1">
                      <div class="flex items-center justify-between gap-2">
                        <span class="text-xs font-semibold text-white">{check.name}</span>
                        {#if check.latency_ms !== null}
                          <span class="font-mono text-[10px] text-slate-400">
                            {check.latency_ms} ms
                          </span>
                        {/if}
                      </div>
                      <p class="mt-0.5 break-all text-[11px] text-slate-300">{check.detail}</p>
                    </div>
                  </div>
                {/each}
              </div>
            {:else if !running}
              <div class="rounded-xl border border-dashed border-surface-700 p-4 text-center text-xs text-slate-500">
                Click "Run Connection Test" to verify API latency, token/stream resolution, local 127.0.0.1 relay, and VLC/mpv availability.
              </div>
            {/if}
          </div>
        {/if}
      </div>
    </div>
  </div>
{/if}
