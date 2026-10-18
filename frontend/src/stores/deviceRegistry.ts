import { defineStore } from 'pinia';
import { computed, ref } from 'vue';
import {
  ApiError,
  fetchManagedDevice,
  listManagedDevices,
  type ManagedDeviceSummary,
} from '@/api';

export type RegistryLoadState = 'idle' | 'loading' | 'ready' | 'error';

export type SelectionState =
  | 'loading'
  | 'empty'
  | 'selection_required'
  | 'selected'
  | 'error';

/** Resolution of the device id carried by the current URL. */
export type DeviceResolutionState =
  | 'idle'
  | 'resolving'
  | 'selected'
  | 'unknown'
  | 'deleted'
  | 'history_only'
  | 'error';

const TERMINAL_RESOLUTIONS: DeviceResolutionState[] = [
  'selected',
  'unknown',
  'deleted',
  'history_only',
  'error',
];

const DEVICE_UNAVAILABLE_NOTICE = '受管设备不可用，请重新选择设备。';
const DEVICE_LIST_MISSING_DEVICE = '设备列表尚未包含该设备，请重试';

/**
 * Managed-device directory, the single explicit selection, and the resolution
 * of the device id in the URL. This store is the only source of device scope:
 * it never writes a route from the selection. The sole implicit selection is
 * the sole-device bootstrap that preserves the single-device dashboard.
 */
