// WebSocket v2 message envelope types. All wire fields are snake_case.
import type {
  DashboardSnapshot,
  DashboardUpdate,
  ServiceProbesPayload,
} from './dashboard';

export type ConnectionState = 'connecting' | 'connected' | 'disconnected';

export interface WsDeviceFrameBase {
  device_id: string;
  subscription_id: string;
  runtime_generation: number;
  sequence: number;
}

export type WsDeviceFrame = (
  | { type: 'snapshot'; data: DashboardSnapshot }
  | { type: 'update'; data: DashboardUpdate }
  | { type: 'connection_status'; connected: boolean; last_poll: string | null }
  | { type: 'reset'; reason: 'runtime_replaced' | 'lag' }
  | { type: 'device_deleted' }
) & WsDeviceFrameBase;

export type WsServiceFrame = {
  type: 'service_snapshot' | 'service_update';
  service: 'probes';
  subscription_id: string;
  sequence: number;
  data: ServiceProbesPayload;
};

export interface WsUnsubscribedFrame {
  type: 'unsubscribed';
  scope: 'device' | 'service';
  subscription_id?: string;
}

export interface WsErrorFrame {
  type: 'error';
  scope: 'protocol' | 'device' | 'service';
  device_id?: string;
  subscription_id?: string;
  service?: 'probes';
  code: string;
  status: number;
  message: string;
}

export type WsServerMessage =
  | WsDeviceFrame
  | WsServiceFrame
  | WsUnsubscribedFrame
  | WsErrorFrame;

export type WsClientMessage =
  | { type: 'subscribe'; device_id: string; subscription_id: string }
  | { type: 'unsubscribe' }
  | { type: 'subscribe_service'; subscription_id: string }
  | { type: 'unsubscribe_service' };
