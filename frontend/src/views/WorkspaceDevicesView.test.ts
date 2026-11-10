import { beforeEach, describe, expect, it, vi } from 'vitest';
import { flushPromises, mount } from '@vue/test-utils';
import type { VueWrapper } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { reactive } from 'vue';
import { ApiError, type WorkspaceMember, type WorkspaceMembershipPage } from '@/api';
import { useAuthStore } from '@/stores/auth';
import { useWorkspaceRegistryStore } from '@/stores/workspaceRegistry';
import WorkspaceDevicesView from './WorkspaceDevicesView.vue';
import { deferred } from '@/test/deferred';

const mocks = vi.hoisted(() => ({
  route: { params: { workspaceId: 'a' } },
  listWorkspaceDevices: vi.fn(), moveWorkspaceDevice: vi.fn(),
  listWorkspaces: vi.fn(), listManagedDevices: vi.fn(),
}));
vi.mock('@/api', async (original) => ({
  ...await original<Record<string, unknown>>(),
  listWorkspaceDevices: mocks.listWorkspaceDevices,
  moveWorkspaceDevice: mocks.moveWorkspaceDevice,
  listWorkspaces: mocks.listWorkspaces,
  listManagedDevices: mocks.listManagedDevices,
}));
vi.mock('vue-router', () => ({
  useRoute: () => mocks.route,
  RouterLink: {
    props: ['to'],
    template: '<a :data-name="to.name" :data-device="to.params?.deviceId"><slot /></a>',
  },
}));

function member(deviceId: string, workspaceId = 'a'): WorkspaceMember {
  return {
    device_id: deviceId, workspace_id: workspaceId, asset_id: null,
    added_at_ms: 10, display_name: deviceId, lifecycle: 'managed', hardware_identity: null,
    configured: true, onboarding_complete: true, config_revision: 0,
    poll_interval_secs: 3, deleted_at_ms: null, readiness: null,
  };
}
function page(devices: WorkspaceMember[], next: string | null = null): WorkspaceMembershipPage {
  return { devices, total: next === null ? devices.length : 3,
    page: { limit: 200, cursor: null, next_cursor: next, has_more: next !== null } };
}
async function mountView(viewer = false) {
  const pinia = createPinia();
  setActivePinia(pinia);
  const auth = useAuthStore();
  auth.state = 'authenticated';
  auth.user = { username: 'user', display_name: 'User', role: viewer ? 'viewer' : 'admin',
    session_kind: 'standard', auth_method: 'password', provider_name: null,
    capabilities: viewer ? ['read'] : ['read', 'manage_devices', 'configure'] };
  const registry = useWorkspaceRegistryStore();
  registry.workspaces = ['a', 'b'].map(id => ({ workspace_id: id, name: id, description: null,
    revision: 0, device_count: 2, asset_count: 0, created_at_ms: 0, updated_at_ms: 0 }));
  registry.state = 'ready';
  const wrapper = mount(WorkspaceDevicesView, { global: { plugins: [pinia], stubs: { FeatherIcon: true } } });
  await flushPromises();
  return { wrapper, auth, registry };
}
function button(wrapper: VueWrapper, text: string) {
  const result = wrapper.findAll('button').find(element => element.text() === text);
  if (!result) throw new Error(`Button not found: ${text}`);
  return result;
}

beforeEach(() => {
  mocks.route = reactive({ params: { workspaceId: 'a' } });
  for (const name of ['listWorkspaceDevices', 'moveWorkspaceDevice', 'listWorkspaces', 'listManagedDevices'] as const) {
    mocks[name].mockReset();
  }
  mocks.listWorkspaceDevices.mockResolvedValue(page([member('device-a')]));
  mocks.listWorkspaces.mockResolvedValue(['a', 'b'].map(id => ({ workspace_id: id, name: id,
    description: null, revision: 0, device_count: 0, asset_count: 0, created_at_ms: 0, updated_at_ms: 0 })));
  mocks.listManagedDevices.mockResolvedValue([]);
});

