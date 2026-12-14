<script lang="ts">
  import { buildMSEWebSocketURL, buildWebRTCURL } from '../api';
  import type { Channel, Device, StreamKind, TransportMode } from '../types';

  interface Props {
    slotIndex: number;
    device: Device | null;
    channel: Channel | null;
    stream: StreamKind;
    transport: TransportMode;
    selected: boolean;
    onSelect: () => void;
    onChangeStream: (stream: StreamKind) => void;
    onClear: () => void;
    onDoubleClickTile: () => void;
  }

  let {
    slotIndex,
    device,
    channel,
    stream,
    transport,
    selected,
    onSelect,
    onChangeStream,
    onClear,
    onDoubleClickTile,
  }: Props = $props();

  let tileEl: HTMLDivElement | undefined = $state();
  let videoEl: HTMLVideoElement | undefined = $state();
  let muted = $state(true);
  let status = $state<'idle' | 'connecting' | 'playing' | 'error'>('idle');
  let activeProto = $state<'webrtc' | 'mse' | ''>('');
  let errorText = $state('');
  let retryTick = $state(0);

  function supportedMSECodecs(): string {
    if (typeof MediaSource === 'undefined') return '';
    const supported: string[] = [];
    if (MediaSource.isTypeSupported('video/mp4; codecs="avc1.640029"')) {
      supported.push('avc1.640029');
    }
    const hevcCandidates = ['hvc1.1.6.L153.B0', 'hvc1.1.6.L93.B0', 'hev1.1.6.L93.B0', 'hev1.1.6.L120.B0'];
    if (hevcCandidates.some((c) => MediaSource.isTypeSupported(`video/mp4; codecs="${c}"`))) {
      supported.push('hvc1.1.6.L153.B0');
    }
    for (const ac of ['mp4a.40.2', 'flac', 'opus']) {
      if (MediaSource.isTypeSupported(`audio/mp4; codecs="${ac}"`)) {
        supported.push(ac);
      }
    }
    return supported.join(',');
  }

  $effect(() => {
    const dev = device;
    const ch = channel;
    const str = stream;
    const mode = transport;
    const _retry = retryTick;

    if (!dev || !ch || !videoEl) {
      status = 'idle';
      activeProto = '';
      errorText = '';
      return;
    }

    let disposed = false;
    let pc: RTCPeerConnection | null = null;
    let ws: WebSocket | null = null;
    let objectUrl: string | null = null;
    let connectTimer: number | undefined;
    const abortCtrl = new AbortController();

    const cleanup = () => {
      disposed = true;
      abortCtrl.abort();
      if (connectTimer !== undefined) {
        window.clearTimeout(connectTimer);
      }
      if (pc) {
        pc.ontrack = null;
        pc.onconnectionstatechange = null;
        pc.close();
        pc = null;
      }
      if (ws) {
        ws.onopen = null;
        ws.onmessage = null;
        ws.onerror = null;
        ws.onclose = null;
        if (ws.readyState === WebSocket.OPEN || ws.readyState === WebSocket.CONNECTING) {
          ws.close();
        }
        ws = null;
      }
      if (videoEl) {
        videoEl.srcObject = null;
        videoEl.removeAttribute('src');
        videoEl.load();
      }
      if (objectUrl) {
        URL.revokeObjectURL(objectUrl);
        objectUrl = null;
      }
    };

    const startMSE = () => {
      if (disposed || !videoEl) return;
      if (typeof MediaSource === 'undefined') {
        status = 'error';
        errorText = 'Браузер не підтримує MSE';
        return;
      }

      status = 'connecting';
      activeProto = 'mse';
      errorText = '';

      const ms = new MediaSource();
      objectUrl = URL.createObjectURL(ms);
      videoEl.src = objectUrl;

      let sb: SourceBuffer | null = null;
      const queue: ArrayBuffer[] = [];
      let sourceOpened = false;
      let pendingMime = '';

      const flushQueue = () => {
        if (!sb || sb.updating || queue.length === 0 || ms.readyState !== 'open') return;
        const next = queue.shift()!;
        try {
          sb.appendBuffer(next);
        } catch (err) {
          if (!disposed) {
            status = 'error';
            errorText = err instanceof Error ? err.message : 'MSE append error';
          }
        }
      };

      const resolveSupportedMime = (mime: string): string | null => {
        if (MediaSource.isTypeSupported(mime)) return mime;
        if (mime.includes('hvc1.1.6.L153.B0')) {
          for (const alt of ['hvc1.1.6.L93.B0', 'hev1.1.6.L93.B0', 'hev1.1.6.L120.B0', 'hvc1.1.6.L120.B0']) {
            const candidate = mime.replace('hvc1.1.6.L153.B0', alt);
            if (MediaSource.isTypeSupported(candidate)) return candidate;
          }
        }
        return null;
      };

      const initSourceBuffer = (mime: string): boolean => {
        if (!sourceOpened || !mime || sb || ms.readyState !== 'open') return true;
        const resolved = resolveSupportedMime(mime);
        if (!resolved) {
          status = 'error';
          errorText = `Кодек не підтримується браузером: ${mime}`;
          ws?.close();
          return false;
        }
        sb = ms.addSourceBuffer(resolved);
        sb.mode = 'segments';
        sb.addEventListener('updateend', () => {
          if (videoEl && sb && !sb.updating && videoEl.buffered.length > 0) {
            const start = videoEl.buffered.start(0);
            const end = videoEl.buffered.end(videoEl.buffered.length - 1);
            if (videoEl.currentTime - start > 12) {
              try {
                sb.remove(start, videoEl.currentTime - 4);
                return;
              } catch {
                // ignore trim error while seeking/updating
              }
            }
            if (end - videoEl.currentTime > 2.5) {
              videoEl.currentTime = end - 0.3;
            }
          }
          flushQueue();
        });
        flushQueue();
        return true;
      };

      ms.addEventListener('sourceopen', () => {
        sourceOpened = true;
        if (pendingMime) {
          initSourceBuffer(pendingMime);
        }
      });

      const wsURL = buildMSEWebSocketURL(dev.id, ch.channel_no, str, supportedMSECodecs());
      ws = new WebSocket(wsURL);
      ws.binaryType = 'arraybuffer';

      ws.onmessage = (ev) => {
        if (disposed) return;
        if (typeof ev.data === 'string') {
          try {
            const msg = JSON.parse(ev.data);
            if (msg.type === 'mse' && typeof msg.value === 'string') {
              pendingMime = msg.value;
              if (initSourceBuffer(pendingMime)) {
                status = 'playing';
                void videoEl?.play().catch(() => {});
              }
            } else if (msg.type === 'error') {
              status = 'error';
              errorText = msg.value || 'Помилка MSE-потоку';
            }
          } catch {
            // ignore non-json message
          }
          return;
        }

        if (ev.data instanceof ArrayBuffer) {
          queue.push(ev.data);
          if (queue.length > 120) {
            queue.splice(0, queue.length - 60);
          }
          flushQueue();
        }
      };

      ws.onerror = () => {
        if (!disposed) {
          status = 'error';
          errorText = 'Помилка WebSocket MSE';
        }
      };

      ws.onclose = () => {
        if (!disposed && status !== 'error') {
          status = 'error';
          errorText = 'З’єднання перервано';
        }
      };
    };

    const startWebRTC = async () => {
      if (disposed || !videoEl) return;
      status = 'connecting';
      activeProto = 'webrtc';
      errorText = '';

      try {
        pc = new RTCPeerConnection({
          iceServers: [{ urls: 'stun:stun.cloudflare.com:3478' }],
        });

        const mediaStream = new MediaStream();
        videoEl.srcObject = mediaStream;

        pc.ontrack = (event) => {
          if (disposed) return;
          mediaStream.addTrack(event.track);
          status = 'playing';
          void videoEl?.play().catch(() => {});
        };

        pc.onconnectionstatechange = () => {
          if (!pc || disposed) return;
          if (pc.connectionState === 'failed' || pc.connectionState === 'disconnected') {
            if (mode === 'auto') {
              pc.close();
              pc = null;
              startMSE();
            } else {
              status = 'error';
              errorText = `WebRTC: ${pc.connectionState}`;
            }
          }
        };

        pc.addTransceiver('video', { direction: 'recvonly' });
        pc.addTransceiver('audio', { direction: 'recvonly' });

        const offer = await pc.createOffer();
        await pc.setLocalDescription(offer);

        const res = await fetch(buildWebRTCURL(dev.id, ch.channel_no, str), {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ type: 'offer', sdp: offer.sdp }),
          signal: abortCtrl.signal,
        });

        if (!res.ok) {
          const errJson = await res.json().catch(() => ({}));
          throw new Error(errJson.error || `HTTP ${res.status}`);
        }

        const answer = await res.json();
        if (disposed || !pc) return;
        await pc.setRemoteDescription({ type: 'answer', sdp: answer.sdp });

        if (mode === 'auto') {
          connectTimer = window.setTimeout(() => {
            if (!disposed && status !== 'playing' && pc) {
              pc.close();
              pc = null;
              startMSE();
            }
          }, 5000);
        }
      } catch (err) {
        if (disposed) return;
        if (pc) {
          pc.close();
          pc = null;
        }
        if (mode === 'auto') {
          startMSE();
        } else {
          status = 'error';
          errorText = err instanceof Error ? err.message : 'Помилка WebRTC';
        }
      }
    };

    if (mode === 'mse') {
      startMSE();
    } else {
      void startWebRTC();
    }

    return cleanup;
  });

  function toggleMute(e: MouseEvent) {
    e.stopPropagation();
    muted = !muted;
    if (videoEl) {
      videoEl.muted = muted;
    }
  }

  function toggleFullscreen(e: MouseEvent) {
    e.stopPropagation();
    if (!tileEl) return;
    if (document.fullscreenElement === tileEl) {
      void document.exitFullscreen();
    } else {
      void tileEl.requestFullscreen();
    }
  }

  function toggleStream(e: MouseEvent) {
    e.stopPropagation();
    onChangeStream(stream === 'main' ? 'sub' : 'main');
  }
