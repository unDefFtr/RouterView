import { beforeEach, describe, expect, it, vi } from 'vitest';
import { flushPromises, mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { createMemoryHistory, createRouter } from 'vue-router';
import { ApiError, type WorkspaceSummary } from '@/api';
import { useWorkspaceRegistryStore } from '@/stores/workspaceRegistry';
import WorkspaceRouteLayout from './WorkspaceRouteLayout.vue';

const apiMocks = vi.hoisted(() => ({ listWorkspaces: vi.fn(), fetchWorkspace: vi.fn() }));
vi.mock('@/api', async (importOriginal) => ({ ...await importOriginal<Record<string, unknown>>(), ...apiMocks }));
const workspace: WorkspaceSummary = { workspace_id: 'a', name: 'Identifying workspace', description: 'Workspace description', revision: 0, device_count: 3, asset_count: 0, created_at_ms: 0, updated_at_ms: 0 };

async function mountLayout(path = '/workspaces/a/devices') {
  const pinia = createPinia(); setActivePinia(pinia);
  const router = createRouter({
    history: createMemoryHistory(),
    routes: [
      { path: '/workspaces', name: 'workspaces', component: { template: '<p>Directory</p>' } },
      { path: '/workspaces/:workspaceId', component: WorkspaceRouteLayout, children: [
        { path: 'topology', name: 'workspace-topology', component: { template: '<p>topology child</p>' } },
        { path: 'devices', name: 'workspace-devices', component: { template: '<p>device child</p>' } },
        { path: 'settings', name: 'workspace-settings', component: { template: '<p>settings child</p>' } },
      ] },
    ],
  });
  await router.push(path); await router.isReady();
  const wrapper = mount({ template: '<router-view />' }, { global: { plugins: [pinia, router], stubs: { FeatherIcon: true } } });
  await flushPromises();
  return { wrapper, registry: useWorkspaceRegistryStore() };
}

beforeEach(() => {
  for (const mock of Object.values(apiMocks)) mock.mockReset();
  apiMocks.listWorkspaces.mockResolvedValue([workspace]);
});

describe('WorkspaceRouteLayout', () => {
  it('renders the selected workspace identity, navigation and child route', async () => {
    const { wrapper } = await mountLayout();
    expect(wrapper.text()).toContain('Identifying workspace');
    expect(wrapper.text()).toContain('Workspace description');
    expect(wrapper.text()).toContain('3 台受管设备');
    expect(wrapper.get('nav[aria-label="工作区导航"]').text()).toContain('拓扑');
    expect(wrapper.get('nav[aria-label="工作区导航"]').text()).toContain('设备');
    expect(wrapper.get('nav[aria-label="工作区导航"]').text()).toContain('设置');
    expect(wrapper.get('a.active').text()).toContain('设备');
    expect(wrapper.text()).toContain('device child');
  });

  it('marks the topology tab active on the topology route', async () => {
    const { wrapper } = await mountLayout('/workspaces/a/topology');
    expect(wrapper.get('a.active').text()).toContain('拓扑');
    expect(wrapper.text()).toContain('topology child');
  });

  it('renders unknown and deleted workspace states', async () => {
    apiMocks.listWorkspaces.mockResolvedValue([]);
    apiMocks.fetchWorkspace.mockRejectedValue(new ApiError(404, { code: 'not_found', message: 'missing', fields: {}, request_id: '' }));
    const unknown = await mountLayout('/workspaces/missing/devices');
    expect(unknown.wrapper.text()).toContain('工作区不存在');
    apiMocks.listWorkspaces.mockResolvedValue([workspace]);
    const deleted = await mountLayout('/workspaces/a/devices');
    await deleted.registry.resolveWorkspaceRoute('a');
    apiMocks.listWorkspaces.mockResolvedValue([]);
    await deleted.registry.load();
    await flushPromises();
    expect(deleted.wrapper.text()).toContain('工作区已删除');
  });

  it('reports a resolution error and retries successfully', async () => {
    apiMocks.listWorkspaces.mockRejectedValueOnce(new Error('offline')).mockResolvedValue([workspace]);
    const { wrapper } = await mountLayout();
    expect(wrapper.text()).toContain('无法打开工作区');
    expect(wrapper.text()).toContain('工作区列表加载失败');
    await wrapper.get('button').trigger('click');
    await flushPromises();
    expect(wrapper.text()).toContain('Identifying workspace');
    expect(wrapper.text()).toContain('device child');
  });
});