describe('WorkspaceDevicesView', () => {
  it('links each member to the exact canonical device pages without selecting a device', async () => {
    mocks.listWorkspaceDevices.mockResolvedValue(page([member('device-a'), member('device-b')]));
    const { wrapper } = await mountView();
    expect(wrapper.findAll('[data-name="device-dashboard"]').map(link => link.attributes('data-device')))
      .toEqual(['device-a', 'device-b']);
    expect(wrapper.find('[data-name="device-traffic"][data-device="device-b"]').exists()).toBe(true);
    expect(wrapper.find('[data-name="device-settings"][data-device="device-a"]').exists()).toBe(true);
  });

  it('forwards the server next cursor and refreshes from the beginning', async () => {
    mocks.listWorkspaceDevices.mockResolvedValueOnce(page([member('device-a')], 'wm1:opaque'));
    const { wrapper } = await mountView();
    mocks.listWorkspaceDevices.mockResolvedValueOnce(page([member('device-b')]));
    await button(wrapper, '加载更多').trigger('click');
    await flushPromises();
    expect(mocks.listWorkspaceDevices.mock.calls[1][1]).toEqual({ cursor: 'wm1:opaque' });
    await button(wrapper, '刷新').trigger('click');
    await flushPromises();
    expect(mocks.listWorkspaceDevices.mock.calls[2][1]).toEqual({ cursor: null });
  });

  it('shows an empty workspace and offers explicit workspace registration', async () => {
    mocks.listWorkspaceDevices.mockResolvedValue(page([]));
    const { wrapper } = await mountView();
    expect(wrapper.text()).toContain('该工作区还没有受管设备');
    expect(wrapper.find('[data-name="managed-device-add"]').exists()).toBe(true);
  });

  it('renders a read failure and retries', async () => {
    mocks.listWorkspaceDevices.mockRejectedValueOnce(new Error('offline'));
    const { wrapper } = await mountView();
    expect(wrapper.find('[role="alert"]').exists()).toBe(true);
    await button(wrapper, '重试').trigger('click');
    await flushPromises();
    expect(wrapper.find('[data-name="device-dashboard"]').exists()).toBe(true);
  });

  it('does not offer registration, movement or device settings to viewers', async () => {
    const { wrapper } = await mountView(true);
    expect(wrapper.find('select').exists()).toBe(false);
    expect(wrapper.find('[data-name="managed-device-add"]').exists()).toBe(false);
    expect(wrapper.find('[data-name="device-settings"]').exists()).toBe(false);
  });

  it('drops late A responses after B and after an A to B to A switch', async () => {
    const first = deferred<WorkspaceMembershipPage>();
    mocks.listWorkspaceDevices.mockReturnValueOnce(first.promise);
    const { wrapper } = await mountView();
    mocks.listWorkspaceDevices.mockResolvedValueOnce(page([member('device-b', 'b')]));
    mocks.route.params.workspaceId = 'b';
    await flushPromises();
    expect(wrapper.text()).toContain('device-b');
    mocks.listWorkspaceDevices.mockResolvedValueOnce(page([member('device-new-a')]));
    mocks.route.params.workspaceId = 'a';
    await flushPromises();
    first.resolve(page([member('device-old-a')]));
    await flushPromises();
    expect(wrapper.text()).toContain('device-new-a');
    expect(wrapper.text()).not.toContain('device-old-a');
    expect(wrapper.text()).not.toContain('device-b');
  });

  it('does not reinsert a moved member from an outstanding directory response', async () => {
    const { wrapper } = await mountView();
    const stalePage = deferred<WorkspaceMembershipPage>();
    mocks.listWorkspaceDevices.mockReturnValueOnce(stalePage.promise);
    await button(wrapper, '刷新').trigger('click');
    await wrapper.get('select').setValue('b');
    mocks.moveWorkspaceDevice.mockResolvedValue({ workspace_id: 'b', device_id: 'device-a' });
    mocks.listWorkspaceDevices.mockResolvedValueOnce(page([]));
    await button(wrapper, '移动').trigger('click');
    await flushPromises();
    stalePage.resolve(page([member('device-a')]));
    await flushPromises();
    expect(wrapper.find('[data-name="device-dashboard"][data-device="device-a"]').exists()).toBe(false);
    expect(mocks.moveWorkspaceDevice).toHaveBeenCalledWith('b', 'device-a');
  });

  it('restores pagination when a move interrupts a first-page refresh', async () => {
    mocks.listWorkspaceDevices.mockResolvedValueOnce(page([member('device-a'), member('device-c')], 'wm1:before'));
    const { wrapper } = await mountView();
    const stalePage = deferred<WorkspaceMembershipPage>();
    mocks.listWorkspaceDevices.mockReturnValueOnce(stalePage.promise);
    await button(wrapper, '刷新').trigger('click');
    mocks.listWorkspaceDevices.mockResolvedValueOnce(page([member('device-c')], 'wm1:after'));
    mocks.moveWorkspaceDevice.mockResolvedValue({ workspace_id: 'b', device_id: 'device-a' });
    await wrapper.findAll('select')[0]!.setValue('b');
    await button(wrapper, '移动').trigger('click');
    await flushPromises();
    stalePage.resolve(page([member('device-a')], 'wm1:stale'));
    await flushPromises();
    expect(wrapper.text()).not.toContain('device-a');
    mocks.listWorkspaceDevices.mockResolvedValueOnce(page([member('device-d')]));
    await button(wrapper, '加载更多').trigger('click');
    await flushPromises();
    expect(mocks.listWorkspaceDevices.mock.lastCall?.[1]).toEqual({ cursor: 'wm1:after' });
    expect(wrapper.text()).toContain('device-d');
  });

  it('drops a move completion after A to B to A and never applies it to a new view', async () => {
    const { wrapper } = await mountView();
    const moving = deferred<{workspace_id: string; device_id: string}>();
    mocks.moveWorkspaceDevice.mockReturnValueOnce(moving.promise);
    await wrapper.get('select').setValue('b');
    await button(wrapper, '移动').trigger('click');
    mocks.listWorkspaceDevices.mockResolvedValueOnce(page([member('device-b', 'b')]));
    mocks.route.params.workspaceId = 'b';
    await flushPromises();
    mocks.listWorkspaceDevices.mockResolvedValueOnce(page([member('device-a')]));
    mocks.route.params.workspaceId = 'a';
    await flushPromises();
    moving.resolve({ workspace_id: 'b', device_id: 'device-a' });
    await flushPromises();
    expect(wrapper.find('[data-name="device-dashboard"][data-device="device-a"]').exists()).toBe(true);
  });

  it('drops membership loads when the session expires', async () => {
    const pending = deferred<WorkspaceMembershipPage>();
    mocks.listWorkspaceDevices.mockReturnValueOnce(pending.promise);
    const { wrapper, auth, registry } = await mountView();
    auth.state = 'anonymous';
    auth.user = null;
    registry.clear();
    await flushPromises();
    pending.resolve(page([member('private-device')]));
    await flushPromises();
    expect(wrapper.text()).not.toContain('private-device');
  });

  it('refreshes existence when the workspace was deleted remotely', async () => {
    mocks.listWorkspaceDevices.mockRejectedValueOnce(new ApiError(404, {
      code: 'not_found', message: 'not found', fields: {}, request_id: '',
    }));
    const { registry } = await mountView();
    expect(mocks.listWorkspaces).toHaveBeenCalledOnce();
    expect(registry.state).toBe('ready');
  });
});
