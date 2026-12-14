<script lang="ts">
  import { onMount } from 'svelte';
  import { api } from '../api';
  import type { Channel, CloudAccount, Device, DeviceInfo, DeviceInput, DeviceType } from '../types';

  interface Props {
    devices: Device[];
    channelsByDevice: Record<number, Channel[]>;
    onRefresh: () => Promise<void>;
  }

  let { devices, channelsByDevice, onRefresh }: Props = $props();

  let selectedDeviceId = $state<number | null>(null);
  let deviceInfoMap = $state<Record<number, DeviceInfo>>({});
  let busyDeviceId = $state<number | null>(null);
  let statusMessage = $state<string>('');
  let errorMessage = $state<string>('');

  let dialogEl: HTMLDialogElement | undefined = $state();
  let nameInputEl: HTMLInputElement | undefined = $state();
  let editingId = $state<number | null>(null);
  let saving = $state(false);
  let formError = $state('');

  let formName = $state('');
  let formHost = $state('');
  let formHTTPPort = $state(80);
  let formRTSPPort = $state(554);
  let formUsername = $state('admin');
  let formPassword = $state('');
  let formUseHTTPS = $state(false);
  let formDeviceType = $state<DeviceType>('dvr');

  // Hik-Connect cloud state
  let cloudAccounts = $state<CloudAccount[]>([]);
  let cloudDialogEl: HTMLDialogElement | undefined = $state();
  let cloudAccountInput = $state('');
  let cloudPasswordInput = $state('');
  let cloudAuthCodeInput = $state('');
  let cloudSaving = $state(false);
  let cloudError = $state('');
  let cloudSyncUser = $state('admin');
  let cloudSyncPass = $state('');

  async function refreshCloudAccounts() {
    try {
      cloudAccounts = await api.listCloudAccounts();
    } catch {
      // ignore initial load error
    }
  }

  onMount(() => {
    void refreshCloudAccounts();
  });

  function openCloudDialog() {
    cloudError = '';
    cloudAuthCodeInput = '';
    cloudDialogEl?.showModal();
  }

  async function submitCloudLogin(e: SubmitEvent) {
    e.preventDefault();
    cloudSaving = true;
    cloudError = '';
    try {
      const acc = await api.hikConnectLogin(
        cloudAccountInput.trim(),
        cloudPasswordInput,
        cloudAuthCodeInput.trim(),
      );
      cloudDialogEl?.close();
      cloudPasswordInput = '';
      cloudAuthCodeInput = '';
      await refreshCloudAccounts();
      statusMessage = `Акаунт Hik-Connect «${acc.account}» підключено.`;
    } catch (err) {
      cloudError = err instanceof Error ? err.message : 'Помилка входу в Hik-Connect';
    } finally {
      cloudSaving = false;
    }
  }

  async function handleSyncCloud(acc: CloudAccount) {
    errorMessage = '';
    statusMessage = '';
    try {
      const synced = await api.syncCloudAccount(acc.id, cloudSyncUser.trim(), cloudSyncPass);
      await onRefresh();
      statusMessage = `Імпортовано пристроїв з Hik-Connect («${acc.account}»): ${synced.length}.`;
    } catch (err) {
      errorMessage = err instanceof Error ? err.message : 'Помилка синхронізації Hik-Connect';
    }
  }

  async function handleDeleteCloud(acc: CloudAccount) {
    if (!window.confirm(`Відключити акаунт Hik-Connect «${acc.account}»?`)) return;
    try {
      await api.deleteCloudAccount(acc.id);
      await refreshCloudAccounts();
      statusMessage = `Акаунт «${acc.account}» відключено.`;
    } catch (err) {
      errorMessage = err instanceof Error ? err.message : 'Помилка видалення акаунта';
    }
  }

  const selectedDevice = $derived(
    devices.find((d) => d.id === selectedDeviceId) ?? devices[0] ?? null,
  );

  const selectedChannels = $derived(
    selectedDevice ? (channelsByDevice[selectedDevice.id] ?? []) : [],
  );

  function openCreateDialog() {
    editingId = null;
    formName = '';
    formHost = '';
    formHTTPPort = 80;
    formRTSPPort = 554;
    formUsername = 'admin';
    formPassword = '';
    formUseHTTPS = false;
    formDeviceType = 'dvr';
    formError = '';
    dialogEl?.showModal();
    nameInputEl?.focus();
  }

  function openEditDialog(d: Device) {
    editingId = d.id;
    formName = d.name;
    formHost = d.host;
    formHTTPPort = d.http_port;
    formRTSPPort = d.rtsp_port;
    formUsername = d.username;
    formPassword = '';
    formUseHTTPS = d.use_https;
    formDeviceType = d.device_type;
    formError = '';
    dialogEl?.showModal();
    nameInputEl?.focus();
  }

  function closeDialog() {
    dialogEl?.close();
  }

  async function submitForm(e: SubmitEvent) {
    e.preventDefault();
    saving = true;
    formError = '';

    const payload: DeviceInput = {
      name: formName.trim(),
      host: formHost.trim(),
      http_port: Number(formHTTPPort) || (formUseHTTPS ? 443 : 80),
      rtsp_port: Number(formRTSPPort) || 554,
      username: formUsername.trim(),
      password: formPassword,
      use_https: formUseHTTPS,
      device_type: formDeviceType,
    };

    try {
      if (editingId === null) {
        const created = await api.createDevice(payload);
        selectedDeviceId = created.id;
        statusMessage = `Пристрій «${created.name}» додано.`;
      } else {
        const updated = await api.updateDevice(editingId, payload);
        selectedDeviceId = updated.id;
        statusMessage = `Пристрій «${updated.name}» оновлено.`;
      }
      errorMessage = '';
      dialogEl?.close();
      await onRefresh();
    } catch (err) {
      formError = err instanceof Error ? err.message : 'Помилка збереження';
    } finally {
      saving = false;
    }
  }

  async function handleCheckInfo(d: Device) {
    busyDeviceId = d.id;
    errorMessage = '';
    statusMessage = '';
    try {
      const info = await api.getDeviceInfo(d.id);
      deviceInfoMap = { ...deviceInfoMap, [d.id]: info };
      selectedDeviceId = d.id;
      statusMessage = `З'єднання з «${d.name}» успішне (${info.model || info.device_name}).`;
    } catch (err) {
      errorMessage = err instanceof Error ? err.message : 'Не вдалося отримати інформацію';
    } finally {
      busyDeviceId = null;
    }
  }

  async function handleSyncChannels(d: Device) {
    busyDeviceId = d.id;
    errorMessage = '';
    statusMessage = '';
    try {
      const channels = await api.syncChannels(d.id);
      selectedDeviceId = d.id;
      await onRefresh();
      statusMessage = `Синхронізовано каналів для «${d.name}»: ${channels.length}.`;
    } catch (err) {
      errorMessage = err instanceof Error ? err.message : 'Помилка синхронізації каналів';
    } finally {
      busyDeviceId = null;
    }
  }

  async function handleDelete(d: Device) {
    if (!window.confirm(`Видалити пристрій «${d.name}» та всі його канали?`)) {
      return;
    }
    busyDeviceId = d.id;
    errorMessage = '';
    statusMessage = '';
    try {
      await api.deleteDevice(d.id);
      if (selectedDeviceId === d.id) {
        selectedDeviceId = null;
      }
      await onRefresh();
      statusMessage = `Пристрій «${d.name}» видалено.`;
    } catch (err) {
      errorMessage = err instanceof Error ? err.message : 'Помилка видалення';
    } finally {
      busyDeviceId = null;
    }
  }
