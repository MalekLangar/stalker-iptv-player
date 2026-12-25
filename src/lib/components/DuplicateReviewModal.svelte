<script lang="ts">
  import {
    X,
    Check,
    Ban,
    GitMerge,
    Unlink2,
    Pin,
    PinOff,
    RefreshCw,
    ArrowRight,
  } from 'lucide-svelte';
  import { api } from '../api';
  import type { LinkedGroupDto, MatchCandidateDto, UnmergeSummary } from '../types';
  import ConfirmDialog from './ConfirmDialog.svelte';

  interface Props {
    open: boolean;
    providerId: string;
    providerName: string;
    channelMergingEnabled?: boolean;
    onToggleChannelMerging?: (enabled: boolean) => Promise<void> | void;
    onUnmergeAll?: (summary: UnmergeSummary) => Promise<void> | void;
    onClose: () => void;
    onNotify: (msg: string, isError?: boolean) => void;
    onPendingCountChange?: (count: number) => void;
  }

  let {
    open,
    providerId,
    providerName,
    channelMergingEnabled = true,
    onToggleChannelMerging,
    onUnmergeAll,
    onClose,
    onNotify,
    onPendingCountChange,
  }: Props = $props();

  let activeTab: 'pending' | 'linked' = $state('pending');
  let candidates: MatchCandidateDto[] = $state([]);
  let linkedGroups: LinkedGroupDto[] = $state([]);
  let loading = $state(false);
  let scanning = $state(false);
  let busyId: string | null = $state(null);
  let manualSourceId = $state('');
  let manualTargetId = $state('');
  let errorMsg: string | null = $state(null);
  let confirmUnmergeAllOpen = $state(false);
  let unmergingAll = $state(false);
  let togglingMerge = $state(false);

  $effect(() => {
    if (open) {
      void refreshAll();
    }
  });

  function formatReason(reason: string | null): string {
    if (!reason) return 'Candidate';
    return reason.replace(/_/g, ' ');
  }

  function healthDotClass(status: string, failures: number): string {
    if (failures >= 3 || status === 'dead') return 'bg-rose-400';
    if (failures >= 1 || status === 'degraded') return 'bg-amber-400';
    if (status === 'alive') return 'bg-emerald-400';
    return 'bg-slate-500';
  }

  async function refreshAll() {
    loading = true;
    errorMsg = null;
    try {
      const [pending, groups] = await Promise.all([
        api.listMatchCandidates({ statusFilter: 'pending', limit: 200 }),
        api.listLinkedGroups(150),
      ]);
      // Single-provider UI safety: only show candidates & groups belonging to active provider
      const filteredPending = pending.filter(
        (c) => c.source_provider_id === providerId
      );
      const filteredGroups = groups
        .map((g) => ({
          ...g,
          sources: g.sources.filter((s) => s.provider_id === providerId),
        }))
        .filter((g) => g.sources.length >= 2);
      candidates = filteredPending;
      linkedGroups = filteredGroups;
      onPendingCountChange?.(filteredPending.length);
    } catch (err) {
      errorMsg = String(err);
    } finally {
      loading = false;
    }
  }

  async function handleToggleMerging(next: boolean) {
    if (!onToggleChannelMerging) return;
    togglingMerge = true;
    errorMsg = null;
    try {
      await onToggleChannelMerging(next);
    } catch (err) {
      errorMsg = String(err);
    } finally {
      togglingMerge = false;
    }
  }

  async function handleConfirmUnmergeAll() {
    unmergingAll = true;
    errorMsg = null;
    try {
      const summary = await api.unmergeAllChannels(providerId);
      confirmUnmergeAllOpen = false;
      manualSourceId = '';
      manualTargetId = '';
      candidates = [];
      linkedGroups = [];
      onPendingCountChange?.(0);
      onNotify(
        summary.affected_groups > 0
          ? `Split ${summary.affected_groups} merged group${summary.affected_groups === 1 ? '' : 's'} into ${summary.affected_feeds} individual channel${summary.affected_feeds === 1 ? '' : 's'}`
          : 'No merged channel groups found. Channel merging turned off.'
      );
      await onUnmergeAll?.(summary);
      onClose();
    } catch (err) {
      errorMsg = String(err);
    } finally {
      unmergingAll = false;
    }
  }

  async function handleRunMatcher() {
    scanning = true;
    errorMsg = null;
    try {
      const summary = await api.runChannelMatcher(false);
      onNotify(
        `Matched ${summary.auto_exact} exact, ${summary.auto_fuzzy} fuzzy · ${summary.candidates_added} new candidate(s)`
      );
      await refreshAll();
    } catch (err) {
      errorMsg = String(err);
    } finally {
      scanning = false;
    }
  }

  async function handleResolve(c: MatchCandidateDto, action: 'accept' | 'reject') {
    busyId = c.id;
    errorMsg = null;
    try {
      await api.resolveMatchCandidate(c.id, action);
      onNotify(
        action === 'accept'
          ? `Merged "${c.source_raw_name}" into "${c.target_display_name}"`
          : `Rejected duplicate suggestion`
      );
      await refreshAll();
    } catch (err) {
      errorMsg = String(err);
    } finally {
      busyId = null;
    }
  }

  async function handleManualMerge() {
    const src = manualSourceId.trim();
    const tgt = manualTargetId.trim();
    if (!src || !tgt) {
      errorMsg = 'Enter both a source provider_channel_id and target canonical_channel_id.';
      return;
    }
    busyId = 'manual-merge';
    errorMsg = null;
    try {
      await api.mergeChannels(src, tgt);
      manualSourceId = '';
      manualTargetId = '';
      onNotify('Channels merged successfully');
      await refreshAll();
    } catch (err) {
      errorMsg = String(err);
    } finally {
      busyId = null;
    }
  }

  async function handleUnmerge(providerChannelId: string, rawName: string) {
    busyId = providerChannelId;
    errorMsg = null;
    try {
      await api.unmergeChannel(providerChannelId);
      onNotify(`Unmerged "${rawName}" into its own channel`);
      await refreshAll();
    } catch (err) {
      errorMsg = String(err);
    } finally {
      busyId = null;
    }
  }

  async function handleTogglePin(group: LinkedGroupDto, providerChannelId: string) {
    busyId = `pin-${providerChannelId}`;
    errorMsg = null;
    const isCurrentlyPinned = group.pinned_source_id === providerChannelId;
    try {
      await api.pinSource(
        group.canonical_channel_id,
        isCurrentlyPinned ? null : providerChannelId
      );
      onNotify(isCurrentlyPinned ? 'Source unpinned' : 'Source pinned for failover priority');
      await refreshAll();
    } catch (err) {
      errorMsg = String(err);
    } finally {
      busyId = null;
    }
  }
