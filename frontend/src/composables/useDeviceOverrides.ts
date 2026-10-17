/**
 * Device override composable - manages user-assigned custom names and types
 * for devices. Overrides are loaded from the backend REST API and kept in a
 * reactive acknowledgement map keyed by `[device_id, lowercase_mac]`. The
 * WebSocket device list stays authoritative; this map only bridges writes that
 * the server has not broadcast yet.
 */
import { ref } from 'vue';
import type { Device } from '@/types/dashboard';
import {
  fetchDeviceOverrides,
  updateDeviceOverride as apiUpdateOverride,
} from '@/api';
import { isAbortError } from '@/utils/trafficHistory';

interface OverrideEntry {
  custom_name: string | null;
  custom_type: string | null;
}

const overrideMap = ref<Map<string, OverrideEntry>>(new Map());
const loadingDeviceIds = ref<Set<string>>(new Set());
const loadedDeviceIds = ref<Set<string>>(new Set());

/** Per-device reconciliation versions; bumped by every authoritative source. */
const versions = new Map<string, number>();
const loadControllers = new Map<string, AbortController>();
const writeControllers = new Map<string, Set<AbortController>>();
const knownDeviceIds = new Set<string>();
let sessionEpoch = 0;

function deviceKey(deviceId: string, mac: string): string {
  return `${deviceId}\u0000${mac.toLowerCase()}`;
}

function deviceVersion(deviceId: string): number {
  return versions.get(deviceId) ?? 0;
}

function bumpDeviceVersion(deviceId: string): void {
  versions.set(deviceId, deviceVersion(deviceId) + 1);
}

/** Drop every pending acknowledgement for one device. */
function removeDeviceEntries(deviceId: string): void {
  const prefix = `${deviceId}\u0000`;
  const next = new Map(overrideMap.value);
  let changed = false;
  for (const key of next.keys()) {
    if (!key.startsWith(prefix)) continue;
    next.delete(key);
    changed = true;
  }
  if (changed) overrideMap.value = next;
}

function abortLoad(deviceId: string): void {
  const controller = loadControllers.get(deviceId);
  if (!controller) return;
  loadControllers.delete(deviceId);
  controller.abort();
  const next = new Set(loadingDeviceIds.value);
  next.delete(deviceId);
  loadingDeviceIds.value = next;
}

function abortWrites(deviceId: string): void {
  const controllers = writeControllers.get(deviceId);
  if (!controllers) return;
  writeControllers.delete(deviceId);
  for (const controller of controllers) controller.abort();
}

function abortAllControllers(): void {
  for (const controller of loadControllers.values()) controller.abort();
  loadControllers.clear();
  for (const controllers of writeControllers.values()) {
    for (const controller of controllers) controller.abort();
  }
  writeControllers.clear();
  loadingDeviceIds.value = new Set();
}

/** An authoritative device state arrived: drop that device's acknowledgements. */
export function reconcileDeviceOverrides(deviceId: string): void {
  bumpDeviceVersion(deviceId);
  removeDeviceEntries(deviceId);
}

/** Evict one device's acknowledgement state and in-flight requests. */
export function clearDeviceOverrides(deviceId: string): void {
  abortLoad(deviceId);
  abortWrites(deviceId);
  bumpDeviceVersion(deviceId);
  removeDeviceEntries(deviceId);
  knownDeviceIds.delete(deviceId);
  const loaded = new Set(loadedDeviceIds.value);
  loaded.delete(deviceId);
  loadedDeviceIds.value = loaded;
}

/** Logout or session expiry: nothing device-scoped survives. */
export function resetDeviceOverrides(): void {
  sessionEpoch++;
  abortAllControllers();
  overrideMap.value = new Map();
  loadedDeviceIds.value = new Set();
  knownDeviceIds.clear();
  versions.clear();
}

/** Bound the acknowledgement state by the currently managed device set. */
export function retainDeviceOverrides(deviceIds: readonly string[]): void {
  const allowed = new Set(deviceIds);
  const candidates = new Set<string>([
    ...knownDeviceIds,
    ...versions.keys(),
    ...loadedDeviceIds.value,
    ...loadingDeviceIds.value,
  ]);
  for (const key of overrideMap.value.keys()) {
    const separator = key.indexOf('\u0000');
    if (separator > 0) candidates.add(key.slice(0, separator));
  }
  for (const deviceId of candidates) {
    if (allowed.has(deviceId)) continue;
    clearDeviceOverrides(deviceId);
  }
  knownDeviceIds.clear();
  for (const deviceId of allowed) knownDeviceIds.add(deviceId);
}

