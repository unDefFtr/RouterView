import { beforeEach, describe, expect, it, vi } from 'vitest';
import { flushPromises } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import type { ManagedDeviceSummary } from '@/api';
import { deferred } from '@/test/deferred';
import { useDeviceRegistryStore } from './deviceRegistry';

const apiMocks = vi.hoisted(() => ({
  listManagedDevices: vi.fn(),
}));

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
    onboarding_complete: true,
    config_revision: 0,
    poll_interval_secs: 3,
    deleted_at_ms: null,
    readiness: null,
  };
}

describe('device registry store', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    apiMocks.listManagedDevices.mockReset();
  });

  it('reports an explicit empty state with no devices', async () => {
    apiMocks.listManagedDevices.mockResolvedValue([]);
    const store = useDeviceRegistryStore();

    await expect(store.load()).resolves.toBe(true);

    expect(store.state).toBe('ready');
    expect(store.selectionState).toBe('empty');
    expect(store.selectedDeviceId).toBeNull();
  });

  it('bootstraps the sole managed device and never another one', async () => {
    apiMocks.listManagedDevices.mockResolvedValue([managedDevice('device-a')]);
    const store = useDeviceRegistryStore();

    await store.load();

    expect(store.selectionState).toBe('selected');
    expect(store.selectedDeviceId).toBe('device-a');
    expect(store.selectedDevice?.device_id).toBe('device-a');
  });

  it('requires an explicit selection when several devices are managed', async () => {
    apiMocks.listManagedDevices.mockResolvedValue([
      managedDevice('device-a'),
      managedDevice('device-b'),
    ]);
    const store = useDeviceRegistryStore();

    await store.load();

    expect(store.selectionState).toBe('selection_required');
    expect(store.selectedDeviceId).toBeNull();
  });

  it('keeps only managed devices and rejects unknown selections', async () => {
    apiMocks.listManagedDevices.mockResolvedValue([
      managedDevice('device-a'),
      managedDevice('device-deleted', 'deleted'),
      managedDevice('device-history', 'history_only'),
    ]);
    const store = useDeviceRegistryStore();

    await store.load();

    expect(store.devices.map(device => device.device_id)).toEqual(['device-a']);
    expect(store.selectDevice('device-history')).toBe(false);
    expect(store.selectDevice('device-unknown')).toBe(false);
    expect(store.selectedDeviceId).toBe('device-a');
    expect(store.selectDevice(null)).toBe(true);
    expect(store.selectedDeviceId).toBeNull();
  });

  it('clears the selection on deletion and never promotes a remaining device', async () => {
    apiMocks.listManagedDevices.mockResolvedValue([managedDevice('device-a')]);
    const store = useDeviceRegistryStore();
    await store.load();
    expect(store.selectedDeviceId).toBe('device-a');

    store.removeDevice('device-a');
    expect(store.selectedDeviceId).toBeNull();

    apiMocks.listManagedDevices.mockResolvedValue([managedDevice('device-b')]);
    await store.load();

    expect(store.devices.map(device => device.device_id)).toEqual(['device-b']);
    expect(store.selectedDeviceId).toBeNull();
    expect(store.selectionState).toBe('selection_required');
  });

  it('suppresses the sole-device bootstrap after a refresh removes an ID', async () => {
    apiMocks.listManagedDevices.mockResolvedValue([
      managedDevice('device-a'),
      managedDevice('device-b'),
    ]);
    const store = useDeviceRegistryStore();
    await store.load();
    expect(store.selectDevice('device-a')).toBe(true);

    apiMocks.listManagedDevices.mockResolvedValue([managedDevice('device-b')]);
    await store.load();

    expect(store.selectedDeviceId).toBeNull();
    expect(store.devices.map(device => device.device_id)).toEqual(['device-b']);
  });

  it('keeps the previous list and selection when a load fails', async () => {
    apiMocks.listManagedDevices.mockResolvedValue([managedDevice('device-a')]);
    const store = useDeviceRegistryStore();
    await store.load();

    apiMocks.listManagedDevices.mockRejectedValue(new Error('network down'));
    await expect(store.load()).resolves.toBe(false);

    expect(store.state).toBe('error');
    expect(store.error).toBe('设备列表加载失败');
    expect(store.selectionState).toBe('error');
    expect(store.devices.map(device => device.device_id)).toEqual(['device-a']);
    expect(store.selectedDeviceId).toBe('device-a');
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
    expect(store.selectedDeviceId).toBe('device-b');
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
    expect(store.selectionState).toBe('loading');
  });
});
