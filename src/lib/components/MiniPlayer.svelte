<script lang="ts">
  import { onDestroy, onMount, tick } from 'svelte';
  import { listen, type UnlistenFn } from '@tauri-apps/api/event';
  import { getCurrentWindow } from '@tauri-apps/api/window';
  import { open as openFileDialog } from '@tauri-apps/plugin-dialog';
  import {
    AlertTriangle,
    Captions,
    ExternalLink,
    Loader2,
    Maximize2,
    Minimize2,
    Pause,
    Pin,
    Play,
    RotateCcw,
    RotateCw,
    SlidersHorizontal,
    Volume2,
    VolumeX,
    X,
  } from 'lucide-svelte';
  import { api } from '../api';
  import type {
    AudioNormPreset,
    ChannelFeedDto,
    MpvBounds,
    MpvPlaybackState,
  } from '../types';

  interface Props {
    streamUrl: string | null;
    title: string;
    isLive?: boolean;
    canonicalId?: string | null;
    backupUrls?: string[];
    startSecs?: number;
    feeds?: ChannelFeedDto[];
    activeFeedId?: string | null;
    switchingFeed?: boolean;
    onSelectFeed?: (feed: ChannelFeedDto) => Promise<void> | void;
    onPinFeed?: (feed: ChannelFeedDto) => Promise<void> | void;
    onRefreshStreamUrl?: () => Promise<{ url: string; backupUrls?: string[] } | null>;
    onAttemptFailover?: (
      errorMsg: string
    ) => Promise<{
      url: string;
      backupUrls?: string[];
      title?: string;
      providerId?: string;
      remoteId?: string;
      stopFirst?: boolean;
      delayMs?: number;
    } | null>;
    onOpenInVlc: () => void;
    onClose: () => void;
    onProgress?: (positionSecs: number, durationSecs: number) => void;
  }

  let {
    streamUrl,
    title,
    isLive = false,
    canonicalId = null,
    backupUrls = [],
    startSecs,
    feeds = [],
    activeFeedId = null,
    switchingFeed = false,
    onSelectFeed,
    onPinFeed,
    onRefreshStreamUrl,
    onAttemptFailover,
    onOpenInVlc,
    onClose,
    onProgress,
  }: Props = $props();

  const STALL_THRESHOLD_MS = 8000;
  const RETRY_DELAYS_MS = [1500, 3000, 5000, 8000, 12000];
  const MAX_RETRIES = RETRY_DELAYS_MS.length;
  const WATCHDOG_TICK_MS = 1000;
  const RECONNECT_GRACE_MS = 1500;

  let backendMode: 'loading' | 'mpv' | 'web' = $state('loading');
  let mpvState = $state<MpvPlaybackState | null>(null);
  let isFullscreen = $state(false);
  let seekDragging = $state(false);
  let seekPreviewSecs = $state(0);
  let volumeLevel = $state(100);
  let lastNonZeroVolume = $state(100);
  let audioPopoverOpen = $state(false);
  let globalAudioNormPreset: AudioNormPreset = $state('off');
  let globalNormalizeDownmix = $state(false);
  let channelVolumeOffset = $state(0);
  let channelNormOverride: AudioNormPreset | null = $state(null);
  let audioPrefsSaving = $state(false);
  let playerError: string | null = $state(null);
  let mpvFallbackNotice: string | null = $state(null);
  let reconnecting = $state(false);
  let reconnectMessage = $state('Reconnecting stream...');

  let viewportEl: HTMLDivElement | undefined = $state();
  let videoEl: HTMLVideoElement | undefined = $state();

  let lastProgressSent = 0;
  let latestKnownPos = 0;
  let latestKnownDur = 0;
  let activeStreamUrl: string | null = null;
  let lastStartedPropUrl: string | null = null;
  let activeVideoEl: HTMLVideoElement | null = null;
  let attachSeq = 0;
  let boundsRaf = 0;
  let unlistenMpv: UnlistenFn | null = null;
  let resizeObserver: ResizeObserver | null = null;
  let intersectionObserver: IntersectionObserver | null = null;
  let modalObserver: MutationObserver | null = null;
  let lastSentVisible: boolean | null = null;
  let lastSentBoundsKey = '';

  let watchdogInterval: ReturnType<typeof setInterval> | null = null;
  let reconnectTimer: ReturnType<typeof setTimeout> | null = null;
  let lastObservedPos = 0;
  let lastProgressAt = Date.now();
  let reconnectGraceUntil = 0;
  let hasStartedPlayback = false;
  let userPaused = false;
  let retryCount = 0;
  let candidateUrls: string[] = [];
  let candidateIndex = 0;

  let hlsInstance: { destroy: () => void } | null = null;
  let mpegtsInstance: {
    pause: () => void;
    unload: () => void;
    detachMediaElement: () => void;
    destroy: () => void;
  } | null = null;

  function formatTime(totalSecs: number): string {
    if (!Number.isFinite(totalSecs) || totalSecs < 0) return '00:00';
    const secs = Math.floor(totalSecs);
    const hrs = Math.floor(secs / 3600);
    const mins = Math.floor((secs % 3600) / 60);
    const rem = secs % 60;
    const pad = (n: number) => String(n).padStart(2, '0');
    return hrs > 0 ? `${hrs}:${pad(mins)}:${pad(rem)}` : `${pad(mins)}:${pad(rem)}`;
  }

  function hasOpenModalOverlay(): boolean {
    if (!viewportEl) return false;
    const overlays = document.querySelectorAll<HTMLElement>('.fixed.inset-0');
    for (const el of overlays) {
      if (el.dataset.mpvPlayerRoot === 'true') continue;
      if (el.contains(viewportEl)) continue;
      const style = window.getComputedStyle(el);
      if (style.display !== 'none' && style.visibility !== 'hidden') {
        return true;
      }
    }
    return false;
  }

  function getViewportBounds(): { bounds: MpvBounds; visible: boolean } | null {
    if (!viewportEl) return null;
    const rect = viewportEl.getBoundingClientRect();

    // Compute visible intersection against the window viewport and clipping/scroll ancestors
    let visLeft = Math.max(0, rect.left);
    let visTop = Math.max(0, rect.top);
    let visRight = Math.min(window.innerWidth, rect.right);
    let visBottom = Math.min(window.innerHeight, rect.bottom);

    let parent = viewportEl.parentElement;
    while (parent && parent !== document.documentElement) {
      const style = window.getComputedStyle(parent);
      const ov = `${style.overflow} ${style.overflowX} ${style.overflowY}`;
      if (/(auto|scroll|hidden|clip)/.test(ov)) {
        const pRect = parent.getBoundingClientRect();
        visLeft = Math.max(visLeft, pRect.left);
        visTop = Math.max(visTop, pRect.top);
        visRight = Math.min(visRight, pRect.right);
        visBottom = Math.min(visBottom, pRect.bottom);
      }
      parent = parent.parentElement;
    }

    const visibleWidth = visRight - visLeft;
    const visibleHeight = visBottom - visTop;
    const inViewport =
      rect.width >= 8 &&
      rect.height >= 8 &&
      visibleWidth >= 8 &&
      visibleHeight >= 8 &&
      !hasOpenModalOverlay();

    const dpr = window.devicePixelRatio || 1;
    return {
      visible: inViewport,
      bounds: {
        x: Math.round(rect.left * dpr),
        y: Math.round(rect.top * dpr),
        width: Math.max(1, Math.round(rect.width * dpr)),
        height: Math.max(1, Math.round(rect.height * dpr)),
      },
    };
  }

  function syncBoundsNow() {
    if (backendMode !== 'mpv') return;
    const info = getViewportBounds();
    if (!info || !info.visible) {
      if (lastSentVisible !== false) {
        lastSentVisible = false;
        void api.mpvSetVisible(false).catch(() => {});
      }
      return;
    }

    const boundsKey = `${info.bounds.x},${info.bounds.y},${info.bounds.width},${info.bounds.height}`;
    const needsShow = lastSentVisible !== true;
    const boundsChanged = boundsKey !== lastSentBoundsKey;

    if (boundsChanged || needsShow) {
      lastSentBoundsKey = boundsKey;
      void api.mpvSetBounds(info.bounds).catch(() => {});
    }
    if (needsShow) {
      lastSentVisible = true;
      void api.mpvSetVisible(true).catch(() => {});
    }
  }

  function scheduleBoundsSync(immediate = false) {
    if (backendMode !== 'mpv') return;
    if (immediate) {
      if (boundsRaf) {
        cancelAnimationFrame(boundsRaf);
        boundsRaf = 0;
      }
      syncBoundsNow();
      return;
    }
    if (boundsRaf) cancelAnimationFrame(boundsRaf);
    boundsRaf = requestAnimationFrame(() => {
      boundsRaf = 0;
      syncBoundsNow();
    });
  }

  function cleanupWebEngines() {
    if (hlsInstance) {
      try {
        hlsInstance.destroy();
      } catch {}
      hlsInstance = null;
    }
    if (mpegtsInstance) {
      try {
        mpegtsInstance.pause();
        mpegtsInstance.unload();
        mpegtsInstance.detachMediaElement();
        mpegtsInstance.destroy();
      } catch {}
      mpegtsInstance = null;
    }
    const targetVideo = activeVideoEl ?? videoEl;
    activeVideoEl = null;
    if (targetVideo) {
      try {
        targetVideo.pause();
        targetVideo.src = '';
        targetVideo.removeAttribute('src');
        targetVideo.load();
      } catch {}
    }
  }

  function clearWatchdog() {
    if (watchdogInterval) {
      clearInterval(watchdogInterval);
      watchdogInterval = null;
    }
    if (reconnectTimer) {
      clearTimeout(reconnectTimer);
      reconnectTimer = null;
    }
    reconnecting = false;
    reconnectMessage = 'Reconnecting stream...';
    retryCount = 0;
    candidateIndex = 0;
    lastObservedPos = 0;
    lastProgressAt = Date.now();
    reconnectGraceUntil = 0;
    hasStartedPlayback = false;
    userPaused = false;
  }

  function formatFeedResolution(feed: ChannelFeedDto): string {
    if (feed.consecutive_failures >= 3 || feed.status.toLowerCase() === 'dead') {
      return 'Dead';
    }
    if (feed.is_fake_4k) {
      return 'Fake 4K';
    }
    if (feed.status.toLowerCase() === 'alive' && feed.probed_height && feed.probed_height > 0) {
      const h = feed.probed_height;
      const base =
        h >= 2100 ? '2160P' : h >= 1060 ? '1080P' : h >= 700 ? '720P' : h >= 540 ? '576P' : `${h}P`;
      const fps = feed.fps && feed.fps >= 45 ? Math.round(feed.fps) : null;
      return fps ? `${base}${fps}` : base;
    }
    if (feed.consecutive_failures >= 1 || feed.status.toLowerCase() === 'degraded') {
      return 'Degraded';
    }
    return 'Unknown';
  }

  function formatFeedOptionLabel(feed: ChannelFeedDto, idx: number, total: number, multiProvider: boolean): string {
    const num = feed.display_number || feed.remote_id;
    const providerPart = multiProvider ? ` · ${feed.provider_name}` : '';
    const resPart = formatFeedResolution(feed);
    const catchupPart = feed.has_catchup ? ' · Catch-up' : '';
    const pinPart = feed.is_pinned ? ' · Pinned' : '';
    return `Feed ${idx + 1}/${total}: #${num}${providerPart} (${resPart})${catchupPart}${pinPart}`;
  }

  function handleFeedSelectChange(e: Event) {
    const targetId = (e.currentTarget as HTMLSelectElement).value;
    const chosen = feeds.find((f) => f.provider_channel_id === targetId);
    if (chosen && onSelectFeed) {
      void onSelectFeed(chosen);
    }
  }

  export async function switchFeedInPlace(
    url: string,
    opts?: {
      backupUrls?: string[];
      providerId?: string | null;
      remoteId?: string | null;
      stopFirst?: boolean;
      delayMs?: number;
    }
  ) {
    const mySeq = ++attachSeq;
    if (reconnectTimer) {
      clearTimeout(reconnectTimer);
      reconnectTimer = null;
    }
    activeStreamUrl = url;
    const extras = (opts?.backupUrls ?? []).filter((u) => Boolean(u) && u !== url);
    candidateUrls = [url, ...extras];
    candidateIndex = 0;
    userPaused = false;
    reconnecting = false;
    playerError = null;
    retryCount = 0;
    lastObservedPos = 0;
    lastProgressAt = Date.now();
    // Treat manual feed selection as active with a buffer grace window before watchdog intervenes.
    reconnectGraceUntil = Date.now() + 4000;
    hasStartedPlayback = false;

    if (backendMode === 'mpv') {
      // Clear stale track lists immediately; FILE_LOADED repopulates them for the new feed.
      if (mpvState) {
        mpvState = {
          ...mpvState,
          audio_tracks: [],
          subtitle_tracks: [],
          audio_track_id: null,
          subtitle_track_id: null,
          eof_reached: false,
          paused: false,
          buffering: true,
        };
      }
      try {
        const state = await api.mpvSwitchFeed({
          url,
          providerId: opts?.providerId ?? null,
          remoteId: opts?.remoteId ?? null,
          stopFirst: opts?.stopFirst ?? false,
          delayMs: opts?.delayMs ?? 0,
          canonicalId: canonicalId ?? null,
        });
        if (mySeq !== attachSeq) return;
        mpvState = state;
        lastProgressAt = Date.now();
        reconnectGraceUntil = Date.now() + 4000;
        scheduleBoundsSync(true);
        startWatchdog();
      } catch (err) {
        if (mySeq !== attachSeq) return;
        playerError = String(err);
      }
      return;
    }

    cleanupWebEngines();
    await attachWebPlayer(url, mySeq);
    if (mySeq === attachSeq) {
      lastProgressAt = Date.now();
      reconnectGraceUntil = Date.now() + 4000;
      startWatchdog();
    }
  }

  function startWatchdog() {
    if (watchdogInterval) {
      clearInterval(watchdogInterval);
      watchdogInterval = null;
    }
    if (!isLive || !streamUrl) return;
    lastProgressAt = Date.now();
    reconnectGraceUntil = Date.now() + RECONNECT_GRACE_MS;
    watchdogInterval = setInterval(checkStreamHealth, WATCHDOG_TICK_MS);
  }

  function checkStreamHealth() {
    if (!isLive || !streamUrl || userPaused || reconnecting || backendMode === 'loading') {
      if (userPaused) lastProgressAt = Date.now();
      return;
    }

    const now = Date.now();
    if (backendMode === 'mpv') {
      if (!mpvState) return;
      // Only user-initiated pause suspends the watchdog; unexpected EOF/idle pause must recover.
      const pastGrace = now >= reconnectGraceUntil;
      const unexpectedDrop =
        pastGrace &&
        (mpvState.eof_reached || !mpvState.active || (mpvState.paused && !userPaused));
      const stalled = now - lastProgressAt >= STALL_THRESHOLD_MS;
      if (unexpectedDrop || stalled) {
        triggerReconnect();
      }
      return;
    }

    if (backendMode === 'web') {
      const video = videoEl;
      if (!video) {
        if (playerError) triggerReconnect();
        return;
      }
      if (video.paused && !video.ended && userPaused) {
        lastProgressAt = now;
        return;
      }
      if (!video.seeking && video.readyState >= 3 && video.currentTime > lastObservedPos + 0.05) {
        hasStartedPlayback = true;
        lastObservedPos = video.currentTime;
        lastProgressAt = now;
        retryCount = 0;
        return;
      }
      const pastGrace = now >= reconnectGraceUntil;
      const dropped =
        Boolean(playerError) || (pastGrace && (video.ended || (video.paused && !userPaused)));
      const stalled = now - lastProgressAt >= STALL_THRESHOLD_MS;
      if (dropped || stalled) {
        triggerReconnect();
      }
    }
  }

  function triggerReconnect(immediate = false) {
    if (!isLive || !streamUrl || userPaused) return;
    if (reconnecting && !immediate) return;

    if (immediate) {
      if (reconnectTimer) {
        clearTimeout(reconnectTimer);
        reconnectTimer = null;
      }
      if (retryCount >= MAX_RETRIES && candidateIndex + 1 >= candidateUrls.length) {
        retryCount = 0;
        candidateIndex = 0;
      }
    }

    if (retryCount < MAX_RETRIES) {
      retryCount += 1;
      reconnectMessage =
        candidateIndex > 0
          ? `Reconnecting backup stream (${retryCount}/${MAX_RETRIES})...`
          : `Reconnecting stream (${retryCount}/${MAX_RETRIES})...`;
    } else if (candidateIndex + 1 < candidateUrls.length) {
      candidateIndex += 1;
      retryCount = 1;
      reconnectMessage = 'Switching to backup stream...';
    } else if (onAttemptFailover) {
      const mySeq = attachSeq;
      reconnecting = true;
      reconnectMessage = 'Switching to ranked failover source...';
      void onAttemptFailover(playerError ?? 'stream_dropped_or_stalled')
        .then((switched) => {
          if (mySeq !== attachSeq || userPaused) {
            reconnecting = false;
            return;
          }
          if (switched?.url) {
            retryCount = 0;
            candidateIndex = 0;
            const extras = (switched.backupUrls ?? []).filter(
              (u) => Boolean(u) && u !== switched.url
            );
            candidateUrls = [switched.url, ...extras];
            activeStreamUrl = switched.url;
            void performReconnect(switched.url, mySeq, {
              providerId: switched.providerId,
              remoteId: switched.remoteId,
              stopFirst: switched.stopFirst,
              delayMs: switched.delayMs,
            });
            return;
          }
          if (watchdogInterval) {
            clearInterval(watchdogInterval);
            watchdogInterval = null;
          }
          reconnecting = false;
          playerError = `Live stream disconnected after ${MAX_RETRIES} reconnection attempts. Try External VLC or another channel.`;
        })
        .catch(() => {
          if (mySeq !== attachSeq) return;
          if (watchdogInterval) {
            clearInterval(watchdogInterval);
            watchdogInterval = null;
          }
          reconnecting = false;
          playerError = `Live stream disconnected after ${MAX_RETRIES} reconnection attempts. Try External VLC or another channel.`;
        });
      return;
    } else {
      if (watchdogInterval) {
        clearInterval(watchdogInterval);
        watchdogInterval = null;
      }
      reconnecting = false;
      playerError = `Live stream disconnected after ${MAX_RETRIES} reconnection attempts. Try External VLC or another channel.`;
      return;
    }

    const fallbackUrl = candidateUrls[candidateIndex] ?? activeStreamUrl ?? streamUrl;
    const delayMs = immediate ? 150 : (RETRY_DELAYS_MS[retryCount - 1] ?? 12000);
    reconnecting = true;
    const mySeq = attachSeq;

    if (reconnectTimer) clearTimeout(reconnectTimer);
    reconnectTimer = setTimeout(() => {
      reconnectTimer = null;
      void performReconnect(fallbackUrl, mySeq);
    }, delayMs);
  }

  async function performReconnect(
    fallbackUrl: string,
    expectedSeq: number,
    feedOpts?: {
      providerId?: string;
      remoteId?: string;
      stopFirst?: boolean;
      delayMs?: number;
    }
  ) {
    if (expectedSeq !== attachSeq || (!activeStreamUrl && !streamUrl) || userPaused) {
      reconnecting = false;
      return;
    }
    playerError = null;
    lastObservedPos = 0;
    lastProgressAt = Date.now();
    reconnectGraceUntil = Date.now() + RECONNECT_GRACE_MS;
    hasStartedPlayback = false;

    let targetUrl = fallbackUrl;
    if (!feedOpts && candidateIndex === 0 && onRefreshStreamUrl) {
      const refreshed = await onRefreshStreamUrl().catch(() => null);
      if (expectedSeq !== attachSeq || userPaused) {
        reconnecting = false;
        return;
      }
      if (refreshed?.url) {
        targetUrl = refreshed.url;
        activeStreamUrl = refreshed.url;
        const extras = (refreshed.backupUrls ?? []).filter((u) => Boolean(u) && u !== refreshed.url);
        candidateUrls = [refreshed.url, ...extras];
      }
    }

    if (backendMode === 'mpv') {
      try {
        if (feedOpts) {
          const state = await api.mpvSwitchFeed({
            url: targetUrl,
            providerId: feedOpts.providerId ?? null,
            remoteId: feedOpts.remoteId ?? null,
            stopFirst: feedOpts.stopFirst ?? false,
            delayMs: feedOpts.delayMs ?? 0,
            canonicalId: canonicalId ?? null,
          });
          if (expectedSeq !== attachSeq) return;
          mpvState = state;
        } else {
          const boundsInfo = getViewportBounds();
          const state = await api.mpvPlay(
            targetUrl,
            undefined,
            boundsInfo?.bounds,
            canonicalId ?? null
          );
          if (expectedSeq !== attachSeq) return;
          mpvState = state;
        }
        reconnecting = false;
        lastProgressAt = Date.now();
        reconnectGraceUntil = Date.now() + RECONNECT_GRACE_MS;
        scheduleBoundsSync();
      } catch {
        if (expectedSeq !== attachSeq) return;
        reconnecting = false;
        triggerReconnect();
      }
      return;
    }

    cleanupWebEngines();
    await attachWebPlayer(targetUrl, expectedSeq);
    if (expectedSeq === attachSeq) {
      reconnecting = false;
      lastProgressAt = Date.now();
      reconnectGraceUntil = Date.now() + RECONNECT_GRACE_MS;
    }
  }

  function handleNetworkOnline() {
    if (!isLive || !streamUrl || userPaused) return;
    const needsRecovery =
      reconnecting ||
      Boolean(playerError) ||
      (backendMode === 'mpv' &&
        (!mpvState || mpvState.eof_reached || !mpvState.active || mpvState.paused)) ||
      (backendMode === 'web' && (!videoEl || videoEl.ended || videoEl.paused));

    if (!needsRecovery) return;
    playerError = null;
    startWatchdog();
    triggerReconnect(true);
  }

  function flushProgress(force = false) {
    if (!onProgress) return;
    const pos = Math.floor(latestKnownPos);
    const dur = Math.floor(latestKnownDur);
    if (pos <= 0) return;
    const now = Date.now();
    if (!force && now - lastProgressSent < 5000) return;
    lastProgressSent = now;
    onProgress(pos, dur);
  }

  export function destroyPlayer() {
    flushProgress(true);
    attachSeq += 1;
    clearWatchdog();
    if (boundsRaf) {
      cancelAnimationFrame(boundsRaf);
      boundsRaf = 0;
    }
    cleanupWebEngines();
    if (backendMode === 'mpv') {
      void api.mpvStop().catch(() => {});
    }
    if (isFullscreen) {
      isFullscreen = false;
      void getCurrentWindow().setFullscreen(false).catch(() => {});
    }
    audioPopoverOpen = false;
    latestKnownPos = 0;
    latestKnownDur = 0;
    lastSentVisible = null;
    lastSentBoundsKey = '';
    mpvState = null;
    playerError = null;
  }

  async function attachWebPlayer(url: string, mySeq: number) {
    backendMode = 'web';
    await tick();
    const video = videoEl;
    if (!video || mySeq !== attachSeq) return;

    activeVideoEl = video;
    playerError = null;

    const resumeTarget =
      typeof startSecs === 'number' && Number.isFinite(startSecs) && startSecs > 5 ? startSecs : 0;
    if (resumeTarget > 0) {
      video.addEventListener(
        'loadedmetadata',
        () => {
          if (mySeq !== attachSeq) return;
          if (!Number.isFinite(video.duration) || resumeTarget < video.duration - 2) {
            try {
              video.currentTime = resumeTarget;
            } catch {}
          }
        },
        { once: true }
      );
    }

    const isHls = url.includes('.m3u8');
    const isDirectFile = url.includes('.mp4') || url.includes('.mkv');

    try {
      if (isDirectFile) {
        video.src = url;
        await video.play();
        return;
      }

      if (isHls) {
        const HlsModule = await import('hls.js');
        if (mySeq !== attachSeq) return;
        const Hls = HlsModule.default;
        if (Hls.isSupported()) {
          const hls = new Hls({
            maxBufferLength: 10,
            maxMaxBufferLength: 20,
            backBufferLength: 0,
            enableWorker: true,
          });
          hlsInstance = hls;
          hls.loadSource(url);
          hls.attachMedia(video);
          hls.on(Hls.Events.MANIFEST_PARSED, () => {
            if (mySeq === attachSeq) {
              video.play().catch(() => {});
            }
          });
          hls.on(Hls.Events.ERROR, (_evt, data) => {
            if (data.fatal && mySeq === attachSeq) {
              playerError = 'HLS stream error. Switch to External VLC for full codec support.';
            }
          });
          return;
        }
      }

      const mpegtsModule = await import('mpegts.js');
      if (mySeq !== attachSeq) return;
      const mpegts = mpegtsModule.default;
      if (mpegts.isSupported()) {
        const player = mpegts.createPlayer(
          {
            type: 'mpegts',
            isLive: true,
            url,
          },
          {
            enableWorker: false,
            enableStashBuffer: false,
            stashInitialSize: 128,
            liveBufferLatencyChasing: true,
          }
        );
        mpegtsInstance = player;
        player.attachMediaElement(video);
        player.load();
        await video.play();
      } else {
        video.src = url;
        await video.play();
      }
    } catch {
      if (mySeq === attachSeq) {
        playerError = 'Codec unsupported in native WebView. Use "Play in VLC" for hardware decoding.';
      }
    }
  }

  async function startPlayback(url: string) {
    cleanupWebEngines();
    clearWatchdog();
    const mySeq = ++attachSeq;
    activeStreamUrl = url;
    candidateUrls = [url, ...backupUrls.filter((u) => Boolean(u) && u !== url)];
    candidateIndex = 0;
    playerError = null;
    mpvFallbackNotice = null;
    backendMode = 'loading';

    await tick();
    if (mySeq !== attachSeq) return;

    const boundsInfo = getViewportBounds();
    try {
      const state = await api.mpvPlay(url, startSecs, boundsInfo?.bounds, canonicalId ?? null);
      if (mySeq !== attachSeq) {
        void api.mpvStop().catch(() => {});
        return;
      }
      backendMode = 'mpv';
      mpvState = state;
      volumeLevel = Math.round(state.base_volume ?? state.volume ?? 100);
      channelVolumeOffset = state.channel_volume_offset ?? channelVolumeOffset;
      void refreshAudioPrefs(canonicalId);
      lastSentVisible = null;
      lastSentBoundsKey = '';
      scheduleBoundsSync(true);
      startWatchdog();
    } catch (err) {
      if (mySeq !== attachSeq) return;
      mpvFallbackNotice = String(err);
      await attachWebPlayer(url, mySeq);
      if (mySeq === attachSeq) {
        startWatchdog();
      }
    }
  }

  async function handleTogglePause() {
    try {
      const paused = await api.mpvPauseToggle();
      userPaused = paused;
      lastProgressAt = Date.now();
      if (paused) {
        if (reconnectTimer) {
          clearTimeout(reconnectTimer);
          reconnectTimer = null;
          reconnecting = false;
        }
        flushProgress(true);
      }
      if (mpvState) {
        mpvState = { ...mpvState, paused };
      }
    } catch (err) {
      playerError = String(err);
    }
  }

  async function handleSeekCommit(seconds: number) {
    seekDragging = false;
    try {
      await api.mpvSeek(seconds, false);
    } catch (err) {
      playerError = String(err);
    }
  }

  async function handleRelativeSeek(deltaSecs: number) {
    try {
      await api.mpvSeek(deltaSecs, true);
    } catch (err) {
      playerError = String(err);
    }
  }

  async function handleVolumeChange(level: number) {
    volumeLevel = level;
    if (level > 0) lastNonZeroVolume = level;
    try {
      await api.mpvSetVolume(level);
    } catch {}
  }

  async function handleToggleMute() {
    if (volumeLevel > 0) {
      lastNonZeroVolume = volumeLevel;
      await handleVolumeChange(0);
    } else {
      await handleVolumeChange(lastNonZeroVolume > 0 ? lastNonZeroVolume : 100);
    }
  }

  async function refreshAudioPrefs(cid: string | null) {
    try {
      const globalPrefs = await api.getAudioSettings();
      globalAudioNormPreset = globalPrefs.audio_norm_preset;
      globalNormalizeDownmix = globalPrefs.audio_normalize_downmix;
    } catch {}
    if (cid) {
      try {
        const ch = await api.getChannelAudioPrefs(cid);
        channelVolumeOffset = ch.volume_offset;
        channelNormOverride = ch.norm_override;
      } catch {
        channelVolumeOffset = 0;
        channelNormOverride = null;
      }
    } else {
      channelVolumeOffset = 0;
      channelNormOverride = null;
    }
  }

  function normPresetShortLabel(preset: AudioNormPreset): string {
    switch (preset) {
      case 'night':
        return 'Night';
      case 'dialogue':
        return 'Dialogue';
      case 'loudnorm':
        return 'Loudnorm';
      default:
        return 'Off';
    }
  }

  async function handleNormOverrideSelect(value: 'global' | AudioNormPreset) {
    audioPrefsSaving = true;
    try {
      if (canonicalId) {
        const nextOverride = value === 'global' ? null : value;
        const saved = await api.setChannelAudioPrefs(
          canonicalId,
          channelVolumeOffset,
          nextOverride
        );
        channelNormOverride = saved.norm_override;
      } else {
        const nextGlobal = value === 'global' ? globalAudioNormPreset : value;
        const saved = await api.setAudioSettings(nextGlobal, globalNormalizeDownmix);
        globalAudioNormPreset = saved.audio_norm_preset;
        globalNormalizeDownmix = saved.audio_normalize_downmix;
      }
    } catch (err) {
      playerError = String(err);
    } finally {
      audioPrefsSaving = false;
    }
  }

  async function handleDownmixToggle(next: boolean) {
    globalNormalizeDownmix = next;
    try {
      const saved = await api.setAudioSettings(globalAudioNormPreset, next);
      globalAudioNormPreset = saved.audio_norm_preset;
      globalNormalizeDownmix = saved.audio_normalize_downmix;
    } catch (err) {
      playerError = String(err);
    }
  }

  async function handleChannelOffsetInput(nextOffset: number) {
    const clamped = Math.max(-30, Math.min(50, Math.round(nextOffset)));
    channelVolumeOffset = clamped;
    try {
      const state = await api.mpvApplyAudioSettings({ volumeOffset: clamped });
      mpvState = state;
    } catch {}
  }

  async function handleChannelOffsetCommit(nextOffset: number) {
    const clamped = Math.max(-30, Math.min(50, Math.round(nextOffset)));
    channelVolumeOffset = clamped;
    if (!canonicalId) return;
    try {
      const saved = await api.setChannelAudioPrefs(
        canonicalId,
        clamped,
        channelNormOverride
      );
      channelVolumeOffset = saved.volume_offset;
    } catch (err) {
      playerError = String(err);
    }
  }

  async function handleAudioTrackChange(e: Event) {
    const id = Number((e.currentTarget as HTMLSelectElement).value);
    try {
      await api.mpvSetAudioTrack(id);
    } catch (err) {
      playerError = String(err);
    }
  }

  async function handleSubtitleTrackChange(e: Event) {
    const id = Number((e.currentTarget as HTMLSelectElement).value);
    try {
      await api.mpvSetSubtitleTrack(id);
    } catch (err) {
      playerError = String(err);
    }
  }

  async function handleLoadSubtitleFile() {
    try {
      const selected = await openFileDialog({
        multiple: false,
        title: 'Load Subtitle File',
        filters: [
          {
            name: 'Subtitles',
            extensions: ['srt', 'vtt', 'ass', 'ssa', 'sub'],
          },
        ],
      });
      if (typeof selected === 'string' && selected.trim()) {
        const next = await api.mpvLoadSubtitle(selected);
        mpvState = next;
      }
    } catch (err) {
      playerError = String(err);
    }
  }

  async function toggleFullscreen() {
    const next = !isFullscreen;
    isFullscreen = next;
    try {
      await getCurrentWindow().setFullscreen(next);
    } catch {}
    await tick();
    scheduleBoundsSync();
  }

  function toggleAudioStrip() {
    audioPopoverOpen = !audioPopoverOpen;
    void tick().then(() => scheduleBoundsSync(true));
  }

  function handleWindowKeydown(e: KeyboardEvent) {
    if (e.key === 'Escape') {
      if (audioPopoverOpen) {
        audioPopoverOpen = false;
        void tick().then(() => scheduleBoundsSync(true));
        return;
      }
      if (isFullscreen) {
        void toggleFullscreen();
      }
    }
  }

  onMount(() => {
    void listen<MpvPlaybackState>('mpv://state', (event) => {
      if (backendMode !== 'mpv') return;
      const s = event.payload;
      mpvState = s;
      if (!seekDragging) {
        seekPreviewSecs = s.position_secs;
      }
      volumeLevel = Math.round(s.base_volume ?? volumeLevel);

      if (userPaused) {
        lastProgressAt = Date.now();
      } else if (s.active && !s.buffering && !s.eof_reached && !s.paused && s.position_secs > lastObservedPos + 0.05) {
        hasStartedPlayback = true;
        lastObservedPos = s.position_secs;
        lastProgressAt = Date.now();
        if (!reconnecting) {
          retryCount = 0;
        }
      }

      if (s.active && s.position_secs > 0) {
        latestKnownPos = s.position_secs;
        latestKnownDur = s.duration_secs || 0;
        flushProgress(false);
      }
    }).then((fn) => {
      unlistenMpv = fn;
    });

    const onScrollOrResize = () => scheduleBoundsSync();
    window.addEventListener('resize', onScrollOrResize);
    document.addEventListener('scroll', onScrollOrResize, true);
    window.addEventListener('keydown', handleWindowKeydown);
    window.addEventListener('online', handleNetworkOnline);

    modalObserver = new MutationObserver(() => {
      scheduleBoundsSync(true);
    });
    modalObserver.observe(document.body, {
      childList: true,
      subtree: true,
      attributes: true,
      attributeFilter: ['class', 'style', 'hidden'],
    });

    return () => {
      window.removeEventListener('resize', onScrollOrResize);
      document.removeEventListener('scroll', onScrollOrResize, true);
    };
  });

  $effect(() => {
    const el = viewportEl;
    if (!el) return;
    resizeObserver?.disconnect();
    resizeObserver = new ResizeObserver(() => {
      scheduleBoundsSync();
    });
    resizeObserver.observe(el);

    intersectionObserver?.disconnect();
    intersectionObserver = new IntersectionObserver(
      () => {
        scheduleBoundsSync(true);
      },
      { threshold: [0, 0.01, 0.5, 1] }
    );
    intersectionObserver.observe(el);

    return () => {
      resizeObserver?.disconnect();
      resizeObserver = null;
      intersectionObserver?.disconnect();
      intersectionObserver = null;
    };
  });

  $effect(() => {
    const url = streamUrl;
    if (url) {
      if (url !== lastStartedPropUrl) {
        lastStartedPropUrl = url;
        void startPlayback(url);
      }
    } else {
      lastStartedPropUrl = null;
      activeStreamUrl = null;
      destroyPlayer();
    }
  });

  $effect(() => {
    const cid = canonicalId;
    if (streamUrl) {
      void refreshAudioPrefs(cid);
    }
  });

  onDestroy(() => {
    unlistenMpv?.();
    resizeObserver?.disconnect();
    intersectionObserver?.disconnect();
    modalObserver?.disconnect();
    window.removeEventListener('keydown', handleWindowKeydown);
    window.removeEventListener('online', handleNetworkOnline);
    destroyPlayer();
  });

  function handleStop() {
    destroyPlayer();
    onClose();
  }

  function handleSwitchVlc() {
    destroyPlayer();
    onOpenInVlc();
  }

  const displayedPos = $derived(seekDragging ? seekPreviewSecs : (mpvState?.position_secs ?? 0));
  const durationSecs = $derived(mpvState?.duration_secs ?? 0);
  const multiProviderFeeds = $derived(new Set(feeds.map((f) => f.provider_id)).size > 1);
  const activeFeed = $derived(
    feeds.find((f) => f.provider_channel_id === activeFeedId) ?? feeds[0] ?? null
  );
  const resolvedNormPreset = $derived<AudioNormPreset>(
    channelNormOverride ?? globalAudioNormPreset
  );
  const effectiveVolume = $derived(
    Math.max(0, Math.min(150, volumeLevel + channelVolumeOffset))
  );
  const normButtonActive = $derived(
    resolvedNormPreset !== 'off' || channelVolumeOffset !== 0 || globalNormalizeDownmix
  );
  const audioNormWarning = $derived(mpvState?.audio_norm_warning ?? null);
