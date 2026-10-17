import { listManagedDevices } from '../api';

/**
 * Result of resolving the device scope for the single-device compatibility
 * views (traffic history and terminal overrides). There is deliberately no
 * default: zero and multiple devices are explicit, non-actionable states.
 */
export type SingleManagedDeviceScope =
  | { state: 'ready'; deviceId: string }
  | { state: 'empty' }
  | { state: 'multiple'; deviceIds: string[] };

export async function resolveSingleManagedDeviceScope(
  signal?: AbortSignal,
): Promise<SingleManagedDeviceScope> {
  const devices = await listManagedDevices(signal);
  if (devices.length === 0) return { state: 'empty' };
  if (devices.length === 1) return { state: 'ready', deviceId: devices[0].device_id };
  return { state: 'multiple', deviceIds: devices.map(device => device.device_id) };
}
