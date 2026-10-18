import type { ManagedDeviceReadiness, ManagedDeviceSummary } from '@/api';

/** Trimmed display name, else a short, stable device label. */
export function deviceDisplayName(
  device: Pick<ManagedDeviceSummary, 'device_id' | 'display_name'>,
): string {
  const trimmed = device.display_name?.trim() ?? '';
  return trimmed.length > 0 ? trimmed : `设备 ${device.device_id.slice(0, 8)}`;
}

/**
 * RouterOS readiness in operator terms. Transport (WebSocket) state is reported
 * separately and never conflated with this label.
 */
export function deviceReadiness(
  readiness: ManagedDeviceReadiness | null,
): { label: string; tone: 'online' | 'stale' | 'offline' | 'unknown' } {
  if (readiness === null) return { label: '状态未知', tone: 'unknown' };
  if (!readiness.router_connected) {
    const label = readiness.state === 'starting'
      ? '启动中'
      : readiness.state === 'stopped' ? '已停止' : '未连接';
    return { label, tone: 'offline' };
  }
  return readiness.fresh
    ? { label: '在线', tone: 'online' }
    : { label: '数据已过期', tone: 'stale' };
}
