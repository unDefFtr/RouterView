import { beforeEach, describe, expect, it, vi } from 'vitest';
import { flushPromises, mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { nextTick } from 'vue';
import TrafficChart from './TrafficChart.vue';
import type { ManagedDeviceSummary, TrafficHistoryResponse } from '@/api/index';
import type { DashboardSnapshot } from '@/types/dashboard';
import { useDashboardStore } from '@/stores/dashboard';
import { useDeviceRegistryStore } from '@/stores/deviceRegistry';
import { deferred } from '@/test/deferred';

const apiMocks = vi.hoisted(() => ({
  fetchTrafficHistory: vi.fn(),
}));

const chartMocks = vi.hoisted(() => ({
  initChart: vi.fn(),
  updateOption: vi.fn(),
}));

vi.mock('@/api/index', async (importOriginal) => {
  const actual = await importOriginal() as Record<string, unknown>;
  return { ...actual, fetchTrafficHistory: apiMocks.fetchTrafficHistory };
});

vi.mock('@/composables/useECharts', async () => {
  const { ref } = await import('vue');
  return {
    useECharts: () => ({
      chartRef: ref<HTMLElement | null>(null),
      initChart: chartMocks.initChart,
      updateOption: chartMocks.updateOption,
      hasInstance: () => false,
    }),
  };
});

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

function interfaceMetadata(id: string, name = 'ether1') {
  return {
    id,
    name,
    kind: 'wan',
    hardware_id: id,
    aggregate: false,
    first_seen_at_ms: 10,
    last_seen_at_ms: 20,
  };
}

function trafficResponse(
  points: Array<{ timestamp_ms: number; download_bps: number; upload_bps: number }>,
  interfaces: Array<ReturnType<typeof interfaceMetadata>> = [],
): TrafficHistoryResponse {
  return {
    schema_version: 4,
    points: points.map(point => ({
      ...point,
      wan_name: null,
      started_at_ms: point.timestamp_ms,
      ended_at_ms: point.timestamp_ms + 1_000,
      duration_ms: 1_000,
      download_bytes: '0',
      upload_bytes: '0',
    })),
    ...(interfaces.length > 0
      ? { wan_interfaces: interfaces, interface: interfaces[0] }
      : {}),
    interval_secs: 1,
  };
}

function snapshot(overrides: Partial<DashboardSnapshot> = {}): DashboardSnapshot {
  return {
    system: {
      model: 'A',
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
  };
}

function selectDevice(deviceId: string): void {
  const registry = useDeviceRegistryStore();
  registry.devices = [managedDevice(deviceId)];
  registry.state = 'ready';
  expect(registry.selectDevice(deviceId)).toBe(true);
}

let pinia: ReturnType<typeof createPinia>;

function mountChart() {
  return mount(TrafficChart, {
    global: { plugins: [pinia], stubs: { FeatherIcon: true } },
  });
}

function lastSeriesData(): number[] {
  const calls = chartMocks.initChart.mock.calls;
  const option = calls.at(-1)?.[0] as { series?: Array<{ data?: number[] }> } | undefined;
  return option?.series?.[0]?.data ?? [];
}

describe('TrafficChart device scoping', () => {
  beforeEach(() => {
    pinia = createPinia();
    setActivePinia(pinia);
    apiMocks.fetchTrafficHistory.mockReset();
    apiMocks.fetchTrafficHistory.mockResolvedValue(trafficResponse([]));
    chartMocks.initChart.mockReset();
    chartMocks.updateOption.mockReset();
  });

  it('requests history for the selected device and its canonical selector', async () => {
    selectDevice('device-a');
    const wrapper = mountChart();
    await flushPromises();

    expect(apiMocks.fetchTrafficHistory).toHaveBeenCalledWith(
      expect.any(Number),
      expect.any(Number),
      { routerId: 'device-a' },
      expect.any(AbortSignal),
    );

    useDashboardStore().applySnapshot('device-a', snapshot());
    apiMocks.fetchTrafficHistory.mockResolvedValue(trafficResponse([], [
      interfaceMetadata('*1'),
      interfaceMetadata('*2'),
    ]));
    useDashboardStore().selectInterface('*2', 'ether1');
    await flushPromises();

    expect(apiMocks.fetchTrafficHistory).toHaveBeenLastCalledWith(
      expect.any(Number),
      expect.any(Number),
      { routerId: 'device-a', interfaceId: '*2' },
      expect.any(AbortSignal),
    );
    wrapper.unmount();
  });

  it('drops a late response from the previously selected device', async () => {
    const { promise, resolve } = deferred<TrafficHistoryResponse>();
    apiMocks.fetchTrafficHistory.mockReturnValueOnce(promise);
    selectDevice('device-a');
    const wrapper = mountChart();
    await flushPromises();
    expect(apiMocks.fetchTrafficHistory).toHaveBeenCalledTimes(1);

    apiMocks.fetchTrafficHistory.mockResolvedValue(trafficResponse([
      { timestamp_ms: Date.now(), download_bps: 2_222, upload_bps: 222 },
    ]));
    selectDevice('device-b');
    await flushPromises();
    await nextTick();
    expect(lastSeriesData()).toContain(2_222);

    resolve(trafficResponse([
      { timestamp_ms: Date.now(), download_bps: 1_111, upload_bps: 111 },
    ]));
    await flushPromises();
    await nextTick();

    expect(lastSeriesData()).toContain(2_222);
    expect(lastSeriesData()).not.toContain(1_111);
    wrapper.unmount();
  });

  it('drops a late error from the previously selected device', async () => {
    const { promise, reject } = deferred<TrafficHistoryResponse>();
    apiMocks.fetchTrafficHistory.mockReturnValueOnce(promise);
    selectDevice('device-a');
    const wrapper = mountChart();
    await flushPromises();

    apiMocks.fetchTrafficHistory.mockResolvedValue(trafficResponse([
      { timestamp_ms: Date.now(), download_bps: 2_222, upload_bps: 222 },
    ]));
    selectDevice('device-b');
    await flushPromises();

    reject(new Error('late failure'));
    await flushPromises();

    expect(wrapper.find('.history-warning').exists()).toBe(false);
    expect(lastSeriesData()).toContain(2_222);
    wrapper.unmount();
  });

  it('resolves a WAN name to a unique interface key and keeps duplicates on the WAN fallback', async () => {
    selectDevice('device-a');
    useDashboardStore().applySnapshot('device-a', snapshot({
      wans: [
        { wan_name: 'ether1', wan_ip: '1', gateway_ip: '1', online: true, download_bps: 1, upload_bps: 1, is_primary: true },
        { wan_name: 'ether2', wan_ip: '2', gateway_ip: '2', online: true, download_bps: 2, upload_bps: 2, is_primary: false },
      ],
    }));
    apiMocks.fetchTrafficHistory.mockResolvedValue(trafficResponse([], [interfaceMetadata('*1', 'ether1')]));
    const wrapper = mountChart();
    await flushPromises();

    useDashboardStore().selectWan('ether1');
    await flushPromises();

    expect(apiMocks.fetchTrafficHistory).toHaveBeenLastCalledWith(
      expect.any(Number),
      expect.any(Number),
      { routerId: 'device-a', interfaceId: '*1' },
      expect.any(AbortSignal),
    );

    apiMocks.fetchTrafficHistory.mockResolvedValue(trafficResponse([], [
      interfaceMetadata('*1', 'ether1'),
      interfaceMetadata('*2', 'ether1'),
    ]));
    useDashboardStore().selectWan('ether2');
    await flushPromises();
    useDashboardStore().selectWan('ether1');
    await flushPromises();

    expect(apiMocks.fetchTrafficHistory).toHaveBeenLastCalledWith(
      expect.any(Number),
      expect.any(Number),
      { routerId: 'device-a', wanName: 'ether1' },
      expect.any(AbortSignal),
    );
    wrapper.unmount();
  });

  it('merges live points over history for overlapping timestamps', async () => {
    const timestamp = new Date().toISOString();
    selectDevice('device-a');
    useDashboardStore().applySnapshot('device-a', snapshot({
      traffic: { points: [{ timestamp, download_bps: 999, upload_bps: 99 }] },
    }));
    apiMocks.fetchTrafficHistory.mockResolvedValue(trafficResponse([
      { timestamp_ms: Date.parse(timestamp), download_bps: 111, upload_bps: 11 },
    ]));
    const wrapper = mountChart();
    await flushPromises();
    await nextTick();

    const data = lastSeriesData();
    expect(data).toHaveLength(1);
    expect(data[0]).toBe(999);
    wrapper.unmount();
  });

  it('issues no request without a selected device', async () => {
    const registry = useDeviceRegistryStore();
    registry.devices = [];
    registry.state = 'ready';
    const wrapper = mountChart();
    await flushPromises();

    expect(apiMocks.fetchTrafficHistory).not.toHaveBeenCalled();
    expect(wrapper.text()).toContain('暂无受管设备，历史回填已停用');
    wrapper.unmount();
  });
});
