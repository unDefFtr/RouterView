import { beforeEach, describe, expect, it, vi } from 'vitest';
import { flushPromises, mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { ApiError, type WorkspaceSummary } from '@/api';
import Settings from './WorkspaceSettingsView.vue';
import { useAuthStore } from '@/stores/auth';
import { useWorkspaceRegistryStore } from '@/stores/workspaceRegistry';
import { deferred } from '@/test/deferred';

const mocks = vi.hoisted(() => ({ listWorkspaces: vi.fn(), fetchWorkspace: vi.fn(), updateWorkspace: vi.fn(), deleteWorkspace: vi.fn() }));
vi.mock('@/api', async (original) => ({ ...(await original<Record<string, unknown>>()), ...mocks }));
let routeId = 'workspace-a';
vi.mock('vue-router', () => ({ useRoute: () => ({ params: { get workspaceId() { return routeId; } } }), RouterLink: { props: ['to'], template: '<a :href="String(to.params?.workspaceId || to.name)"><slot /></a>' } }));

function workspace(id: string, overrides: Partial<WorkspaceSummary> = {}): WorkspaceSummary {
  return { workspace_id: id, name: id === 'workspace-a' ? 'North' : 'South', description: 'Original', revision: id === 'workspace-a' ? 4 : 9, device_count: 0, asset_count: 0, created_at_ms: 1_700_000_000_000, updated_at_ms: 1_700_000_000_000, ...overrides };
}
function authenticate(canManage = true) {
  const auth = useAuthStore(); auth.state = 'authenticated';
  auth.user = { username: 'user', display_name: 'User', role: canManage ? 'admin' : 'viewer', session_kind: 'standard', auth_method: 'password', provider_name: null, capabilities: canManage ? ['read', 'manage_devices'] : ['read'] };
}
async function mountView(canManage = true) {
  const pinia = createPinia(); setActivePinia(pinia); authenticate(canManage);
  const registry = useWorkspaceRegistryStore(); await registry.load(); await registry.resolveWorkspaceRoute(routeId);
  const wrapper = mount(Settings, { global: { plugins: [pinia], stubs: { FeatherIcon: true } } }); await flushPromises();
  return { wrapper, registry };
}
function revisionConflict() { return new ApiError(409, { code: 'revision_conflict', message: 'conflict', fields: {}, request_id: '' }); }

describe('WorkspaceSettingsView', () => {
  beforeEach(() => {
    routeId = 'workspace-a';
    for (const mock of Object.values(mocks)) mock.mockReset();
    mocks.listWorkspaces.mockResolvedValue([workspace('workspace-a'), workspace('workspace-b')]);
  });

  it('omits unchanged metadata and explicitly clears an emptied description', async () => {
    mocks.updateWorkspace.mockResolvedValue(workspace('workspace-a', { name: 'Renamed', revision: 5 }));
    const { wrapper } = await mountView();
    await wrapper.get('#workspace-settings-name').setValue(' Renamed ');
    await wrapper.get('form').trigger('submit'); await flushPromises();
    expect(mocks.updateWorkspace).toHaveBeenCalledWith('workspace-a', { name: 'Renamed', expected_revision: 4 });
    await wrapper.get('#workspace-settings-description').setValue('');
    await wrapper.get('form').trigger('submit'); await flushPromises();
    expect(mocks.updateWorkspace).toHaveBeenLastCalledWith('workspace-a', { description: null, expected_revision: 5 });
  });

  it('accepts Unicode code-point boundaries and rejects overlong metadata', async () => {
    mocks.updateWorkspace.mockResolvedValue(workspace('workspace-a', { revision: 5 }));
    const { wrapper } = await mountView();
    await wrapper.get('#workspace-settings-name').setValue('😀'.repeat(65));
    await wrapper.get('form').trigger('submit');
    expect(wrapper.find('[role="alert"]').text()).toContain('64');
    expect(mocks.updateWorkspace).not.toHaveBeenCalled();
    await wrapper.get('#workspace-settings-name').setValue('😀'.repeat(64));
    await wrapper.get('#workspace-settings-description').setValue('𐐷'.repeat(501));
    await wrapper.get('form').trigger('submit');
    expect(wrapper.find('[role="alert"]').text()).toContain('500');
    expect(mocks.updateWorkspace).not.toHaveBeenCalled();

    const name = '😀'.repeat(64);
    const description = '𐐷'.repeat(500);
    await wrapper.get('#workspace-settings-name').setValue(name);
    await wrapper.get('#workspace-settings-description').setValue(description);
    await wrapper.get('form').trigger('submit'); await flushPromises();
    expect(mocks.updateWorkspace).toHaveBeenCalledWith('workspace-a', {
      name, description, expected_revision: 4,
    });
  });

  it('matches Rust Unicode whitespace trimming and raw description limits', async () => {
    mocks.updateWorkspace.mockResolvedValue(workspace('workspace-a', { revision: 5 }));
    const { wrapper } = await mountView();
    const supplementary = '𐐷'.repeat(64);

    await wrapper.get('#workspace-settings-name').setValue(`\uFEFF${supplementary}`);
    await wrapper.get('form').trigger('submit');
    expect(wrapper.find('[role="alert"]').text()).toContain('64');
    expect(mocks.updateWorkspace).not.toHaveBeenCalled();

    await wrapper.get('#workspace-settings-name').setValue('Valid');
    await wrapper.get('#workspace-settings-description').setValue(` ${'𐐷'.repeat(500)}`);
    await wrapper.get('form').trigger('submit');
    expect(wrapper.find('[role="alert"]').text()).toContain('500');
    expect(mocks.updateWorkspace).not.toHaveBeenCalled();

    await wrapper.get('#workspace-settings-name').setValue(`\u0085${supplementary}`);
    await wrapper.get('#workspace-settings-description').setValue('𐐷'.repeat(500));
    await wrapper.get('form').trigger('submit');
    await flushPromises();
    expect(mocks.updateWorkspace).toHaveBeenCalledWith('workspace-a', {
      name: supplementary,
      description: '𐐷'.repeat(500),
      expected_revision: 4,
    });
  });

  it('keeps mutation and refresh targeted to captured workspace after route identity changes', async () => {
    const pending = deferred<WorkspaceSummary>(); mocks.updateWorkspace.mockReturnValue(pending.promise);
    const { wrapper, registry } = await mountView();
    await wrapper.get('#workspace-settings-name').setValue('Edited North');
    const submit = wrapper.get('form').trigger('submit'); await flushPromises();
    routeId = 'workspace-b'; await registry.resolveWorkspaceRoute(routeId); await wrapper.vm.$nextTick();
    pending.resolve(workspace('workspace-a', { name: 'Edited North', revision: 5 })); await submit; await flushPromises();
    expect(mocks.updateWorkspace).toHaveBeenCalledWith('workspace-a', { name: 'Edited North', expected_revision: 4 });
    expect(wrapper.get('#workspace-settings-name').element).toHaveProperty('value', 'South');
  });

  it('does not borrow a refreshed revision for an older edit draft', async () => {
    mocks.updateWorkspace.mockRejectedValueOnce(revisionConflict());
    const { wrapper, registry } = await mountView();
    await wrapper.get('#workspace-settings-name').setValue('My draft');
    mocks.fetchWorkspace.mockResolvedValue(workspace('workspace-a', {
      name: 'Remote name', description: 'Remote description', revision: 5,
    }));
    await registry.refreshWorkspace('workspace-a');
    expect(wrapper.get('#workspace-settings-name').element).toHaveProperty('value', 'My draft');
    await wrapper.get('form').trigger('submit');
    await flushPromises();
    expect(mocks.updateWorkspace).toHaveBeenCalledWith('workspace-a', {
      name: 'My draft', expected_revision: 4,
    });
    expect(wrapper.get('#workspace-settings-description').element).toHaveProperty('value', 'Remote description');
    expect(wrapper.get('#workspace-settings-name').element).toHaveProperty('value', 'My draft');
    expect(wrapper.text()).toContain('Remote name');
    mocks.updateWorkspace.mockResolvedValue(workspace('workspace-a', {
      name: 'My draft', description: 'Remote description', revision: 6,
    }));
    await wrapper.get('form').trigger('submit');
    await flushPromises();
    expect(mocks.updateWorkspace).toHaveBeenLastCalledWith('workspace-a', {
      name: 'My draft', expected_revision: 5,
    });
  });

  it('refreshes a conflict without replacing the draft or retrying the mutation', async () => {
    mocks.updateWorkspace.mockRejectedValueOnce(revisionConflict());
    mocks.fetchWorkspace.mockResolvedValue(workspace('workspace-a', { name: 'Remote North', revision: 5 }));
    const { wrapper, registry } = await mountView();
    await wrapper.get('#workspace-settings-name').setValue('My draft');
    await wrapper.get('form').trigger('submit'); await flushPromises();
    expect(mocks.updateWorkspace).toHaveBeenCalledTimes(1);
    expect(mocks.fetchWorkspace).toHaveBeenCalledTimes(1);
    expect(wrapper.get('#workspace-settings-name').element).toHaveProperty('value', 'My draft');
    expect(registry.currentWorkspace?.name).toBe('Remote North');
    expect(wrapper.find('[role="alert"]').exists()).toBe(true);
  });

  it('confirms deletion only for the selected empty workspace and blocks nonempty deletion', async () => {
    mocks.listWorkspaces.mockResolvedValue([workspace('workspace-a'), workspace('workspace-b', { device_count: 3 })]);
    mocks.deleteWorkspace.mockResolvedValue(undefined);
    const { wrapper, registry } = await mountView();
    await wrapper.get('.danger-card .btn-danger').trigger('click');
    expect(mocks.deleteWorkspace).not.toHaveBeenCalled();
    await wrapper.get('.delete-confirm .btn-danger').trigger('click'); await flushPromises();
    expect(mocks.deleteWorkspace).toHaveBeenCalledWith('workspace-a', 4);
    expect(registry.workspaces.map(item => item.workspace_id)).toEqual(['workspace-b']);

    routeId = 'workspace-b'; await registry.resolveWorkspaceRoute(routeId); await wrapper.vm.$nextTick();
    expect(wrapper.get('.danger-card .btn-danger').element).toHaveProperty('disabled', true);
    await wrapper.get('.danger-card .btn-danger').trigger('click');
    expect(mocks.deleteWorkspace).toHaveBeenCalledTimes(1);
  });
  it('surfaces a nonempty rejection when deletion is attempted against stale metadata', async () => {
    mocks.deleteWorkspace.mockRejectedValue(new ApiError(409, { code: 'workspace_not_empty', message: 'not empty', fields: {}, request_id: '' }));
    const { wrapper } = await mountView();
    await wrapper.get('.danger-card .btn-danger').trigger('click');
    await wrapper.get('.delete-confirm .btn-danger').trigger('click'); await flushPromises();
    expect(mocks.deleteWorkspace).toHaveBeenCalledWith('workspace-a', 4);
    expect(wrapper.find('[role="alert"]').exists()).toBe(true);
  });

  it('does not expose writes to read-only viewers', async () => {
    const { wrapper } = await mountView(false);
    expect((wrapper.get('#workspace-settings-name').element as HTMLInputElement).disabled).toBe(true);
    expect((wrapper.get('#workspace-settings-description').element as HTMLTextAreaElement).disabled).toBe(true);
    expect(wrapper.find('.danger-card').exists()).toBe(false);
    expect(wrapper.find('button[type="submit"]').element).toHaveProperty('disabled', true);
    await wrapper.get('form').trigger('submit'); await flushPromises();
    expect(mocks.updateWorkspace).not.toHaveBeenCalled();
    expect(mocks.deleteWorkspace).not.toHaveBeenCalled();
  });

  it('reloads the new A lifecycle without an old A response consuming its freshness', async () => {
    const older = deferred<WorkspaceSummary>();
    const newer = deferred<WorkspaceSummary>();
    mocks.fetchWorkspace.mockReturnValueOnce(older.promise).mockReturnValueOnce(newer.promise);
    const { wrapper, registry } = await mountView();
    const reloadButton = () => wrapper.findAll('button').find(button => button.text().startsWith('重新加载'))!;
    await reloadButton().trigger('click');
    routeId = 'workspace-b';
    await registry.resolveWorkspaceRoute(routeId);
    await flushPromises();
    routeId = 'workspace-a';
    await registry.resolveWorkspaceRoute(routeId);
    await flushPromises();
    await reloadButton().trigger('click');
    older.resolve(workspace('workspace-a', { name: 'Old A response', revision: 4 }));
    await flushPromises();
    expect(wrapper.text()).not.toContain('已重新加载工作区设置');
    newer.resolve(workspace('workspace-a', { name: 'Current A response', revision: 5 }));
    await flushPromises();
    expect(registry.currentWorkspace?.revision).toBe(5);
    expect(wrapper.get('#workspace-settings-name').element).toHaveProperty('value', 'Current A response');
    expect(wrapper.text()).toContain('已重新加载工作区设置');
  });

  it('does not announce a superseded same-view reload as successful', async () => {
    const older = deferred<WorkspaceSummary>();
    const newer = deferred<WorkspaceSummary>();
    mocks.fetchWorkspace.mockReturnValueOnce(older.promise).mockReturnValueOnce(newer.promise);
    const { wrapper, registry } = await mountView();
    const reloadButton = wrapper.findAll('button').find(button => button.text().startsWith('重新加载'))!;
    await reloadButton.trigger('click');
    await reloadButton.trigger('click');
    older.resolve(workspace('workspace-a', { name: 'Old A response', revision: 4 }));
    await flushPromises();
    expect(wrapper.text()).not.toContain('已重新加载工作区设置');
    newer.resolve(workspace('workspace-a', { name: 'Latest', revision: 5 }));
    await flushPromises();
    expect(registry.currentWorkspace?.name).toBe('Latest');
    expect(wrapper.get('#workspace-settings-name').element).toHaveProperty('value', 'Latest');
  });

  it('does not re-enable empty deletion from a delayed metadata mutation', async () => {
    const pending = deferred<WorkspaceSummary>();
    mocks.updateWorkspace.mockReturnValueOnce(pending.promise);
    const { wrapper, registry } = await mountView();
    await wrapper.get('#workspace-settings-name').setValue('Renamed');
    await wrapper.get('form').trigger('submit');
    mocks.listWorkspaces.mockResolvedValue([workspace('workspace-a', { name: 'Renamed', revision: 5, device_count: 1 })]);
    await registry.load();
    pending.resolve(workspace('workspace-a', { name: 'Renamed', revision: 5, device_count: 0 }));
    await flushPromises();
    expect(wrapper.get('.danger-card .btn-danger').element).toHaveProperty('disabled', true);
    expect(wrapper.text()).toContain('当前工作区仍有 1 台受管设备');
    expect(mocks.deleteWorkspace).not.toHaveBeenCalled();
  });

  it('keeps the new A save busy when an obsolete A mutation fails after A to B to A', async () => {
    const obsolete = deferred<WorkspaceSummary>();
    const current = deferred<WorkspaceSummary>();
    mocks.updateWorkspace.mockReturnValueOnce(obsolete.promise).mockReturnValueOnce(current.promise);
    const { wrapper, registry } = await mountView();
    await wrapper.get('#workspace-settings-name').setValue('Old draft');
    await wrapper.get('form').trigger('submit');
    routeId = 'workspace-b';
    await registry.resolveWorkspaceRoute(routeId);
    routeId = 'workspace-a';
    await registry.resolveWorkspaceRoute(routeId);
    await wrapper.get('#workspace-settings-name').setValue('Current draft');
    await wrapper.get('form').trigger('submit');
    obsolete.reject(new Error('obsolete failure'));
    await flushPromises();
    expect(wrapper.text()).not.toContain('obsolete failure');
    expect(wrapper.get('button[type=\"submit\"]').element).toHaveProperty('disabled', true);
    expect(wrapper.get('button[type=\"submit\"]').text()).toBe('保存中…');
    current.resolve(workspace('workspace-a', { name: 'Current draft', revision: 5 }));
    await flushPromises();
    expect(wrapper.get('#workspace-settings-name').element).toHaveProperty('value', 'Current draft');
    expect(wrapper.text()).toContain('工作区设置已保存');
  });
});