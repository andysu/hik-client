<script lang="ts">
  import {
    api,
    buildISAPIDownloadURL,
    buildPlaybackMP4ExportURL,
    buildPlaybackMSEURL,
    buildPlaybackWebRTCURL,
  } from '../api';
  import type { Channel, Device, RecordingSegment, TransportMode } from '../types';

  interface Props {
    devices: Device[];
    channelsByDevice: Record<number, Channel[]>;
    onGoDevices: () => void;
  }

  let { devices, channelsByDevice, onGoDevices }: Props = $props();

  let selectedDeviceId = $state<number | null>(null);
  let selectedChannelNo = $state<number>(1);
  let selectedDate = $state<string>(todayLocalDate());
  let transportMode = $state<TransportMode>('mse');

  let searching = $state(false);
  let searchError = $state('');
  let segments = $state<RecordingSegment[]>([]);
  let activeSegment = $state<RecordingSegment | null>(null);

  // Playback target window (ISO strings)
  let playStartISO = $state('');
  let playEndISO = $state('');
  let playTick = $state(0);

  // Export range (HH:MM:SS local time on selectedDate)
  let exportStartHMS = $state('00:00:00');
  let exportEndHMS = $state('00:05:00');

  // Video state
  let videoEl: HTMLVideoElement | undefined = $state();
  let playerBoxEl: HTMLDivElement | undefined = $state();
  let timelineEl: HTMLDivElement | undefined = $state();
  let playStatus = $state<'idle' | 'connecting' | 'playing' | 'paused' | 'error'>('idle');
  let playError = $state('');
  let muted = $state(true);
  let playbackRate = $state<number>(1);
  let hoverTimeLabel = $state('');
  let playheadPercent = $state<number | null>(null);

  function todayLocalDate(): string {
    const now = new Date();
    const y = now.getFullYear();
    const m = String(now.getMonth() + 1).padStart(2, '0');
    const d = String(now.getDate()).padStart(2, '0');
    return `${y}-${m}-${d}`;
  }

  const activeDevice = $derived(
    devices.find((d) => d.id === selectedDeviceId) ?? devices[0] ?? null,
  );

  const availableChannels = $derived(
    activeDevice ? (channelsByDevice[activeDevice.id] ?? []) : [],
  );

  $effect(() => {
    if (availableChannels.length > 0 && !availableChannels.some((c) => c.channel_no === selectedChannelNo)) {
      selectedChannelNo = availableChannels[0].channel_no;
    }
  });

  function dayBounds(dateStr: string): { dayStart: Date; dayEnd: Date } {
    const [y, m, d] = dateStr.split('-').map(Number);
    const dayStart = new Date(y, (m || 1) - 1, d || 1, 0, 0, 0, 0);
    const dayEnd = new Date(y, (m || 1) - 1, d || 1, 23, 59, 59, 999);
    return { dayStart, dayEnd };
  }

  function toHMS(date: Date): string {
    return [
      String(date.getHours()).padStart(2, '0'),
      String(date.getMinutes()).padStart(2, '0'),
      String(date.getSeconds()).padStart(2, '0'),
    ].join(':');
  }

  function parseDateAndHMS(dateStr: string, hms: string): Date {
    const [y, m, d] = dateStr.split('-').map(Number);
    const [hh, mm, ss] = hms.split(':').map(Number);
    return new Date(y, (m || 1) - 1, d || 1, hh || 0, mm || 0, ss || 0, 0);
  }

  function formatTimeRange(seg: RecordingSegment): string {
    const s = new Date(seg.start_time);
    const e = new Date(seg.end_time);
    return `${toHMS(s)} — ${toHMS(e)}`;
  }

  function segmentPositionStyle(seg: RecordingSegment): string {
    const { dayStart, dayEnd } = dayBounds(selectedDate);
    const totalMs = dayEnd.getTime() - dayStart.getTime();
    const sMs = Math.max(dayStart.getTime(), new Date(seg.start_time).getTime());
    const eMs = Math.min(dayEnd.getTime(), new Date(seg.end_time).getTime());
    if (eMs <= sMs || totalMs <= 0) return 'display:none;';
    const leftPct = ((sMs - dayStart.getTime()) / totalMs) * 100;
    const widthPct = Math.max(0.35, ((eMs - sMs) / totalMs) * 100);
    return `inset-inline-start: ${leftPct.toFixed(3)}%; inline-size: ${widthPct.toFixed(3)}%;`;
  }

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

  async function handleSearch() {
    if (!activeDevice) return;
    searching = true;
    searchError = '';
    segments = [];
    activeSegment = null;

    const { dayStart, dayEnd } = dayBounds(selectedDate);
    try {
      segments = await api.searchRecordings(
        activeDevice.id,
        selectedChannelNo,
        dayStart.toISOString(),
        dayEnd.toISOString(),
      );
    } catch (err) {
      searchError = err instanceof Error ? err.message : 'Помилка пошуку записів';
    } finally {
      searching = false;
    }
  }

  function startPlaybackWindow(start: Date, end: Date, seg: RecordingSegment | null = null) {
    activeSegment = seg;
    playStartISO = start.toISOString();
    playEndISO = end.toISOString();
    exportStartHMS = toHMS(start);
    exportEndHMS = toHMS(end);

    const { dayStart, dayEnd } = dayBounds(selectedDate);
    const totalMs = dayEnd.getTime() - dayStart.getTime();
    playheadPercent = Math.min(100, Math.max(0, ((start.getTime() - dayStart.getTime()) / totalMs) * 100));
    playTick += 1;
  }

  function playSegment(seg: RecordingSegment) {
    startPlaybackWindow(new Date(seg.start_time), new Date(seg.end_time), seg);
  }

  function handleTimelineClick(e: MouseEvent) {
    if (!timelineEl) return;
    const rect = timelineEl.getBoundingClientRect();
    const ratio = Math.min(1, Math.max(0, (e.clientX - rect.left) / rect.width));
    const { dayStart, dayEnd } = dayBounds(selectedDate);
    const totalMs = dayEnd.getTime() - dayStart.getTime();
    const clickedTime = new Date(dayStart.getTime() + ratio * totalMs);

    const matched = segments.find((seg) => {
      const s = new Date(seg.start_time).getTime();
      const en = new Date(seg.end_time).getTime();
      return clickedTime.getTime() >= s && clickedTime.getTime() <= en;
    });

    const endTime = matched ? new Date(matched.end_time) : dayEnd;
    startPlaybackWindow(clickedTime, endTime, matched ?? null);
  }

  function handleTimelineHover(e: MouseEvent) {
    if (!timelineEl) return;
    const rect = timelineEl.getBoundingClientRect();
    const ratio = Math.min(1, Math.max(0, (e.clientX - rect.left) / rect.width));
    const { dayStart, dayEnd } = dayBounds(selectedDate);
    const hoverTime = new Date(dayStart.getTime() + ratio * (dayEnd.getTime() - dayStart.getTime()));
    hoverTimeLabel = toHMS(hoverTime);
  }

  $effect(() => {
    const dev = activeDevice;
    const chNo = selectedChannelNo;
    const start = playStartISO;
    const end = playEndISO;
    const mode = transportMode;
    const _tick = playTick;

    if (!dev || !start || !end || !videoEl) {
      playStatus = 'idle';
      playError = '';
      return;
    }

    let disposed = false;
    let pc: RTCPeerConnection | null = null;
    let ws: WebSocket | null = null;
    let objectUrl: string | null = null;
    const abortCtrl = new AbortController();

    const cleanup = () => {
      disposed = true;
      abortCtrl.abort();
      if (pc) {
        pc.ontrack = null;
        pc.onconnectionstatechange = null;
        pc.close();
        pc = null;
      }
      if (ws) {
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
        playStatus = 'error';
        playError = 'Браузер не підтримує MSE';
        return;
      }

      playStatus = 'connecting';
      playError = '';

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
            playStatus = 'error';
            playError = err instanceof Error ? err.message : 'MSE error';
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
          playStatus = 'error';
          playError = `Непідтримуваний кодек: ${mime}`;
          ws?.close();
          return false;
        }
        sb = ms.addSourceBuffer(resolved);
        sb.mode = 'segments';
        sb.addEventListener('updateend', () => {
          if (videoEl && sb && !sb.updating && videoEl.buffered.length > 0) {
            const bufStart = videoEl.buffered.start(0);
            if (videoEl.currentTime - bufStart > 30) {
              try {
                sb.remove(bufStart, videoEl.currentTime - 10);
                return;
              } catch {
                // ignore trim error
              }
            }
          }
          flushQueue();
        });
        flushQueue();
        return true;
      };

      ms.addEventListener('sourceopen', () => {
        sourceOpened = true;
        if (pendingMime) initSourceBuffer(pendingMime);
      });

      ws = new WebSocket(buildPlaybackMSEURL(dev.id, chNo, start, end, supportedMSECodecs()));
      ws.binaryType = 'arraybuffer';

      ws.onmessage = (ev) => {
        if (disposed) return;
        if (typeof ev.data === 'string') {
          try {
            const msg = JSON.parse(ev.data);
            if (msg.type === 'mse' && typeof msg.value === 'string') {
              pendingMime = msg.value;
              if (initSourceBuffer(pendingMime)) {
                playStatus = 'playing';
                if (videoEl) {
                  videoEl.playbackRate = playbackRate;
                  void videoEl.play().catch(() => {});
                }
              }
            } else if (msg.type === 'error') {
              playStatus = 'error';
              playError = msg.value || 'Помилка архівного потоку';
            }
          } catch {
            // ignore
          }
          return;
        }
        if (ev.data instanceof ArrayBuffer) {
          queue.push(ev.data);
          flushQueue();
        }
      };

      ws.onerror = () => {
        if (!disposed) {
          playStatus = 'error';
          playError = 'Помилка WebSocket MSE';
        }
      };
    };

    const startWebRTC = async () => {
      if (disposed || !videoEl) return;
      playStatus = 'connecting';
      playError = '';

      try {
        pc = new RTCPeerConnection({
          iceServers: [{ urls: 'stun:stun.cloudflare.com:3478' }],
        });
        const mediaStream = new MediaStream();
        videoEl.srcObject = mediaStream;

        pc.ontrack = (event) => {
          if (disposed) return;
          mediaStream.addTrack(event.track);
          playStatus = 'playing';
          void videoEl?.play().catch(() => {});
        };

        pc.addTransceiver('video', { direction: 'recvonly' });
        pc.addTransceiver('audio', { direction: 'recvonly' });

        const offer = await pc.createOffer();
        await pc.setLocalDescription(offer);

        const res = await fetch(buildPlaybackWebRTCURL(dev.id, chNo, start, end), {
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
      } catch (err) {
        if (disposed) return;
        if (mode === 'auto') {
          startMSE();
        } else {
          playStatus = 'error';
          playError = err instanceof Error ? err.message : 'Помилка WebRTC Playback';
        }
      }
    };

    if (mode === 'webrtc') {
      void startWebRTC();
    } else {
      startMSE();
    }

    return cleanup;
  });

  function togglePlayPause() {
    if (!videoEl) return;
    if (videoEl.paused) {
      void videoEl.play();
      playStatus = 'playing';
    } else {
      videoEl.pause();
      playStatus = 'paused';
    }
  }

  function changeRate(rate: number) {
    playbackRate = rate;
    if (videoEl) {
      videoEl.playbackRate = rate;
    }
  }

  function toggleMute() {
    muted = !muted;
    if (videoEl) {
      videoEl.muted = muted;
    }
  }

  function toggleFullscreen() {
    if (!playerBoxEl) return;
    if (document.fullscreenElement === playerBoxEl) {
      void document.exitFullscreen();
    } else {
      void playerBoxEl.requestFullscreen();
    }
  }

  const exportMP4Href = $derived.by(() => {
    if (!activeDevice) return '#';
    const start = parseDateAndHMS(selectedDate, exportStartHMS);
    const end = parseDateAndHMS(selectedDate, exportEndHMS);
    if (!(end > start)) return '#';
    const fname = `ch${selectedChannelNo}_${selectedDate}_${exportStartHMS.replaceAll(':', '')}.mp4`;
    return buildPlaybackMP4ExportURL(
      activeDevice.id,
      selectedChannelNo,
      start.toISOString(),
      end.toISOString(),
      fname,
    );
  });

  const exportISAPIHref = $derived.by(() => {
    if (!activeDevice || !activeSegment?.playback_uri) return '';
    const fname = `ch${selectedChannelNo}_${selectedDate}_isapi.mp4`;
    return buildISAPIDownloadURL(activeDevice.id, activeSegment.playback_uri, fname);
  });
