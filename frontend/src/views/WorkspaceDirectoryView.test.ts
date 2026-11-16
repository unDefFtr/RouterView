import { beforeEach, describe, expect, it, vi } from 'vitest';
import { flushPromises, mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import type { WorkspaceSummary } from '@/api';
import Directory from './WorkspaceDirectoryView.vue';
import { useAuthStore } from '@/stores/auth';
import { useWorkspaceRegistryStore } from '@/stores/workspaceRegistry';
import { deferred } from '@/test/deferred';

const mocks = vi.hoisted(() => ({
  listWorkspaces: vi.fn(),
  createWorkspace: vi.fn(),
  deleteWorkspace: vi.fn(),
  routerPush: vi.fn(),
  // Navigation lifecycle races are covered by the router integration tests.
  route: { name: 'workspaces', fullPath: '/workspaces?directory=1', query: { directory: '1' } },
  beforeRouteLeave: vi.fn(),
}));
vi.mock('@/api', async (original) => ({ ...(await original<Record<string, unknown>>()), listWorkspaces: mocks.listWorkspaces, createWorkspace: mocks.createWorkspace, deleteWorkspace: mocks.deleteWorkspace }));
vi.mock('vue-router', () => ({
  useRoute: () => mocks.route,
  useRouter: () => ({ push: mocks.routerPush }),
  onBeforeRouteLeave: mocks.beforeRouteLeave,
  RouterLink: { props: ['to'], template: '<a class="router-link" :data-name="to.name" :href="String(to.params?.workspaceId || to.name)"><slot /></a>' },
}));

function workspace(id: string, overrides: Partial<WorkspaceSummary> = {}): WorkspaceSummary {
  return { workspace_id: id, name: id === 'workspace-a' ? 'North' : 'South', description: null, revision: 1, device_count: 0, asset_count: 0, created_at_ms: 1_700_000_000_000, updated_at_ms: 1_700_000_000_000, ...overrides };
}
function authenticate(canManage = true) {
  const auth = useAuthStore(); auth.state = 'authenticated';
  auth.user = { username: 'user', display_name: 'User', role: canManage ? 'admin' : 'viewer', session_kind: 'standard', auth_method: 'password', provider_name: null, capabilities: canManage ? ['read', 'manage_devices'] : ['read'] };
}
async function mountView(canManage = true) {
  const pinia = createPinia();
  setActivePinia(pinia);
  authenticate(canManage);
  const wrapper = mount(Directory, { global: { plugins: [pinia], stubs: { FeatherIcon: true } } });
  return { wrapper, registry: useWorkspaceRegistryStore() };
}

describe('WorkspaceDirectoryView', () => {
  beforeEach(() => { mocks.listWorkspaces.mockReset(); mocks.createWorkspace.mockReset(); mocks.deleteWorkspace.mockReset(); mocks.routerPush.mockReset(); });

  it('shows pending directory load, then retries a failed load', async () => {
    const first = deferred<WorkspaceSummary[]>();
    mocks.listWorkspaces.mockReturnValueOnce(first.promise).mockResolvedValueOnce([workspace('workspace-a')]);
    const { wrapper } = await mountView();
    expect(wrapper.find('[role="status"]').exists()).toBe(true);
    first.reject(new Error('network')); await flushPromises();
    expect(wrapper.find('[role="alert"]').exists()).toBe(true);
    await wrapper.get('[role="alert"] button').trigger('click'); await flushPromises();
    expect(mocks.listWorkspaces).toHaveBeenCalledTimes(2);
    expect(wrapper.findAll('.workspace-row')).toHaveLength(1);
  });

  it('shows empty state and lets an administrator create and enter a workspace', async () => {
    mocks.listWorkspaces.mockResolvedValue([]); mocks.createWorkspace.mockResolvedValue(workspace('workspace-b', { name: 'South' }));
    const { wrapper } = await mountView(); await flushPromises();
    await wrapper.get('.directory-panel button').trigger('click');
    await wrapper.get('#workspace-create-name').setValue(' South ');
    await wrapper.get('#workspace-create-description').setValue('');
    await wrapper.get('form').trigger('submit'); await flushPromises();
    expect(mocks.createWorkspace).toHaveBeenCalledWith({ name: 'South', description: null });
    expect(mocks.routerPush).toHaveBeenCalledWith({ name: 'workspace-topology', params: { workspaceId: 'workspace-b' } });
  });

  it('accepts Unicode code-point boundaries and rejects overlong names and descriptions', async () => {
    mocks.listWorkspaces.mockResolvedValue([]);
    mocks.createWorkspace.mockResolvedValue(workspace('workspace-b'));
    const { wrapper } = await mountView(); await flushPromises();
    await wrapper.get('.directory-panel button').trigger('click');
    await wrapper.get('#workspace-create-name').setValue('😀'.repeat(65));
    await wrapper.get('#workspace-create-description').setValue('');
    await wrapper.get('form').trigger('submit');
    expect(wrapper.find('[role="alert"]').text()).toContain('64');
    expect(mocks.createWorkspace).not.toHaveBeenCalled();
    await wrapper.get('#workspace-create-name').setValue('Valid');
    await wrapper.get('#workspace-create-description').setValue('𐐷'.repeat(501));
    await wrapper.get('form').trigger('submit');
    expect(wrapper.find('[role="alert"]').text()).toContain('500');
    expect(mocks.createWorkspace).not.toHaveBeenCalled();

    const name = '😀'.repeat(64);
    const description = '𐐷'.repeat(500);
    await wrapper.get('#workspace-create-name').setValue(name);
    await wrapper.get('#workspace-create-description').setValue(description);
    await wrapper.get('form').trigger('submit'); await flushPromises();
    expect(mocks.createWorkspace).toHaveBeenCalledWith({ name, description });
  });

  it('matches Rust Unicode whitespace trimming and raw description limits', async () => {
    mocks.listWorkspaces.mockResolvedValue([]);
    mocks.createWorkspace.mockResolvedValue(workspace('workspace-b'));
    const { wrapper } = await mountView();
    await flushPromises();
    await wrapper.get('.directory-panel button').trigger('click');

    const supplementary = '𐐷'.repeat(64);
    await wrapper.get('#workspace-create-name').setValue(`\uFEFF${supplementary}`);
    await wrapper.get('#workspace-create-description').setValue('');
    await wrapper.get('form').trigger('submit');
    expect(wrapper.find('[role="alert"]').text()).toContain('64');
    expect(mocks.createWorkspace).not.toHaveBeenCalled();

    await wrapper.get('#workspace-create-name').setValue('Valid');
    await wrapper.get('#workspace-create-description').setValue(` ${'𐐷'.repeat(500)}`);
    await wrapper.get('form').trigger('submit');
    expect(wrapper.find('[role="alert"]').text()).toContain('500');
    expect(mocks.createWorkspace).not.toHaveBeenCalled();

    await wrapper.get('#workspace-create-name').setValue(`\u0085${supplementary}`);
    await wrapper.get('#workspace-create-description').setValue('𐐷'.repeat(500));
    await wrapper.get('form').trigger('submit');
    await flushPromises();
    expect(mocks.createWorkspace).toHaveBeenCalledWith({
      name: supplementary,
      description: '𐐷'.repeat(500),
    });
  });

  it('does not enter a workspace whose create response was superseded by deletion', async () => {
    const creation = deferred<WorkspaceSummary>();
    mocks.listWorkspaces.mockResolvedValue([]);
    mocks.createWorkspace.mockReturnValueOnce(creation.promise);
    mocks.deleteWorkspace.mockResolvedValue(undefined);
    const { wrapper, registry } = await mountView();
    await flushPromises();
    await wrapper.get('.directory-panel button').trigger('click');
    await wrapper.get('#workspace-create-name').setValue('Deleted soon');
    await wrapper.get('form').trigger('submit');
    await flushPromises();

    mocks.listWorkspaces.mockResolvedValue([workspace('workspace-b', { name: 'Deleted soon' })]);
    await registry.load();
    await registry.removeWorkspace('workspace-b');
    creation.resolve(workspace('workspace-b', { name: 'Deleted soon' }));
    await flushPromises();

    expect(mocks.routerPush).not.toHaveBeenCalled();
    expect(wrapper.find('[role="alert"]').text()).toContain('已被删除');
    expect(registry.knownIds.has('workspace-b')).toBe(false);
  });

  it('lists both workspaces, navigates by identity, and hides mutations from viewers', async () => {
    mocks.listWorkspaces.mockResolvedValue([workspace('workspace-a'), workspace('workspace-b', { name: 'South', device_count: 2 })]);
    const { wrapper } = await mountView(false); await flushPromises();
    expect(wrapper.findAll('.workspace-row')).toHaveLength(2);
    expect(wrapper.findAll('.workspace-row').map(row => row.text())).toEqual(expect.arrayContaining([expect.stringContaining('North'), expect.stringContaining('South')]));
    expect(wrapper.findAll('.workspace-row')[0].findAll('a').map(link => link.attributes('href'))).toContain('workspace-a');
    expect(wrapper.findAll('.workspace-row').some(row => row.find('button').exists())).toBe(false);
    expect(wrapper.find('form').exists()).toBe(false);
  });
});