</script>

<!-- svelte-ignore a11y_no_static_element_interactions -->
<div
  bind:this={tileEl}
  class="video-tile"
  class:selected
  onclick={onSelect}
  ondblclick={onDoubleClickTile}
  onkeydown={(e) => {
    if (e.target === tileEl && (e.key === 'Enter' || e.key === ' ')) {
      e.preventDefault();
      onSelect();
    }
  }}
>
  {#if device && channel}
    <video bind:this={videoEl} autoplay playsinline {muted}></video>

    <div class="tile-overlay-top">
      <span class="tile-label">
        <strong>{channel.name}</strong>
        <span class="mono">#{channel.channel_no}</span>
      </span>

      <div class="tile-badges">
        {#if activeProto}
          <span class="badge" class:badge-ok={status === 'playing'}>{activeProto}</span>
        {/if}
        <button type="button" class="chip-btn" onclick={toggleStream} title="Перемкнути Main / Sub потік">
          {stream.toUpperCase()}
        </button>
        <button type="button" class="chip-btn" onclick={toggleMute} title={muted ? 'Увімкнути звук' : 'Вимкнути звук'}>
          {muted ? '🔇' : '🔊'}
        </button>
        <button type="button" class="chip-btn" onclick={toggleFullscreen} title="Повноекранний режим">
          ⛶
        </button>
        <button
          type="button"
          class="chip-btn"
          onclick={(e) => {
            e.stopPropagation();
            onClear();
          }}
          title="Закрити камеру"
        >
          ✕
        </button>
      </div>
    </div>

    {#if status === 'connecting'}
      <div class="tile-status">Підключення потоку...</div>
    {:else if status === 'error'}
      <div class="tile-status tile-status-err">
        <span>{errorText || 'Немає сигналу'}</span>
        <button
          type="button"
          class="btn btn-sm"
          onclick={(e) => {
            e.stopPropagation();
            retryTick += 1;
          }}
        >
          Повторити
        </button>
      </div>
    {/if}
  {:else}
    <div class="tile-empty">
      <span class="mono">Слот {slotIndex + 1}</span>
      <span class="tile-hint">Оберіть канал ліворуч</span>
    </div>
  {/if}
</div>

<style>
  .video-tile {
    position: relative;
    background: #06080b;
    border: 1px solid var(--border);
    border-radius: 6px;
    overflow: hidden;
    aspect-ratio: 16 / 9;
    min-inline-size: 0;
    min-block-size: 0;
    display: flex;
    align-items: center;
    justify-content: center;
    cursor: pointer;
  }

  .video-tile.selected {
    border-color: var(--accent);
    box-shadow: inset 0 0 0 1px var(--accent);
  }

  video {
    display: block;
    inline-size: 100%;
    block-size: 100%;
    object-fit: contain;
    background: #000;
  }

  .tile-overlay-top {
    position: absolute;
    inset-block-start: 0;
    inset-inline: 0;
    display: flex;
    justify-content: space-between;
    align-items: center;
    gap: 0.4rem;
    padding: 0.35rem 0.5rem;
    background: linear-gradient(to bottom, rgb(0 0 0 / 0.78), rgb(0 0 0 / 0));
    font-size: 0.78rem;
  }

  .tile-label {
    display: flex;
    align-items: center;
    gap: 0.35rem;
    min-inline-size: 0;
    overflow: hidden;
    white-space: nowrap;
    text-overflow: ellipsis;
  }

  .tile-badges {
    display: flex;
    align-items: center;
    gap: 0.25rem;
    flex-shrink: 0;
  }

  .chip-btn {
    background: rgb(19 25 34 / 0.85);
    border: 1px solid var(--border);
    border-radius: 4px;
    color: var(--text-primary);
    padding: 0.12rem 0.4rem;
    font-size: 0.72rem;
    line-height: 1.2;
  }

  .chip-btn:hover {
    background: var(--bg-hover);
  }

  .tile-status {
    position: absolute;
    inset-block-end: 0.5rem;
    inset-inline-start: 0.5rem;
    background: rgb(11 15 20 / 0.85);
    border: 1px solid var(--border);
    border-radius: 6px;
    padding: 0.35rem 0.6rem;
    font-size: 0.78rem;
    color: var(--text-secondary);
    display: flex;
    align-items: center;
    gap: 0.5rem;
  }

  .tile-status-err {
    border-color: rgb(239 68 68 / 0.5);
    color: #fecaca;
  }

  .tile-empty {
    display: flex;
    flex-direction: column;
    align-items: center;
    gap: 0.25rem;
    color: var(--text-secondary);
    font-size: 0.85rem;
  }

  .tile-hint {
    font-size: 0.75rem;
    opacity: 0.75;
  }
</style>
