import { beforeEach, describe, expect, it } from 'vitest';
import { mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import DashboardView from './DashboardView.vue';
import type { ManagedDeviceSummary } from '@/api';
import type { DashboardSnapshot } from '@/types/dashboard';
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

function snapshot(): DashboardSnapshot {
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
    interfaces: { ethernet_count: 2, wifi_count: 1, connected_devices: 3, wifi_online: true },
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
      client_count: 0,
      packet_loss_pct: 0,
      retransmit_pct: 0,
      devices: [],
    },
    interface_statuses: [],
    timestamp: new Date().toISOString(),
    wans: [],
    wans_isp: [],
    wan_traffic_points: [],
  };
}

let pinia: ReturnType<typeof createPinia>;

function mountView() {
  return mount(DashboardView, {
    global: {
      plugins: [pinia],
      stubs: {
        FeatherIcon: true,
        TrafficChart: true,
        ConnectedDevicesCard: true,
      },
    },
  });
}

describe('DashboardView device scope', () => {
  beforeEach(() => {
    pinia = createPinia();
    setActivePinia(pinia);
  });

  it('renders the selected device model and rates without a scope banner', () => {
    const registry = useDeviceRegistryStore();
    registry.devices = [managedDevice('device-a')];
    registry.state = 'ready';
    expect(registry.selectDevice('device-a')).toBe(true);
    useDashboardStore().applySnapshot('device-a', snapshot());
    useDashboardStore().wsConnected = true;

    const wrapper = mountView();

    expect(wrapper.text()).toContain('RB5009UG');
    expect(wrapper.text()).toContain('2.0');
    expect(wrapper.text()).toContain('Mbps');
    expect(wrapper.find('.connection-banner').exists()).toBe(false);
    expect(wrapper.find('select').exists()).toBe(false);
  });

  it('announces an empty registry without a device selector', () => {
    const registry = useDeviceRegistryStore();
    registry.devices = [];
    registry.state = 'ready';

    const wrapper = mountView();

    expect(wrapper.get('.connection-banner').text()).toContain('暂无受管设备');
    expect(wrapper.find('select').exists()).toBe(false);
  });

  it('announces selection-required without a device selector', () => {
    const registry = useDeviceRegistryStore();
    registry.devices = [managedDevice('device-a'), managedDevice('device-b')];
    registry.state = 'ready';

    const wrapper = mountView();

    expect(wrapper.get('.connection-banner').text())
      .toContain('检测到多台受管设备，请选择设备后查看实时数据');
    expect(wrapper.find('select').exists()).toBe(false);
  });
});

describe('DashboardView connection banner', () => {
  beforeEach(() => {
    pinia = createPinia();
    setActivePinia(pinia);
  });

  function selectDeviceA(): void {
    const registry = useDeviceRegistryStore();
    registry.devices = [managedDevice('device-a')];
    registry.state = 'ready';
    expect(registry.selectDevice('device-a')).toBe(true);
  }

  it('names a missing WebSocket transport', () => {
    selectDeviceA();
    useDashboardStore().wsConnected = false;

    const wrapper = mountView();

    expect(wrapper.get('.connection-banner').text()).toContain('WebSocket 未连接');
  });

  it('names an unreachable RouterOS device while the transport is up', () => {
    selectDeviceA();
    const dashboard = useDashboardStore();
    dashboard.wsConnected = true;
    dashboard.applyConnectionStatus('device-a', false, null);

    const wrapper = mountView();

    const banner = wrapper.get('.connection-banner');
    expect(banner.text()).toContain('RouterOS 未连接');
    expect(banner.text()).not.toContain('WebSocket 未连接');
  });

  it('reports stale live data when both layers are up', () => {
    selectDeviceA();
    const dashboard = useDashboardStore();
    dashboard.applySnapshot('device-a', {
      ...snapshot(),
      timestamp: '2020-01-01T00:00:00Z',
    });
    dashboard.wsConnected = true;

    const wrapper = mountView();

    const banner = wrapper.get('.connection-banner');
    expect(banner.text()).toContain('实时数据已过期');
    expect(banner.text()).not.toContain('RouterOS 未连接');
  });
});
