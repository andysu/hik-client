<script lang="ts">
  import { onMount } from 'svelte';
  import { api } from './lib/api';
  import AlertsView from './lib/components/AlertsView.svelte';
  import DevicesView from './lib/components/DevicesView.svelte';
  import LiveView from './lib/components/LiveView.svelte';
  import PlaybackView from './lib/components/PlaybackView.svelte';
  import type { Channel, Device } from './lib/types';

  type Tab = 'live' | 'playback' | 'alerts' | 'devices';

  let activeTab = $state<Tab>('live');
  let devices = $state<Device[]>([]);
  let channelsByDevice = $state<Record<number, Channel[]>>({});
  let loadError = $state('');

  async function refreshAll() {
    try {
      const list = await api.listDevices();
      devices = list;

      const entries = await Promise.all(
        list.map(async (d) => {
          try {
            const chs = await api.listChannels(d.id);
            return [d.id, chs] as const;
          } catch {
            return [d.id, [] as Channel[]] as const;
          }
        }),
      );
      channelsByDevice = Object.fromEntries(entries);
      loadError = '';
    } catch (err) {
      loadError = err instanceof Error ? err.message : 'Помилка підключення до бекенду';
    }
  }

  onMount(() => {
    void refreshAll();
  });
</script>

<header class="topbar">
  <div class="brand">
    <span class="brand-dot"></span>
    <strong>hik-client</strong>
  </div>

  <nav class="nav-tabs" aria-label="Основна навігація">
    <button
      type="button"
      class="nav-tab"
      class:active={activeTab === 'live'}
      onclick={() => (activeTab = 'live')}
    >
      Live View
    </button>
    <button
      type="button"
      class="nav-tab"
      class:active={activeTab === 'playback'}
      onclick={() => (activeTab = 'playback')}
    >
      Архів
    </button>
    <button
      type="button"
      class="nav-tab"
      class:active={activeTab === 'alerts'}
      onclick={() => (activeTab = 'alerts')}
    >
      Події
    </button>
    <button
      type="button"
      class="nav-tab"
      class:active={activeTab === 'devices'}
      onclick={() => (activeTab = 'devices')}
    >
      Пристрої ({devices.length})
    </button>
  </nav>
</header>

{#if loadError}
  <div class="global-error">
    <span>Помилка API: {loadError}</span>
    <button type="button" class="btn btn-sm" onclick={refreshAll}>Повторити</button>
  </div>
{/if}

<main class="main-container">
  {#if activeTab === 'live'}
    <LiveView
      {devices}
      {channelsByDevice}
      onGoDevices={() => (activeTab = 'devices')}
    />
  {:else if activeTab === 'playback'}
    <PlaybackView
      {devices}
      {channelsByDevice}
      onGoDevices={() => (activeTab = 'devices')}
    />
  {:else if activeTab === 'alerts'}
    <AlertsView
      {devices}
      onGoDevices={() => (activeTab = 'devices')}
    />
  {:else}
    <DevicesView
      {devices}
      {channelsByDevice}
      onRefresh={refreshAll}
    />
  {/if}
</main>

<style>
  .topbar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 1rem;
    padding: 0.6rem 1rem;
    background: var(--bg-panel);
    border-bottom: 1px solid var(--border);
  }

  .brand {
    display: flex;
    align-items: center;
    gap: 0.5rem;
    font-size: 1rem;
  }

  .brand-dot {
    inline-size: 0.6rem;
    block-size: 0.6rem;
    border-radius: 999px;
    background: var(--success);
  }

  .nav-tabs {
    display: flex;
    gap: 0.35rem;
  }

  .nav-tab {
    background: transparent;
    border: 1px solid transparent;
    border-radius: 6px;
    padding: 0.35rem 0.75rem;
    font-size: 0.875rem;
    color: var(--text-secondary);
  }

  .nav-tab:hover {
    color: var(--text-primary);
    background: var(--bg-elevated);
  }

  .nav-tab.active {
    color: var(--text-primary);
    background: var(--bg-elevated);
    border-color: var(--border);
  }

  .global-error {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 0.75rem;
    padding: 0.5rem 1rem;
    background: rgb(239 68 68 / 0.14);
    border-bottom: 1px solid rgb(239 68 68 / 0.35);
    color: #fecaca;
    font-size: 0.85rem;
  }

  .main-container {
    display: flex;
    flex-direction: column;
    flex: 1;
    min-block-size: 0;
  }
</style>