</script>

<div class="playback-layout">
  <aside class="sidebar">
    <div class="sidebar-header">Пошук архіву</div>

    {#if devices.length === 0}
      <div class="sidebar-empty">
        <p>Немає підключених пристроїв.</p>
        <button type="button" class="btn btn-primary btn-sm" onclick={onGoDevices}>
          Додати пристрій
        </button>
      </div>
    {:else}
      <div class="search-form">
        <label>
          <span>Пристрій</span>
          <select
            value={activeDevice?.id ?? ''}
            onchange={(e) => {
              selectedDeviceId = Number((e.currentTarget as HTMLSelectElement).value);
              segments = [];
            }}
          >
            {#each devices as dev (dev.id)}
              <option value={dev.id}>{dev.name}</option>
            {/each}
          </select>
        </label>

        <label>
          <span>Канал</span>
          <select bind:value={selectedChannelNo}>
            {#if availableChannels.length === 0}
              <option value={1}>Канал 1</option>
            {:else}
              {#each availableChannels as ch (ch.id)}
                <option value={ch.channel_no}>#{ch.channel_no} {ch.name}</option>
              {/each}
            {/if}
          </select>
        </label>

        <label>
          <span>Дата</span>
          <input type="date" bind:value={selectedDate} />
        </label>

        <button type="button" class="btn btn-primary" disabled={searching} onclick={handleSearch}>
          {searching ? 'Пошук...' : 'Знайти записи'}
        </button>

        {#if searchError}
          <div class="err-box">{searchError}</div>
        {/if}
      </div>

      <div class="segments-header">Знайдено фрагментів: {segments.length}</div>
      <ul class="segment-list">
        {#each segments as seg, idx (seg.playback_uri + idx)}
          <li>
            <button
              type="button"
              class="segment-btn"
              class:active={activeSegment === seg}
              onclick={() => playSegment(seg)}
            >
              <span class="mono">{formatTimeRange(seg)}</span>
              <span class="badge">Запис</span>
            </button>
          </li>
        {/each}
      </ul>
    {/if}
  </aside>

  <section class="playback-stage">
    <div class="player-box" bind:this={playerBoxEl}>
      {#if playStartISO}
        <video bind:this={videoEl} autoplay playsinline {muted}></video>
      {:else}
        <div class="player-placeholder">
          Знайдіть записи ліворуч та оберіть фрагмент або клікніть на таймлайн.
        </div>
      {/if}

      {#if playStatus === 'connecting'}
        <div class="player-badge">Завантаження архіву...</div>
      {:else if playStatus === 'error'}
        <div class="player-badge player-badge-err">{playError || 'Помилка відтворення'}</div>
      {/if}
    </div>

    <div class="controls-bar">
      <div class="controls-group">
        <button type="button" class="btn btn-sm" disabled={!playStartISO} onclick={togglePlayPause}>
          {playStatus === 'paused' ? '▶ Продовжити' : '⏸ Пауза'}
        </button>

        <span class="ctrl-label">Швидкість:</span>
        {#each [0.5, 1, 2, 4] as rate (rate)}
          <button
            type="button"
            class="btn btn-sm"
            class:btn-primary={playbackRate === rate}
            onclick={() => changeRate(rate)}
          >
            {rate}x
          </button>
        {/each}

        <button type="button" class="btn btn-sm" onclick={toggleMute}>
          {muted ? '🔇' : '🔊'}
        </button>
        <button type="button" class="btn btn-sm" onclick={toggleFullscreen}>⛶</button>
      </div>

      <div class="controls-group">
        <span class="ctrl-label">Протокол:</span>
        <button
          type="button"
          class="btn btn-sm"
          class:btn-primary={transportMode === 'mse'}
          onclick={() => (transportMode = 'mse')}
        >
          MSE
        </button>
        <button
          type="button"
          class="btn btn-sm"
          class:btn-primary={transportMode === 'webrtc'}
          onclick={() => (transportMode = 'webrtc')}
        >
          WebRTC
        </button>
      </div>
    </div>

    <div class="timeline-card">
      <div class="timeline-header">
        <span>Таймлайн ({selectedDate})</span>
        {#if hoverTimeLabel}
          <span class="mono">{hoverTimeLabel}</span>
        {/if}
      </div>

      <!-- svelte-ignore a11y_no_static_element_interactions -->
      <div
        bind:this={timelineEl}
        class="timeline-track"
        onclick={handleTimelineClick}
        onmousemove={handleTimelineHover}
        onmouseleave={() => (hoverTimeLabel = '')}
        onkeydown={() => {}}
      >
        {#each segments as seg, idx (seg.playback_uri + idx)}
          <div class="timeline-seg" style={segmentPositionStyle(seg)}></div>
        {/each}
        {#if playheadPercent !== null}
          <div class="timeline-playhead" style={`inset-inline-start: ${playheadPercent.toFixed(3)}%;`}></div>
        {/if}
      </div>

      <div class="timeline-hours mono">
        <span>00:00</span>
        <span>06:00</span>
        <span>12:00</span>
        <span>18:00</span>
        <span>24:00</span>
      </div>
    </div>

    <div class="export-card">
      <span class="export-title">Експорт MP4:</span>
      <label class="inline-field">
        <span>Від</span>
        <input type="text" class="mono" bind:value={exportStartHMS} placeholder="00:00:00" />
      </label>
      <label class="inline-field">
        <span>До</span>
        <input type="text" class="mono" bind:value={exportEndHMS} placeholder="00:05:00" />
      </label>
      <a
        class="btn btn-primary btn-sm"
        href={exportMP4Href}
        download
        aria-disabled={exportMP4Href === '#'}
      >
        Завантажити MP4
      </a>
      {#if exportISAPIHref}
        <a class="btn btn-sm" href={exportISAPIHref} download>Завантажити ISAPI</a>
      {/if}
    </div>
  </section>
</div>

<style>
  .playback-layout {
    display: grid;
    grid-template-columns: 290px minmax(0, 1fr);
    flex: 1;
    min-block-size: 0;
  }

  @media (max-width: 900px) {
    .playback-layout {
      grid-template-columns: minmax(0, 1fr);
    }
  }

  .sidebar {
    background: var(--bg-panel);
    border-inline-end: 1px solid var(--border);
    display: flex;
    flex-direction: column;
    min-block-size: 0;
  }

  .sidebar-header {
    padding: 0.75rem 0.9rem;
    border-bottom: 1px solid var(--border);
    font-weight: 600;
    font-size: 0.9rem;
  }

  .sidebar-empty {
    padding: 1rem;
    color: var(--text-secondary);
    font-size: 0.85rem;
  }

  .search-form {
    padding: 0.75rem;
    display: flex;
    flex-direction: column;
    gap: 0.65rem;
    border-bottom: 1px solid var(--border);
  }

  .search-form label {
    display: flex;
    flex-direction: column;
    gap: 0.25rem;
    font-size: 0.8rem;
    color: var(--text-secondary);
  }

  .search-form select,
  .search-form input {
    background: var(--bg-root);
    border: 1px solid var(--border);
    border-radius: 6px;
    padding: 0.4rem 0.55rem;
    color: var(--text-primary);
  }

  .err-box {
    font-size: 0.8rem;
    color: #fecaca;
    background: rgb(239 68 68 / 0.14);
    border: 1px solid rgb(239 68 68 / 0.35);
    border-radius: 6px;
    padding: 0.45rem 0.6rem;
  }

  .segments-header {
    padding: 0.55rem 0.75rem;
    font-size: 0.8rem;
    color: var(--text-secondary);
    border-bottom: 1px solid var(--border);
  }

  .segment-list {
    list-style: none;
    margin: 0;
    padding: 0.5rem;
    overflow-y: auto;
    overscroll-behavior: contain;
    display: flex;
    flex-direction: column;
    gap: 0.25rem;
    max-block-size: 45dvh;
  }

  .segment-btn {
    width: 100%;
    display: flex;
    justify-content: space-between;
    align-items: center;
    padding: 0.45rem 0.55rem;
    border-radius: 6px;
    border: 1px solid transparent;
    background: transparent;
    font-size: 0.8rem;
  }

  .segment-btn:hover,
  .segment-btn.active {
    background: var(--bg-elevated);
    border-color: var(--accent);
  }

  .playback-stage {
    padding: 0.75rem;
    display: flex;
    flex-direction: column;
    gap: 0.65rem;
    min-inline-size: 0;
  }

  .player-box {
    position: relative;
    background: #000;
    border: 1px solid var(--border);
    border-radius: 8px;
    aspect-ratio: 16 / 9;
    max-block-size: 56dvh;
    inline-size: 100%;
    overflow: hidden;
    display: flex;
    align-items: center;
    justify-content: center;
  }

  video {
    display: block;
    inline-size: 100%;
    block-size: 100%;
    object-fit: contain;
  }

  .player-placeholder {
    color: var(--text-secondary);
    font-size: 0.9rem;
    padding: 1rem;
    text-align: center;
  }

  .player-badge {
    position: absolute;
    inset-block-end: 0.65rem;
    inset-inline-start: 0.65rem;
    background: rgb(11 15 20 / 0.85);
    border: 1px solid var(--border);
    border-radius: 6px;
    padding: 0.35rem 0.6rem;
    font-size: 0.8rem;
  }

  .player-badge-err {
    border-color: rgb(239 68 68 / 0.5);
    color: #fecaca;
  }

  .controls-bar,
  .timeline-card,
  .export-card {
    background: var(--bg-panel);
    border: 1px solid var(--border);
    border-radius: 8px;
    padding: 0.55rem 0.75rem;
  }

  .controls-bar {
    display: flex;
    flex-wrap: wrap;
    justify-content: space-between;
    align-items: center;
    gap: 0.6rem;
  }

  .controls-group {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 0.35rem;
  }

  .ctrl-label {
    font-size: 0.8rem;
    color: var(--text-secondary);
    margin-inline-start: 0.25rem;
  }

  .timeline-header {
    display: flex;
    justify-content: space-between;
    font-size: 0.8rem;
    color: var(--text-secondary);
    margin-bottom: 0.4rem;
  }

  .timeline-track {
    position: relative;
    block-size: 26px;
    background: var(--bg-root);
    border: 1px solid var(--border);
    border-radius: 4px;
    cursor: pointer;
    overflow: hidden;
  }

  .timeline-seg {
    position: absolute;
    inset-block: 2px;
    background: rgb(34 197 94 / 0.55);
    border-radius: 2px;
  }

  .timeline-playhead {
    position: absolute;
    inset-block: 0;
    inline-size: 2px;
    background: var(--accent);
  }

  .timeline-hours {
    display: flex;
    justify-content: space-between;
    font-size: 0.72rem;
    color: var(--text-secondary);
    margin-top: 0.25rem;
  }

  .export-card {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 0.6rem;
  }

  .export-title {
    font-size: 0.85rem;
    font-weight: 600;
  }

  .inline-field {
    display: flex;
    align-items: center;
    gap: 0.35rem;
    font-size: 0.8rem;
    color: var(--text-secondary);
  }

  .inline-field input {
    inline-size: 6.2rem;
    background: var(--bg-root);
    border: 1px solid var(--border);
    border-radius: 6px;
    padding: 0.3rem 0.45rem;
    color: var(--text-primary);
  }
</style>
