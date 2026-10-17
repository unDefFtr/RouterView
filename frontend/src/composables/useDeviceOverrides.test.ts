import { beforeEach, describe, expect, it, vi } from 'vitest';
import { flushPromises, mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import type { ManagedDeviceSummary } from '@/api';
import type { Device } from '@/types/dashboard';
import DeviceDetail from '@/components/devices/DeviceDetail.vue';
import { useDashboardStore } from '@/stores/dashboard';
import { useAuthStore } from '@/stores/auth';
import {
  reconcileDeviceOverrides,
  useDeviceOverrides,
} from './useDeviceOverrides';

const apiMocks = vi.hoisted(() => ({
  fetchDeviceOverrides: vi.fn(),
  listManagedDevices: vi.fn(),
  updateDeviceOverride: vi.fn(),
}));

vi.mock('@/api', () => apiMocks);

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

describe('useDeviceOverrides', () => {
  beforeEach(async () => {
    setActivePinia(createPinia());
    const auth = useAuthStore();
    auth.state = 'authenticated';
    auth.user = {
      username: 'admin', display_name: 'Local administrator', role: 'admin',
      session_kind: 'standard', auth_method: 'password', provider_name: null,
      capabilities: ['read', 'configure', 'manage_devices', 'manage_sessions'],
    };
    apiMocks.listManagedDevices.mockReset();
    apiMocks.listManagedDevices.mockResolvedValue([managedDevice('device-a')]);
    apiMocks.fetchDeviceOverrides.mockReset();
    apiMocks.fetchDeviceOverrides.mockResolvedValue([]);
    apiMocks.updateDeviceOverride.mockReset();
    apiMocks.updateDeviceOverride.mockResolvedValue([]);
    await useDeviceOverrides().loadOverrides();
  });

  it('uses overrides carried by the authoritative device snapshot', () => {
    const overrides = useDeviceOverrides();
    const serverDevice = {
      ...device,
      custom_name: 'Office PC',
      custom_type: 'laptop',
    };

    expect(overrides.displayName(serverDevice)).toBe('Office PC');
    expect(overrides.displayType(serverDevice)).toBe('laptop');
    expect(overrides.hasOverride(serverDevice)).toBe(true);
  });

  it('loads and saves overrides for the single managed device', async () => {
    const overrides = useDeviceOverrides();

    await overrides.loadOverrides();
    expect(apiMocks.fetchDeviceOverrides).toHaveBeenLastCalledWith('device-a');
    expect(overrides.scopeState.value).toBe('ready');
    expect(overrides.scopeDeviceId.value).toBe('device-a');

    await overrides.saveOverride(device.mac, 'Office PC', 'desktop');
    expect(apiMocks.updateDeviceOverride).toHaveBeenCalledWith('device-a', device.mac, {
      custom_name: 'Office PC',
      custom_type: 'desktop',
    });
    expect(overrides.overrideMap.value.size).toBe(1);
  });

  it('uses a successful save only until the next server device state arrives', async () => {
    const staleDevice = {
      ...device,
      custom_name: 'Old name',
      custom_type: 'camera',
    };
    const overrides = useDeviceOverrides();

    await overrides.saveOverride(device.mac, null, null);

    expect(overrides.displayName(staleDevice)).toBe(device.hostname);
    expect(overrides.displayType(staleDevice)).toBe(device.device_type);
    expect(overrides.hasOverride(staleDevice)).toBe(false);

    const otherSessionDevice = {
      ...device,
      custom_name: 'Changed elsewhere',
      custom_type: 'printer',
    };
    useDashboardStore().handleUpdate({
      system: null,
      gateway: null,
      interfaces: null,
      isp: null,
      traffic: null,
      latency_probes: null,
      wifi: {
        interface_count: 1,
        client_count: 1,
        packet_loss_pct: 0,
        retransmit_pct: 0,
        devices: [otherSessionDevice],
      },
      stability: null,
      interface_statuses: null,
      timestamp: new Date().toISOString(),
      wans: null,
      wans_isp: null,
      wan_traffic_points: null,
    });

    expect(overrides.overrideMap.value.size).toBe(0);
    expect(overrides.displayName(otherSessionDevice)).toBe('Changed elsewhere');
    expect(overrides.displayType(otherSessionDevice)).toBe('printer');
  });

  it('does not recreate pending state when a broadcast beats the PUT response', async () => {
    let finishRequest!: () => void;
    apiMocks.updateDeviceOverride.mockReturnValueOnce(new Promise<void>((resolve) => {
      finishRequest = resolve;
    }));
    const overrides = useDeviceOverrides();
    const saving = overrides.saveOverride(device.mac, 'Office PC', 'desktop');

    reconcileDeviceOverrides();
    finishRequest();
    await saving;

    expect(overrides.overrideMap.value.size).toBe(0);
  });

  it('keeps a pending write bound to the device it was captured for', async () => {
    let finishRequest!: () => void;
    apiMocks.updateDeviceOverride.mockReturnValueOnce(new Promise<void>((resolve) => {
      finishRequest = resolve;
    }));
    const overrides = useDeviceOverrides();
    const saving = overrides.saveOverride(device.mac, 'Office PC', 'desktop');
    expect(overrides.scopeDeviceId.value).toBe('device-a');

    // A later scope resolution points at another device while the PUT is open.
    apiMocks.listManagedDevices.mockResolvedValue([managedDevice('device-b')]);
    await overrides.loadOverrides();
    expect(overrides.scopeDeviceId.value).toBe('device-b');

    finishRequest();
    await saving;

    expect(apiMocks.updateDeviceOverride).toHaveBeenCalledTimes(1);
    expect(apiMocks.updateDeviceOverride).toHaveBeenCalledWith('device-a', device.mac, {
      custom_name: 'Office PC',
      custom_type: 'desktop',
    });
    // The authoritative reload already reconciled this write away.
    expect(overrides.overrideMap.value.size).toBe(0);
  });

  it('clears pending state when a complete REST override list arrives', async () => {
    const overrides = useDeviceOverrides();
    await overrides.saveOverride(device.mac, 'Office PC', 'desktop');
    expect(overrides.overrideMap.value.size).toBe(1);

    await overrides.loadOverrides();

    expect(overrides.overrideMap.value.size).toBe(0);
  });

  it('refuses writes without exactly one managed device', async () => {
    apiMocks.fetchDeviceOverrides.mockClear();
    apiMocks.updateDeviceOverride.mockClear();
    apiMocks.listManagedDevices.mockResolvedValue([]);
    const overrides = useDeviceOverrides();
    await overrides.loadOverrides();
    expect(overrides.scopeState.value).toBe('empty');
    expect(overrides.scopeDeviceId.value).toBeNull();
    await expect(overrides.saveOverride(device.mac, 'Office PC', 'desktop'))
      .rejects.toThrow('设备上下文不可用');

    apiMocks.listManagedDevices.mockResolvedValue([
      managedDevice('device-a'),
      managedDevice('device-b'),
    ]);
    await overrides.loadOverrides();
    expect(overrides.scopeState.value).toBe('multiple');
    expect(overrides.scopeDeviceId.value).toBeNull();

    expect(apiMocks.fetchDeviceOverrides).not.toHaveBeenCalled();
    expect(apiMocks.updateDeviceOverride).not.toHaveBeenCalled();
  });

  it('exposes the failure state when the device scope cannot be resolved', async () => {
    apiMocks.listManagedDevices.mockRejectedValue(new Error('scope failed'));
    const overrides = useDeviceOverrides();
    await overrides.loadOverrides();

    expect(overrides.scopeState.value).toBe('error');
    expect(overrides.scopeDeviceId.value).toBeNull();
    await expect(overrides.saveOverride(device.mac, 'Office PC', 'desktop'))
      .rejects.toThrow('设备上下文不可用');
    expect(apiMocks.updateDeviceOverride).not.toHaveBeenCalled();
  });

  it('updates the detail panel immediately after a successful edit', async () => {
    const wrapper = mount(DeviceDetail, {
      props: { device, isOverlay: false },
      global: { stubs: { FeatherIcon: true } },
    });

    await wrapper.get('.edit-btn').trigger('click');
    await wrapper.get('#device-edit-name').setValue('Camera Hall');
    await wrapper.get('#device-edit-type').setValue('camera');
    await wrapper.get('.save-btn').trigger('click');
    await flushPromises();

    expect(apiMocks.updateDeviceOverride).toHaveBeenCalledWith('device-a', device.mac, {
      custom_name: 'Camera Hall',
      custom_type: 'camera',
    });
    expect(wrapper.get('.detail-hostname').text()).toBe('Camera Hall');
    expect(wrapper.get('.detail-type').text()).toBe('摄像头');
  });

  it('disables terminal edits when no single device scope is available', async () => {
    apiMocks.listManagedDevices.mockResolvedValue([]);
    await useDeviceOverrides().loadOverrides();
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