</script>

{#if streamUrl}
  <div
    data-mpv-player-root="true"
    class={isFullscreen
      ? 'fixed inset-0 z-50 flex flex-col overflow-hidden bg-transparent'
      : `flex shrink-0 flex-col overflow-hidden rounded-xl border border-surface-700 ${
          backendMode === 'mpv' ? 'bg-transparent' : 'bg-black'
        }`}
  >
    <!-- Header Bar (always above native surface) -->
    <div
      class="relative z-10 flex shrink-0 items-center justify-between border-b border-surface-800 bg-surface-900 px-3 py-2"
    >
      <div class="flex min-w-0 items-center gap-2">
        <Volume2 class="h-4 w-4 shrink-0 text-accent-400" />
        <span class="truncate text-xs font-semibold text-white">{title}</span>
        {#if backendMode === 'mpv'}
          <span
            class="shrink-0 rounded bg-emerald-500/15 px-1.5 py-0.5 text-[10px] font-semibold uppercase text-emerald-300"
            title={mpvState?.hwdec_current ? `Hardware decode: ${mpvState.hwdec_current}` : 'Embedded MPV'}
          >
            MPV{mpvState?.hwdec_current ? ` · ${mpvState.hwdec_current}` : ''}
          </span>
        {:else if backendMode === 'web' && mpvFallbackNotice}
          <span
            class="shrink-0 rounded bg-amber-500/15 px-1.5 py-0.5 text-[10px] font-medium text-amber-300"
            title={mpvFallbackNotice}
          >
            Web Fallback
          </span>
        {/if}
      </div>

      <div class="flex shrink-0 items-center gap-1.5">
        {#if reconnecting}
          <span
            class="flex shrink-0 items-center gap-1.5 rounded-full border border-amber-500/40 bg-amber-500/15 px-2.5 py-0.5 text-[11px] font-medium text-amber-200"
          >
            <Loader2 class="h-3 w-3 animate-spin" />
            <span>{reconnectMessage}</span>
          </span>
        {/if}
        {#if backendMode === 'mpv'}
          <button
            type="button"
            onclick={toggleFullscreen}
            title={isFullscreen ? 'Exit Fullscreen (Esc)' : 'Fullscreen'}
            class="rounded-lg p-1 text-slate-300 hover:bg-surface-800 hover:text-white"
          >
            {#if isFullscreen}
              <Minimize2 class="h-3.5 w-3.5" />
            {:else}
              <Maximize2 class="h-3.5 w-3.5" />
            {/if}
          </button>
        {/if}
        <button
          type="button"
          onclick={handleSwitchVlc}
          class="flex items-center gap-1 rounded-lg bg-accent-500/20 px-2.5 py-1 text-[11px] font-semibold text-accent-300 hover:bg-accent-500 hover:text-white"
        >
          <ExternalLink class="h-3 w-3" /> VLC
        </button>
        <button
          type="button"
          onclick={handleStop}
          title="Stop & Release Buffer"
          class="rounded-lg p-1 text-slate-400 hover:bg-surface-800 hover:text-white"
        >
          <X class="h-4 w-4" />
        </button>
      </div>
    </div>

    <!-- Video Viewport: transparent when libmpv is active -->
    <div
      bind:this={viewportEl}
      class="relative w-full {isFullscreen ? 'flex-1 min-h-0' : 'shrink-0 aspect-video'} {backendMode === 'mpv'
        ? 'bg-transparent'
        : 'bg-black'}"
    >
      {#if backendMode === 'web'}
        <!-- svelte-ignore a11y_media_has_caption -->
        <video
          bind:this={videoEl}
          controls
          playsinline
          onpause={() => {
            if (videoEl && !videoEl.ended) {
              userPaused = true;
              lastProgressAt = Date.now();
              latestKnownPos = videoEl.currentTime || latestKnownPos;
              latestKnownDur = Number.isFinite(videoEl.duration)
                ? videoEl.duration
                : latestKnownDur;
              flushProgress(true);
            }
          }}
          onplay={() => {
            userPaused = false;
            lastProgressAt = Date.now();
          }}
          ontimeupdate={() => {
            if (!videoEl) return;
            if (!videoEl.paused && videoEl.currentTime > lastObservedPos + 0.05) {
              hasStartedPlayback = true;
              lastObservedPos = videoEl.currentTime;
              lastProgressAt = Date.now();
              if (!reconnecting) retryCount = 0;
            }
            if (videoEl.currentTime > 0) {
              latestKnownPos = videoEl.currentTime;
              latestKnownDur = Number.isFinite(videoEl.duration) ? videoEl.duration : 0;
              flushProgress(false);
            }
          }}
          class="h-full w-full object-contain"
        ></video>
      {/if}

      {#if reconnecting && backendMode === 'web'}
        <div
          class="pointer-events-none absolute right-3 top-3 flex items-center gap-1.5 rounded-full border border-amber-500/40 bg-surface-950/90 px-3 py-1 text-xs font-medium text-amber-200 shadow-lg"
        >
          <Loader2 class="h-3.5 w-3.5 animate-spin" />
          <span>{reconnectMessage}</span>
        </div>
      {/if}

      {#if playerError}
        <div
          class="absolute inset-0 flex flex-col items-center justify-center gap-2 bg-surface-950/90 p-4 text-center"
        >
          <AlertTriangle class="h-6 w-6 text-amber-400" />
          <p class="max-w-xs text-xs text-slate-300">{playerError}</p>
          <button
            type="button"
            onclick={handleSwitchVlc}
            class="mt-1 flex items-center gap-1.5 rounded-lg bg-accent-500 px-3 py-1.5 text-xs font-semibold text-white hover:bg-accent-400"
          >
            <ExternalLink class="h-3.5 w-3.5" /> Open in VLC
          </button>
        </div>
      {/if}
    </div>

    <!-- Native libmpv Control Bar (docked outside the native HWND rect) -->
    {#if backendMode === 'mpv'}
      <div
        class="relative z-10 flex shrink-0 flex-col gap-2 border-t border-surface-800 bg-surface-900 px-3 py-2 text-xs text-slate-200"
      >
        <!-- Row 1: Dedicated Full-Width Progress / Seek Bar -->
        <div class="flex w-full items-center gap-2.5">
          <span
            class="min-w-[3.25rem] shrink-0 text-right font-mono text-[11px] tabular-nums whitespace-nowrap text-slate-400"
          >
            {formatTime(displayedPos)}
          </span>
          <input
            type="range"
            min={0}
            max={durationSecs > 0 ? Math.floor(durationSecs) : 0}
            step={1}
            disabled={durationSecs <= 0}
            value={Math.floor(displayedPos)}
            oninput={(e) => {
              seekDragging = true;
              seekPreviewSecs = Number((e.currentTarget as HTMLInputElement).value);
            }}
            onchange={(e) => handleSeekCommit(Number((e.currentTarget as HTMLInputElement).value))}
            class="h-1.5 min-w-0 flex-1 cursor-pointer accent-accent-500 disabled:cursor-not-allowed disabled:opacity-40"
          />
          <span
            class="min-w-[3.25rem] shrink-0 font-mono text-[11px] tabular-nums whitespace-nowrap text-slate-400"
          >
            {durationSecs > 0 ? formatTime(durationSecs) : isLive ? 'LIVE' : '--:--'}
          </span>
        </div>

        <!-- Row 2: Playback Actions, Volume, and Track Controls -->
        <div class="flex w-full flex-wrap items-center justify-between gap-2">
          <div class="flex shrink-0 items-center gap-1.5">
            <button
              type="button"
              onclick={handleTogglePause}
              title={mpvState?.paused ? 'Play' : 'Pause'}
              class="flex h-7 w-7 shrink-0 items-center justify-center rounded-lg bg-accent-500 text-white hover:bg-accent-400"
            >
              {#if mpvState?.paused}
                <Play class="h-3.5 w-3.5" />
              {:else}
                <Pause class="h-3.5 w-3.5" />
              {/if}
            </button>

            {#if durationSecs > 0}
              <button
                type="button"
                onclick={() => handleRelativeSeek(-10)}
                title="Seek -10s"
                class="rounded-md p-1 text-slate-300 hover:bg-surface-800 hover:text-white"
              >
                <RotateCcw class="h-3.5 w-3.5" />
              </button>
              <button
                type="button"
                onclick={() => handleRelativeSeek(10)}
                title="Seek +10s"
                class="rounded-md p-1 text-slate-300 hover:bg-surface-800 hover:text-white"
              >
                <RotateCw class="h-3.5 w-3.5" />
              </button>
            {/if}

            <!-- Fixed-width Volume Control -->
            <div class="ml-1 flex shrink-0 items-center gap-1.5">
              <button
                type="button"
                onclick={handleToggleMute}
                title={volumeLevel === 0 ? 'Unmute' : 'Mute'}
                class="shrink-0 rounded-md p-1 text-slate-300 hover:bg-surface-800 hover:text-white"
              >
                {#if volumeLevel === 0}
                  <VolumeX class="h-3.5 w-3.5 text-rose-400" />
                {:else}
                  <Volume2 class="h-3.5 w-3.5" />
                {/if}
              </button>
              <input
                type="range"
                min={0}
                max={100}
                step={1}
                value={volumeLevel}
                oninput={(e) => handleVolumeChange(Number((e.currentTarget as HTMLInputElement).value))}
                class="h-1.5 w-24 shrink-0 cursor-pointer accent-accent-500"
                title={channelVolumeOffset !== 0
                  ? `Volume: ${volumeLevel}% (${channelVolumeOffset > 0 ? '+' : ''}${channelVolumeOffset}% ch → ${effectiveVolume}%)`
                  : `Volume: ${volumeLevel}%`}
              />
            </div>
          </div>

          <!-- Feed, Audio & Subtitle Track Controls -->
          <div class="ml-auto flex flex-wrap items-center gap-1.5">
            {#if isLive && feeds.length >= 2}
              <div class="flex shrink-0 items-center gap-1">
                <select
                  aria-label="Channel feed"
                  disabled={switchingFeed}
                  value={activeFeed?.provider_channel_id ?? ''}
                  onchange={handleFeedSelectChange}
                  class="max-w-52 rounded-lg border border-surface-700 bg-surface-850 px-2 py-1 text-[11px] text-slate-200 focus:border-accent-500 focus:outline-none disabled:opacity-60"
                >
                  {#each feeds as f, idx (f.provider_channel_id)}
                    <option value={f.provider_channel_id}>
                      {formatFeedOptionLabel(f, idx, feeds.length, multiProviderFeeds)}
                    </option>
                  {/each}
                </select>
                {#if onPinFeed && activeFeed}
                  <button
                    type="button"
                    disabled={switchingFeed}
                    onclick={() => onPinFeed(activeFeed)}
                    title={activeFeed.is_pinned ? 'Unpin default feed' : 'Set as default / Pin this feed'}
                    class="flex shrink-0 items-center justify-center rounded-lg border px-1.5 py-1 text-[11px] transition-colors disabled:opacity-50 {activeFeed.is_pinned
                      ? 'border-accent-500/60 bg-accent-500/20 text-accent-300'
                      : 'border-surface-700 bg-surface-850 text-slate-400 hover:border-accent-500/50 hover:text-white'}"
                  >
                    <Pin class="h-3.5 w-3.5 {activeFeed.is_pinned ? 'fill-current' : ''}" />
                  </button>
                {/if}
              </div>
            {/if}

            {#if (mpvState?.audio_tracks?.length ?? 0) > 0}
              <select
                aria-label="Audio track"
                value={mpvState?.audio_track_id ?? ''}
                onchange={handleAudioTrackChange}
                class="max-w-36 rounded-lg border border-surface-700 bg-surface-850 px-2 py-1 text-[11px] text-slate-200 focus:border-accent-500 focus:outline-none"
              >
                {#each mpvState?.audio_tracks ?? [] as tr}
                  <option value={tr.id}>
                    Audio: {tr.title ?? tr.lang ?? `Track ${tr.id}`}{tr.codec ? ` (${tr.codec})` : ''}
                  </option>
                {/each}
              </select>
            {/if}

            <select
              aria-label="Subtitle track"
              value={mpvState?.subtitle_track_id ?? 0}
              onchange={handleSubtitleTrackChange}
              class="max-w-32 rounded-lg border border-surface-700 bg-surface-850 px-2 py-1 text-[11px] text-slate-200 focus:border-accent-500 focus:outline-none"
            >
              <option value={0}>Sub: Off</option>
              {#each mpvState?.subtitle_tracks ?? [] as sub}
                <option value={sub.id}>
                  {sub.title ?? sub.lang ?? `Sub ${sub.id}`}{sub.external ? ' (Ext)' : ''}
                </option>
              {/each}
            </select>

            <button
              type="button"
              aria-expanded={audioPopoverOpen}
              onclick={toggleAudioStrip}
              title="Audio Normalization, 5.1 Downmix & Channel Volume Offset"
              class="flex shrink-0 items-center gap-1 rounded-lg border px-2 py-1 text-[11px] font-medium transition-colors {normButtonActive || audioPopoverOpen
                ? 'border-accent-500/60 bg-accent-500/20 text-accent-200 hover:bg-accent-500/30'
                : 'border-surface-700 bg-surface-850 text-slate-300 hover:border-accent-500/50 hover:text-white'}"
            >
              <SlidersHorizontal class="h-3.5 w-3.5" />
              <span>
                Norm: {normPresetShortLabel(resolvedNormPreset)}{channelVolumeOffset !== 0
                  ? ` ${channelVolumeOffset > 0 ? '+' : ''}${channelVolumeOffset}%`
                  : ''}
              </span>
            </button>

            <button
              type="button"
              onclick={handleLoadSubtitleFile}
              title="Load external .srt / .vtt subtitle"
              class="flex shrink-0 items-center gap-1 rounded-lg border border-surface-700 bg-surface-850 px-2 py-1 text-[11px] font-medium text-slate-200 hover:border-accent-500/50 hover:text-white"
            >
              <Captions class="h-3.5 w-3.5 text-accent-400" />
              <span>.SRT</span>
            </button>
          </div>
        </div>

        {#if audioPopoverOpen}
          <!-- Collapsible inline control strip docked inside bottom flex column (never overlaps native HWND) -->
          <div
            class="flex w-full flex-wrap items-center gap-x-3 gap-y-2 rounded-lg border border-surface-700/80 bg-surface-950/90 px-2.5 py-2"
          >
            <!-- Mode buttons -->
            <div class="flex flex-wrap items-center gap-1" role="group" aria-label="Audio normalization mode">
              {#if canonicalId}
                <button
                  type="button"
                  disabled={audioPrefsSaving}
                  onclick={() => handleNormOverrideSelect('global')}
                  title={`Use global default (${normPresetShortLabel(globalAudioNormPreset)})`}
                  class="rounded-md border px-2 py-1 text-[11px] font-medium transition-colors disabled:opacity-50 {channelNormOverride === null
                    ? 'border-accent-500 bg-accent-500/20 text-white'
                    : 'border-surface-700 bg-surface-850 text-slate-300 hover:border-surface-500 hover:text-white'}"
                >
                  Use Global
                </button>
              {/if}
              <button
                type="button"
                disabled={audioPrefsSaving}
                onclick={() => handleNormOverrideSelect('off')}
                class="rounded-md border px-2 py-1 text-[11px] font-medium transition-colors disabled:opacity-50 {(canonicalId ? channelNormOverride === 'off' : globalAudioNormPreset === 'off')
                  ? 'border-accent-500 bg-accent-500/20 text-white'
                  : 'border-surface-700 bg-surface-850 text-slate-300 hover:border-surface-500 hover:text-white'}"
              >
                Off
              </button>
              <button
                type="button"
                disabled={audioPrefsSaving}
                onclick={() => handleNormOverrideSelect('night')}
                title="dynaudnorm — smoothest real-time leveling for live TV & sports"
                class="rounded-md border px-2 py-1 text-[11px] font-medium transition-colors disabled:opacity-50 {(canonicalId ? channelNormOverride === 'night' : globalAudioNormPreset === 'night')
                  ? 'border-accent-500 bg-accent-500/20 text-white'
                  : 'border-surface-700 bg-surface-850 text-slate-300 hover:border-surface-500 hover:text-white'}"
              >
                Night
              </button>
              <button
                type="button"
                disabled={audioPrefsSaving}
                onclick={() => handleNormOverrideSelect('dialogue')}
                title="speechnorm — gentle boost for quiet speech"
                class="rounded-md border px-2 py-1 text-[11px] font-medium transition-colors disabled:opacity-50 {(canonicalId ? channelNormOverride === 'dialogue' : globalAudioNormPreset === 'dialogue')
                  ? 'border-accent-500 bg-accent-500/20 text-white'
                  : 'border-surface-700 bg-surface-850 text-slate-300 hover:border-surface-500 hover:text-white'}"
              >
                Dialogue
              </button>
              <button
                type="button"
                disabled={audioPrefsSaving}
                onclick={() => handleNormOverrideSelect('loudnorm')}
                title="Single-pass EBU R128 loudnorm — may occasionally jump in loudness compared to Night"
                class="rounded-md border px-2 py-1 text-[11px] font-medium transition-colors disabled:opacity-50 {(canonicalId ? channelNormOverride === 'loudnorm' : globalAudioNormPreset === 'loudnorm')
                  ? 'border-accent-500 bg-accent-500/20 text-white'
                  : 'border-surface-700 bg-surface-850 text-slate-300 hover:border-surface-500 hover:text-white'}"
              >
                Loudnorm
              </button>
            </div>

            <div class="hidden h-4 w-px bg-surface-700 sm:block"></div>

            <!-- Styled dark-theme toggle switch for 5.1 -> Stereo Downmix -->
            <button
              type="button"
              role="switch"
              aria-checked={globalNormalizeDownmix}
              onclick={() => handleDownmixToggle(!globalNormalizeDownmix)}
              title="Enable libmpv audio-normalize-downmix for 5.1 to stereo"
              class="flex shrink-0 items-center gap-2 rounded-md border border-surface-700/80 bg-surface-900 px-2 py-1 text-[11px] font-medium text-slate-200 transition-colors hover:border-surface-500"
            >
              <span class="whitespace-nowrap">5.1 → Stereo Downmix</span>
              <span
                class="relative inline-flex h-4 w-7 shrink-0 items-center rounded-full border transition-colors {globalNormalizeDownmix
                  ? 'border-accent-400 bg-accent-500'
                  : 'border-surface-600 bg-surface-800'}"
              >
                <span
                  class="inline-block h-2.5 w-2.5 rounded-full bg-white shadow transition-transform {globalNormalizeDownmix
                    ? 'translate-x-3.5'
                    : 'translate-x-0.5'}"
                ></span>
              </span>
            </button>

            <div class="hidden h-4 w-px bg-surface-700 sm:block"></div>

            <!-- Channel Offset slider (-30% to +50%) + readout + Reset -->
            <div class="flex min-w-[200px] flex-1 items-center gap-2">
              <span class="shrink-0 whitespace-nowrap text-[11px] font-medium text-slate-300">
                Channel Offset
              </span>
              <input
                type="range"
                min={-30}
                max={50}
                step={1}
                disabled={!canonicalId}
                value={channelVolumeOffset}
                aria-label="Channel Volume Offset"
                oninput={(e) => handleChannelOffsetInput(Number((e.currentTarget as HTMLInputElement).value))}
                onchange={(e) => handleChannelOffsetCommit(Number((e.currentTarget as HTMLInputElement).value))}
                class="h-1.5 min-w-[72px] flex-1 cursor-pointer accent-accent-500 disabled:cursor-not-allowed disabled:opacity-40"
              />
              <span
                class="min-w-[2.75rem] shrink-0 text-right font-mono text-[11px] font-semibold tabular-nums text-accent-300"
                title={canonicalId ? `Effective volume: ${effectiveVolume}%` : 'Live TV only'}
              >
                {channelVolumeOffset > 0 ? '+' : ''}{channelVolumeOffset}%
              </span>
              <button
                type="button"
                disabled={!canonicalId || channelVolumeOffset === 0}
                onclick={() => handleChannelOffsetCommit(0)}
                class="shrink-0 rounded border border-surface-700 bg-surface-850 px-1.5 py-0.5 text-[10px] font-medium text-slate-300 hover:border-accent-500/50 hover:text-white disabled:opacity-40"
              >
                Reset
              </button>
            </div>

            {#if audioNormWarning}
              <div
                class="flex w-full items-center gap-1.5 rounded-md border border-amber-500/40 bg-amber-500/10 px-2 py-1 text-[10px] leading-snug text-amber-200"
              >
                <AlertTriangle class="h-3.5 w-3.5 shrink-0 text-amber-400" />
                <span>{audioNormWarning}</span>
              </div>
            {/if}
          </div>
        {/if}
      </div>
    {/if}
  </div>
{/if}
