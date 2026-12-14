export type DeviceType = 'dvr' | 'nvr' | 'ipc';
export type StreamKind = 'main' | 'sub';
export type TransportMode = 'auto' | 'webrtc' | 'mse';

export interface Device {
  id: number;
  name: string;
  host: string;
  http_port: number;
  rtsp_port: number;
  username: string;
  use_https: boolean;
  device_type: DeviceType;
  source?: string;
  serial_no?: string;
  cloud_account_id?: number;
  created_at: string;
  updated_at: string;
}

export interface DeviceInput {
  name: string;
  host: string;
  http_port: number;
  rtsp_port: number;
  username: string;
  password: string;
  use_https: boolean;
  device_type: DeviceType;
}

export interface Channel {
  id: number;
  device_id: number;
  channel_no: number;
  name: string;
  enabled: boolean;
  main_stream_id: number;
  sub_stream_id: number;
  has_ptz: boolean;
}

export interface DeviceInfo {
  device_name: string;
  device_id: string;
  model: string;
  serial_number: string;
  firmware_version: string;
  device_type: string;
}

export interface LiveSlot {
  slotIndex: number;
  device: Device | null;
  channel: Channel | null;
  stream: StreamKind;
  transport: TransportMode;
}

export interface RecordingSegment {
  track_id: number;
  start_time: string;
  end_time: string;
  playback_uri: string;
  content_type?: string;
}

export interface AlertEvent {
  device_id: number;
  device_name: string;
  channel_id: number;
  event_type: string;
  event_state: string;
  event_description?: string;
  date_time: string;
  active_post_count?: number;
}

export interface CloudAccount {
  id: number;
  provider: string;
  account: string;
  base_url: string;
  user_id?: string;
  expires_at: string;
}
