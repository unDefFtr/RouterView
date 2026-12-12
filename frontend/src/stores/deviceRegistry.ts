import { defineStore } from 'pinia';
import { computed, ref } from 'vue';
import {
  ApiError,
  fetchManagedDevice,
  listManagedDevices,
  type ManagedDeviceSummary,
} from '@/api';

export type RegistryLoadState = 'idle' | 'loading' | 'ready' | 'error';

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
 * Managed-device directory and resolution of the device id in the URL.
 * Device scope is derived exclusively from the resolved canonical route.
 */
export const useDeviceRegistryStore = defineStore('device-registry', () => {
  const devices = ref<ManagedDeviceSummary[]>([]);
  const state = ref<RegistryLoadState>('idle');
  const error = ref<string | null>(null);

  const routeDeviceId = ref<string | null>(null);
  const routeResolution = ref<DeviceResolutionState>('idle');
  const routeError = ref<string | null>(null);
  const removalNotice = ref<string | null>(null);

  let resolutionGeneration = 0;
  let loadController: AbortController | null = null;
  let activeLoad: Promise<boolean> | null = null;

  const managedIds = computed(() => new Set(devices.value.map(device => device.device_id)));

  const selectedDevice = computed(() => devices.value.find(
    device => device.device_id === selectedDeviceId.value,
  ) ?? null);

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

  const selectedDeviceId = computed(() => (
    routeDeviceState.value === 'selected' ? routeDeviceId.value : null
  ));

  async function runLoad(signal?: AbortSignal): Promise<boolean> {
    loadController?.abort();
    const controller = new AbortController();
    loadController = controller;
    const abortFromCaller = () => controller.abort(signal?.reason);
    if (signal?.aborted) abortFromCaller();
    else signal?.addEventListener('abort', abortFromCaller, { once: true });

    state.value = 'loading';
    error.value = null;
    try {
      const list = (await listManagedDevices(controller.signal))
        .filter(device => device.lifecycle === 'managed');
      if (controller.signal.aborted) return false;

      devices.value = list;
      if (routeResolution.value === 'selected' && routeDeviceState.value === 'deleted') {
        removalNotice.value = DEVICE_UNAVAILABLE_NOTICE;
        markRouteDeleted();
      }

      state.value = 'ready';
      error.value = null;
      return true;
    } catch {
      if (controller.signal.aborted) return false;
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
    routeError.value = null;
    if (!options.force && state.value === 'ready' && managedIds.value.has(deviceId)) {
      routeResolution.value = 'selected';
      return 'selected';
    }
    routeResolution.value = 'resolving';
    const isCurrent = () => generation === resolutionGeneration
      && routeDeviceId.value === deviceId;

    // Refresh a missing ID once. It may have been registered since the cached read.
    const loaded = await (activeLoad ?? load());
    if (!isCurrent()) return routeResolution.value;
    if (!loaded) {
      routeError.value = error.value ?? '设备列表加载失败';
      routeResolution.value = 'error';
      return 'error';
    }
    if (managedIds.value.has(deviceId)) {
      routeResolution.value = 'selected';
      return 'selected';
    }

    let summary: ManagedDeviceSummary;
    try {
      summary = await fetchManagedDevice(deviceId);
    } catch (caught: unknown) {
      if (!isCurrent()) return routeResolution.value;
      if (caught instanceof ApiError && caught.status === 404) {
        routeResolution.value = 'unknown';
        return 'unknown';
      }
      if (
        caught instanceof ApiError
        && caught.status === 409
        && caught.detail.code === 'not_managed'
      ) {
        routeResolution.value = 'history_only';
        return 'history_only';
      }
      routeError.value = caught instanceof Error ? caught.message : '设备状态读取失败';
      routeResolution.value = 'error';
      return 'error';
    }
    if (!isCurrent()) return routeResolution.value;

    if (summary.lifecycle === 'deleted') {
      removalNotice.value = DEVICE_UNAVAILABLE_NOTICE;
      routeResolution.value = 'deleted';
      return 'deleted';
    }
    if (summary.lifecycle === 'managed') {
      routeError.value = DEVICE_LIST_MISSING_DEVICE;
      routeResolution.value = 'error';
      return 'error';
    }
    routeResolution.value = 'history_only';
    return 'history_only';
  }

  function markRouteDeleted(): void {
    resolutionGeneration++;
    routeResolution.value = 'deleted';
    routeError.value = null;
  }

  function removeDevice(deviceId: string): void {
    devices.value = devices.value.filter(device => device.device_id !== deviceId);
    if (routeDeviceId.value === deviceId) markRouteDeleted();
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
    clearRouteResolution();
    devices.value = [];
    state.value = 'idle';
    error.value = null;
    activeLoad = null;
    removalNotice.value = null;
  }

  return {
    devices,
    selectedDeviceId,
    state,
    error,
    managedIds,
    selectedDevice,
    routeDeviceId,
    routeResolution,
    routeError,
    routeDeviceState,
    removalNotice,
    load,
    resolveDeviceRoute,
    removeDevice,
    clearRouteResolution,
    clear,
  };
});