</script>

<section class="devices-page">
  <header class="page-header">
    <div>
      <h1>Пристрої Hikvision (DVR / NVR / IP-камери)</h1>
      <p class="subtitle">Додайте реєстратор, перевірте ISAPI-з'єднання та синхронізуйте список каналів.</p>
    </div>
    <div class="header-btns">
      <button type="button" class="btn" onclick={openCloudDialog}>Hik-Connect</button>
      <button type="button" class="btn btn-primary" onclick={openCreateDialog}>+ Додати пристрій</button>
    </div>
  </header>

  {#if cloudAccounts.length > 0}
    <div class="panel cloud-panel">
      <div class="cloud-header">
        <strong>Акаунти Hik-Connect ({cloudAccounts.length})</strong>
        <div class="cloud-creds">
          <input type="text" bind:value={cloudSyncUser} placeholder="Логін DVR (admin)" />
          <input type="password" bind:value={cloudSyncPass} placeholder="Пароль DVR (опц.)" />
        </div>
      </div>
      <div class="cloud-list">
        {#each cloudAccounts as acc (acc.id)}
          <div class="cloud-item">
            <div>
              <strong>{acc.account}</strong>
              <span class="mono cloud-url">{acc.base_url}</span>
            </div>
            <div class="device-actions">
              <button type="button" class="btn btn-sm btn-primary" onclick={() => handleSyncCloud(acc)}>
                Синхронізувати пристрої
              </button>
              <button type="button" class="btn btn-sm btn-danger" onclick={() => handleDeleteCloud(acc)}>
                Відключити
              </button>
            </div>
          </div>
        {/each}
      </div>
    </div>
  {/if}

  {#if statusMessage}
    <div class="alert alert-ok">{statusMessage}</div>
  {/if}
  {#if errorMessage}
    <div class="alert alert-err">{errorMessage}</div>
  {/if}

  <div class="devices-layout">
    <div class="panel">
      <div class="panel-title">Збережені пристрої ({devices.length})</div>
      {#if devices.length === 0}
        <div class="empty-state">
          Пристроїв ще немає. Натисніть «Додати пристрій», щоб підключити DVR або NVR.
        </div>
      {:else}
        <ul class="device-list">
          {#each devices as dev (dev.id)}
            {@const isSelected = selectedDevice?.id === dev.id}
            {@const info = deviceInfoMap[dev.id]}
            {@const chCount = (channelsByDevice[dev.id] ?? []).length}
            <li class="device-card" class:selected={isSelected}>
              <button
                type="button"
                class="device-select"
                onclick={() => (selectedDeviceId = dev.id)}
              >
                <div class="device-main">
                  <strong>{dev.name}</strong>
                  <span class="badge">{dev.device_type}</span>
                  {#if dev.source === 'hikconnect'}
                    <span class="badge badge-warn">Hik-Connect</span>
                  {/if}
                  {#if dev.use_https}
                    <span class="badge badge-ok">HTTPS</span>
                  {/if}
                </div>
                <div class="device-meta mono">
                  {dev.host}:{dev.http_port} · RTSP {dev.rtsp_port} · {chCount} кан.{dev.serial_no ? ` · SN ${dev.serial_no}` : ''}
                </div>
                {#if info}
                  <div class="device-info-line">
                    Модель: <span class="mono">{info.model}</span> · FW: <span class="mono">{info.firmware_version}</span>
                  </div>
                {/if}
              </button>

              <div class="device-actions">
                <button
                  type="button"
                  class="btn btn-sm"
                  disabled={busyDeviceId === dev.id}
                  onclick={() => handleCheckInfo(dev)}
                >
                  Перевірити
                </button>
                <button
                  type="button"
                  class="btn btn-sm btn-primary"
                  disabled={busyDeviceId === dev.id}
                  onclick={() => handleSyncChannels(dev)}
                >
                  Синхр. канали
                </button>
                <button
                  type="button"
                  class="btn btn-sm"
                  disabled={busyDeviceId === dev.id}
                  onclick={() => openEditDialog(dev)}
                >
                  Змінити
                </button>
                <button
                  type="button"
                  class="btn btn-sm btn-danger"
                  disabled={busyDeviceId === dev.id}
                  onclick={() => handleDelete(dev)}
                >
                  Видалити
                </button>
              </div>
            </li>
          {/each}
        </ul>
      {/if}
    </div>

    <div class="panel">
      <div class="panel-title">
        {#if selectedDevice}
          Канали: {selectedDevice.name} ({selectedChannels.length})
        {:else}
          Канали пристрою
        {/if}
      </div>

      {#if !selectedDevice}
        <div class="empty-state">Оберіть пристрій ліворуч.</div>
      {:else if selectedChannels.length === 0}
        <div class="empty-state">
          Канали ще не синхронізовані. Натисніть «Синхр. канали» на картці пристрою.
        </div>
      {:else}
        <div class="table-wrap">
          <table class="channels-table">
            <thead>
              <tr>
                <th>#</th>
                <th>Назва</th>
                <th>Стан</th>
                <th>Main / Sub ID</th>
              </tr>
            </thead>
            <tbody>
              {#each selectedChannels as ch (ch.id)}
                <tr>
                  <td class="mono">{ch.channel_no}</td>
                  <td>{ch.name}</td>
                  <td>
                    {#if ch.enabled}
                      <span class="badge badge-ok">Активний</span>
                    {:else}
                      <span class="badge badge-warn">Вимкнено</span>
                    {/if}
                  </td>
                  <td class="mono">{ch.main_stream_id} / {ch.sub_stream_id}</td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
      {/if}
    </div>
  </div>
</section>

<dialog bind:this={dialogEl} aria-labelledby="device-dialog-title">
  <h2 id="device-dialog-title" class="dialog-title">
    {editingId === null ? 'Новий пристрій Hikvision' : 'Редагування пристрою'}
  </h2>

  <form class="device-form" onsubmit={submitForm}>
    <label>
      <span>Назва</span>
      <input bind:this={nameInputEl} type="text" required bind:value={formName} placeholder="DVR Офіс" />
    </label>

    <div class="form-row">
      <label>
        <span>IP або домен</span>
        <input type="text" required bind:value={formHost} placeholder="192.168.1.64" />
      </label>
      <label>
        <span>Тип</span>
        <select bind:value={formDeviceType}>
          <option value="dvr">DVR</option>
          <option value="nvr">NVR</option>
          <option value="ipc">IP-камера</option>
        </select>
      </label>
    </div>

    <div class="form-row">
      <label>
        <span>HTTP/ISAPI порт</span>
        <input type="number" min="1" max="65535" bind:value={formHTTPPort} />
      </label>
      <label>
        <span>RTSP порт</span>
        <input type="number" min="1" max="65535" bind:value={formRTSPPort} />
      </label>
    </div>

    <div class="form-row">
      <label>
        <span>Логін</span>
        <input type="text" required bind:value={formUsername} />
      </label>
      <label>
        <span>Пароль {editingId !== null ? '(порожньо — без змін)' : ''}</span>
        <input
          type="password"
          required={editingId === null}
          bind:value={formPassword}
          placeholder={editingId !== null ? '••••••••' : ''}
        />
      </label>
    </div>

    <label class="checkbox-row">
      <input type="checkbox" bind:checked={formUseHTTPS} />
      <span>Використовувати HTTPS для ISAPI</span>
    </label>

    {#if formError}
      <div class="alert alert-err">{formError}</div>
    {/if}

    <div class="dialog-actions">
      <button type="button" class="btn" onclick={closeDialog}>Скасувати</button>
      <button type="submit" class="btn btn-primary" disabled={saving}>
        {saving ? 'Збереження...' : 'Зберегти'}
      </button>
    </div>
  </form>
</dialog>

<dialog bind:this={cloudDialogEl} aria-labelledby="cloud-dialog-title">
  <h2 id="cloud-dialog-title" class="dialog-title">Підключення Hik-Connect</h2>
  <form class="device-form" onsubmit={submitCloudLogin}>
    <label>
      <span>Email або телефон Hik-Connect</span>
      <input type="text" required bind:value={cloudAccountInput} placeholder="user@example.com" />
    </label>
    <label>
      <span>Пароль Hik-Connect</span>
      <input type="password" required bind:value={cloudPasswordInput} />
    </label>
    <label>
      <span>Код підтвердження / 2FA (якщо потрібно)</span>
      <input type="text" bind:value={cloudAuthCodeInput} placeholder="Опціонально" />
    </label>
    {#if cloudError}
      <div class="alert alert-err">{cloudError}</div>
    {/if}
    <div class="dialog-actions">
      <button type="button" class="btn" onclick={() => cloudDialogEl?.close()}>Скасувати</button>
      <button type="submit" class="btn btn-primary" disabled={cloudSaving}>
        {cloudSaving ? 'Вхід...' : 'Увійти'}
      </button>
    </div>
  </form>
</dialog>

<style>
  .devices-page {
    padding: 1.25rem;
    display: flex;
    flex-direction: column;
    gap: 1rem;
    flex: 1;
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

  .alert {
    padding: 0.65rem 0.9rem;
    border-radius: 6px;
    font-size: 0.875rem;
    border: 1px solid var(--border);
  }

  .alert-ok {
    background: rgb(34 197 94 / 0.1);
    border-color: rgb(34 197 94 / 0.35);
    color: #bbf7d0;
  }

  .alert-err {
    background: rgb(239 68 68 / 0.12);
    border-color: rgb(239 68 68 / 0.4);
    color: #fecaca;
  }

  .devices-layout {
    display: grid;
    grid-template-columns: minmax(0, 1.2fr) minmax(0, 1fr);
    gap: 1rem;
    align-items: start;
  }

  @media (max-width: 960px) {
    .devices-layout {
      grid-template-columns: minmax(0, 1fr);
    }
  }

  .panel {
    background: var(--bg-panel);
    border: 1px solid var(--border);
    border-radius: 8px;
    padding: 1rem;
    min-inline-size: 0;
  }

  .panel-title {
    font-weight: 600;
    font-size: 0.95rem;
    margin-bottom: 0.75rem;
  }

  .empty-state {
    color: var(--text-secondary);
    font-size: 0.875rem;
    padding: 1.25rem 0;
  }

  .device-list {
    list-style: none;
    margin: 0;
    padding: 0;
    display: flex;
    flex-direction: column;
    gap: 0.65rem;
  }

  .device-card {
    border: 1px solid var(--border);
    border-radius: 8px;
    background: var(--bg-root);
    padding: 0.75rem;
    display: flex;
    flex-direction: column;
    gap: 0.6rem;
  }

  .device-card.selected {
    border-color: var(--accent);
  }

  .device-select {
    background: transparent;
    border: 0;
    padding: 0;
    text-align: start;
    display: flex;
    flex-direction: column;
    gap: 0.25rem;
    width: 100%;
  }

  .device-main {
    display: flex;
    align-items: center;
    gap: 0.5rem;
    flex-wrap: wrap;
  }

  .device-meta,
  .device-info-line {
    font-size: 0.8rem;
    color: var(--text-secondary);
  }

  .device-actions {
    display: flex;
    flex-wrap: wrap;
    gap: 0.4rem;
  }

  .table-wrap {
    max-block-size: 65dvh;
    overflow: auto;
    overscroll-behavior: contain;
  }

  .channels-table {
    width: 100%;
    border-collapse: collapse;
    font-size: 0.85rem;
  }

  .channels-table th,
  .channels-table td {
    text-align: start;
    padding: 0.45rem 0.5rem;
    border-bottom: 1px solid var(--border);
  }

  .channels-table th {
    color: var(--text-secondary);
    font-weight: 500;
  }

  .dialog-title {
    margin: 0 0 1rem;
    font-size: 1.1rem;
  }

  .device-form {
    display: flex;
    flex-direction: column;
    gap: 0.8rem;
  }

  .device-form label {
    display: flex;
    flex-direction: column;
    gap: 0.3rem;
    font-size: 0.85rem;
    color: var(--text-secondary);
  }

  .device-form input[type='text'],
  .device-form input[type='password'],
  .device-form input[type='number'],
  .device-form select {
    background: var(--bg-root);
    border: 1px solid var(--border);
    border-radius: 6px;
    padding: 0.45rem 0.6rem;
    color: var(--text-primary);
  }

  .form-row {
    display: grid;
    grid-template-columns: 1fr 1fr;
    gap: 0.75rem;
  }

  .device-form label.checkbox-row {
    flex-direction: row;
    align-items: center;
    gap: 0.5rem;
    color: var(--text-primary);
  }

  .dialog-actions {
    display: flex;
    justify-content: flex-end;
    gap: 0.5rem;
    margin-top: 0.4rem;
  }

  .header-btns {
    display: flex;
    gap: 0.5rem;
    flex-wrap: wrap;
  }

  .cloud-panel {
    display: flex;
    flex-direction: column;
    gap: 0.65rem;
  }

  .cloud-header {
    display: flex;
    flex-wrap: wrap;
    justify-content: space-between;
    align-items: center;
    gap: 0.5rem;
  }

  .cloud-creds {
    display: flex;
    gap: 0.4rem;
    flex-wrap: wrap;
  }

  .cloud-creds input {
    background: var(--bg-root);
    border: 1px solid var(--border);
    border-radius: 6px;
    padding: 0.3rem 0.5rem;
    font-size: 0.8rem;
  }

  .cloud-list {
    display: flex;
    flex-direction: column;
    gap: 0.45rem;
  }

  .cloud-item {
    display: flex;
    flex-wrap: wrap;
    justify-content: space-between;
    align-items: center;
    gap: 0.5rem;
    padding: 0.55rem 0.7rem;
    background: var(--bg-root);
    border: 1px solid var(--border);
    border-radius: 6px;
  }

  .cloud-url {
    margin-inline-start: 0.5rem;
    font-size: 0.78rem;
    color: var(--text-secondary);
  }
</style>
