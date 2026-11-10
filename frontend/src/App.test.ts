import { beforeEach, describe, expect, it, vi } from 'vitest';
import { flushPromises, mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { nextTick, reactive } from 'vue';
import App from './App.vue';
import type { ManagedDeviceSummary } from '@/api';
import { useAuthStore } from '@/stores/auth';
import { useDashboardStore } from '@/stores/dashboard';
import { useDeviceRegistryStore } from '@/stores/deviceRegistry';
import { deferred } from '@/test/deferred';

const appMocks = vi.hoisted(() => ({
  route: {
    name: 'dashboard' as string,
    fullPath: '/',
    meta: { fullScreen: false, requiresAuth: true } as Record<string, unknown>,
  },
  replace: vi.fn(),
  loadOverrides: vi.fn(),
  cancelOverrideLoads: vi.fn(),
  resetDeviceOverrides: vi.fn(),
  retainDeviceOverrides: vi.fn(),
  setSelectedDevice: vi.fn(),
  fetchAuthStatus: vi.fn(),
  fetchMe: vi.fn(),
  listManagedDevices: vi.fn(),
  resetConfigState: vi.fn(),
  retainManagedDeviceConfig: vi.fn(),
  websocketStore: null as null | {
    sessionExpired: boolean;
    connect: ReturnType<typeof vi.fn>;
    disconnect: ReturnType<typeof vi.fn>;
    setSelectedDevice: ReturnType<typeof vi.fn>;
  },
}));

vi.mock('vue-router', () => ({
  useRoute: () => appMocks.route,
  useRouter: () => ({ replace: appMocks.replace }),
}));

vi.mock('@/composables/useDeviceOverrides', () => ({
  useDeviceOverrides: () => ({ loadOverrides: appMocks.loadOverrides }),
  cancelOverrideLoads: appMocks.cancelOverrideLoads,
  resetDeviceOverrides: appMocks.resetDeviceOverrides,
  retainDeviceOverrides: appMocks.retainDeviceOverrides,
}));

vi.mock('@/stores/websocket', () => ({
  useWebSocketStore: () => appMocks.websocketStore,
}));

vi.mock('@/api', async (importOriginal) => ({
  ...await importOriginal<Record<string, unknown>>(),
  API_UNAUTHORIZED_EVENT: 'routerview:unauthorized',
  fetchAuthStatus: appMocks.fetchAuthStatus,
  fetchMe: appMocks.fetchMe,
  listManagedDevices: appMocks.listManagedDevices,
  fetchManagedDevice: vi.fn(),
  resetConfigState: appMocks.resetConfigState,
  retainManagedDeviceConfig: appMocks.retainManagedDeviceConfig,
  login: vi.fn(),
  logout: vi.fn(),
  pair: vi.fn(),
  setupAdmin: vi.fn(),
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

function authenticate(): void {
  const auth = useAuthStore();
  auth.user = {
    username: 'admin',
    display_name: 'Local administrator',
    role: 'admin',
    session_kind: 'standard',
    auth_method: 'password',
    provider_name: null,
    capabilities: ['read', 'configure'],
  };
  auth.state = 'authenticated';
}

function mountApp(pinia: ReturnType<typeof createPinia>) {
  return mount(App, {
    global: {
      plugins: [pinia],
      stubs: {
        MainLayout: { template: '<main><slot /></main>' },
        RouterView: true,
      },
    },
  });
}

describe('App authenticated lifecycle', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    appMocks.replace.mockReset();
    appMocks.loadOverrides.mockReset();
    appMocks.cancelOverrideLoads.mockReset();
    appMocks.resetDeviceOverrides.mockReset();
    appMocks.retainDeviceOverrides.mockReset();
    appMocks.setSelectedDevice.mockReset();
    appMocks.fetchAuthStatus.mockReset();
    appMocks.fetchMe.mockReset();
    appMocks.listManagedDevices.mockReset();
    appMocks.resetConfigState.mockReset();
    appMocks.retainManagedDeviceConfig.mockReset();
    appMocks.fetchAuthStatus.mockResolvedValue({
      setup_required: false, authenticated: false, oidc: null,
    });
    appMocks.listManagedDevices.mockResolvedValue([]);
    appMocks.route.name = 'dashboard';
    appMocks.route.fullPath = '/';
    appMocks.route.meta = { fullScreen: false, requiresAuth: true };
    appMocks.websocketStore = reactive({
      sessionExpired: false,
      connect: vi.fn(),
      disconnect: vi.fn(),
      setSelectedDevice: appMocks.setSelectedDevice,
    });
  });

  it('applies a registry selection made before mount exactly once', async () => {
    appMocks.listManagedDevices.mockResolvedValue([managedDevice('device-a')]);
    const pinia = createPinia();
    setActivePinia(pinia);
    authenticate();
    const registry = useDeviceRegistryStore();
    await registry.load();
    expect(registry.selectedDeviceId).toBe('device-a');
    expect(appMocks.setSelectedDevice).not.toHaveBeenCalled();

    mountApp(pinia);
    await flushPromises();

    expect(appMocks.websocketStore?.connect).toHaveBeenCalledOnce();
    expect(appMocks.setSelectedDevice.mock.calls.map(call => call[0])).toEqual(['device-a']);
    expect(appMocks.loadOverrides).toHaveBeenCalledTimes(1);
    expect(appMocks.loadOverrides).toHaveBeenCalledWith('device-a');
  });

  it('moves the subscription with A to B to A and never rewrites the route', async () => {
    appMocks.listManagedDevices.mockResolvedValue([
      managedDevice('device-a'),
      managedDevice('device-b'),
    ]);
    const pinia = createPinia();
    setActivePinia(pinia);
    authenticate();
    const registry = useDeviceRegistryStore();

    mountApp(pinia);
    await flushPromises();
    expect(appMocks.setSelectedDevice.mock.calls.map(call => call[0])).toEqual([null]);

    registry.selectDevice('device-a');
    await flushPromises();
    registry.selectDevice('device-b');
    await flushPromises();
    registry.selectDevice('device-a');
    await flushPromises();

    expect(appMocks.setSelectedDevice.mock.calls.map(call => call[0]))
      .toEqual([null, 'device-a', 'device-b', 'device-a']);
    expect(appMocks.loadOverrides.mock.calls.map(call => call[0]))
      .toEqual(['device-a', 'device-b', 'device-a']);
    expect(appMocks.websocketStore?.connect).toHaveBeenCalledOnce();
    expect(appMocks.replace).not.toHaveBeenCalled();
  });

  it('loads the registry, selects the sole device and subscribes over /ws/v2', async () => {
    appMocks.listManagedDevices.mockResolvedValue([managedDevice('device-a')]);
    const pinia = createPinia();
    setActivePinia(pinia);
    authenticate();

    mountApp(pinia);
    await flushPromises();

    expect(appMocks.websocketStore?.connect).toHaveBeenCalledTimes(1);
    expect(appMocks.websocketStore?.connect.mock.calls[0][0]).toMatch(/\/ws\/v2$/);
    expect(appMocks.setSelectedDevice).toHaveBeenCalledWith('device-a');
    expect(appMocks.loadOverrides).toHaveBeenCalledWith('device-a');
    expect(useDeviceRegistryStore().selectedDeviceId).toBe('device-a');
  });

  it('does not select a device when several are managed', async () => {
    appMocks.listManagedDevices.mockResolvedValue([
      managedDevice('device-a'),
      managedDevice('device-b'),
    ]);
    const pinia = createPinia();
    setActivePinia(pinia);
    authenticate();

    mountApp(pinia);
    await flushPromises();

    expect(useDeviceRegistryStore().selectedDeviceId).toBeNull();
    expect(useDeviceRegistryStore().selectionState).toBe('selection_required');
    expect(appMocks.setSelectedDevice).not.toHaveBeenCalledWith('device-a');
    expect(appMocks.setSelectedDevice).not.toHaveBeenCalledWith('device-b');
    expect(appMocks.loadOverrides).not.toHaveBeenCalled();
  });

  it('discards a startup load that finished after logout', async () => {
    const { promise, resolve } = deferred<ManagedDeviceSummary[]>();
    appMocks.listManagedDevices
      .mockReturnValueOnce(promise)
      .mockResolvedValueOnce([]);
    const pinia = createPinia();
    setActivePinia(pinia);
    authenticate();
    const auth = useAuthStore();
    const dashboard = useDashboardStore();

    mountApp(pinia);
    await nextTick();
    await flushPromises();
    expect(appMocks.websocketStore?.connect).toHaveBeenCalledOnce();
    dashboard.wsConnected = true;

    auth.state = 'anonymous';
    auth.user = null;
    await nextTick();
    expect(appMocks.websocketStore?.disconnect).toHaveBeenCalledOnce();
    expect(appMocks.resetDeviceOverrides).toHaveBeenCalledOnce();
    expect(appMocks.resetConfigState).toHaveBeenCalledOnce();
    expect(appMocks.cancelOverrideLoads).not.toHaveBeenCalled();

    resolve([managedDevice('device-a')]);
    await flushPromises();

    expect(useDeviceRegistryStore().selectedDeviceId).toBeNull();
    expect(appMocks.setSelectedDevice).not.toHaveBeenCalledWith('device-a');
    expect(appMocks.loadOverrides).not.toHaveBeenCalled();
    expect(dashboard.wsConnected).toBe(false);
    expect(useDeviceRegistryStore().devices).toEqual([]);
  });

  it('retains device state and overrides for the managed registry', async () => {
    appMocks.listManagedDevices.mockResolvedValue([managedDevice('device-a')]);
    const pinia = createPinia();
    setActivePinia(pinia);
    authenticate();

    mountApp(pinia);
    await flushPromises();

    expect(appMocks.retainDeviceOverrides).toHaveBeenLastCalledWith(['device-a']);
    expect(appMocks.retainManagedDeviceConfig).toHaveBeenLastCalledWith(['device-a']);
    expect(useDashboardStore().deviceState('device-a')).toBeNull();
  });

  it('resets every configuration revision when the session expires over the websocket', async () => {
    appMocks.listManagedDevices.mockResolvedValue([managedDevice('device-a')]);
    const pinia = createPinia();
    setActivePinia(pinia);
    authenticate();

    mountApp(pinia);
    await flushPromises();
    expect(appMocks.resetConfigState).not.toHaveBeenCalled();

    if (appMocks.websocketStore) appMocks.websocketStore.sessionExpired = true;
    await flushPromises();

    expect(appMocks.resetConfigState).toHaveBeenCalledOnce();
  });

  it('leaves OIDC completion initialization to the dedicated completion view', async () => {
    appMocks.route.name = 'oidc-complete';
    appMocks.route.fullPath = '/login/oidc/complete';
    appMocks.route.meta = { fullScreen: true, oidcCompletion: true };
    const pinia = createPinia();
    setActivePinia(pinia);

    mountApp(pinia);
    await flushPromises();

    expect(appMocks.fetchAuthStatus).not.toHaveBeenCalled();
    expect(useAuthStore().state).toBe('unknown');
  });
});
