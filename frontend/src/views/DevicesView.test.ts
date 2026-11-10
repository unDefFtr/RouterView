import { beforeEach, describe, expect, it } from 'vitest';
import { mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import DevicesView from './DevicesView.vue';
import type { DashboardSnapshot, Device } from '@/types/dashboard';
import type { ManagedDeviceSummary } from '@/api';
import { useDashboardStore } from '@/stores/dashboard';
import { useDeviceRegistryStore } from '@/stores/deviceRegistry';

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

function terminal(mac: string, hostname: string): Device {
  return {
    mac,
    hostname,
    ip: '192.168.88.20',
    device_type: 'wifi',
    signal: -60,
    connected_duration: 60,
    dhcp_status: 'bound',
    dhcp_expires: null,
    interface: 'wifi1',
    arp_status: 'reachable',
  };
}

function snapshot(devices: Device[]): DashboardSnapshot {
  return {
    system: {
      model: 'RB5009UG',
      version: '7.15',
      uptime: '2d',
      uptime_seconds: 172_800,
      cpu_load: 10,
      free_memory: 50,
      total_memory: 100,
      total_hdd: 100,
      free_hdd: 90,
      architecture: 'arm64',
      board_name: 'rb5009',
    },
    gateway: {
      wan_interface: 'ether1',
      wan_ip: '192.0.2.2',
      gateway_ip: '192.0.2.1',
      wan_online: true,
      ip_allocations: 1,
      wans: [],
    },
    interfaces: { ethernet_count: 2, wifi_count: 1, connected_devices: devices.length, wifi_online: true },
    isp: {
      name: 'Example ISP',
      online: true,
      monthly_usage_gb: 12,
      download_bps: 2_000_000,
      upload_bps: 500_000,
      connection_count: 5,
      wans: [],
    },
    traffic: { points: [] },
    wifi: {
      interface_count: 1,
      client_count: devices.length,
      packet_loss_pct: 0,
      retransmit_pct: 0,
      devices,
    },
    interface_statuses: [],
    timestamp: new Date().toISOString(),
    wans: [],
    wans_isp: [],
    wan_traffic_points: [],
  };
}

describe('DevicesView device scope', () => {
  let pinia: ReturnType<typeof createPinia>;

  beforeEach(() => {
    pinia = createPinia();
    setActivePinia(pinia);
  });

  it('renders only the selected device terminals and replaces them on a switch', async () => {
    const registry = useDeviceRegistryStore();
    const dashboard = useDashboardStore();
    registry.devices = [managedDevice('device-a'), managedDevice('device-b')];
    registry.state = 'ready';
    expect(registry.selectDevice('device-a')).toBe(true);
    dashboard.applySnapshot('device-a', snapshot([terminal('AA:AA:AA:AA:AA:AA', 'alpha-laptop')]));
    dashboard.applySnapshot('device-b', snapshot([terminal('BB:BB:BB:BB:BB:BB', 'beta-phone')]));

    const wrapper = mount(DevicesView, {
      global: { plugins: [pinia], stubs: { FeatherIcon: true } },
    });

    expect(wrapper.text()).toContain('alpha-laptop');
    expect(wrapper.text()).not.toContain('beta-phone');
    expect(wrapper.findAll('.device-row')).toHaveLength(1);

    await wrapper.get('.device-row').trigger('click');
    expect(wrapper.find('.detail-panel').exists()).toBe(true);
    expect(wrapper.get('.detail-panel').text()).toContain('alpha-laptop');

    registry.selectDevice('device-b');
    await wrapper.vm.$nextTick();

    expect(wrapper.text()).toContain('beta-phone');
    expect(wrapper.text()).not.toContain('alpha-laptop');
    expect(wrapper.find('.detail-placeholder').exists()).toBe(true);
    expect(wrapper.find('.detail-panel').exists()).toBe(false);

    registry.selectDevice('device-a');
    await wrapper.vm.$nextTick();

    expect(wrapper.text()).toContain('alpha-laptop');
    expect(wrapper.find('.detail-placeholder').exists()).toBe(true);
    expect(wrapper.find('.detail-panel').exists()).toBe(false);
  });

  it('shows no terminals and the scope notice without a selection', async () => {
    const registry = useDeviceRegistryStore();
    registry.devices = [managedDevice('device-a'), managedDevice('device-b')];
    registry.state = 'ready';

    const wrapper = mount(DevicesView, {
      global: { plugins: [pinia], stubs: { FeatherIcon: true } },
    });

    expect(wrapper.findAll('.device-row')).toHaveLength(0);
    expect(wrapper.get('[role="status"]').text()).toContain('请选择受管设备');
  });
});