</script>

{#if open}
  <div class="fixed inset-0 z-50 flex items-center justify-center bg-black/75 p-4 backdrop-blur-sm">
    <div
      class="flex max-h-[88vh] w-full max-w-3xl flex-col overflow-hidden rounded-2xl border border-surface-700 bg-surface-900 shadow-2xl"
    >
      <!-- Header -->
      <div class="flex items-center justify-between border-b border-surface-700 px-5 py-4">
        <div class="flex items-center gap-2.5">
          <GitMerge class="h-4 w-4 text-accent-400" />
          <div>
            <div class="flex flex-wrap items-center gap-2">
              <h2 class="text-sm font-bold text-white">Review Possible Duplicates</h2>
              <span
                class="rounded-md border border-accent-500/30 bg-accent-500/10 px-2 py-0.5 text-[10px] font-semibold text-accent-300"
              >
                Merging within: {providerName} only
              </span>
            </div>
            <p class="text-[11px] text-slate-400">
              Accept, reject, merge, unmerge, or pin preferred failover sources.
            </p>
          </div>
        </div>

        <div class="flex items-center gap-2">
          <button
            type="button"
            onclick={handleRunMatcher}
            disabled={scanning || !channelMergingEnabled}
            title={channelMergingEnabled
              ? 'Scan for duplicate channels within the active provider'
              : 'Enable Channel Merging first to run the matcher'}
            class="flex items-center gap-1.5 rounded-xl border border-accent-500/40 bg-accent-500/15 px-3 py-1.5 text-xs font-semibold text-accent-200 hover:bg-accent-500/25 disabled:opacity-50"
          >
            <RefreshCw class="h-3.5 w-3.5 {scanning ? 'animate-spin' : ''}" />
            {scanning ? 'Scanning...' : 'Run Matcher'}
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

      <!-- Tabs -->
      <div class="flex flex-wrap items-center justify-between gap-2 border-b border-surface-800 bg-surface-950/60 px-5 py-2">
        <div class="flex items-center gap-2">
          <button
            type="button"
            onclick={() => (activeTab = 'pending')}
            class="rounded-lg px-3 py-1.5 text-xs font-semibold transition-colors {activeTab ===
            'pending'
              ? 'bg-accent-500/20 text-accent-200'
              : 'text-slate-400 hover:bg-surface-800 hover:text-white'}"
          >
            Pending Matches ({candidates.length})
          </button>
          <button
            type="button"
            onclick={() => (activeTab = 'linked')}
            class="rounded-lg px-3 py-1.5 text-xs font-semibold transition-colors {activeTab ===
            'linked'
              ? 'bg-accent-500/20 text-accent-200'
              : 'text-slate-400 hover:bg-surface-800 hover:text-white'}"
          >
            Linked Groups ({linkedGroups.length})
          </button>
        </div>

        {#if onToggleChannelMerging}
          <label
            class="flex cursor-pointer items-center gap-2 rounded-lg border border-surface-700 bg-surface-900 px-2.5 py-1 text-[11px] text-slate-300 select-none"
            title="Turning off pauses merging without deleting saved groups"
          >
            <input
              type="checkbox"
              checked={channelMergingEnabled}
              disabled={togglingMerge}
              onchange={(e) => handleToggleMerging((e.currentTarget as HTMLInputElement).checked)}
              class="h-3.5 w-3.5 accent-accent-500"
            />
            <span>Channel Merging</span>
          </label>
        {/if}
      </div>

      <!-- Body -->
      <div class="flex-1 overflow-y-auto p-4 space-y-3">
        {#if errorMsg}
          <div
            class="rounded-xl border border-rose-500/40 bg-rose-500/10 px-3 py-2 text-xs text-rose-200"
          >
            {errorMsg}
          </div>
        {/if}

        {#if loading}
          <div class="py-12 text-center text-xs text-slate-400">Loading duplicate review data...</div>
        {:else if activeTab === 'pending'}
          {#if candidates.length === 0}
            <div class="rounded-xl border border-surface-800 bg-surface-850/50 py-12 text-center">
              <p class="text-xs font-semibold text-slate-300">No pending duplicate suggestions</p>
              <p class="mt-1 text-[11px] text-slate-500">
                Click "Run Matcher" to scan newly synced channels across providers.
              </p>
            </div>
          {:else}
            {#each candidates as c (c.id)}
              <div
                class="rounded-xl border border-surface-800 bg-surface-850 p-3.5 space-y-2.5"
              >
                <div class="flex flex-wrap items-center justify-between gap-2">
                  <div class="flex items-center gap-2">
                    <span
                      class="rounded-md bg-amber-500/15 px-2 py-0.5 font-mono text-[10px] font-semibold text-amber-300"
                    >
                      {(c.score * 100).toFixed(1)}%
                    </span>
                    <span
                      class="rounded-md bg-surface-800 px-2 py-0.5 text-[10px] uppercase tracking-wide text-slate-300"
                    >
                      {formatReason(c.reason)}
                    </span>
                  </div>

                  <div class="flex items-center gap-1.5">
                    <button
                      type="button"
                      disabled={busyId === c.id}
                      onclick={() => handleResolve(c, 'accept')}
                      class="flex items-center gap-1 rounded-lg bg-emerald-500/20 px-2.5 py-1 text-[11px] font-semibold text-emerald-300 hover:bg-emerald-500 hover:text-white disabled:opacity-50"
                    >
                      <Check class="h-3.5 w-3.5" /> Accept & Merge
                    </button>
                    <button
                      type="button"
                      disabled={busyId === c.id}
                      onclick={() => handleResolve(c, 'reject')}
                      class="flex items-center gap-1 rounded-lg bg-rose-500/15 px-2.5 py-1 text-[11px] font-semibold text-rose-300 hover:bg-rose-500 hover:text-white disabled:opacity-50"
                    >
                      <Ban class="h-3.5 w-3.5" /> Reject
                    </button>
                  </div>
                </div>

                <div class="grid grid-cols-[1fr_auto_1fr] items-center gap-2 text-xs">
                  <div class="min-w-0 rounded-lg border border-surface-700/70 bg-surface-900 p-2.5">
                    <div class="truncate font-semibold text-white">{c.source_raw_name}</div>
                    <div class="mt-0.5 truncate text-[10px] text-slate-400">
                      {c.source_provider_name} · {c.source_group_name || 'Ungrouped'}
                    </div>
                  </div>
                  <ArrowRight class="h-4 w-4 text-slate-500" />
                  <div class="min-w-0 rounded-lg border border-surface-700/70 bg-surface-900 p-2.5">
                    <div class="truncate font-semibold text-white">{c.target_display_name}</div>
                    <div class="mt-0.5 truncate text-[10px] text-slate-400">
                      {c.target_linked_count} linked · {c.target_group_name || 'Ungrouped'}
                    </div>
                  </div>
                </div>
              </div>
            {/each}
          {/if}
        {:else}
          <!-- Manual Merge Form -->
          <div class="rounded-xl border border-surface-800 bg-surface-850/70 p-3 space-y-2">
            <div class="text-[11px] font-semibold uppercase tracking-wider text-slate-400">
              Manual Merge
            </div>
            <div class="grid grid-cols-1 gap-2 sm:grid-cols-[1fr_1fr_auto]">
              <input
                type="text"
                bind:value={manualSourceId}
                placeholder="Source provider_channel_id"
                class="rounded-lg border border-surface-700 bg-surface-900 px-2.5 py-1.5 text-xs text-white placeholder-slate-500 focus:border-accent-500 focus:outline-none"
              />
              <input
                type="text"
                bind:value={manualTargetId}
                placeholder="Target canonical_channel_id"
                class="rounded-lg border border-surface-700 bg-surface-900 px-2.5 py-1.5 text-xs text-white placeholder-slate-500 focus:border-accent-500 focus:outline-none"
              />
              <button
                type="button"
                disabled={busyId === 'manual-merge'}
                onclick={handleManualMerge}
                class="flex items-center justify-center gap-1 rounded-lg bg-accent-500 px-3 py-1.5 text-xs font-semibold text-white hover:bg-accent-400 disabled:opacity-50"
              >
                <GitMerge class="h-3.5 w-3.5" /> Merge
              </button>
            </div>
          </div>

          {#if linkedGroups.length === 0}
            <div class="rounded-xl border border-surface-800 bg-surface-850/50 py-10 text-center">
              <p class="text-xs font-semibold text-slate-300">No multi-source groups yet</p>
              <p class="mt-1 text-[11px] text-slate-500">
                Accept matches or run the matcher to link duplicate channels for failover.
              </p>
            </div>
          {:else}
            {#each linkedGroups as group (group.canonical_channel_id)}
              <div class="rounded-xl border border-surface-800 bg-surface-850 p-3.5 space-y-2">
                <div class="flex items-center justify-between gap-2">
                  <div class="min-w-0">
                    <div class="truncate text-xs font-bold text-white">{group.display_name}</div>
                    <div class="font-mono text-[10px] text-slate-500 truncate">
                      {group.canonical_channel_id}
                    </div>
                  </div>
                  <span
                    class="shrink-0 rounded-md bg-emerald-500/15 px-2 py-0.5 font-mono text-[10px] font-semibold text-emerald-300"
                  >
                    {group.sources.length} sources
                  </span>
                </div>

                <div class="space-y-1.5">
                  {#each group.sources as src (src.provider_channel_id)}
                    <div
                      class="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-surface-700/70 bg-surface-900 px-3 py-2 text-xs"
                    >
                      <div class="flex min-w-0 items-center gap-2">
                        <span
                          class="h-2 w-2 shrink-0 rounded-full {healthDotClass(
                            src.status,
                            src.consecutive_failures
                          )}"
                          title={`Status: ${src.status} (${src.consecutive_failures} failures)`}
                        ></span>
                        <div class="min-w-0">
                          <div class="flex items-center gap-1.5">
                            <span class="truncate font-semibold text-slate-100">{src.raw_name}</span>
                            {#if src.is_backup_tag}
                              <span
                                class="rounded bg-slate-700 px-1.5 py-0.5 text-[9px] uppercase text-slate-300"
                              >
                                Backup
                              </span>
                            {/if}
                            {#if src.is_pinned}
                              <span
                                class="rounded bg-accent-500/20 px-1.5 py-0.5 text-[9px] font-semibold uppercase text-accent-300"
                              >
                                Pinned
                              </span>
                            {/if}
                          </div>
                          <div class="text-[10px] text-slate-400">
                            {src.provider_name}
                            {#if src.height}
                              · {src.height}p{src.fps && src.fps >= 45 ? Math.round(src.fps) : ''}
                            {:else}
                              · Unprobed
                            {/if}
                          </div>
                        </div>
                      </div>

                      <div class="flex shrink-0 items-center gap-1.5">
                        <button
                          type="button"
                          disabled={busyId === `pin-${src.provider_channel_id}`}
                          onclick={() => handleTogglePin(group, src.provider_channel_id)}
                          title={src.is_pinned ? 'Unpin source' : 'Pin as preferred source'}
                          class="flex items-center gap-1 rounded-lg border px-2 py-1 text-[10px] font-semibold {src.is_pinned
                            ? 'border-accent-500/50 bg-accent-500/20 text-accent-200 hover:bg-accent-500/30'
                            : 'border-surface-700 bg-surface-850 text-slate-300 hover:border-accent-500/40 hover:text-white'}"
                        >
                          {#if src.is_pinned}
                            <PinOff class="h-3 w-3" /> Unpin
                          {:else}
                            <Pin class="h-3 w-3" /> Pin
                          {/if}
                        </button>
                        <button
                          type="button"
                          disabled={busyId === src.provider_channel_id}
                          onclick={() => handleUnmerge(src.provider_channel_id, src.raw_name)}
                          title="Detach into its own channel"
                          class="flex items-center gap-1 rounded-lg border border-surface-700 bg-surface-850 px-2 py-1 text-[10px] font-semibold text-rose-300 hover:border-rose-500/50 hover:bg-rose-500/15"
                        >
                          <Unlink2 class="h-3 w-3" /> Unmerge
                        </button>
                      </div>
                    </div>
                  {/each}
                </div>
              </div>
            {/each}
          {/if}
        {/if}
      </div>

      <!-- Footer -->
      <div class="flex items-center justify-between gap-2 border-t border-surface-700 px-5 py-3">
        <button
          type="button"
          disabled={loading || unmergingAll}
          onclick={() => (confirmUnmergeAllOpen = true)}
          class="flex items-center gap-1.5 rounded-xl border border-rose-500/40 bg-rose-500/10 px-3 py-1.5 text-xs font-semibold text-rose-200 hover:bg-rose-500/20 disabled:opacity-50"
        >
          <Unlink2 class="h-3.5 w-3.5" />
          Unmerge All Channels
        </button>
        <button
          type="button"
          onclick={onClose}
          class="rounded-xl border border-surface-700 px-4 py-1.5 text-xs font-medium text-slate-300 hover:bg-surface-800"
        >
          Close
        </button>
      </div>
    </div>
  </div>

  <ConfirmDialog
    open={confirmUnmergeAllOpen}
    title="Unmerge All Channels?"
    message={`This will split all merged channel groups for "${providerName}" back into individual channels.`}
    details={[
      'Health and resolution stats (probe telemetry) will be kept intact.',
      'Channel Merging will be turned off so sync will not re-merge them.',
    ]}
    confirmLabel="Unmerge All Channels"
    busy={unmergingAll}
    onCancel={() => (confirmUnmergeAllOpen = false)}
    onConfirm={handleConfirmUnmergeAll}
  />
{/if}
