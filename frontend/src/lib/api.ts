import type { Channel, CloudAccount, Device, DeviceInfo, DeviceInput, RecordingSegment } from './types';

async function request<T>(url: string, init?: RequestInit): Promise<T> {
  const res = await fetch(url, {
    headers: {
      'Content-Type': 'application/json',
      ...(init?.headers ?? {}),
    },
    ...init,
  });

  if (res.status === 204) {
    return undefined as T;
  }

  const text = await res.text();
  const data = text ? JSON.parse(text) : null;
  if (!res.ok) {
    const msg = data?.error || `HTTP ${res.status}`;
    throw new Error(msg);
  }
  return data as T;
}

export const api = {
  health: () => request<{ status: string }>('/api/health'),
  listDevices: () => request<Device[]>('/api/devices'),
  createDevice: (input: DeviceInput) =>
    request<Device>('/api/devices', {
      method: 'POST',
      body: JSON.stringify(input),
    }),
  updateDevice: (id: number, input: DeviceInput) =>
    request<Device>(`/api/devices/${id}`, {
      method: 'PUT',
      body: JSON.stringify(input),
    }),
  deleteDevice: (id: number) =>
    request<void>(`/api/devices/${id}`, {
      method: 'DELETE',
    }),
  listChannels: (deviceId: number) =>
    request<Channel[]>(`/api/devices/${deviceId}/channels`),
  getDeviceInfo: (deviceId: number) =>
    request<DeviceInfo>(`/api/devices/${deviceId}/info`),
  syncChannels: (deviceId: number) =>
    request<Channel[]>(`/api/devices/${deviceId}/sync`, {
      method: 'POST',
    }),
  searchRecordings: (deviceId: number, channelNo: number, start: string, end: string) =>
    request<RecordingSegment[]>(`/api/devices/${deviceId}/search`, {
      method: 'POST',
      body: JSON.stringify({ channel_no: channelNo, start, end }),
    }),
  listCloudAccounts: () => request<CloudAccount[]>('/api/cloud/accounts'),
  hikConnectLogin: (account: string, password: string, authCode?: string) =>
    request<CloudAccount>('/api/cloud/hikconnect/login', {
      method: 'POST',
      body: JSON.stringify({ account, password, auth_code: authCode || undefined }),
    }),
  syncCloudAccount: (accountId: number, deviceUsername?: string, devicePassword?: string) =>
    request<Device[]>(`/api/cloud/accounts/${accountId}/sync`, {
      method: 'POST',
      body: JSON.stringify({
        device_username: deviceUsername || undefined,
        device_password: devicePassword || undefined,
      }),
    }),
  deleteCloudAccount: (accountId: number) =>
    request<void>(`/api/cloud/accounts/${accountId}`, {
      method: 'DELETE',
    }),
};

export function buildWebRTCURL(deviceId: number, channelNo: number, stream: 'main' | 'sub'): string {
  const params = new URLSearchParams({
    device_id: String(deviceId),
    channel: String(channelNo),
    stream,
  });
  return `/api/streams/webrtc?${params.toString()}`;
}

export function buildMSEWebSocketURL(
  deviceId: number,
  channelNo: number,
  stream: 'main' | 'sub',
  codecs: string,
): string {
  const proto = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
  const params = new URLSearchParams({
    device_id: String(deviceId),
    channel: String(channelNo),
    stream,
  });
  if (codecs) {
    params.set('codecs', codecs);
  }
  return `${proto}//${window.location.host}/api/streams/mse?${params.toString()}`;
}

export function buildPlaybackWebRTCURL(
  deviceId: number,
  channelNo: number,
  start: string,
  end: string,
): string {
  const params = new URLSearchParams({
    device_id: String(deviceId),
    channel: String(channelNo),
    mode: 'playback',
    start,
    end,
  });
  return `/api/streams/webrtc?${params.toString()}`;
}

export function buildPlaybackMSEURL(
  deviceId: number,
  channelNo: number,
  start: string,
  end: string,
  codecs: string,
): string {
  const proto = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
  const params = new URLSearchParams({
    device_id: String(deviceId),
    channel: String(channelNo),
    mode: 'playback',
    start,
    end,
  });
  if (codecs) {
    params.set('codecs', codecs);
  }
  return `${proto}//${window.location.host}/api/streams/mse?${params.toString()}`;
}

export function buildPlaybackMP4ExportURL(
  deviceId: number,
  channelNo: number,
  start: string,
  end: string,
  filename: string,
): string {
  const params = new URLSearchParams({
    device_id: String(deviceId),
    channel: String(channelNo),
    mode: 'playback',
    start,
    end,
    filename,
  });
  return `/api/streams/mp4?${params.toString()}`;
}

export function buildISAPIDownloadURL(
  deviceId: number,
  playbackURI: string,
  filename: string,
): string {
  const params = new URLSearchParams({
    playback_uri: playbackURI,
    filename,
  });
  return `/api/devices/${deviceId}/download?${params.toString()}`;
}
