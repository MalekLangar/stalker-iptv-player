<script lang="ts">
  import { onDestroy } from 'svelte';
  import { ExternalLink, X, Volume2, AlertTriangle } from 'lucide-svelte';

  interface Props {
    streamUrl: string | null;
    title: string;
    onOpenInVlc: () => void;
    onClose: () => void;
    onProgress?: (positionSecs: number, durationSecs: number) => void;
  }

  let { streamUrl, title, onOpenInVlc, onClose, onProgress }: Props = $props();
  let lastProgressSent = 0;

  let videoEl: HTMLVideoElement | undefined = $state();
  let playerError: string | null = $state(null);

  let activeVideoEl: HTMLVideoElement | null = null;
  let attachSeq = 0;
  let hlsInstance: { destroy: () => void } | null = null;
  let mpegtsInstance: {
    pause: () => void;
    unload: () => void;
    detachMediaElement: () => void;
    destroy: () => void;
  } | null = null;

  export function destroyPlayer() {
    attachSeq += 1;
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

  async function attachStream(url: string, video: HTMLVideoElement) {
    destroyPlayer();
    const mySeq = ++attachSeq;
    activeVideoEl = video;
    playerError = null;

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

  $effect(() => {
    const url = streamUrl;
    const video = videoEl;
    if (url && video) {
      attachStream(url, video);
    }
    return () => {
      destroyPlayer();
    };
  });

  onDestroy(() => {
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
</script>

{#if streamUrl}
  <div class="overflow-hidden rounded-xl border border-surface-700 bg-black" style="transform: translateZ(0);">
    <div
      class="flex items-center justify-between border-b border-surface-800 bg-surface-900 px-3 py-2"
    >
      <div class="flex min-w-0 items-center gap-2">
        <Volume2 class="h-4 w-4 shrink-0 text-accent-400" />
        <span class="truncate text-xs font-semibold text-white">{title}</span>
      </div>
      <div class="flex shrink-0 items-center gap-1.5">
        <button
          onclick={handleSwitchVlc}
          class="flex items-center gap-1 rounded-lg bg-accent-500/20 px-2.5 py-1 text-[11px] font-semibold text-accent-300 hover:bg-accent-500 hover:text-white"
        >
          <ExternalLink class="h-3 w-3" /> VLC
        </button>
        <button
          onclick={handleStop}
          title="Stop & Release Buffer"
          class="rounded-lg p-1 text-slate-400 hover:bg-surface-800 hover:text-white"
        >
          <X class="h-4 w-4" />
        </button>
      </div>
    </div>

    <div class="relative aspect-video w-full bg-black" style="transform: translateZ(0);">
      <!-- svelte-ignore a11y_media_has_caption -->
      <video
        bind:this={videoEl}
        controls
        playsinline
        ontimeupdate={() => {
          if (!onProgress || !videoEl) return;
          const now = Date.now();
          if (now - lastProgressSent < 5000) return;
          const dur = Number.isFinite(videoEl.duration) ? Math.floor(videoEl.duration) : 0;
          const pos = Math.floor(videoEl.currentTime || 0);
          if (pos > 0) {
            lastProgressSent = now;
            onProgress(pos, dur);
          }
        }}
        class="h-full w-full object-contain"
        style="transform: translateZ(0);"
      ></video>

      {#if playerError}
        <div
          class="absolute inset-0 flex flex-col items-center justify-center gap-2 bg-surface-950/90 p-4 text-center"
        >
          <AlertTriangle class="h-6 w-6 text-amber-400" />
          <p class="max-w-xs text-xs text-slate-300">{playerError}</p>
          <button
            onclick={handleSwitchVlc}
            class="mt-1 flex items-center gap-1.5 rounded-lg bg-accent-500 px-3 py-1.5 text-xs font-semibold text-white hover:bg-accent-400"
          >
            <ExternalLink class="h-3.5 w-3.5" /> Open in VLC
          </button>
        </div>
      {/if}
    </div>
  </div>
{/if}