export const useDeviceRegistryStore = defineStore('device-registry', () => {
  const devices = ref<ManagedDeviceSummary[]>([]);
  const selectedDeviceId = ref<string | null>(null);
  const state = ref<RegistryLoadState>('idle');
  const error = ref<string | null>(null);

  const routeDeviceId = ref<string | null>(null);
  const routeResolution = ref<DeviceResolutionState>('idle');
  const routeError = ref<string | null>(null);
  const removalNotice = ref<string | null>(null);

  // Sole-device bootstrap is suppressed for the rest of the session once a
  // device disappears, so a deletion never silently promotes another device.
  const autoSelectionSuppressed = ref(false);
  let resolutionGeneration = 0;
  let loadGeneration = 0;
  let loadController: AbortController | null = null;
  let activeLoad: Promise<boolean> | null = null;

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

  /**
   * The resolved route state also reports a device that vanished from the
   * managed list after the route had accepted it.
   */
  const routeDeviceState = computed<DeviceResolutionState>(() => {
    if (
      routeResolution.value === 'selected'
      && routeDeviceId.value !== null
      && !managedIds.value.has(routeDeviceId.value)
    ) {
      return 'deleted';
    }
    return routeResolution.value;
  });

  async function runLoad(signal?: AbortSignal): Promise<boolean> {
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
      const removedIds = [...previousIds].filter(id => !nextIds.has(id));
      const selectedWasRemoved = selectedDeviceId.value !== null
        && removedIds.includes(selectedDeviceId.value);

      devices.value = list;
      if (removedIds.length > 0) autoSelectionSuppressed.value = true;
      if (routeDeviceId.value !== null && removedIds.includes(routeDeviceId.value)) {
        // The URL names a device that no longer exists. Invalidate any
        // resolution in flight for it before reporting the deletion.
        resolutionGeneration++;
        routeResolution.value = 'deleted';
        routeError.value = null;
      }
      if (selectedWasRemoved) {
        selectedDeviceId.value = null;
        removalNotice.value = DEVICE_UNAVAILABLE_NOTICE;
      }

      if (
        selectedDeviceId.value === null
        && !autoSelectionSuppressed.value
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

  /** Refreshes the managed directory, aborting a previous load. */
  function load(signal?: AbortSignal): Promise<boolean> {
    const promise = runLoad(signal);
    activeLoad = promise;
    const settle = () => {
      if (activeLoad === promise) activeLoad = null;
    };
    void promise.then(settle, settle);
    return promise;
  }

  /**
   * Joins the startup or route-guard load instead of aborting it. Only an
   * explicit `load()` retries a failed directory read.
   */
  function ensureLoaded(): Promise<boolean> {
    if (state.value === 'ready') return Promise.resolve(true);
    if (state.value === 'error') return Promise.resolve(false);
    if (activeLoad !== null) return activeLoad;
    return load();
  }

  /**
   * Classifies an unavailable device id. Nothing is selected, so an invalid
   * URL can never leave another device live behind it.
   */
  function clearSelectionForInvalidRoute(notice?: string): void {
    selectedDeviceId.value = null;
    autoSelectionSuppressed.value = true;
    if (notice !== undefined) removalNotice.value = notice;
  }

  /**
   * Resolves the device id carried by a canonical device route and selects it
   * when the managed directory contains it. Never writes a route.
   */
  async function resolveDeviceRoute(
    deviceId: string,
    options: { force?: boolean } = {},
  ): Promise<DeviceResolutionState> {
    if (typeof deviceId !== 'string' || deviceId.length === 0) {
      routeDeviceId.value = null;
      routeResolution.value = 'unknown';
      routeError.value = null;
      return 'unknown';
    }
    if (
      !(options.force ?? false)
      && routeDeviceId.value === deviceId
      && TERMINAL_RESOLUTIONS.includes(routeResolution.value)
    ) {
      return routeResolution.value;
    }

    const generation = ++resolutionGeneration;
    routeDeviceId.value = deviceId;
    routeResolution.value = 'resolving';
    routeError.value = null;
    const isCurrent = () => generation === resolutionGeneration
      && routeDeviceId.value === deviceId;

    const loaded = options.force && state.value === 'error'
      ? await load()
      : await ensureLoaded();
    if (!isCurrent()) return routeResolution.value;
    if (!loaded) {
      routeError.value = error.value ?? '设备列表加载失败';
      routeResolution.value = 'error';
      return 'error';
    }
    if (managedIds.value.has(deviceId)) {
      selectDevice(deviceId);
      routeResolution.value = 'selected';
      return 'selected';
    }

    // A wizard or another session may have created the device after the list
    // this store already trusts was read.
    const reloaded = await load();
    if (!isCurrent()) return routeResolution.value;
    if (!reloaded) {
      routeError.value = error.value ?? '设备列表加载失败';
      routeResolution.value = 'error';
      return 'error';
    }
    if (managedIds.value.has(deviceId)) {
      selectDevice(deviceId);
      routeResolution.value = 'selected';
      return 'selected';
    }

    let summary: ManagedDeviceSummary;
    try {
      summary = await fetchManagedDevice(deviceId);
    } catch (caught: unknown) {
      if (!isCurrent()) return routeResolution.value;
      if (caught instanceof ApiError && caught.status === 404) {
        clearSelectionForInvalidRoute();
        routeResolution.value = 'unknown';
        return 'unknown';
      }
      if (
        caught instanceof ApiError
        && caught.status === 409
        && caught.detail.code === 'not_managed'
      ) {
        clearSelectionForInvalidRoute();
        routeResolution.value = 'history_only';
        return 'history_only';
      }
      routeError.value = caught instanceof Error ? caught.message : '设备状态读取失败';
      routeResolution.value = 'error';
      return 'error';
    }
    if (!isCurrent()) return routeResolution.value;

    if (summary.lifecycle === 'deleted') {
      clearSelectionForInvalidRoute(DEVICE_UNAVAILABLE_NOTICE);
      routeResolution.value = 'deleted';
      return 'deleted';
    }
    if (summary.lifecycle === 'managed') {
      routeError.value = DEVICE_LIST_MISSING_DEVICE;
      routeResolution.value = 'error';
      return 'error';
    }
    clearSelectionForInvalidRoute();
    routeResolution.value = 'history_only';
    return 'history_only';
  }

  /** Accept only a known managed ID; unknown and history-only IDs are rejected. */
  function selectDevice(deviceId: string | null): boolean {
    if (deviceId === null) {
      selectedDeviceId.value = null;
      return true;
    }
    if (!managedIds.value.has(deviceId)) return false;
    selectedDeviceId.value = deviceId;
    removalNotice.value = null;
    return true;
  }

  function removeDevice(deviceId: string): void {
    autoSelectionSuppressed.value = true;
    devices.value = devices.value.filter(device => device.device_id !== deviceId);
    if (selectedDeviceId.value === deviceId) selectedDeviceId.value = null;
    if (routeDeviceId.value === deviceId) {
      resolutionGeneration++;
      routeResolution.value = 'deleted';
      routeError.value = null;
    }
  }

  /** Route guards for non-device pages release the device-scoped URL state. */
  function clearRouteResolution(): void {
    resolutionGeneration++;
    routeDeviceId.value = null;
    routeResolution.value = 'idle';
    routeError.value = null;
  }

  function clear(): void {
    loadController?.abort();
    loadController = null;
    loadGeneration++;
    resolutionGeneration++;
    devices.value = [];
    selectedDeviceId.value = null;
    state.value = 'idle';
    error.value = null;
    activeLoad = null;
    routeDeviceId.value = null;
    routeResolution.value = 'idle';
    routeError.value = null;
    removalNotice.value = null;
    autoSelectionSuppressed.value = false;
  }

  return {
    devices,
    selectedDeviceId,
    state,
    error,
    managedIds,
    selectedDevice,
    selectionState,
    routeDeviceId,
    routeResolution,
    routeError,
    routeDeviceState,
    removalNotice,
    autoSelectionSuppressed,
    load,
    ensureLoaded,
    resolveDeviceRoute,
    selectDevice,
    removeDevice,
    clearRouteResolution,
    clear,
  };
});
