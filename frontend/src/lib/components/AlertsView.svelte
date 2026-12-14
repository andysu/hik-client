<script lang="ts">
  import type { AlertEvent, Device } from '../types';

  interface Props {
    devices: Device[];
    onGoDevices: () => void;
  }

  let { devices, onGoDevices }: Props = $props();

  let selectedDeviceId = $state<string>('all');
  let activeOnly = $state(true);
  let listening = $state(true);
  let connected = $state(false);
  let streamError = $state('');
  let events = $state<AlertEvent[]>([]);

  const eventLabels: Record<string, string> = {
    VMD: 'Рух (VMD)',
    linedetection: 'Перетин лінії',
    fielddetection: 'Вторгнення в зону',
    videoloss: 'Втрата сигналу',
    shelteralarm: 'Закриття камери',
    diskfull: 'Диск заповнено',
    io: 'Тривожний вхід',
    connection_error: 'Помилка з’єднання',
  };

  function formatEventType(t: string): string {
    return eventLabels[t] ?? t;
  }

  function formatTime(raw: string): string {
    const d = new Date(raw);
    if (Number.isNaN(d.getTime())) return raw;
    return d.toLocaleTimeString('uk-UA');
  }

  $effect(() => {
    const devFilter = selectedDeviceId;
    const enabled = listening;

    if (!enabled || devices.length === 0) {
      connected = false;
      return;
    }

    const params = new URLSearchParams();
    if (devFilter !== 'all') {
      params.set('device_id', devFilter);
    }
    const qs = params.toString();
    const url = `/api/alerts/stream${qs ? `?${qs}` : ''}`;

    const es = new EventSource(url);
    streamError = '';

    es.onopen = () => {
      connected = true;
      streamError = '';
    };

    es.addEventListener('alert', (e) => {
      try {
        const ev = JSON.parse((e as MessageEvent).data) as AlertEvent;
        events = [ev, ...events].slice(0, 200);
      } catch {
        // ignore malformed event payload
      }
    });

    es.onerror = () => {
      connected = false;
      streamError = 'Потік подій перервано (автоперепідключення...)';
    };

    return () => {
      connected = false;
      es.close();
    };
  });

  const visibleEvents = $derived(
    activeOnly ? events.filter((e) => e.event_state === 'active') : events,
  );
</script>

<section class="alerts-page">
  <header class="page-header">
    <div>
      <h1>Стрічка подій та тривог</h1>
      <p class="subtitle">Потоковий прийом тривог через ISAPI alertStream (рух, перетин лінії, втрата сигналу).</p>
    </div>

    <div class="header-actions">
      <span class="badge" class:badge-ok={connected} class:badge-warn={!connected}>
        {connected ? 'Онлайн' : listening ? 'Очікування' : 'Пауза'}
      </span>

      <select bind:value={selectedDeviceId} class="select-input">
        <option value="all">Усі пристрої ({devices.length})</option>
        {#each devices as dev (dev.id)}
          <option value={String(dev.id)}>{dev.name}</option>
        {/each}
      </select>

      <label class="toggle-label">
        <input type="checkbox" bind:checked={activeOnly} />
        <span>Лише активні</span>
      </label>

      <button type="button" class="btn btn-sm" onclick={() => (listening = !listening)}>
        {listening ? 'Призупинити' : 'Відновити'}
      </button>

      <button type="button" class="btn btn-sm" onclick={() => (events = [])}>
        Очистити
      </button>
    </div>
  </header>

  {#if devices.length === 0}
    <div class="panel empty-state">
      <p>Немає підключених пристроїв для моніторингу.</p>
      <button type="button" class="btn btn-primary btn-sm" onclick={onGoDevices}>
        Додати пристрій
      </button>
    </div>
  {:else}
    {#if streamError}
      <div class="warn-box">{streamError}</div>
    {/if}

    <div class="panel table-panel">
      {#if visibleEvents.length === 0}
        <div class="empty-state">
          Подій поки немає. Очікування тривог від DVR/NVR...
        </div>
      {:else}
        <table class="events-table">
          <thead>
            <tr>
              <th>Час</th>
              <th>Пристрій</th>
              <th>Канал</th>
              <th>Тип події</th>
              <th>Стан</th>
              <th>Опис</th>
            </tr>
          </thead>
          <tbody>
            {#each visibleEvents as ev, i (`${ev.date_time}-${ev.device_id}-${ev.channel_id}-${i}`)}
              <tr>
                <td class="mono">{formatTime(ev.date_time)}</td>
                <td>{ev.device_name || `#${ev.device_id}`}</td>
                <td class="mono">{ev.channel_id > 0 ? `#${ev.channel_id}` : '—'}</td>
                <td>{formatEventType(ev.event_type)}</td>
                <td>
                  <span
                    class="badge"
                    class:badge-err={ev.event_state === 'active'}
                    class:badge-ok={ev.event_state !== 'active'}
                  >
                    {ev.event_state}
                  </span>
                </td>
                <td class="desc-cell">{ev.event_description || '—'}</td>
              </tr>
            {/each}
          </tbody>
        </table>
      {/if}
    </div>
  {/if}
</section>

<style>
  .alerts-page {
    padding: 1.25rem;
    display: flex;
    flex-direction: column;
    gap: 1rem;
    flex: 1;
    min-block-size: 0;
  }

  .page-header {
    display: flex;
    flex-wrap: wrap;
    justify-content: space-between;
    align-items: center;
    gap: 0.75rem;
  }

  .page-header h1 {
    margin: 0;
    font-size: 1.25rem;
  }

  .subtitle {
    margin: 0.2rem 0 0;
    color: var(--text-secondary);
    font-size: 0.875rem;
  }

  .header-actions {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 0.5rem;
  }

  .select-input {
    background: var(--bg-panel);
    border: 1px solid var(--border);
    border-radius: 6px;
    padding: 0.35rem 0.6rem;
    font-size: 0.85rem;
  }

  .toggle-label {
    display: inline-flex;
    align-items: center;
    gap: 0.35rem;
    font-size: 0.85rem;
    color: var(--text-secondary);
  }

  .warn-box {
    background: rgb(245 158 11 / 0.12);
    border: 1px solid rgb(245 158 11 / 0.4);
    color: #fde68a;
    border-radius: 6px;
    padding: 0.5rem 0.75rem;
    font-size: 0.85rem;
  }

  .panel {
    background: var(--bg-panel);
    border: 1px solid var(--border);
    border-radius: 8px;
    padding: 1rem;
  }

  .table-panel {
    overflow: auto;
    max-block-size: 72dvh;
    overscroll-behavior: contain;
  }

  .empty-state {
    color: var(--text-secondary);
    font-size: 0.875rem;
  }

  .events-table {
    width: 100%;
    border-collapse: collapse;
    font-size: 0.85rem;
  }

  .events-table th,
  .events-table td {
    text-align: start;
    padding: 0.5rem 0.6rem;
    border-bottom: 1px solid var(--border);
  }

  .events-table th {
    color: var(--text-secondary);
    font-weight: 500;
  }

  .desc-cell {
    color: var(--text-secondary);
    max-inline-size: 320px;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
</style>
