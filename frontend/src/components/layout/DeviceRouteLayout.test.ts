import { beforeEach, describe, expect, it, vi } from 'vitest';
import { flushPromises, mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { createMemoryHistory, createRouter } from 'vue-router';
import type { Router } from 'vue-router';
import DeviceRouteLayout from './DeviceRouteLayout.vue';
import type { ManagedDeviceSummary } from '@/api';
import { useDeviceRegistryStore } from '@/stores/deviceRegistry';

const apiMocks = vi.hoisted(() => ({
  listManagedDevices: vi.fn(),
  fetchManagedDevice: vi.fn(),
}));

vi.mock('@/api', async (importOriginal) => {
  const actual = await importOriginal<Record<string, unknown>>();
  return { ...actual, ...apiMocks };
});

const Root = { template: '<router-view />' };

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

async function mountLayout(deviceId = 'device-a') {
  const pinia = createPinia();
  setActivePinia(pinia);
  const router: Router = createRouter({
    history: createMemoryHistory(),
    routes: [
      {
        path: '/managed-devices/:deviceId',
        component: DeviceRouteLayout,
        children: [
          {
            path: 'dashboard',
            name: 'device-dashboard',
            component: { template: '<p class="child-view">child</p>' },
          },
        ],
      },
      {
        path: '/managed-devices',
        name: 'managed-devices',
        component: { template: '<p class="directory-view">directory</p>' },
      },
    ],
  });
  await router.push(`/managed-devices/${deviceId}/dashboard`);
  await router.isReady();
  const wrapper = mount(Root, {
    global: { plugins: [pinia, router], stubs: { FeatherIcon: true } },
  });
  await flushPromises();
  return { wrapper, registry: useDeviceRegistryStore() };
}

describe('DeviceRouteLayout', () => {
  beforeEach(() => {
    apiMocks.listManagedDevices.mockReset();
    apiMocks.fetchManagedDevice.mockReset();
    apiMocks.listManagedDevices.mockResolvedValue([managedDevice('device-a')]);
  });

  it('renders a resolving status before the store knows the route device', async () => {
    const { wrapper, registry } = await mountLayout();
    registry.routeDeviceId = null;
    registry.routeResolution = 'idle';
    await flushPromises();

    expect(wrapper.get('[role="status"]').text()).toContain('正在解析受管设备');
    expect(wrapper.find('.child-view').exists()).toBe(false);
    expect(wrapper.get('a').attributes('href')).toBe('/managed-devices');
  });

  it('renders the child route once the device is selected', async () => {
    apiMocks.listManagedDevices.mockResolvedValue([managedDevice('device-a')]);
    const { wrapper, registry } = await mountLayout();

    await flushPromises();

    expect(registry.selectedDeviceId).toBe('device-a');
    expect(wrapper.find('.child-view').exists()).toBe(true);
    expect(wrapper.find('[role="status"]').exists()).toBe(false);
  });

  it('explains an unknown device and links back to the directory', async () => {
    const { wrapper, registry } = await mountLayout();
    registry.routeDeviceId = 'device-a';
    registry.routeResolution = 'unknown';
    await flushPromises();

    const status = wrapper.get('[role="status"]');
    expect(status.text()).toContain('受管设备不存在');
    expect(wrapper.find('.child-view').exists()).toBe(false);
    expect(status.get('a').attributes('href')).toBe('/managed-devices');
  });

  it('states that history survives after a device is deleted', async () => {
    const { wrapper, registry } = await mountLayout();
    registry.routeDeviceId = 'device-a';
    registry.routeResolution = 'deleted';
    await flushPromises();

    const status = wrapper.get('[role="status"]');
    expect(status.text()).toContain('受管设备已删除');
    expect(status.text()).toContain('历史流量仍会保留');
  });

  it('reports a history-only device without device controls', async () => {
    const { wrapper, registry } = await mountLayout();
    registry.routeDeviceId = 'device-a';
    registry.routeResolution = 'history_only';
    await flushPromises();

    expect(wrapper.get('[role="status"]').text()).toContain('仅保留历史记录');
    expect(wrapper.find('.child-view').exists()).toBe(false);
  });

  it('retries a failed resolution and renders the child afterwards', async () => {
    apiMocks.listManagedDevices
      .mockRejectedValueOnce(new Error('network down'))
      .mockResolvedValue([managedDevice('device-a')]);
    const { wrapper, registry } = await mountLayout();

    const alert = wrapper.get('[role="alert"]');
    expect(alert.text()).toContain('设备列表加载失败');

    await wrapper.get('[role="alert"] button').trigger('click');
    await flushPromises();

    expect(registry.routeDeviceState).toBe('selected');
    expect(wrapper.find('.child-view').exists()).toBe(true);
  });

  it('switches to the deleted status when the selected device is removed', async () => {
    const { wrapper, registry } = await mountLayout();
    await flushPromises();
    expect(wrapper.find('.child-view').exists()).toBe(true);

    registry.removeDevice('device-a');
    await flushPromises();

    expect(wrapper.get('[role="status"]').text()).toContain('受管设备已删除');
    expect(wrapper.find('.child-view').exists()).toBe(false);
  });
});
