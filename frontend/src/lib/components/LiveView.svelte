<script lang="ts">
  import type { Channel, Device, LiveSlot, StreamKind, TransportMode } from '../types';
  import VideoTile from './VideoTile.svelte';

  interface Props {
    devices: Device[];
    channelsByDevice: Record<number, Channel[]>;
    onGoDevices: () => void;
  }

  let { devices, channelsByDevice, onGoDevices }: Props = $props();

  let gridCount = $state<1 | 4 | 9 | 16>(4);
  let savedGridCount = $state<1 | 4 | 9 | 16>(4);
  let selectedSlot = $state(0);
  let defaultStream = $state<StreamKind>('sub');
  let transportMode = $state<TransportMode>('auto');
  let slots = $state<LiveSlot[]>(createEmptySlots(16));

  function createEmptySlots(count: number): LiveSlot[] {
    return Array.from({ length: count }, (_, idx) => ({
      slotIndex: idx,
      device: null,
      channel: null,
      stream: 'sub',
      transport: 'auto',
    }));
  }

  const gridCols = $derived(
    gridCount === 1 ? 1 : gridCount === 4 ? 2 : gridCount === 9 ? 3 : 4,
  );

  const visibleSlots = $derived(slots.slice(0, gridCount));

  function assignChannel(device: Device, channel: Channel) {
    const targetIdx = selectedSlot < gridCount ? selectedSlot : 0;
    const next = [...slots];
    next[targetIdx] = {
      slotIndex: targetIdx,
      device,
      channel,
      stream: gridCount === 1 ? 'main' : defaultStream,
      transport: transportMode,
    };
    slots = next;

    if (gridCount > 1) {
      selectedSlot = (targetIdx + 1) % gridCount;
    }
  }

  function fillGrid() {
    const allPairs: Array<{ device: Device; channel: Channel }> = [];
    for (const dev of devices) {
      const chs = (channelsByDevice[dev.id] ?? []).filter((c) => c.enabled);
      for (const ch of chs) {
        allPairs.push({ device: dev, channel: ch });
      }
    }

    const next = [...slots];
    for (let i = 0; i < gridCount; i++) {
      const pair = allPairs[i];
      if (pair) {
        next[i] = {
          slotIndex: i,
          device: pair.device,
          channel: pair.channel,
          stream: gridCount === 1 ? 'main' : defaultStream,
          transport: transportMode,
        };
      }
    }
    slots = next;
  }

  function clearAll() {
    slots = createEmptySlots(16);
    selectedSlot = 0;
  }

  function updateSlotStream(idx: number, stream: StreamKind) {
    const next = [...slots];
    next[idx] = { ...next[idx], stream };
    slots = next;
  }

  function clearSlot(idx: number) {
    const next = [...slots];
    next[idx] = {
      slotIndex: idx,
      device: null,
      channel: null,
      stream: defaultStream,
      transport: transportMode,
    };
    slots = next;
  }

  function handleDoubleClickTile(idx: number) {
    if (gridCount !== 1) {
      savedGridCount = gridCount;
      const next = [...slots];
      const clicked = next[idx];
      next[idx] = next[0];
      next[0] = { ...clicked, slotIndex: 0 };
      next[idx] = { ...next[idx], slotIndex: idx };
      slots = next;
      gridCount = 1;
      selectedSlot = 0;
    } else {
      gridCount = savedGridCount;
    }
  }

  function setTransportAll(mode: TransportMode) {
    transportMode = mode;
    slots = slots.map((s) => ({ ...s, transport: mode }));
  }
</script>

