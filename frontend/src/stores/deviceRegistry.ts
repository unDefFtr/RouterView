import { defineStore } from 'pinia';
import { computed, ref } from 'vue';
import { listManagedDevices, type ManagedDeviceSummary } from '@/api';

export type RegistryLoadState = 'idle' | 'loading' | 'ready' | 'error';

export type SelectionState =
  | 'loading'
  | 'empty'
  | 'selection_required'
  | 'selected'
  | 'error';

/**
 * Managed-device directory and the single explicit selection. This store is
 * the only source of device scope: it never selects a device implicitly except
 * the sole-device bootstrap that preserves the single-device dashboard.
 */
export const useDeviceRegistryStore = defineStore('device-registry', () => {
  const devices = ref<ManagedDeviceSummary[]>([]);
  const selectedDeviceId = ref<string | null>(null);
  const state = ref<RegistryLoadState>('idle');
  const error = ref<string | null>(null);

  // Sole-device bootstrap is suppressed for the rest of the session once a
  // device disappears, so a deletion never silently promotes another device.
  let autoSelectSuppressed = false;
  let loadGeneration = 0;
  let loadController: AbortController | null = null;

  const managedIds = computed(() => new Set(devices.value.map(device => device.device_id)));

  const selectedDevice = computed(() => devices.value.find(
    device => device.device_id === selectedDeviceId.value,
  ) ?? null);

  const selectionState = computed<SelectionState>(() => {
    if (state.value === 'error') return 'error';
    if (state.value !== 'ready') return 'loading';
    if (devices.value.length === 0) return 'empty';
    if (selectedDeviceId.value && managedIds.value.has(selectedDeviceId.value)) {
      return 'selected';
    }
    return 'selection_required';
  });

  async function load(signal?: AbortSignal): Promise<boolean> {
    loadController?.abort();
    const controller = new AbortController();
    loadController = controller;
    const abortFromCaller = () => controller.abort(signal?.reason);
    if (signal?.aborted) abortFromCaller();
    else signal?.addEventListener('abort', abortFromCaller, { once: true });

    const generation = ++loadGeneration;
    state.value = 'loading';
    error.value = null;
    try {
      const list = (await listManagedDevices(controller.signal))
        .filter(device => device.lifecycle === 'managed');
      if (generation !== loadGeneration || controller.signal.aborted) return false;

      const previousIds = new Set(devices.value.map(device => device.device_id));
      const nextIds = new Set(list.map(device => device.device_id));
      const removed = [...previousIds].some(id => !nextIds.has(id));

      devices.value = list;
      if (removed) autoSelectSuppressed = true;
      if (selectedDeviceId.value && !nextIds.has(selectedDeviceId.value)) {
        selectedDeviceId.value = null;
        autoSelectSuppressed = true;
      }

      if (
        selectedDeviceId.value === null
        && !autoSelectSuppressed
        && list.length === 1
      ) {
        selectedDeviceId.value = list[0].device_id;
      }

      state.value = 'ready';
      error.value = null;
      return true;
    } catch (caught: unknown) {
      if (generation !== loadGeneration || controller.signal.aborted) return false;
      void caught;
      state.value = 'error';
      error.value = '设备列表加载失败';
      return false;
    } finally {
      signal?.removeEventListener('abort', abortFromCaller);
      if (loadController === controller) loadController = null;
    }
  }

  /** Accept only a known managed ID; unknown and history-only IDs are rejected. */
  function selectDevice(deviceId: string | null): boolean {
    if (deviceId === null) {
      selectedDeviceId.value = null;
      return true;
    }
    if (!managedIds.value.has(deviceId)) return false;
    selectedDeviceId.value = deviceId;
    return true;
  }

  function removeDevice(deviceId: string): void {
    autoSelectSuppressed = true;
    devices.value = devices.value.filter(device => device.device_id !== deviceId);
    if (selectedDeviceId.value === deviceId) selectedDeviceId.value = null;
  }

  function clear(): void {
    loadController?.abort();
    loadController = null;
    loadGeneration++;
    devices.value = [];
    selectedDeviceId.value = null;
    state.value = 'idle';
    error.value = null;
    autoSelectSuppressed = false;
  }

  return {
    devices,
    selectedDeviceId,
    state,
    error,
    managedIds,
    selectedDevice,
    selectionState,
    load,
    selectDevice,
    removeDevice,
    clear,
  };
});
