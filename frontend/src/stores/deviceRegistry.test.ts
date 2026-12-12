import { beforeEach, describe, expect, it, vi } from 'vitest';
import { flushPromises } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import type { ManagedDeviceSummary } from '@/api';
import { deferred } from '@/test/deferred';
import { useDeviceRegistryStore } from './deviceRegistry';

const apiMocks = vi.hoisted(() => {
  class TestApiError extends Error {
    constructor(
      readonly status: number,
      readonly detail: { code: string; message: string },
    ) {
      super(detail.message);
    }
  }
  return {
    ApiError: TestApiError,
    listManagedDevices: vi.fn(),
    fetchManagedDevice: vi.fn(),
  };
});

vi.mock('@/api', () => apiMocks);

function managedDevice(
  deviceId: string,
  lifecycle: ManagedDeviceSummary['lifecycle'] = 'managed',
): ManagedDeviceSummary {
  return {
    device_id: deviceId,
    display_name: null,
    lifecycle,
    hardware_identity: null,
    configured: true,
    config_revision: 0,
    poll_interval_secs: 3,
    deleted_at_ms: null,
    workspace_id: 'workspace-a',
    asset_id: null,
    readiness: null,
  };
}

describe('device registry store', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    apiMocks.listManagedDevices.mockReset();
    apiMocks.fetchManagedDevice.mockReset();
  });

  it('reports an explicit empty state with no devices', async () => {
    apiMocks.listManagedDevices.mockResolvedValue([]);
    const store = useDeviceRegistryStore();

    await expect(store.load()).resolves.toBe(true);

    expect(store.state).toBe('ready');
    expect(store.selectedDeviceId).toBeNull();
  });

  it('never implicitly selects the sole managed device', async () => {
    apiMocks.listManagedDevices.mockResolvedValue([managedDevice('device-a')]);
    const store = useDeviceRegistryStore();

    await store.load();

    expect(store.selectedDeviceId).toBeNull();
  });

  it('requires an explicit selection when several devices are managed', async () => {
    apiMocks.listManagedDevices.mockResolvedValue([
      managedDevice('device-a'),
      managedDevice('device-b'),
    ]);
    const store = useDeviceRegistryStore();

    await store.load();

    expect(store.selectedDeviceId).toBeNull();
  });

  it('keeps only managed devices and never selects a device without a resolved route', async () => {
    apiMocks.listManagedDevices.mockResolvedValue([
      managedDevice('device-a'),
      managedDevice('device-deleted', 'deleted'),
      managedDevice('device-history', 'history_only'),
    ]);
    const store = useDeviceRegistryStore();

    await store.load();

    expect(store.devices.map(device => device.device_id)).toEqual(['device-a']);
    expect(store.selectedDeviceId).toBeNull();
  });

  it('does not select a remaining device after deletion', async () => {
    apiMocks.listManagedDevices.mockResolvedValue([managedDevice('device-a')]);
    const store = useDeviceRegistryStore();
    await store.load();
    expect(store.selectedDeviceId).toBeNull();

    store.removeDevice('device-a');
    expect(store.selectedDeviceId).toBeNull();

    apiMocks.listManagedDevices.mockResolvedValue([managedDevice('device-b')]);
    await store.load();

    expect(store.devices.map(device => device.device_id)).toEqual(['device-b']);
    expect(store.selectedDeviceId).toBeNull();
  });

  it('does not select the sole remaining device after refresh', async () => {
    apiMocks.listManagedDevices.mockResolvedValue([
      managedDevice('device-a'),
      managedDevice('device-b'),
    ]);
    const store = useDeviceRegistryStore();
    await store.load();
    apiMocks.listManagedDevices.mockResolvedValue([managedDevice('device-b')]);
    await store.load();

    expect(store.selectedDeviceId).toBeNull();
    expect(store.devices.map(device => device.device_id)).toEqual(['device-b']);
  });

  it('keeps the previous directory when a load fails', async () => {
    apiMocks.listManagedDevices.mockResolvedValue([managedDevice('device-a')]);
    const store = useDeviceRegistryStore();
    await store.load();

    apiMocks.listManagedDevices.mockRejectedValue(new Error('network down'));
    await expect(store.load()).resolves.toBe(false);

    expect(store.state).toBe('error');
    expect(store.error).toBe('设备列表加载失败');
    expect(store.devices.map(device => device.device_id)).toEqual(['device-a']);
    expect(store.selectedDeviceId).toBeNull();
  });

  it('ignores a stale or aborted load result', async () => {
    const { promise: firstLoad, resolve: resolveFirst } = deferred<ManagedDeviceSummary[]>();
    apiMocks.listManagedDevices.mockImplementationOnce(() => firstLoad);
    const store = useDeviceRegistryStore();
    const first = store.load();

    apiMocks.listManagedDevices.mockResolvedValueOnce([managedDevice('device-b')]);
    await store.load();
    resolveFirst([managedDevice('device-a')]);
    await first;

    expect(store.devices.map(device => device.device_id)).toEqual(['device-b']);
    expect(store.selectedDeviceId).toBeNull();
  });

  it('drops a result whose caller signal was aborted', async () => {
    apiMocks.listManagedDevices.mockResolvedValue([managedDevice('device-a')]);
    const store = useDeviceRegistryStore();
    const controller = new AbortController();
    const pending = store.load(controller.signal);

    controller.abort();
    await pending;

    expect(store.devices).toEqual([]);
    expect(store.state).toBe('loading');
  });

  it('resets every field on clear', async () => {
    apiMocks.listManagedDevices.mockResolvedValue([managedDevice('device-a')]);
    const store = useDeviceRegistryStore();
    await store.load();

    store.clear();
    await flushPromises();

    expect(store.devices).toEqual([]);
    expect(store.selectedDeviceId).toBeNull();
    expect(store.state).toBe('idle');
    expect(store.error).toBeNull();
  });
});