<div class="live-layout">
  <aside class="sidebar">
    <div class="sidebar-header">
      <span>Камери</span>
      <button type="button" class="btn btn-sm" onclick={fillGrid} disabled={devices.length === 0}>
        Заповнити сітку
      </button>
    </div>

    {#if devices.length === 0}
      <div class="sidebar-empty">
        <p>Немає підключених DVR/NVR.</p>
        <button type="button" class="btn btn-primary btn-sm" onclick={onGoDevices}>
          Додати пристрій
        </button>
      </div>
    {:else}
      <div class="sidebar-scroll">
        {#each devices as dev (dev.id)}
          {@const chs = channelsByDevice[dev.id] ?? []}
          <div class="dev-group">
            <div class="dev-group-title">
              <span>{dev.name}</span>
              <span class="badge">{chs.length}</span>
            </div>
            {#if chs.length === 0}
              <div class="no-channels">Канали не синхронізовано</div>
            {:else}
              <ul class="ch-list">
                {#each chs as ch (ch.id)}
                  <li>
                    <button
                      type="button"
                      class="ch-btn"
                      class:disabled-ch={!ch.enabled}
                      onclick={() => assignChannel(dev, ch)}
                    >
                      <span class="mono ch-no">{ch.channel_no}</span>
                      <span class="ch-name">{ch.name}</span>
                    </button>
                  </li>
                {/each}
              </ul>
            {/if}
          </div>
        {/each}
      </div>
    {/if}
  </aside>

  <section class="stage">
    <div class="toolbar">
      <div class="toolbar-group">
        <span class="toolbar-label">Сітка:</span>
        {#each [1, 4, 9, 16] as count (count)}
          <button
            type="button"
            class="btn btn-sm"
            class:btn-primary={gridCount === count}
            onclick={() => {
              gridCount = count as 1 | 4 | 9 | 16;
              if (selectedSlot >= gridCount) selectedSlot = 0;
            }}
          >
            {count}
          </button>
        {/each}
      </div>

      <div class="toolbar-group">
        <span class="toolbar-label">Потік:</span>
        <button
          type="button"
          class="btn btn-sm"
          class:btn-primary={defaultStream === 'main'}
          onclick={() => (defaultStream = 'main')}
        >
          Main
        </button>
        <button
          type="button"
          class="btn btn-sm"
          class:btn-primary={defaultStream === 'sub'}
          onclick={() => (defaultStream = 'sub')}
        >
          Sub
        </button>
      </div>

      <div class="toolbar-group">
        <span class="toolbar-label">Протокол:</span>
        {#each ['auto', 'webrtc', 'mse'] as mode (mode)}
          <button
            type="button"
            class="btn btn-sm"
            class:btn-primary={transportMode === mode}
            onclick={() => setTransportAll(mode as TransportMode)}
          >
            {mode.toUpperCase()}
          </button>
        {/each}
      </div>

      <button type="button" class="btn btn-sm btn-danger" onclick={clearAll}>Очистити</button>
    </div>

    <div class="video-grid" style={`--cols: ${gridCols};`}>
      {#each visibleSlots as slot (slot.slotIndex)}
        <VideoTile
          slotIndex={slot.slotIndex}
          device={slot.device}
          channel={slot.channel}
          stream={slot.stream}
          transport={slot.transport}
          selected={selectedSlot === slot.slotIndex}
          onSelect={() => (selectedSlot = slot.slotIndex)}
          onChangeStream={(st) => updateSlotStream(slot.slotIndex, st)}
          onClear={() => clearSlot(slot.slotIndex)}
          onDoubleClickTile={() => handleDoubleClickTile(slot.slotIndex)}
        />
      {/each}
    </div>
  </section>
</div>

<style>
  .live-layout {
    display: grid;
    grid-template-columns: 270px minmax(0, 1fr);
    flex: 1;
    min-block-size: 0;
  }

  @media (max-width: 900px) {
    .live-layout {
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
    display: flex;
    justify-content: space-between;
    align-items: center;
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

  .sidebar-scroll {
    padding: 0.6rem;
    overflow-y: auto;
    overscroll-behavior: contain;
    display: flex;
    flex-direction: column;
    gap: 0.75rem;
    max-block-size: calc(100dvh - 105px);
  }

  .dev-group-title {
    display: flex;
    justify-content: space-between;
    align-items: center;
    font-size: 0.82rem;
    font-weight: 600;
    color: var(--text-secondary);
    padding: 0.2rem 0.35rem;
  }

  .no-channels {
    font-size: 0.78rem;
    color: var(--text-secondary);
    padding: 0.25rem 0.35rem;
  }

  .ch-list {
    list-style: none;
    margin: 0.2rem 0 0;
    padding: 0;
    display: flex;
    flex-direction: column;
    gap: 0.2rem;
  }

  .ch-btn {
    width: 100%;
    display: flex;
    align-items: center;
    gap: 0.5rem;
    padding: 0.4rem 0.5rem;
    border-radius: 6px;
    border: 1px solid transparent;
    background: transparent;
    text-align: start;
    font-size: 0.83rem;
  }

  .ch-btn:hover {
    background: var(--bg-elevated);
    border-color: var(--border);
  }

  .ch-btn.disabled-ch {
    opacity: 0.5;
  }

  .ch-no {
    color: var(--text-secondary);
    min-inline-size: 1.5rem;
  }

  .ch-name {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .stage {
    padding: 0.75rem;
    display: flex;
    flex-direction: column;
    gap: 0.75rem;
    min-inline-size: 0;
  }

  .toolbar {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 0.85rem;
    background: var(--bg-panel);
    border: 1px solid var(--border);
    border-radius: 8px;
    padding: 0.5rem 0.75rem;
  }

  .toolbar-group {
    display: flex;
    align-items: center;
    gap: 0.3rem;
  }

  .toolbar-label {
    font-size: 0.8rem;
    color: var(--text-secondary);
    margin-inline-end: 0.15rem;
  }

  .video-grid {
    display: grid;
    grid-template-columns: repeat(var(--cols, 2), minmax(0, 1fr));
    gap: 0.5rem;
    align-content: start;
  }
</style>
