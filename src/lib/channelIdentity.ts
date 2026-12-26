import type { ChannelItem } from './types';

export interface ActivePlaybackIdentity {
  canonicalId?: string | null;
  providerChannelId?: string | null;
  providerId?: string | null;
  remoteId?: string | null;
}

/** Returns the exact `provider_channel_id` (`provider::remote`) for a channel row. */
export function providerChannelIdFor(ch: ChannelItem | null | undefined, portalId: string): string {
  if (!ch) return '';
  const feedPcId = ch.feeds?.[0]?.provider_channel_id;
  if (feedPcId) return feedPcId;
  return `${portalId}::${ch.id}`;
}

/** Returns the canonical group ID for a channel row. */
export function canonicalIdFor(ch: ChannelItem | null | undefined, portalId: string): string {
  if (!ch) return '';
  return ch.canonical_id ?? `${portalId}::${ch.id}`;
}

/**
 * Single mode-aware identity helper:
 * - When `channelMergingEnabled` is OFF: strictly `provider_channel_id`
 * - When `channelMergingEnabled` is ON: `canonical_id`
 */
export function channelIdentityKey(
  ch: ChannelItem | null | undefined,
  portalId: string,
  channelMergingEnabled: boolean
): string {
  if (!ch) return '';
  return channelMergingEnabled
    ? canonicalIdFor(ch, portalId)
    : providerChannelIdFor(ch, portalId);
}

/** Returns whether `row` matches the currently selected row under the active merging mode. */
export function isChannelRowSelected(
  row: ChannelItem | null | undefined,
  selected: ChannelItem | null | undefined,
  portalId: string,
  channelMergingEnabled: boolean
): boolean {
  if (!row || !selected) return false;
  const rowKey = channelIdentityKey(row, portalId, channelMergingEnabled);
  const selKey = channelIdentityKey(selected, portalId, channelMergingEnabled);
  return Boolean(rowKey) && rowKey === selKey;
}

/** Returns whether `row` matches the currently playing channel under the active merging mode. */
export function isChannelRowActive(
  row: ChannelItem | null | undefined,
  active: ActivePlaybackIdentity,
  portalId: string,
  channelMergingEnabled: boolean
): boolean {
  if (!row) return false;
  if (channelMergingEnabled) {
    if (!active.canonicalId) return false;
    return canonicalIdFor(row, portalId) === active.canonicalId;
  }
  const activePcId =
    active.providerChannelId ||
    (active.remoteId ? `${active.providerId || portalId}::${active.remoteId}` : '');
  if (!activePcId) return false;
  return providerChannelIdFor(row, portalId) === activePcId;
}

export interface DedupeResult {
  items: ChannelItem[];
  duplicateKeysInBatch: string[];
  skippedExistingCount: number;
}

/**
 * Defensively deduplicates channel rows by the mode-aware identity key.
 * Tracks duplicate keys encountered within the same batch separately from keys
 * already present in `existingKeys` (e.g. from earlier Stalker pages).
 */
export function dedupeChannelRows(
  rows: ChannelItem[],
  portalId: string,
  channelMergingEnabled: boolean,
  existingKeys?: Set<string>
): DedupeResult {
  const seenInBatch = new Set<string>();
  const duplicateKeysInBatch: string[] = [];
  const items: ChannelItem[] = [];
  let skippedExistingCount = 0;

  for (const row of rows) {
    const key = channelIdentityKey(row, portalId, channelMergingEnabled);
    if (!key) {
      items.push(row);
      continue;
    }
    if (seenInBatch.has(key)) {
      duplicateKeysInBatch.push(key);
      continue;
    }
    seenInBatch.add(key);
    if (existingKeys?.has(key)) {
      skippedExistingCount += 1;
      continue;
    }
    items.push(row);
  }

  return { items, duplicateKeysInBatch, skippedExistingCount };
}
