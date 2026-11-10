import { beforeEach, describe, expect, it, vi } from 'vitest';
import { flushPromises } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { createMemoryHistory, createRouter } from 'vue-router';
import type { RouteLocationNormalized, Router } from 'vue-router';
import { ApiError, type ManagedDeviceSummary } from '@/api';
import { authNavigationGuard, deviceNavigationGuard, routes } from './index';
import { useAuthStore } from '@/stores/auth';
import { useDeviceRegistryStore } from '@/stores/deviceRegistry';
import { deferred } from '@/test/deferred';

const apiMocks = vi.hoisted(() => ({
  listManagedDevices: vi.fn(),
  fetchManagedDevice: vi.fn(),
}));

vi.mock('@/api', async (importOriginal) => {
  const actual = await importOriginal<Record<string, unknown>>();
  return { ...actual, ...apiMocks };
});

function managedDevice(
  deviceId: string,
  lifecycle: ManagedDeviceSummary['lifecycle'] = 'managed',
): ManagedDeviceSummary {
  return {
    device_id: deviceId,
    display_name: null,
    lifecycle,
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

function createTestRouter(): Router {
  const router = createRouter({ history: createMemoryHistory(), routes });
  router.beforeEach(deviceNavigationGuard);
  return router;
}

async function navigateBack(router: Router, delta: number): Promise<void> {
  router.go(delta);
  await flushPromises();
  await flushPromises();
}

describe('canonical device routes', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    apiMocks.listManagedDevices.mockReset();
    apiMocks.fetchManagedDevice.mockReset();
  });

  it('redirects legacy device paths to the canonical URL for one device', async () => {
    apiMocks.listManagedDevices.mockResolvedValue([managedDevice('device-a')]);
    const router = createTestRouter();
    const registry = useDeviceRegistryStore();

    await router.push('/');
    expect(router.currentRoute.value.name).toBe('device-dashboard');
    expect(router.currentRoute.value.fullPath).toBe('/managed-devices/device-a/dashboard');

    await router.push('/traffic');
    expect(router.currentRoute.value.name).toBe('device-traffic');
    expect(router.currentRoute.value.fullPath).toBe('/managed-devices/device-a/traffic');

    await router.push('/devices');
    expect(router.currentRoute.value.name).toBe('device-terminals');
    expect(router.currentRoute.value.fullPath).toBe('/managed-devices/device-a/terminals');

    expect(registry.selectedDeviceId).toBe('device-a');
    expect(registry.routeDeviceId).toBe('device-a');
    expect(registry.routeDeviceState).toBe('selected');
  });

  it('sends legacy paths to the directory with zero devices', async () => {
    apiMocks.listManagedDevices.mockResolvedValue([]);
    const router = createTestRouter();

    await router.push('/');
    expect(router.currentRoute.value.name).toBe('managed-devices');
    expect(router.currentRoute.value.fullPath).toBe('/managed-devices');
  });

  it('never redirects a legacy path from an existing selection with several devices', async () => {
    const registry = useDeviceRegistryStore();
    registry.devices = [managedDevice('device-a'), managedDevice('device-b')];
    registry.state = 'ready';
    expect(registry.selectDevice('device-a')).toBe(true);
    apiMocks.listManagedDevices.mockResolvedValue([
      managedDevice('device-a'),
      managedDevice('device-b'),
    ]);
    const router = createTestRouter();

    await router.push('/traffic');

    expect(router.currentRoute.value.name).toBe('managed-devices');
    expect(registry.selectedDeviceId).toBe('device-a');
  });

  it('redirects a bare device URL to its dashboard section', async () => {
    apiMocks.listManagedDevices.mockResolvedValue([managedDevice('device-b')]);
    const router = createTestRouter();

    await router.push('/managed-devices/device-b');

    expect(router.currentRoute.value.name).toBe('device-dashboard');
    expect(router.currentRoute.value.fullPath).toBe('/managed-devices/device-b/dashboard');
  });

  it('selects the deep-linked device and keeps an unknown URL with its state', async () => {
    apiMocks.listManagedDevices.mockResolvedValue([
      managedDevice('device-a'),
      managedDevice('device-b'),
    ]);
    apiMocks.fetchManagedDevice.mockRejectedValue(
      new ApiError(404, {
        code: 'not_found',
        message: 'missing',
        fields: {},
        request_id: 'request-1',
      }),
    );
    const router = createTestRouter();
    const registry = useDeviceRegistryStore();

    await router.push('/managed-devices/device-b/dashboard');
    expect(router.currentRoute.value.name).toBe('device-dashboard');
    expect(registry.selectedDeviceId).toBe('device-b');

    await router.push('/managed-devices/device-absent/traffic');
    expect(router.currentRoute.value.fullPath).toBe('/managed-devices/device-absent/traffic');
    expect(registry.routeDeviceState).toBe('unknown');
    expect(registry.selectedDeviceId).toBeNull();
    expect(apiMocks.fetchManagedDevice).toHaveBeenCalledWith('device-absent');
  });

  it('follows history between two devices and back to the first', async () => {
    apiMocks.listManagedDevices.mockResolvedValue([
      managedDevice('device-a'),
      managedDevice('device-b'),
    ]);
    const router = createTestRouter();
    const registry = useDeviceRegistryStore();

    await router.push('/managed-devices/device-a/dashboard');
    await router.push('/managed-devices/device-b/traffic');
    expect(registry.selectedDeviceId).toBe('device-b');

    await navigateBack(router, -1);
    expect(router.currentRoute.value.fullPath).toBe('/managed-devices/device-a/dashboard');
    expect(registry.selectedDeviceId).toBe('device-a');

    await navigateBack(router, 1);
    expect(router.currentRoute.value.fullPath).toBe('/managed-devices/device-b/traffic');
    expect(registry.selectedDeviceId).toBe('device-b');
  });

  it('resolves only the latest device when a deferred directory load completes', async () => {
    const list = deferred<ManagedDeviceSummary[]>();
    apiMocks.listManagedDevices
      .mockReturnValueOnce(list.promise)
      .mockResolvedValue([managedDevice('device-a'), managedDevice('device-b')]);
    const router = createTestRouter();
    const registry = useDeviceRegistryStore();

    const first = router.push('/managed-devices/device-a/dashboard');
    await flushPromises();
    const second = router.push('/managed-devices/device-b/dashboard');
    await flushPromises();
    expect(apiMocks.listManagedDevices).toHaveBeenCalledTimes(1);

    list.resolve([managedDevice('device-a'), managedDevice('device-b')]);
    await Promise.all([first, second]);
    await flushPromises();

    expect(router.currentRoute.value.fullPath).toBe('/managed-devices/device-b/dashboard');
    expect(registry.selectedDeviceId).toBe('device-b');
    expect(registry.routeDeviceId).toBe('device-b');
  });

  it('keeps a device deep link as the login redirect for anonymous sessions', async () => {
    const auth = useAuthStore();
    auth.state = 'anonymous';
    const to = {
      name: 'device-dashboard',
      fullPath: '/managed-devices/device-a/dashboard',
      meta: { requiresAuth: true, requiresWizard: true, deviceScoped: true },
      params: { deviceId: 'device-a' },
      query: {},
    } as unknown as RouteLocationNormalized;

    expect(await authNavigationGuard(to)).toEqual({
      name: 'login',
      query: { redirect: '/managed-devices/device-a/dashboard' },
    });
  });

  it('releases device scope when a non-device route is opened', async () => {
    apiMocks.listManagedDevices.mockResolvedValue([managedDevice('device-a')]);
    const router = createTestRouter();
    const registry = useDeviceRegistryStore();

    await router.push('/managed-devices/device-a/dashboard');
    expect(registry.routeDeviceId).toBe('device-a');

    await router.push('/settings');
    expect(router.currentRoute.value.name).toBe('settings');
    expect(registry.routeDeviceId).toBeNull();
    expect(registry.routeDeviceState).toBe('idle');
  });
});

