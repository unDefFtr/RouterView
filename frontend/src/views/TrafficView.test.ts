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
import { useDeviceRegistryStore } from '@/stores/deviceRegistry';
import { deferred } from '@/test/deferred';

const apiMocks = vi.hoisted(() => ({
  fetchTrafficHistory: vi.fn(),
  fetchTrafficRouters: vi.fn(),
}));

vi.mock('@/api/index', async (importOriginal) => {
  const actual = await importOriginal() as Record<string, unknown>;
  return {
    ...actual,
    fetchTrafficHistory: apiMocks.fetchTrafficHistory,
    fetchTrafficRouters: apiMocks.fetchTrafficRouters,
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
    workspace_id: 'workspace-a',
    asset_id: null,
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
  return {
    current_router_id: null,
    routers: [
      ...routerSources().routers,
      routerSources('router-2').routers[0],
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

let pinia: ReturnType<typeof createPinia>;

function setRegistry(deviceIds: string[], selected: string | null = null): void {
  const registry = useDeviceRegistryStore();
  registry.devices = deviceIds.map(managedDevice);
  registry.state = 'ready';
  if (selected) expect(registry.selectDevice(selected)).toBe(true);
}

function mountView() {
  return mount(TrafficView, {
    global: {
      plugins: [pinia],
      stubs: { FeatherIcon: true },
    },
  });
}

describe('TrafficView interface selection', () => {
  beforeEach(() => {
    pinia = createPinia();
    setActivePinia(pinia);
    apiMocks.fetchTrafficRouters.mockReset();
    apiMocks.fetchTrafficRouters.mockResolvedValue(routerSources());
    apiMocks.fetchTrafficHistory.mockReset();
    apiMocks.fetchTrafficHistory.mockResolvedValue(trafficResponse());
  });

  it('disambiguates duplicate names and queries by canonical interface id', async () => {
    setRegistry(['router-1'], 'router-1');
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

  it('queries the explicitly selected managed device', async () => {
    setRegistry(['router-1'], 'router-1');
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
    setRegistry([]);
    const wrapper = mountView();
    await flushPromises();

    expect(apiMocks.fetchTrafficHistory).not.toHaveBeenCalled();
    expect(wrapper.get('[role="status"]').text()).toContain('暂无受管设备，无法加载流量历史');
    expect(wrapper.get('select[aria-label="选择 WAN 接口"]').attributes('disabled'))
      .toBeDefined();
  });

  it('requires an explicit selection when several devices are managed', async () => {
    setRegistry(['router-1', 'router-2']);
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
    setRegistry(['router-missing'], 'router-missing');
    const wrapper = mountView();
    await flushPromises();

    expect(apiMocks.fetchTrafficHistory).not.toHaveBeenCalled();
    expect(wrapper.get('[role="status"]').text()).toContain('所选设备尚无流量历史');
  });

  it('discards a late response for a previous device selection', async () => {
    const { promise, resolve } = deferred<TrafficHistoryResponse>();
    apiMocks.fetchTrafficHistory.mockReturnValueOnce(promise);
    setRegistry(['router-1', 'router-2'], 'router-1');
    apiMocks.fetchTrafficRouters.mockResolvedValue(twoRouterSources());
    const wrapper = mountView();
    await flushPromises();
    expect(apiMocks.fetchTrafficHistory).toHaveBeenCalledTimes(1);

    apiMocks.fetchTrafficHistory.mockResolvedValue(trafficResponse('router-2', '2048'));
    const registry = useDeviceRegistryStore();
    expect(registry.selectDevice('router-2')).toBe(true);
    await flushPromises();

    expect(apiMocks.fetchTrafficHistory).toHaveBeenLastCalledWith(
      expect.any(Number),
      expect.any(Number),
      { routerId: 'router-2' },
      expect.any(AbortSignal),
    );
    expect(wrapper.get('.summary-item.download .summary-value').text()).toContain('2 KB');

    resolve(trafficResponse('router-1', '1024'));
    await flushPromises();

    expect(wrapper.get('.summary-item.download .summary-value').text()).toContain('2 KB');
  });

  it('announces a localized empty-history error', async () => {
    setRegistry(['router-1'], 'router-1');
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
    setRegistry(['router-1'], 'router-1');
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

  it('never downloads a CSV whose device was switched away', async () => {
    const createObjectURL = vi.fn(() => 'blob:traffic');
    Object.defineProperty(URL, 'createObjectURL', { configurable: true, value: createObjectURL });
    const click = vi.spyOn(HTMLAnchorElement.prototype, 'click').mockImplementation(() => undefined);
    const { promise, resolve } = deferred<TrafficHistoryResponse>();
    setRegistry(['router-1', 'router-2'], 'router-1');
    apiMocks.fetchTrafficRouters.mockResolvedValue(twoRouterSources());
    const wrapper = mountView();
    await flushPromises();

    apiMocks.fetchTrafficHistory.mockReturnValueOnce(promise);
    await wrapper.get('button.export-btn').trigger('click');
    expect(useDeviceRegistryStore().selectDevice('router-2')).toBe(true);
    await flushPromises();

    resolve(trafficResponse('router-1'));
    await flushPromises();

    expect(click).not.toHaveBeenCalled();
    expect(createObjectURL).not.toHaveBeenCalled();
    wrapper.unmount();
  });
});
