import { beforeEach, describe, expect, it, vi } from 'vitest';
import { mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import DeviceSelector from './DeviceSelector.vue';
import type { ManagedDeviceSummary } from '@/api';
import { useDeviceRegistryStore } from '@/stores/deviceRegistry';

const routerMocks = vi.hoisted(() => ({
  route: { name: 'device-dashboard' as string | undefined },
  push: vi.fn(),
}));

vi.mock('vue-router', () => ({
  useRoute: () => routerMocks.route,
  useRouter: () => ({ push: routerMocks.push }),
  RouterLink: {
    props: ['to'],
    template: '<a class="router-link" :data-name="to && to.name"><slot /></a>',
  },
}));

function managedDevice(
  deviceId: string,
  overrides: Partial<ManagedDeviceSummary> = {},
): ManagedDeviceSummary {
  return {
    device_id: deviceId,
    display_name: null,
    lifecycle: 'managed',
    hardware_identity: null,
    configured: true,
    config_revision: 0,
    poll_interval_secs: 3,
    deleted_at_ms: null,
    workspace_id: 'workspace-a',
    asset_id: null,
    readiness: null,
    ...overrides,
  };
}

function readiness(overrides: Record<string, unknown>) {
  return {
    state: 'ready',
    reason: 'ready',
    fresh: true,
    router_connected: true,
    consecutive_failures: 0,
    last_successful_poll: null,
    stale_after_secs: 15,
    last_error: null,
    ...overrides,
  } as ManagedDeviceSummary['readiness'];
}

function mountSelector() {
  const pinia = createPinia();
  setActivePinia(pinia);
  const registry = useDeviceRegistryStore();
  const wrapper = mount(DeviceSelector, {
    global: { plugins: [pinia], stubs: { FeatherIcon: true } },
  });
  return { wrapper, registry };
}

describe('DeviceSelector', () => {
  beforeEach(() => {
    routerMocks.push.mockReset();
    routerMocks.route.name = 'device-dashboard';
  });

  it('lists only the managed devices with their trimmed names', async () => {
    const { wrapper, registry } = mountSelector();
    registry.devices = [
      managedDevice('device-aaaaaaaa', { display_name: '  Branch A  ' }),
      managedDevice('device-bbbbbbbb'),
    ];
    registry.state = 'ready';
    await registry.resolveDeviceRoute('device-bbbbbbbb');
    await wrapper.vm.$nextTick();

    const options = wrapper.findAll('select option');
    expect(options.map(option => option.text())).toEqual([
      'Branch A',
      '设备 device-b',
    ]);
    expect(options[1].attributes('title')).toBe('device-bbbbbbbb');
    expect((wrapper.get('select').element as HTMLSelectElement).value).toBe('device-bbbbbbbb');
    expect(wrapper.get('select').attributes('disabled')).toBeUndefined();
  });

  it('pushes the same section for the newly chosen device without selecting it', async () => {
    routerMocks.route.name = 'device-traffic';
    const { wrapper, registry } = mountSelector();
    registry.devices = [managedDevice('device-aaaaaaaa'), managedDevice('device-bbbbbbbb')];
    registry.state = 'ready';
    await registry.resolveDeviceRoute('device-aaaaaaaa');
    await wrapper.vm.$nextTick();

    await wrapper.get('select').setValue('device-bbbbbbbb');
    await wrapper.vm.$nextTick();

    expect(routerMocks.push).toHaveBeenCalledWith({
      name: 'device-traffic',
      params: { deviceId: 'device-bbbbbbbb' },
    });
    expect(registry.selectedDeviceId).toBe('device-aaaaaaaa');
  });

  it('shows the RouterOS readiness of the selected device', async () => {
    const { wrapper, registry } = mountSelector();
    registry.devices = [
      managedDevice('device-aaaaaaaa', { readiness: readiness({ fresh: false }) }),
    ];
    registry.state = 'ready';
    await registry.resolveDeviceRoute('device-aaaaaaaa');
    await wrapper.vm.$nextTick();

    expect(wrapper.get('.selector-readiness').text()).toBe('数据已过期');
    expect(wrapper.get('.selector-readiness').classes()).toContain('stale');

    registry.devices = [managedDevice('device-aaaaaaaa', { readiness: null })];
    await wrapper.vm.$nextTick();
    expect(wrapper.get('.selector-readiness').text()).toBe('状态未知');

    registry.devices = [managedDevice('device-aaaaaaaa', {
      readiness: readiness({ router_connected: false, fresh: false, state: 'starting' }),
    })];
    await wrapper.vm.$nextTick();
    expect(wrapper.get('.selector-readiness').text()).toBe('启动中');
  });
});