describe('device registry route resolution', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    apiMocks.listManagedDevices.mockReset();
    apiMocks.fetchManagedDevice.mockReset();
  });

  it('selects exactly the device named by a managed deep link', async () => {
    apiMocks.listManagedDevices.mockResolvedValue([
      managedDevice('device-a'),
      managedDevice('device-b'),
    ]);
    const store = useDeviceRegistryStore();

    await expect(store.resolveDeviceRoute('device-b')).resolves.toBe('selected');

    expect(store.selectedDeviceId).toBe('device-b');
    expect(store.routeDeviceState).toBe('selected');
    expect(store.routeDeviceId).toBe('device-b');
    expect(store.routeError).toBeNull();
  });

  it('reports no unavailable state while the resolution is still loading', async () => {
    const list = deferred<ManagedDeviceSummary[]>();
    apiMocks.listManagedDevices.mockReturnValueOnce(list.promise);
    const store = useDeviceRegistryStore();

    const pending = store.resolveDeviceRoute('device-a');

    expect(store.routeDeviceState).toBe('resolving');
    expect(store.selectedDeviceId).toBeNull();

    list.resolve([managedDevice('device-a')]);
    await expect(pending).resolves.toBe('selected');
    expect(store.routeDeviceState).toBe('selected');
  });

  it('classifies a deleted device, clears the selection and notifies removal', async () => {
    apiMocks.listManagedDevices.mockResolvedValue([managedDevice('device-a')]);
    apiMocks.fetchManagedDevice.mockResolvedValueOnce(managedDevice('device-gone', 'deleted'));
    const store = useDeviceRegistryStore();
    await store.load();
    expect(store.selectedDeviceId).toBeNull();

    await expect(store.resolveDeviceRoute('device-gone')).resolves.toBe('deleted');

    expect(store.routeDeviceState).toBe('deleted');
    expect(apiMocks.fetchManagedDevice).toHaveBeenCalledWith('device-gone');
    expect(store.selectedDeviceId).toBeNull();
    expect(store.removalNotice).toBe('受管设备不可用，请重新选择设备。');
  });

  it('classifies an unknown device without selecting anything', async () => {
    apiMocks.listManagedDevices.mockResolvedValue([managedDevice('device-a')]);
    apiMocks.fetchManagedDevice.mockRejectedValueOnce(
      new apiMocks.ApiError(404, { code: 'not_found', message: 'missing' }),
    );
    const store = useDeviceRegistryStore();
    await store.load();

    await expect(store.resolveDeviceRoute('device-absent')).resolves.toBe('unknown');

    expect(store.routeDeviceState).toBe('unknown');
    expect(store.selectedDeviceId).toBeNull();
    expect(store.removalNotice).toBeNull();
  });

  it('classifies a history-only device without selecting another device', async () => {
    apiMocks.listManagedDevices.mockResolvedValue([managedDevice('device-a')]);
    apiMocks.fetchManagedDevice.mockRejectedValueOnce(
      new apiMocks.ApiError(409, { code: 'not_managed', message: 'not managed' }),
    );
    const store = useDeviceRegistryStore();
    await store.load();
    expect(store.selectedDeviceId).toBeNull();

    await expect(store.resolveDeviceRoute('device-history')).resolves.toBe('history_only');

    expect(store.routeDeviceState).toBe('history_only');
    expect(store.selectedDeviceId).toBeNull();
  });

  it('never selects a managed device that the directory still omits', async () => {
    apiMocks.listManagedDevices.mockResolvedValue([managedDevice('device-a')]);
    apiMocks.fetchManagedDevice.mockResolvedValueOnce(managedDevice('device-new'));
    const store = useDeviceRegistryStore();
    await store.load();

    await expect(store.resolveDeviceRoute('device-new')).resolves.toBe('error');

    expect(store.routeDeviceState).toBe('error');
    expect(store.routeError).toBe('设备列表尚未包含该设备，请重试');
    expect(store.selectedDeviceId).toBeNull();
    expect(apiMocks.listManagedDevices).toHaveBeenCalledTimes(2);
  });

  it('ignores a stale A resolution once B started resolving', async () => {
    const staleDetail = deferred<ManagedDeviceSummary>();
    apiMocks.listManagedDevices.mockResolvedValue([managedDevice('device-b')]);
    apiMocks.fetchManagedDevice.mockReturnValueOnce(staleDetail.promise);
    const store = useDeviceRegistryStore();
    await store.load();

    const staleA = store.resolveDeviceRoute('device-a');
    await flushPromises();
    expect(apiMocks.fetchManagedDevice).toHaveBeenCalledWith('device-a');

    await expect(store.resolveDeviceRoute('device-b')).resolves.toBe('selected');

    staleDetail.resolve(managedDevice('device-a', 'deleted'));
    await expect(staleA).resolves.toBe('selected');
    await flushPromises();

    expect(store.routeDeviceId).toBe('device-b');
    expect(store.routeDeviceState).toBe('selected');
    expect(store.selectedDeviceId).toBe('device-b');
    expect(store.removalNotice).toBeNull();
    expect(store.routeError).toBeNull();
  });

  it('retries a failed directory load only when the resolution is forced', async () => {
    apiMocks.listManagedDevices.mockRejectedValueOnce(new Error('network down'));
    const store = useDeviceRegistryStore();

    await expect(store.resolveDeviceRoute('device-a')).resolves.toBe('error');
    expect(store.routeError).toBe('设备列表加载失败');
    await expect(store.resolveDeviceRoute('device-a')).resolves.toBe('error');
    expect(apiMocks.listManagedDevices).toHaveBeenCalledTimes(1);

    apiMocks.listManagedDevices.mockResolvedValueOnce([managedDevice('device-a')]);
    await expect(store.resolveDeviceRoute('device-a', { force: true })).resolves.toBe('selected');

    expect(store.selectedDeviceId).toBe('device-a');
    expect(store.routeDeviceState).toBe('selected');
  });

  it('leaves selection to the route after a removal', async () => {
    apiMocks.listManagedDevices.mockResolvedValue([
      managedDevice('device-a'),
      managedDevice('device-b'),
    ]);
    const store = useDeviceRegistryStore();
    await store.load();
    apiMocks.listManagedDevices.mockResolvedValue([managedDevice('device-b')]);
    await store.load();

    expect(store.selectedDeviceId).toBeNull();
    expect(store.removalNotice).toBeNull();
  });

  it('reports the routed device as deleted when a refresh removes it', async () => {
    apiMocks.listManagedDevices.mockResolvedValue([managedDevice('device-a')]);
    const store = useDeviceRegistryStore();
    await store.resolveDeviceRoute('device-a');
    expect(store.routeDeviceState).toBe('selected');

    apiMocks.listManagedDevices.mockResolvedValue([managedDevice('device-b')]);
    await store.load();

    expect(store.routeDeviceState).toBe('deleted');
    expect(store.selectedDeviceId).toBeNull();
  });

  it('shares a directory read while resolving a newer device URL', async () => {
    const list = deferred<ManagedDeviceSummary[]>();
    apiMocks.listManagedDevices.mockReturnValueOnce(list.promise);
    const store = useDeviceRegistryStore();

    const first = store.resolveDeviceRoute('device-a');
    const second = store.resolveDeviceRoute('device-b');
    expect(apiMocks.listManagedDevices).toHaveBeenCalledTimes(1);

    list.resolve([managedDevice('device-a'), managedDevice('device-b')]);
    await Promise.all([first, second]);
    expect(store.selectedDeviceId).toBe('device-b');
  });

  it('reports an aborted caller load as unresolved instead of selecting', async () => {
    apiMocks.listManagedDevices.mockResolvedValue([managedDevice('device-a')]);
    const store = useDeviceRegistryStore();
    const controller = new AbortController();
    const pending = store.load(controller.signal);

    controller.abort();
    await expect(pending).resolves.toBe(false);
    expect(store.selectedDeviceId).toBeNull();
    expect(store.state).toBe('loading');
  });
});