/** Abort every in-flight override load without touching the acknowledgement map. */
export function cancelOverrideLoads(): void {
  for (const deviceId of [...loadControllers.keys()]) abortLoad(deviceId);
}

export function useDeviceOverrides() {
  function getOverride(deviceId: string | null, device: Device): OverrideEntry {
    if (deviceId) {
      const entry = overrideMap.value.get(deviceKey(deviceId, device.mac));
      if (entry) return entry;
    }
    return {
      custom_name: device.custom_name ?? null,
      custom_type: device.custom_type ?? null,
    };
  }

  /** Load the authoritative override list for one explicit device. */
  async function loadOverrides(deviceId: string): Promise<void> {
    for (const otherId of [...loadControllers.keys()]) {
      if (otherId !== deviceId) abortLoad(otherId);
    }
    abortLoad(deviceId);

    const controller = new AbortController();
    loadControllers.set(deviceId, controller);
    const loading = new Set(loadingDeviceIds.value);
    loading.add(deviceId);
    loadingDeviceIds.value = loading;
    const epoch = sessionEpoch;

    try {
      await fetchDeviceOverrides(deviceId, controller.signal);
      if (epoch !== sessionEpoch || controller.signal.aborted) return;
      bumpDeviceVersion(deviceId);
      removeDeviceEntries(deviceId);
      const nextLoaded = new Set(loadedDeviceIds.value);
      nextLoaded.add(deviceId);
      loadedDeviceIds.value = nextLoaded;
    } catch (error: unknown) {
      if (epoch !== sessionEpoch || controller.signal.aborted || isAbortError(error)) return;
      console.error('[DeviceOverrides] Failed to load overrides:', error);
    } finally {
      if (loadControllers.get(deviceId) === controller) {
        loadControllers.delete(deviceId);
        const next = new Set(loadingDeviceIds.value);
        next.delete(deviceId);
        loadingDeviceIds.value = next;
      }
    }
  }

  /**
   * Save a single override. The write is bound to the captured device and
   * session; a late response never recreates an evicted or reconciled entry.
   */
  async function saveOverride(
    deviceId: string,
    mac: string,
    custom_name: string | null,
    custom_type: string | null,
  ): Promise<void> {
    if (!deviceId) throw new Error('设备上下文不可用，无法保存自定义名称');

    const epoch = sessionEpoch;
    const version = deviceVersion(deviceId);
    const controller = new AbortController();
    const controllers = writeControllers.get(deviceId) ?? new Set<AbortController>();
    controllers.add(controller);
    writeControllers.set(deviceId, controllers);

    try {
      await apiUpdateOverride(deviceId, mac, { custom_name, custom_type }, controller.signal);
    } catch (error: unknown) {
      if (controller.signal.aborted || isAbortError(error)) return;
      throw error;
    } finally {
      const active = writeControllers.get(deviceId);
      if (active?.delete(controller) && active.size === 0) writeControllers.delete(deviceId);
    }

    // The broadcast can beat the HTTP response. Do not recreate a pending
    // entry after an authoritative device state, eviction, or logout.
    if (epoch !== sessionEpoch || version !== deviceVersion(deviceId)) return;
    if (knownDeviceIds.size > 0 && !knownDeviceIds.has(deviceId)) return;

    const next = new Map(overrideMap.value);
    next.set(deviceKey(deviceId, mac), { custom_name, custom_type });
    overrideMap.value = next;
  }

  /** Get the display name for a device - custom_name takes precedence. */
  function displayName(deviceId: string | null, device: Device): string {
    return getOverride(deviceId, device).custom_name || device.hostname;
  }

  /** Get the display type for a device - custom_type takes precedence. */
  function displayType(deviceId: string | null, device: Device): string {
    return getOverride(deviceId, device).custom_type || device.device_type;
  }

  /** Check whether a device has any user overrides. */
  function hasOverride(deviceId: string | null, device: Device): boolean {
    const override = getOverride(deviceId, device);
    return !!(override.custom_name || override.custom_type);
  }

  return {
    overrideMap,
    loadingDeviceIds,
    loadedDeviceIds,
    loadOverrides,
    saveOverride,
    getOverride,
    displayName,
    displayType,
    hasOverride,
  };
}