describe('device route selection integration', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    apiMocks.listManagedDevices.mockReset();
    apiMocks.fetchManagedDevice.mockReset();
    apiMocks.listManagedDevices.mockResolvedValue([
      managedDevice('device-a'),
      managedDevice('device-b'),
    ]);
  });

  it('updates the selection when the traffic section moves to another device', async () => {
    const router = createTestRouter();
    const registry = useDeviceRegistryStore();

    await router.push('/managed-devices/device-a/traffic');
    expect(registry.selectedDeviceId).toBe('device-a');

    await router.push('/managed-devices/device-b/traffic');

    expect(router.currentRoute.value.name).toBe('device-traffic');
    expect(registry.selectedDeviceId).toBe('device-b');
  });

  it('keeps the deleted device URL and selects nothing else', async () => {
    const router = createTestRouter();
    const registry = useDeviceRegistryStore();

    await router.push('/managed-devices/device-a/dashboard');
    expect(registry.selectedDeviceId).toBe('device-a');

    registry.removeDevice('device-a');
    await flushPromises();

    expect(router.currentRoute.value.fullPath).toBe('/managed-devices/device-a/dashboard');
    expect(registry.selectedDeviceId).toBeNull();
    expect(registry.routeDeviceState).toBe('deleted');
  });
});
