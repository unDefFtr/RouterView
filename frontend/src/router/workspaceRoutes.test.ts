import { beforeEach, describe, expect, it, vi } from 'vitest';
import { h } from 'vue';
import { flushPromises, mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import {
  NavigationFailureType, RouterView, createMemoryHistory, createRouter, isNavigationFailure,
} from 'vue-router';
import type { RouteRecordRaw, Router } from 'vue-router';
import { ApiError, type WorkspaceSummary } from '@/api';
import { installNavigationGuards, routes } from './index';
import WorkspaceDirectoryView from '@/views/WorkspaceDirectoryView.vue';
import { useAuthStore } from '@/stores/auth';
import { useWorkspaceRegistryStore } from '@/stores/workspaceRegistry';
import { useDeviceRegistryStore } from '@/stores/deviceRegistry';
import { deferred } from '@/test/deferred';

const apiMocks = vi.hoisted(() => ({
  listWorkspaces: vi.fn(),
  createWorkspace: vi.fn(),
  fetchWorkspace: vi.fn(),
  deleteWorkspace: vi.fn(),
  listManagedDevices: vi.fn(),
  fetchServiceConfig: vi.fn(),
  fetchManagedDevice: vi.fn(),
  login: vi.fn(),
}));
vi.mock('@/api', async (importOriginal) => ({
  ...await importOriginal<Record<string, unknown>>(),
  ...apiMocks,
}));

function workspace(id: string): WorkspaceSummary {
  return {
    workspace_id: id,
    name: `Workspace ${id}`,
    description: null,
    revision: 0,
    device_count: 0,
    asset_count: 0,
    created_at_ms: 0,
    updated_at_ms: 0,
  };
}

function authenticate(role: 'admin' | 'viewer' = 'admin') {
  const auth = useAuthStore();
  auth.state = 'authenticated';
  auth.user = {
    username: role,
    display_name: role,
    role,
    session_kind: 'standard',
    auth_method: 'password',
    provider_name: null,
    capabilities: role === 'admin' ? ['read', 'configure', 'manage_devices'] : ['read'],
  };
  return auth;
}

const StubView = { template: '<div />' };

/**
 * Keeps the production route paths and meta while replacing every component
 * except the directory, so these tests exercise the real routes and guards
 * without mounting unrelated views.
 */
function testRoutes(records: RouteRecordRaw[]): RouteRecordRaw[] {
  return records.map(record => {
    const clone: Record<string, unknown> = { ...record };
    if (record.name === 'workspaces') clone.component = WorkspaceDirectoryView;
    else if ('component' in record) clone.component = StubView;
    if ('children' in record && record.children !== undefined) {
      clone.children = testRoutes(record.children);
    }
    return clone as unknown as RouteRecordRaw;
  });
}

function createTestRouter(): Router {
  const router = createRouter({ history: createMemoryHistory(), routes: testRoutes(routes) });
  installNavigationGuards(router);
  return router;
}

async function mountAt(path: string) {
  const pinia = createPinia();
  setActivePinia(pinia);
  authenticate();
  const router = createTestRouter();
  await router.push(path);
  await router.isReady();
  const wrapper = mount(
    { render: () => h(RouterView) },
    { global: { plugins: [pinia, router], stubs: { FeatherIcon: true } } },
  );
  await flushPromises();
  return { router, wrapper, registry: useWorkspaceRegistryStore(), auth: useAuthStore() };
}

async function settle(): Promise<void> {
  await flushPromises();
  await flushPromises();
}

/** Delays the production Settings configuration guard. */
function holdSettingsGuard() {
  const hold = deferred<Record<string, unknown>>();
  apiMocks.fetchServiceConfig.mockReturnValueOnce(hold.promise);
  return hold;
}

beforeEach(() => {
  setActivePinia(createPinia());
  for (const mock of Object.values(apiMocks)) mock.mockReset();
  apiMocks.listWorkspaces.mockResolvedValue([]);
  const device = {
    device_id: 'device-a',
    display_name: 'Device A',
    lifecycle: 'managed',
    configured: true,
    onboarding_complete: true,
    hardware_identity: null,
    config_revision: 0,
    poll_interval_secs: 3,
    deleted_at_ms: null,
    workspace_id: 'a',
    asset_id: null,
    readiness: null,
  };
  apiMocks.listManagedDevices.mockResolvedValue([device]);
  apiMocks.fetchManagedDevice.mockResolvedValue(device);
  apiMocks.fetchServiceConfig.mockResolvedValue({});
});

describe('workspace directory cardinality', () => {
  it('renders a single Workspace as a selectable directory entry without redirecting', async () => {
    apiMocks.listWorkspaces.mockResolvedValue([workspace('a')]);
    const { router, wrapper, registry } = await mountAt('/workspaces');

    expect(router.currentRoute.value.fullPath).toBe('/workspaces');
    expect(router.currentRoute.value.name).toBe('workspaces');
    expect(wrapper.findAll('.workspace-row')).toHaveLength(1);
    expect(wrapper.text()).toContain('Workspace a');
    expect(registry.routeWorkspaceId).toBeNull();

    await router.push('/workspaces/a/devices');
    expect(router.currentRoute.value.fullPath).toBe('/workspaces/a/devices');
    expect(registry.routeWorkspaceState).toBe('selected');
  });

  it('renders the create state for zero Workspaces', async () => {
    const { router, wrapper } = await mountAt('/workspaces');

    expect(router.currentRoute.value.fullPath).toBe('/workspaces');
    expect(wrapper.text()).toContain('尚未创建工作区');
    expect(wrapper.find('.directory-panel .btn-primary').text()).toContain('新建工作区');
    expect(wrapper.find('form').exists()).toBe(false);
  });

  it('requires explicit selection for multiple Workspaces', async () => {
    apiMocks.listWorkspaces.mockResolvedValue([workspace('a'), workspace('b')]);
    const { router, wrapper, registry } = await mountAt('/workspaces');

    expect(router.currentRoute.value.fullPath).toBe('/workspaces');
    expect(wrapper.findAll('.workspace-row')).toHaveLength(2);
    expect(registry.routeWorkspaceId).toBeNull();
  });

  it('treats ?directory=1 as a compatible directory URL at any cardinality', async () => {
    apiMocks.listWorkspaces.mockResolvedValue([workspace('a')]);
    const { router, wrapper, registry } = await mountAt('/workspaces?directory=1');

    expect(router.currentRoute.value.fullPath).toBe('/workspaces?directory=1');
    expect(router.currentRoute.value.name).toBe('workspaces');
    expect(wrapper.findAll('.workspace-row')).toHaveLength(1);
    expect(registry.routeWorkspaceId).toBeNull();
  });

  it('does not redirect a delayed query-only directory navigation after a sole read', async () => {
    const directory = deferred<WorkspaceSummary[]>();
    apiMocks.listWorkspaces.mockReturnValueOnce(directory.promise);
    const { router, registry } = await mountAt('/workspaces');
    await flushPromises();

    const hold = deferred<void>();
    const removeGuard = router.beforeEach(async (to) => {
      if (to.name === 'workspaces' && to.query.directory === '1') await hold.promise;
      return true;
    });
    const navigating = router.push('/workspaces?directory=1');
    await flushPromises();
    expect(router.currentRoute.value.fullPath).toBe('/workspaces');

    directory.resolve([workspace('a')]);
    await flushPromises();
    expect(router.currentRoute.value.fullPath).toBe('/workspaces');
    expect(registry.routeWorkspaceId).toBeNull();

    hold.resolve(undefined);
    expect(isNavigationFailure(await navigating)).toBe(false);
    removeGuard();
    expect(router.currentRoute.value.fullPath).toBe('/workspaces?directory=1');
    expect(router.currentRoute.value.name).toBe('workspaces');
    expect(registry.routeWorkspaceId).toBeNull();
  });
});

describe('directory creation and cancelled departures', () => {
  async function beginCreate(wrapper: Awaited<ReturnType<typeof mountAt>>['wrapper']) {
    await wrapper.get('.directory-panel .btn-primary').trigger('click');
    await wrapper.get('#workspace-create-name').setValue('Created');
    await wrapper.get('form').trigger('submit');
    await flushPromises();
  }

  it('enters the created Workspace when no newer navigation competes', async () => {
    apiMocks.createWorkspace.mockResolvedValue(workspace('created'));
    const { router, wrapper, registry } = await mountAt('/workspaces?directory=1');
    await beginCreate(wrapper);

    expect(router.currentRoute.value.fullPath).toBe('/workspaces/created/topology');
    expect(registry.knownIds.has('created')).toBe(true);
  });

  it('keeps a newer Settings navigation authoritative over a delayed creation', async () => {
    const creation = deferred<WorkspaceSummary>();
    apiMocks.createWorkspace.mockReturnValueOnce(creation.promise);
    const { router, wrapper, registry } = await mountAt('/workspaces?directory=1');
    await beginCreate(wrapper);

    const settingsGuard = holdSettingsGuard();
    const settings = router.push('/settings');
    await flushPromises();
    expect(router.currentRoute.value.fullPath).toBe('/workspaces?directory=1');

    creation.resolve(workspace('created'));
    await flushPromises();
    expect(registry.knownIds.has('created')).toBe(true);
    expect(router.currentRoute.value.fullPath).toBe('/workspaces?directory=1');

    settingsGuard.resolve({});
    expect(isNavigationFailure(await settings)).toBe(false);
    expect(router.currentRoute.value.fullPath).toBe('/settings');
  });

  it('keeps a created Workspace discoverable after a cancelled departure', async () => {
    const creation = deferred<WorkspaceSummary>();
    apiMocks.createWorkspace.mockReturnValueOnce(creation.promise);
    const { router, wrapper, registry } = await mountAt('/workspaces?directory=1');
    await beginCreate(wrapper);

    const settingsGuard = holdSettingsGuard();
    const settings = router.push('/settings');
    await flushPromises();

    const cancelled = await router.push('/workspaces?directory=1');
    expect(isNavigationFailure(cancelled, NavigationFailureType.duplicated)).toBe(true);
    settingsGuard.resolve({});
    expect(isNavigationFailure(await settings)).toBe(true);
    await settle();

    creation.resolve(workspace('created'));
    await settle();

    expect(router.currentRoute.value.fullPath).toBe('/workspaces?directory=1');
    expect(registry.knownIds.has('created')).toBe(true);
    expect(wrapper.findAll('.workspace-row')).toHaveLength(1);
    expect(wrapper.text()).toContain('Workspace created');
    expect(wrapper.find('form').exists()).toBe(false);
  });

  it('settles a directory read to ready after a cancelled Settings departure', async () => {
    const directory = deferred<WorkspaceSummary[]>();
    apiMocks.listWorkspaces.mockReturnValueOnce(directory.promise);
    const { router, wrapper, registry } = await mountAt('/workspaces');
    await flushPromises();
    expect(wrapper.find('[role="status"]').exists()).toBe(true);

    const settingsGuard = holdSettingsGuard();
    const settings = router.push('/settings');
    await flushPromises();

    expect(isNavigationFailure(
      await router.push('/workspaces'),
      NavigationFailureType.duplicated,
    )).toBe(true);
    settingsGuard.resolve({});
    expect(isNavigationFailure(await settings)).toBe(true);
    await settle();

    expect(wrapper.find('[role="status"]').exists()).toBe(true);
    directory.resolve([workspace('a')]);
    await settle();

    expect(registry.state).toBe('ready');
    expect(router.currentRoute.value.fullPath).toBe('/workspaces');
    expect(wrapper.findAll('.workspace-row')).toHaveLength(1);
  });

  it('surfaces a directory read failure after a cancelled Settings departure', async () => {
    const directory = deferred<WorkspaceSummary[]>();
    apiMocks.listWorkspaces.mockReturnValueOnce(directory.promise);
    const { router, wrapper, registry } = await mountAt('/workspaces');
    await flushPromises();

    const settingsGuard = holdSettingsGuard();
    const settings = router.push('/settings');
    await flushPromises();
    await router.push('/workspaces');
    settingsGuard.resolve({});
    await settings;
    await settle();

    directory.reject(new Error('offline'));
    await settle();

    expect(registry.state).toBe('error');
    expect(router.currentRoute.value.fullPath).toBe('/workspaces');
    expect(wrapper.find('[role="alert"]').text()).toContain('工作区列表加载失败');
    expect(wrapper.find('[role="alert"] button').exists()).toBe(true);
  });
});

describe('directory session isolation', () => {
  it('drops a create committed in a replaced session without navigating', async () => {
    const creation = deferred<WorkspaceSummary>();
    apiMocks.createWorkspace.mockReturnValueOnce(creation.promise);
    apiMocks.listWorkspaces
      .mockResolvedValueOnce([])
      .mockResolvedValue([workspace('new-session')]);
    const { router, wrapper, registry, auth } = await mountAt('/workspaces?directory=1');
    await wrapper.get('.directory-panel .btn-primary').trigger('click');
    await wrapper.get('#workspace-create-name').setValue('Old session');
    await wrapper.get('form').trigger('submit');
    await flushPromises();

    apiMocks.login.mockResolvedValueOnce(auth.user);
    await auth.login('admin', 'replacement-password');
    await settle();

    creation.resolve(workspace('old-session'));
    await settle();

    expect(router.currentRoute.value.fullPath).toBe('/workspaces?directory=1');
    expect(registry.knownIds.has('old-session')).toBe(false);
    expect(registry.knownIds.has('new-session')).toBe(true);
  });

  it('drops a directory read started in a replaced session', async () => {
    const oldDirectory = deferred<WorkspaceSummary[]>();
    apiMocks.listWorkspaces
      .mockReturnValueOnce(oldDirectory.promise)
      .mockResolvedValue([workspace('new-session')]);
    const { registry, auth } = await mountAt('/workspaces');
    await flushPromises();

    apiMocks.login.mockResolvedValueOnce(auth.user);
    await auth.login('admin', 'replacement-password');
    await settle();

    oldDirectory.resolve([workspace('old-session')]);
    await settle();

    expect(registry.state).toBe('ready');
    expect(registry.workspaces.map(item => item.workspace_id)).toEqual(['new-session']);
  });
});

describe('workspace guards', () => {
  it('resolves direct device links and redirects a bare workspace URL to topology', async () => {
    authenticate(); apiMocks.listWorkspaces.mockResolvedValue([workspace('a')]);
    const router = createTestRouter(); const registry = useWorkspaceRegistryStore();
    await router.push('/workspaces/a/devices');
    expect(router.currentRoute.value.name).toBe('workspace-devices');
    expect(registry.routeWorkspaceId).toBe('a'); expect(registry.routeWorkspaceState).toBe('selected');
    await router.push('/workspaces/a');
    expect(router.currentRoute.value.fullPath).toBe('/workspaces/a/topology');
  });

  it('resolves a direct topology route and preserves its asset query', async () => {
    authenticate();
    apiMocks.listWorkspaces.mockResolvedValue([workspace('a')]);
    const router = createTestRouter();
    await router.push('/workspaces/a/topology?asset=asset-1');
    expect(router.currentRoute.value.name).toBe('workspace-topology');
    expect(router.currentRoute.value.query.asset).toBe('asset-1');
    expect(useWorkspaceRegistryStore().routeWorkspaceState).toBe('selected');
  });

  it('does not substitute another workspace for unknown or deleted route ids', async () => {
    authenticate(); apiMocks.listWorkspaces.mockResolvedValue([workspace('a')]);
    apiMocks.fetchWorkspace.mockRejectedValue(new ApiError(404, { code: 'not_found', message: 'missing', fields: {}, request_id: '' }));
    const router = createTestRouter(); const registry = useWorkspaceRegistryStore();
    await router.push('/workspaces/missing/devices');
    expect(router.currentRoute.value.fullPath).toBe('/workspaces/missing/devices');
    expect(registry.routeWorkspaceId).toBe('missing'); expect(registry.routeWorkspaceState).toBe('unknown');
    await router.push('/workspaces/a/devices');
    apiMocks.listWorkspaces.mockResolvedValue([]);
    await registry.load();
    expect(registry.routeWorkspaceState).toBe('deleted');
  });

  it.each([
    { items: [workspace('a')] },
    { items: [workspace('a'), workspace('b')] },
    { items: [] },
  ])('resolves directory cardinality without selecting a fallback: $items.length', async ({ items }) => {
    authenticate(); apiMocks.listWorkspaces.mockResolvedValue(items);
    apiMocks.fetchWorkspace.mockRejectedValue(new ApiError(404, { code: 'not_found', message: 'missing', fields: {}, request_id: '' }));
    const router = createTestRouter(); const registry = useWorkspaceRegistryStore();
    await router.push('/workspaces/no-such-workspace/devices');
    expect(router.currentRoute.value.fullPath).toBe('/workspaces/no-such-workspace/devices');
    expect(registry.currentWorkspace).toBeNull();
  });

  it('preserves the bare directory as a login redirect target', async () => {
    useAuthStore().state = 'anonymous';
    const router = createTestRouter();

    await router.push('/workspaces');
    expect(router.currentRoute.value.name).toBe('login');
    expect(router.currentRoute.value.query.redirect).toBe('/workspaces');
  });

  it('retains deep-link login redirect and permits viewers to read workspace metadata', async () => {
    const auth = useAuthStore(); auth.state = 'anonymous';
    const router = createTestRouter();
    await router.push('/workspaces/a/devices');
    expect(router.currentRoute.value.name).toBe('login');
    expect(router.currentRoute.value.query.redirect).toBe('/workspaces/a/devices');
    authenticate('viewer'); apiMocks.listWorkspaces.mockResolvedValue([workspace('a')]);
    await router.push('/workspaces/a/devices');
    expect(router.currentRoute.value.name).toBe('workspace-devices');
    await router.push('/workspaces/a/settings');
    expect(router.currentRoute.value.name).toBe('workspace-settings');
  });

  it('restores scope on browser history, releases it outside scope, and leaves canonical device URLs intact', async () => {
    authenticate(); apiMocks.listWorkspaces.mockResolvedValue([workspace('a'), workspace('b')]);
    const router = createTestRouter(); const registry = useWorkspaceRegistryStore();
    await router.push('/workspaces/a/devices'); await router.push('/workspaces/b/settings');
    router.go(-1); await flushPromises(); await flushPromises();
    expect(router.currentRoute.value.fullPath).toBe('/workspaces/a/devices'); expect(registry.routeWorkspaceId).toBe('a');
    router.go(1); await flushPromises(); await flushPromises();
    expect(router.currentRoute.value.fullPath).toBe('/workspaces/b/settings'); expect(registry.routeWorkspaceId).toBe('b');
    await router.push('/settings'); expect(registry.routeWorkspaceId).toBeNull();
    await router.push('/managed-devices/device-a/dashboard');
    expect(router.currentRoute.value.fullPath).toBe('/managed-devices/device-a/dashboard');
    expect(useDeviceRegistryStore().routeDeviceId).toBe('device-a');
  });

  it('resolves a deep link after a fresh Pinia and router are created', async () => {
    authenticate(); apiMocks.listWorkspaces.mockResolvedValue([workspace('a')]);
    const first = createTestRouter(); await first.push('/workspaces/a/devices');
    setActivePinia(createPinia()); authenticate();
    const second = createTestRouter(); await second.push('/workspaces/a/devices');
    expect(second.currentRoute.value.fullPath).toBe('/workspaces/a/devices');
    expect(useWorkspaceRegistryStore().routeWorkspaceState).toBe('selected');
  });

  it('keeps the A route usable when deleting B supersedes its joined directory read', async () => {
    authenticate();
    apiMocks.listWorkspaces.mockResolvedValue([workspace('a'), workspace('b')]);
    const registry = useWorkspaceRegistryStore();
    await registry.load();
    const deletion = deferred<void>();
    apiMocks.deleteWorkspace.mockReturnValueOnce(deletion.promise);
    const removing = registry.removeWorkspace('b');
    const pending = deferred<WorkspaceSummary[]>();
    apiMocks.listWorkspaces.mockReturnValueOnce(pending.promise);
    const loading = registry.load();
    const router = createTestRouter();
    const navigating = router.push('/workspaces/a/settings');
    await flushPromises();
    deletion.resolve(undefined);
    await removing;
    pending.reject(new DOMException('Superseded by deletion', 'AbortError'));
    await Promise.all([loading, navigating]);
    expect(router.currentRoute.value.fullPath).toBe('/workspaces/a/settings');
    expect(registry.routeWorkspaceState).toBe('selected');
    expect(registry.currentWorkspace?.workspace_id).toBe('a');
    expect(registry.routeError).toBeNull();
  });

  it('cannot restore a workspace route after session expiry', async () => {
    const auth = authenticate();
    const pending = deferred<WorkspaceSummary[]>();
    apiMocks.listWorkspaces.mockReturnValueOnce(pending.promise);
    const router = createTestRouter();
    const navigating = router.push('/workspaces/a/settings');
    await flushPromises();
    auth.expireFromWebSocket();
    pending.resolve([workspace('a')]);
    await navigating;
    expect(router.currentRoute.value.path).toBe('/login');
    expect(router.currentRoute.value.query.redirect).toBe('/workspaces/a/settings');
    expect(useWorkspaceRegistryStore().workspaces).toEqual([]);
  });

  it('cancels an old route resolution when the authenticated session is replaced', async () => {
    const auth = authenticate();
    const router = createTestRouter();
    await router.push('/workspaces?directory=1');
    const pending = deferred<WorkspaceSummary[]>();
    apiMocks.listWorkspaces.mockReturnValueOnce(pending.promise);
    const navigating = router.push('/workspaces/a/settings');
    await flushPromises();
    apiMocks.login.mockResolvedValueOnce(auth.user);
    await auth.login('admin', 'synthetic-password');
    pending.resolve([workspace('a')]);
    await navigating;
    expect(auth.authenticated).toBe(true);
    expect(router.currentRoute.value.fullPath).toBe('/workspaces?directory=1');
    expect(useWorkspaceRegistryStore().routeWorkspaceId).toBeNull();
    expect(useWorkspaceRegistryStore().workspaces).toEqual([]);
  });

  it('installs the shared guards only once per router', async () => {
    authenticate();
    const router = createTestRouter();
    installNavigationGuards(router);
    installNavigationGuards(router);
    await router.push('/settings');
    expect(router.currentRoute.value.name).toBe('settings');
    expect(apiMocks.listManagedDevices).toHaveBeenCalledTimes(1);
  });
});
