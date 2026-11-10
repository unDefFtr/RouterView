import { beforeEach, describe, expect, it } from 'vitest';
import { createPinia, setActivePinia } from 'pinia';
import type { ManagedDeviceSummary } from '@/api';
import type {
  DashboardSnapshot,
  DashboardUpdate,
  LatencyProbe,
  SystemInfo,
  WanEntry,
} from '@/types/dashboard';
import { useDashboardStore } from './dashboard';
import { useDeviceRegistryStore } from './deviceRegistry';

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

const system = (model: string): SystemInfo => ({
  model,
  version: '7.15',
  uptime: '1d',
  uptime_seconds: 86_400,
  cpu_load: 1,
  free_memory: 1,
  total_memory: 2,
  total_hdd: 3,
  free_hdd: 1,
  architecture: 'arm64',
  board_name: 'rb5009',
});

const wan = (name: string, download: number, upload: number): WanEntry => ({
  wan_name: name,
  wan_ip: '192.0.2.2',
  gateway_ip: '192.0.2.1',
  online: true,
  download_bps: download,
  upload_bps: upload,
  is_primary: false,
});

const point = (timestamp: string, download_bps: number, wanName?: string) => ({
  timestamp,
  download_bps,
  upload_bps: download_bps / 10,
  wan_name: wanName,
});

