import { beforeEach, describe, expect, it, vi } from 'vitest';
import { flushPromises, mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import type { ManagedDeviceSummary } from '@/api';
import type { Device } from '@/types/dashboard';
import DeviceDetail from '@/components/devices/DeviceDetail.vue';
import { useDeviceRegistryStore } from '@/stores/deviceRegistry';
import { useAuthStore } from '@/stores/auth';
import {
  clearDeviceOverrides,
  reconcileDeviceOverrides,
  resetDeviceOverrides,
  useDeviceOverrides,
} from './useDeviceOverrides';
import { deferred } from '@/test/deferred';

const apiMocks = vi.hoisted(() => ({
  fetchDeviceOverrides: vi.fn(),
  updateDeviceOverride: vi.fn(),
}));

vi.mock('@/api', async (importOriginal) => ({
  ...await importOriginal<Record<string, unknown>>(),
  ...apiMocks,
}));

function managedDevice(deviceId: string): ManagedDeviceSummary {
  return {
    device_id: deviceId,
    display_name: null,
    lifecycle: 'managed',
    hardware_identity: null,
    configured: true,
    onboarding_complete: true,
    config_revision: 0,
    poll_interval_secs: 3,
    deleted_at_ms: null,
    workspace_id: 'workspace-a',
    asset_id: null,
    readiness: null,
  };
}

const device: Device = {
  mac: 'AA:BB:CC:DD:EE:FF',
  hostname: 'workstation',
  ip: '192.168.88.10',
  device_type: 'desktop',
  signal: null,
  connected_duration: 120,
  dhcp_status: 'bound',
  dhcp_expires: null,
  interface: 'bridge',
  arp_status: 'reachable',
};

function selectDevice(deviceId: string): void {
  const registry = useDeviceRegistryStore();
  registry.devices = [managedDevice(deviceId)];
  registry.state = 'ready';
  expect(registry.selectDevice(deviceId)).toBe(true);
}

describe('useDeviceOverrides', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    resetDeviceOverrides();
    const auth = useAuthStore();
    auth.state = 'authenticated';
    auth.user = {
      username: 'admin', display_name: 'Local administrator', role: 'admin',
      session_kind: 'standard', auth_method: 'password', provider_name: null,
      capabilities: ['read', 'configure', 'manage_devices', 'manage_sessions'],
    };
    apiMocks.fetchDeviceOverrides.mockReset();
    apiMocks.fetchDeviceOverrides.mockResolvedValue([]);
    apiMocks.updateDeviceOverride.mockReset();
    apiMocks.updateDeviceOverride.mockResolvedValue([]);
  });

  it('keeps the same MAC independent per device', async () => {
    const overrides = useDeviceOverrides();
    await overrides.loadOverrides('device-a');
    await overrides.loadOverrides('device-b');

    await overrides.saveOverride('device-a', device.mac, 'A name', 'laptop');
    await overrides.saveOverride('device-b', device.mac, 'B name', 'phone');

    expect(apiMocks.updateDeviceOverride).toHaveBeenNthCalledWith(
      1,
      'device-a',
      device.mac,
      { custom_name: 'A name', custom_type: 'laptop' },
      expect.any(AbortSignal),
    );
    expect(overrides.displayName('device-a', device)).toBe('A name');
    expect(overrides.displayType('device-a', device)).toBe('laptop');
    expect(overrides.displayName('device-b', device)).toBe('B name');
    expect(overrides.displayType('device-b', device)).toBe('phone');
    expect(overrides.displayName(null, device)).toBe(device.hostname);
    expect(overrides.displayType(null, device)).toBe(device.device_type);
  });

  it('reconciles only the device whose authoritative state arrived', async () => {
    const overrides = useDeviceOverrides();
    await overrides.saveOverride('device-a', device.mac, 'A name', null);
    await overrides.saveOverride('device-b', device.mac, 'B name', null);

    reconcileDeviceOverrides('device-b');

    expect(overrides.displayName('device-a', device)).toBe('A name');
    expect(overrides.displayName('device-b', device)).toBe(device.hostname);
  });

  it('clears pending state when an authoritative REST list arrives', async () => {
    const overrides = useDeviceOverrides();
    await overrides.saveOverride('device-a', device.mac, 'A name', null);
    expect(overrides.overrideMap.value.size).toBe(1);

    await overrides.loadOverrides('device-a');

    expect(apiMocks.fetchDeviceOverrides).toHaveBeenLastCalledWith('device-a', expect.any(AbortSignal));
    expect(overrides.overrideMap.value.size).toBe(0);
  });

  it('keeps a save bound to its device across a selection change', async () => {
    const { promise, resolve } = deferred<never[]>();
    apiMocks.updateDeviceOverride.mockReturnValueOnce(promise);
    const overrides = useDeviceOverrides();

    const saving = overrides.saveOverride('device-a', device.mac, 'A name', null);
    await overrides.loadOverrides('device-b');
    resolve([]);
    await saving;

    expect(apiMocks.updateDeviceOverride).toHaveBeenCalledWith(
      'device-a',
      device.mac,
      { custom_name: 'A name', custom_type: null },
      expect.any(AbortSignal),
    );
    expect(overrides.displayName('device-a', device)).toBe('A name');
    expect(overrides.displayName('device-b', device)).toBe(device.hostname);
  });

  it('never recreates an entry after the device was cleared', async () => {
    const { promise, resolve } = deferred<never[]>();
    apiMocks.updateDeviceOverride.mockReturnValueOnce(promise);
    const overrides = useDeviceOverrides();

    const saving = overrides.saveOverride('device-a', device.mac, 'A name', null);
    clearDeviceOverrides('device-a');
    resolve([]);
    await saving;

    expect(overrides.overrideMap.value.size).toBe(0);
    expect(overrides.displayName('device-a', device)).toBe(device.hostname);
  });

  it('aborts a load for another device', async () => {
    const { promise, reject } = deferred<never[]>();
    apiMocks.fetchDeviceOverrides.mockImplementationOnce((_deviceId, signal: AbortSignal) => {
      signal.addEventListener('abort', () => reject(new DOMException('Aborted', 'AbortError')));
      return promise;
    });
    const overrides = useDeviceOverrides();

    const firstLoad = overrides.loadOverrides('device-a');
    await overrides.loadOverrides('device-b');
    await firstLoad;

    expect(overrides.loadingDeviceIds.value.has('device-a')).toBe(false);
    expect(apiMocks.fetchDeviceOverrides).toHaveBeenLastCalledWith(
      'device-b',
      expect.any(AbortSignal),
    );
  });

  it('discards pending writes and controllers on session reset', async () => {
    const { promise, resolve } = deferred<never[]>();
    apiMocks.updateDeviceOverride.mockReturnValueOnce(promise);
    const overrides = useDeviceOverrides();

    const saving = overrides.saveOverride('device-a', device.mac, 'A name', null);
    resetDeviceOverrides();
    resolve([]);
    await saving;

    expect(overrides.overrideMap.value.size).toBe(0);
    expect(overrides.loadingDeviceIds.value.size).toBe(0);
  });

  it('rejects writes without an explicit device', async () => {
    const overrides = useDeviceOverrides();
    await expect(overrides.saveOverride('', device.mac, 'A name', null))
      .rejects.toThrow('设备上下文不可用');
    expect(apiMocks.updateDeviceOverride).not.toHaveBeenCalled();
  });

  it('updates the detail panel for the selected device after a successful edit', async () => {
    selectDevice('device-a');
    await useDeviceOverrides().loadOverrides('device-a');
    const wrapper = mount(DeviceDetail, {
      props: { device, isOverlay: false },
      global: { stubs: { FeatherIcon: true } },
    });

    await wrapper.get('.edit-btn').trigger('click');
    await wrapper.get('#device-edit-name').setValue('Camera Hall');
    await wrapper.get('#device-edit-type').setValue('camera');
    await wrapper.get('.save-btn').trigger('click');
    await flushPromises();

    expect(apiMocks.updateDeviceOverride).toHaveBeenCalledWith(
      'device-a',
      device.mac,
      { custom_name: 'Camera Hall', custom_type: 'camera' },
      expect.any(AbortSignal),
    );
    expect(wrapper.get('.detail-hostname').text()).toBe('Camera Hall');
    expect(wrapper.get('.detail-type').text()).toBe('摄像头');
  });

  it('disables terminal edits without a selected device', async () => {
    const registry = useDeviceRegistryStore();
    registry.devices = [];
    registry.state = 'ready';
    const wrapper = mount(DeviceDetail, {
      props: { device, isOverlay: false },
      global: { stubs: { FeatherIcon: true } },
    });

    const button = wrapper.get('.edit-btn');
    expect(button.attributes('disabled')).toBeDefined();
    expect(button.attributes('title')).toBe('暂无受管设备，无法保存自定义名称');
    expect(wrapper.get('[role="status"]').text()).toBe('暂无受管设备，无法保存自定义名称');
  });
});
