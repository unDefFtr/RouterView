import { beforeEach, describe, expect, it, vi } from 'vitest';
import { flushPromises, mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import TrafficView from './TrafficView.vue';
import {
  ApiError,
  type ManagedDeviceSummary,
  type TrafficHistoryResponse,
  type TrafficRouterSourcesResponse,
} from '@/api/index';

const apiMocks = vi.hoisted(() => ({
  fetchTrafficHistory: vi.fn(),
  fetchTrafficRouters: vi.fn(),
  listManagedDevices: vi.fn(),
}));

vi.mock('@/api/index', async (importOriginal) => {
  const actual = await importOriginal() as Record<string, unknown>;
  return {
    ...actual,
    fetchTrafficHistory: apiMocks.fetchTrafficHistory,
    fetchTrafficRouters: apiMocks.fetchTrafficRouters,
    listManagedDevices: apiMocks.listManagedDevices,
  };
});
vi.mock('@/composables/useECharts', async () => {
  const { ref } = await import('vue');
  return {
    useECharts: () => ({
      chartRef: ref<HTMLElement | null>(null),
      initChart: vi.fn(),
      updateOption: vi.fn(),
      hasInstance: vi.fn(() => false),
    }),
  };
});

vi.mock('@/composables/useEChartsDataZoom', () => ({
  useEChartsDataZoom: vi.fn(),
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
    readiness: null,
  };
}

const interfaceMetadata = (id: string) => ({
  id,
  name: 'ether1',
  kind: 'wan',
  hardware_id: id,
  aggregate: false,
  first_seen_at_ms: 10,
  last_seen_at_ms: 20,
});

function routerSources(routerId = 'router-1'): TrafficRouterSourcesResponse {
  return {
    current_router_id: null,
    routers: [{
      router: {
        id: routerId,
        hardware_identity: 'serial-1',
        fallback_target: '192.168.88.1',
        identity_source: 'hardware',
        first_seen_at_ms: 10,
        last_seen_at_ms: 20,
        lifecycle: 'managed',
        deleted_at_ms: null,
      },
      wan_interfaces: [interfaceMetadata('*1'), interfaceMetadata('*2')],
    }],
  };
}

function twoRouterSources(): TrafficRouterSourcesResponse {
  const second = routerSources('router-2');
  return {
    current_router_id: null,
    routers: [
      ...routerSources().routers,
      {
        ...second.routers[0],
        router: { ...second.routers[0].router, hardware_identity: 'serial-2' },
      },
    ],
  };
}

function trafficResponse(routerId = 'router-1', downloadBytes = '0'): TrafficHistoryResponse {
  return {
    schema_version: 4,
    router: {
      id: routerId,
      hardware_identity: 'serial-1',
      fallback_target: '192.168.88.1',
      identity_source: 'hardware',
      first_seen_at_ms: 10,
      last_seen_at_ms: 20,
      lifecycle: 'managed',
      deleted_at_ms: null,
    },
    interface: {
      id: '__aggregate__',
      name: 'Aggregate',
      kind: 'aggregate',
      hardware_id: null,
      aggregate: true,
      first_seen_at_ms: 10,
      last_seen_at_ms: 20,
    },
    wan_interfaces: [interfaceMetadata('*1'), interfaceMetadata('*2')],
    wan_names: ['ether1'],
    points: [{
      timestamp_ms: 1_000,
      download_bps: 8,
      upload_bps: 4,
      wan_name: null,
      started_at_ms: 1_000,
      ended_at_ms: 2_000,
      duration_ms: 1_000,
      download_bytes: downloadBytes,
      upload_bytes: downloadBytes,
      exact_download_bytes: downloadBytes,
      exact_upload_bytes: downloadBytes,
      estimated_download_bytes: '0',
      estimated_upload_bytes: '0',
      exact_duration_ms: 1_000,
      estimated_duration_ms: 0,
      sample_count: 1,
      estimated: false,
      complete: true,
    }],
    totals: {
      download_bytes: downloadBytes,
      upload_bytes: downloadBytes,
      exact_download_bytes: downloadBytes,
      exact_upload_bytes: downloadBytes,
      estimated_download_bytes: '0',
      estimated_upload_bytes: '0',
      estimated: false,
      complete: true,
      coverage_ratio: 1,
    },
    coverage: {
      requested_duration_ms: 1_000,
      exact_duration_ms: 1_000,
      estimated_duration_ms: 0,
      covered_duration_ms: 1_000,
      completeness: 1,
      gap_count: 0,
    },
    bucket_size_ms: 1_000,
    interval_secs: 1,
  };
}

function mountView() {
  const pinia = createPinia();
  setActivePinia(pinia);
  return mount(TrafficView, {
    global: {
      plugins: [pinia],
      stubs: { FeatherIcon: true },
    },
  });
}

describe('TrafficView interface selection', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    apiMocks.fetchTrafficRouters.mockReset();
    apiMocks.fetchTrafficRouters.mockResolvedValue(routerSources());
    apiMocks.listManagedDevices.mockReset();
    apiMocks.listManagedDevices.mockResolvedValue([managedDevice('router-1')]);
    apiMocks.fetchTrafficHistory.mockReset();
    apiMocks.fetchTrafficHistory.mockResolvedValue(trafficResponse());
  });

  it('disambiguates duplicate names and queries by canonical interface id', async () => {
    const wrapper = mountView();
    await flushPromises();
    expect(wrapper.find('select[aria-label="选择流量设备"]').exists()).toBe(false);
    expect(wrapper.find('select[aria-label="选择 WAN 接口"]').exists()).toBe(true);

    const selector = wrapper.get('select[aria-label="选择 WAN 接口"]');
    expect(selector.findAll('option').map((option) => option.text())).toEqual([
      '全部 (合计)',
      'ether1 (*1)',
      'ether1 (*2)',
    ]);

    await selector.setValue('*2');
    await flushPromises();

    expect(apiMocks.fetchTrafficHistory).toHaveBeenLastCalledWith(
      expect.any(Number),
      expect.any(Number),
      { routerId: 'router-1', interfaceId: '*2' },
      expect.any(AbortSignal),
    );
  });

  it('queries the single managed device instead of any directory default', async () => {
    const wrapper = mountView();
    await flushPromises();

    expect(apiMocks.fetchTrafficHistory).toHaveBeenCalledTimes(1);
    expect(apiMocks.fetchTrafficHistory).toHaveBeenCalledWith(
      expect.any(Number),
      expect.any(Number),
      { routerId: 'router-1' },
      expect.any(AbortSignal),
    );
    expect(wrapper.text()).not.toContain('暂无受管设备');
    expect(wrapper.text()).not.toContain('检测到多台受管设备');
    expect(wrapper.get('select[aria-label="选择 WAN 接口"]').attributes('disabled'))
      .toBeUndefined();
  });

  it('shows an explicit notice and loads nothing when no device is managed', async () => {
    apiMocks.listManagedDevices.mockResolvedValue([]);

    const wrapper = mountView();
    await flushPromises();

    expect(apiMocks.fetchTrafficHistory).not.toHaveBeenCalled();
    expect(wrapper.get('[role="status"]').text()).toContain('暂无受管设备，无法加载流量历史');
    expect(wrapper.get('select[aria-label="选择 WAN 接口"]').attributes('disabled'))
      .toBeDefined();
  });

  it('requires an explicit device when several are managed', async () => {
    apiMocks.listManagedDevices.mockResolvedValue([
      managedDevice('router-1'),
      managedDevice('router-2'),
    ]);
    apiMocks.fetchTrafficRouters.mockResolvedValue(twoRouterSources());

    const wrapper = mountView();
    await flushPromises();

    expect(apiMocks.fetchTrafficHistory).not.toHaveBeenCalled();
    expect(wrapper.get('[role="status"]').text())
      .toContain('检测到多台受管设备，请明确选择设备后再查看流量历史');
    expect(wrapper.get('select[aria-label="选择 WAN 接口"]').attributes('disabled'))
      .toBeDefined();
  });

  it('reports a managed device that has no traffic history', async () => {
    apiMocks.listManagedDevices.mockResolvedValue([managedDevice('router-missing')]);

    const wrapper = mountView();
    await flushPromises();

    expect(apiMocks.fetchTrafficHistory).not.toHaveBeenCalled();
    expect(wrapper.get('[role="status"]').text()).toContain('所选设备尚无流量历史');
  });

  it('discards a late response for a previous device selection', async () => {
    let resolveFirst!: (value: TrafficHistoryResponse) => void;
    apiMocks.fetchTrafficHistory.mockImplementationOnce(() => new Promise((resolve) => {
      resolveFirst = resolve;
    }));
    const wrapper = mountView();
    await flushPromises();
    expect(apiMocks.fetchTrafficHistory).toHaveBeenCalledTimes(1);

    // The scope changes while the first request is still in flight.
    apiMocks.listManagedDevices.mockResolvedValue([managedDevice('router-2')]);
    apiMocks.fetchTrafficRouters.mockResolvedValue(routerSources('router-2'));
    apiMocks.fetchTrafficHistory.mockResolvedValueOnce(trafficResponse('router-2', '2048'));
    const vm = wrapper.vm as unknown as { loadRouterDirectory: () => Promise<void> };
    await vm.loadRouterDirectory();
    await flushPromises();

    expect(apiMocks.fetchTrafficHistory).toHaveBeenLastCalledWith(
      expect.any(Number),
      expect.any(Number),
      { routerId: 'router-2' },
      expect.any(AbortSignal),
    );
    expect(wrapper.get('.summary-item.download .summary-value').text()).toContain('2 KB');

    resolveFirst(trafficResponse('router-1', '1024'));
    await flushPromises();

    expect(wrapper.get('.summary-item.download .summary-value').text()).toContain('2 KB');
    expect(apiMocks.fetchTrafficHistory).toHaveBeenLastCalledWith(
      expect.any(Number),
      expect.any(Number),
      { routerId: 'router-2' },
      expect.any(AbortSignal),
    );
  });

  it('announces a localized empty-history error', async () => {
    apiMocks.fetchTrafficHistory.mockRejectedValue(new ApiError(404, {
      code: 'traffic_history_not_found',
      message: 'traffic history has not been initialized',
      fields: {},
      request_id: 'request-1',
    }));
    const wrapper = mountView();
    await flushPromises();

    expect(wrapper.get('[role="alert"]').text()).toContain(
      '所选范围或接口尚无流量历史数据',
    );
    expect(wrapper.get('.chart-body').attributes('aria-busy')).toBe('false');
  });

  it('exports CSV for the selected device with the exact-point ceiling', async () => {
    const wrapper = mountView();
    await flushPromises();
    apiMocks.fetchTrafficHistory.mockClear();
    apiMocks.fetchTrafficHistory.mockResolvedValueOnce(trafficResponse());

    await wrapper.get('button.export-btn').trigger('click');
    await flushPromises();

    expect(apiMocks.fetchTrafficHistory).toHaveBeenCalledWith(
      expect.any(Number),
      expect.any(Number),
      { routerId: 'router-1' },
      expect.any(AbortSignal),
      5_000,
    );
  });
});
