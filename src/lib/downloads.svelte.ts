import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import { api } from './api';
import type {
  DownloadEnqueueRequest,
  DownloadItem,
  DownloadMediaType,
  DownloadProgressEvent,
  SeasonEnqueueResult,
  SeasonEpisodeDescriptor,
} from './types';

class DownloadsStore {
  items = $state<DownloadItem[]>([]);
  speeds = $state<Record<string, number>>({});
  initialized = $state(false);
  private unlisten: UnlistenFn | null = null;
  private initPromise: Promise<void> | null = null;

  async init() {
    if (this.initialized) return;
    if (this.initPromise) return this.initPromise;

    this.initPromise = (async () => {
      try {
        this.items = await api.vodDownloadList();
      } catch {
        this.items = [];
      }

      if (!this.unlisten) {
        this.unlisten = await listen<DownloadProgressEvent>('vod-download-progress', (event) => {
          const p = event.payload;
          if (p.status === 'cancelled') {
            this.items = this.items.filter((i) => i.id !== p.id);
            return;
          }
          this.speeds = { ...this.speeds, [p.id]: p.speedBps };
          const idx = this.items.findIndex((i) => i.id === p.id);
          if (idx >= 0) {
            const next = [...this.items];
            next[idx] = {
              ...next[idx],
              bytesDownloaded: p.bytesDownloaded,
              totalBytes: p.totalBytes > 0 ? p.totalBytes : next[idx].totalBytes,
              status: p.status,
            };
            this.items = next;
            if (p.status === 'completed' || p.status === 'failed') {
              void this.refresh();
            }
          } else {
            void this.refresh();
          }
        });
      }

      this.initialized = true;
    })();

    return this.initPromise;
  }

  async refresh() {
    try {
      this.items = await api.vodDownloadList();
    } catch {}
  }

  findForMedia(sourceId: string, mediaType: DownloadMediaType, mediaId: string): DownloadItem | undefined {
    return this.items.find(
      (i) => i.sourceId === sourceId && i.mediaType === mediaType && i.mediaId === mediaId
    );
  }

  async enqueue(req: DownloadEnqueueRequest): Promise<DownloadItem> {
    await this.init();
    const created = await api.vodDownloadEnqueue(req);
    await this.refresh();
    return created;
  }

  async enqueueSeason(episodes: SeasonEpisodeDescriptor[]): Promise<SeasonEnqueueResult> {
    await this.init();
    const res = await api.vodDownloadEnqueueSeason(episodes);
    await this.refresh();
    return res;
  }

  private matchesSeason(
    item: DownloadItem,
    sourceId: string,
    seriesName: string,
    seasonNumber: number
  ): boolean {
    return (
      item.mediaType === 'episode' &&
      item.sourceId === sourceId &&
      (item.seriesName?.trim() || '') === seriesName.trim() &&
      (item.seasonNumber ?? 1) === seasonNumber
    );
  }

  async pauseSeason(sourceId: string, seriesName: string, seasonNumber: number) {
    this.items = this.items.map((item) =>
      this.matchesSeason(item, sourceId, seriesName, seasonNumber) &&
      (item.status === 'downloading' ||
        item.status === 'queued' ||
        item.status === 'waiting_for_playback')
        ? { ...item, status: 'paused' }
        : item
    );
    await api.vodDownloadPauseSeason(sourceId, seriesName, seasonNumber);
    await this.refresh();
  }

  async resumeSeason(sourceId: string, seriesName: string, seasonNumber: number) {
    this.items = this.items.map((item) =>
      this.matchesSeason(item, sourceId, seriesName, seasonNumber) &&
      (item.status === 'paused' || item.status === 'failed')
        ? { ...item, status: 'queued', errorMessage: null }
        : item
    );
    await api.vodDownloadResumeSeason(sourceId, seriesName, seasonNumber);
    await this.refresh();
  }

  async cancelSeason(sourceId: string, seriesName: string, seasonNumber: number) {
    this.items = this.items.filter(
      (item) =>
        !(
          this.matchesSeason(item, sourceId, seriesName, seasonNumber) &&
          item.status !== 'completed'
        )
    );
    await api.vodDownloadCancelSeason(sourceId, seriesName, seasonNumber);
    await this.refresh();
  }

  async pause(id: string) {
    await api.vodDownloadPause(id);
    await this.refresh();
  }

  async resume(id: string) {
    await api.vodDownloadResume(id);
    await this.refresh();
  }

  async cancel(id: string) {
    await api.vodDownloadCancel(id);
    await this.refresh();
  }

  async remove(id: string) {
    await api.vodDownloadDelete(id);
    await this.refresh();
  }
}

export const downloadsStore = new DownloadsStore();

export function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return '0 MB';
  const gb = bytes / (1024 * 1024 * 1024);
  if (gb >= 1) return `${gb.toFixed(2)} GB`;
  const mb = bytes / (1024 * 1024);
  return `${mb.toFixed(1)} MB`;
}

export function formatSpeed(bps: number): string {
  if (!Number.isFinite(bps) || bps <= 0) return '0.0 MB/s';
  return `${(bps / (1024 * 1024)).toFixed(1)} MB/s`;
}

export function downloadPct(item: DownloadItem): number {
  if (item.status === 'completed') return 100;
  if (!item.totalBytes || item.totalBytes <= 0) return 0;
  return Math.min(99, Math.max(0, Math.round((item.bytesDownloaded / item.totalBytes) * 100)));
}
