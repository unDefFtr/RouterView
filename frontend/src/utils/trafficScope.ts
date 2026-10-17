import type { TrafficHistorySelector } from '@/api';

/**
 * Canonical selector key. The `wan` form exists only where the history
 * metadata has not supplied an interface key; it is still device-scoped
 * because the request key always includes the device ID.
 */
export function trafficSelectorKey(selector: TrafficHistorySelector): string {
  if (selector.interfaceId) return JSON.stringify(['interface', selector.interfaceId]);
  if (selector.wanName) return JSON.stringify(['wan', selector.wanName]);
  return JSON.stringify(['aggregate']);
}

/** Full history request identity: device, selector, bounds and point budget. */
export function trafficHistoryRequestKey(
  deviceId: string,
  selector: TrafficHistorySelector,
  startMs: number,
  endMs: number,
  maxPoints?: number,
): string {
  return JSON.stringify([
    deviceId,
    trafficSelectorKey(selector),
    startMs,
    endMs,
    maxPoints ?? null,
  ]);
}