const snapshot = (overrides: Partial<DashboardSnapshot> = {}): DashboardSnapshot => ({
  system: system('A'),
  gateway: {
    wan_interface: 'ether1',
    wan_ip: '192.0.2.2',
    gateway_ip: '192.0.2.1',
    wan_online: true,
    ip_allocations: 1,
    wans: [],
  },
  interfaces: {
    ethernet_count: 2,
    wifi_count: 1,
    connected_devices: 3,
    wifi_online: true,
  },
  isp: {
    name: 'ISP',
    online: true,
    monthly_usage_gb: 1,
    download_bps: 1_000,
    upload_bps: 100,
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
  ...overrides,
});

const update = (
  timestamp: string,
  patch: Partial<DashboardUpdate>,
): DashboardUpdate => ({
  system: null,
  gateway: null,
  interfaces: null,
  isp: null,
  traffic: null,
  wifi: null,
  interface_statuses: null,
  timestamp,
  wans: null,
  wans_isp: null,
  wan_traffic_points: null,
  ...patch,
});

function selectDevice(deviceId: string): void {
  const registry = useDeviceRegistryStore();
  registry.devices = [managedDevice(deviceId)];
  expect(registry.selectDevice(deviceId)).toBe(true);
}

describe('dashboard store', () => {
  beforeEach(() => setActivePinia(createPinia()));

  it('keeps device snapshots, rates and selections separate', () => {
    const store = useDashboardStore();
    const timestamp = new Date().toISOString();

    selectDevice('device-a');
    store.applySnapshot('device-a', snapshot({
      system: system('A'),
      wans: [wan('ether1', 1_000, 100)],
      wan_traffic_points: [point(timestamp, 1_000, 'ether1')],
    }));
    selectDevice('device-b');
    store.applySnapshot('device-b', snapshot({
      system: system('B'),
      wans: [wan('ether1', 2_000, 200)],
      wan_traffic_points: [point(timestamp, 2_000, 'ether1')],
    }));

    expect(store.system.model).toBe('B');
    expect(store.totalDownloadBps).toBe(2_000);
    expect(store.deviceState('device-a')?.system.model).toBe('A');
    expect(store.deviceState('device-a')?.wanTrafficBuffers.ether1).toHaveLength(1);

    store.selectWan('ether1');
    expect(store.selectedWan).toBe('ether1');
    selectDevice('device-a');
    expect(store.selectedWan).toBeNull();
    expect(store.deviceState('device-b')?.selectedWan).toBe('ether1');

    store.selectWan('ether1');
    selectDevice('device-b');
    expect(store.currentDownloadBps).toBe(2_000);
    expect(store.selectedWan).toBe('ether1');
  });

  it('applies updates only to their explicit device', () => {
    const store = useDashboardStore();
    const timestamp = new Date().toISOString();
    store.applySnapshot('device-a', snapshot({ system: system('A') }));
    store.applySnapshot('device-b', snapshot({ system: system('B') }));

    store.applyUpdate('device-b', update(timestamp, { system: system('B2') }));

    expect(store.deviceState('device-b')?.system.model).toBe('B2');
    expect(store.deviceState('device-a')?.system.model).toBe('A');
  });

  it('deletes, evicts and retains only the intended device records', () => {
    const store = useDashboardStore();
    const timestamp = new Date().toISOString();
    for (const deviceId of ['device-a', 'device-b', 'device-c']) {
      store.applySnapshot(deviceId, snapshot({ wans: [wan('ether1', 1, 1)] }));
    }
    selectDevice('device-b');
    store.selectWan('ether1');
    store.selectInterface('wan-1', 'ether1');

    store.clearDevice('device-a');
    expect(store.deviceState('device-a')).toBeNull();
    expect(store.deviceState('device-b')).not.toBeNull();

    store.evictDeviceLive('device-b');
    const evicted = store.deviceState('device-b');
    expect(evicted?.system.model).toBe('—');
    expect(evicted?.selectedWan).toBe('ether1');
    expect(evicted?.selectedInterfaceKey).toBe('wan-1');
    expect(evicted?.lastPollTimestamp).toBeNull();

    store.evictDeviceLive('device-missing');
    expect(store.deviceState('device-missing')).toBeNull();

    store.retainDevices(['device-b']);
    expect(Object.keys(store.byDevice)).toEqual(['device-b']);
    expect(timestamp).toBeTruthy();
  });

  it('tracks readiness and freshness per device and drops reset payloads from live', () => {
    const store = useDashboardStore();
    const now = Date.now();
    store.wsConnected = true;
    selectDevice('device-a');
    store.applyConnectionStatus('device-a', true, new Date(now).toISOString());

    expect(store.routerosConnected).toBe(true);
    expect(store.isLive).toBe(true);

    store.refreshFreshness(now + 45_001);
    expect(store.isLive).toBe(false);

    selectDevice('device-b');
    expect(store.routerosConnected).toBe(false);
    expect(store.isLive).toBe(false);

    store.refreshFreshness(now);
    selectDevice('device-a');
    store.markDeviceReset('device-a');
    expect(store.routerosConnected).toBe(false);
    expect(store.isLive).toBe(false);
    expect(store.deviceState('device-a')?.lastPollTimestamp).toBe(new Date(now).toISOString());

    store.markDeviceReset('device-missing');
    expect(store.deviceState('device-missing')).toBeNull();
    store.setDeviceError('device-missing', 'unknown_device');
    expect(store.deviceState('device-missing')).toBeNull();
  });

  it('stores the safe protocol error code for the device', () => {
    const store = useDashboardStore();
    store.applySnapshot('device-a', snapshot());
    store.setDeviceError('device-a', 'device_stream_closed');
    expect(store.deviceState('device-a')?.lastError).toBe('device_stream_closed');
    expect(store.lastError).toBeNull();
    selectDevice('device-a');
    expect(store.lastError).toBe('device_stream_closed');
  });

  it('applies host-level probe state without any device', () => {
    const store = useDashboardStore();
    const probe: LatencyProbe = {
      target: 'dns',
      host: '1.1.1.1',
      latency_ms: 12,
      status: 'good',
      category: 'dns',
    };

    store.applyServiceSnapshot({
      latency_probes: [probe],
      stability: { online_rate: 99, segments: [], window_minutes: 30 },
      timestamp: new Date().toISOString(),
    });

    expect(store.latencyProbes).toHaveLength(1);
    expect(store.onlineRateFormatted).toBe('99.0%');
    expect(store.byDevice).toEqual({});
    expect(store.system.model).toBe('—');

    store.applyUpdate('device-a', update(new Date().toISOString(), { system: system('A') }));
    expect(store.latencyProbes).toHaveLength(1);
  });

  it('writes WAN and interface selections only to the active record', () => {
    const store = useDashboardStore();
    store.applySnapshot('device-a', snapshot({ wans: [wan('ether1', 1, 1), wan('ether2', 2, 2)] }));
    store.applySnapshot('device-b', snapshot({ wans: [wan('ether1', 3, 3), wan('ether2', 4, 4)] }));

    selectDevice('device-a');
    store.selectWan('ether2');
    expect(store.deviceState('device-a')?.selectedWan).toBe('ether2');
    expect(store.deviceState('device-b')?.selectedWan).toBeNull();

    store.selectWan('missing');
    expect(store.selectedWan).toBeNull();

    store.selectInterface('if-1', 'ether1');
    expect(store.deviceState('device-a')?.selectedInterfaceKey).toBe('if-1');
    expect(store.deviceState('device-a')?.selectedWan).toBe('ether1');
    expect(store.deviceState('device-b')?.selectedInterfaceKey).toBeNull();

    selectDevice('device-b');
    store.selectWan('ether1');
    expect(store.deviceState('device-a')?.selectedWan).toBe('ether1');
    expect(store.deviceState('device-b')?.selectedWan).toBe('ether1');
  });

  it('clears every device record and the global probe state', () => {
    const store = useDashboardStore();
    store.applySnapshot('device-a', snapshot());
    store.applyServiceSnapshot({
      latency_probes: [{ target: 't', host: 'h', latency_ms: 1, status: 'good', category: 'dns' }],
      stability: { online_rate: 50, segments: [], window_minutes: 30 },
      timestamp: new Date().toISOString(),
    });
    store.wsConnected = true;
    store.setTrafficTimeRange('7D');

    store.clearAll();

    expect(store.byDevice).toEqual({});
    expect(store.latencyProbes).toEqual([]);
    expect(store.stability.online_rate).toBe(100);
    expect(store.wsConnected).toBe(false);
    expect(store.trafficTimeRange).toBe('1H');
  });
});
