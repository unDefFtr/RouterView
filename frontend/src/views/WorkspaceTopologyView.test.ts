import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { flushPromises, mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { defineComponent } from 'vue';
import { createMemoryHistory, createRouter } from 'vue-router';
import { ApiError, type TopologySnapshot, type WorkspaceLayout } from '@/api';
import { useAuthStore } from '@/stores/auth';
import { useTopologyStore } from '@/stores/topology';
import {
  asset,
  layout,
  link,
  page,
  snapshot,
} from '@/test/topologyFixtures';
import { deferred } from '@/test/deferred';
import WorkspaceTopologyView from './WorkspaceTopologyView.vue';

const mocks = vi.hoisted(() => ({
  fetchWorkspaceTopology: vi.fn(),
  fetchWorkspaceLayout: vi.fn(),
  saveWorkspaceLayout: vi.fn(),
}));
vi.mock('@/api', async (original) => ({
  ...await original<Record<string, unknown>>(),
  ...mocks,
}));

const CanvasStub = defineComponent({
  name: 'CanvasStub',
  props: ['workspaceId', 'record', 'editing', 'layoutEditable'],
  emits: ['select-asset', 'select-link', 'clear-selection'],
  template: '<div data-canvas-stub />',
});

function completeSnapshot(): TopologySnapshot {
  const positions = [
    { asset_id: 'a', x: 10, y: 10 },
    { asset_id: 'b', x: 220, y: 10 },
  ];
  return snapshot([asset('a'), asset('b')], [link('l1', 'a', 'b')], {
    totals: { asset_count: 2, link_count: 1 },
    graph_complete: true,
    links_complete: true,
    layout: layout(positions, {
      revision: 2,
      asset_count: 2,
      stored_count: 2,
      complete: true,
    }),
  });
}

function fullLayoutOf(snap: TopologySnapshot): WorkspaceLayout {
  return layout(snap.layout.positions, {
    revision: snap.layout.revision,
    asset_count: snap.totals.asset_count,
    stored_count: snap.layout.positions.length,
    viewport: snap.layout.viewport,
  });
}

async function mountView(options: {
  path?: string;
  snap?: TopologySnapshot;
  fullLayout?: WorkspaceLayout;
  viewer?: boolean;
  load?: Promise<TopologySnapshot>;
  failFirst?: boolean;
} = {}) {
  const pinia = createPinia();
  setActivePinia(pinia);
  const auth = useAuthStore();
  auth.state = 'authenticated';
  auth.user = {
    username: options.viewer ? 'viewer' : 'admin',
    display_name: options.viewer ? 'Viewer' : 'Admin',
    role: options.viewer ? 'viewer' : 'admin',
    session_kind: 'standard',
    auth_method: 'password',
    provider_name: null,
    capabilities: options.viewer ? ['read'] : ['read', 'configure', 'manage_devices'],
  };
  const router = createRouter({
    history: createMemoryHistory(),
    routes: [
      { path: '/workspaces', name: 'workspaces', component: { template: '<div />' } },
      { path: '/workspaces/:workspaceId/topology', name: 'workspace-topology', component: { template: '<div />' } },
      { path: '/workspaces/:workspaceId/devices', name: 'workspace-devices', component: { template: '<div />' } },
      { path: '/managed-devices/new', name: 'managed-device-add', component: { template: '<div />' } },
    ],
  });
  await router.push(options.path ?? '/workspaces/ws-a/topology');
  await router.isReady();
  const snap = options.snap ?? completeSnapshot();
  if (options.load !== undefined) mocks.fetchWorkspaceTopology.mockReturnValueOnce(options.load);
  else if (options.failFirst === true) mocks.fetchWorkspaceTopology.mockRejectedValueOnce(new Error('offline'));
  else mocks.fetchWorkspaceTopology.mockResolvedValue(snap);
  mocks.fetchWorkspaceLayout.mockResolvedValue(options.fullLayout ?? fullLayoutOf(snap));
  const wrapper = mount(WorkspaceTopologyView, {
    global: {
      plugins: [pinia, router],
      stubs: { TopologyCanvas: CanvasStub },
    },
  });
  await flushPromises();
  return { wrapper, router, store: useTopologyStore(), auth };
}

function button(wrapper: ReturnType<typeof mount>, text: string) {
  const found = wrapper.findAll('button').find(candidate => candidate.text() === text);
  if (found === undefined) throw new Error(`Button not found: ${text}`);
  return found;
}

beforeEach(() => {
  for (const mock of Object.values(mocks)) mock.mockReset();
  mocks.saveWorkspaceLayout.mockResolvedValue(layout([]));
});

afterEach(() => {
  useTopologyStore().clear();
});

describe('WorkspaceTopologyView states', () => {
  it('shows a loading state and then a complete graph summary', async () => {
    const load = deferred<TopologySnapshot>();
    const { wrapper, store } = await mountView({ load: load.promise });
    expect(wrapper.text()).toContain('正在加载拓扑');
    expect(wrapper.find('[data-canvas-stub]').exists()).toBe(false);

    load.resolve(completeSnapshot());
    await flushPromises();

    expect(wrapper.find('[data-canvas-stub]').exists()).toBe(true);
    expect(wrapper.get('[data-topology-summary]').text()).toContain('完整拓扑');
    expect(wrapper.text()).toContain('已显示 2 / 2 个资产');
    expect(wrapper.get('[data-topology-status]').text()).toContain('拖动画布平移');
    expect(store.recordFor('ws-a')!.graphComplete).toBe(true);
  });

  it('reports a partial page without presenting it as complete', async () => {
    const partial = snapshot([asset('a'), asset('b')], [link('l1', 'a', 'b')], {
      page: page({ next_cursor: 'wa1:next', has_more: true }),
      totals: { asset_count: 5, link_count: 9 },
      graph_complete: false,
      links_complete: false,
    });
    const { wrapper } = await mountView({ snap: partial });

    expect(wrapper.find('[data-topology-partial]').exists()).toBe(true);
    expect(wrapper.get('[data-topology-summary]').text()).toContain('已显示 2 / 5');
    expect(wrapper.get('[data-topology-summary]').text()).toContain('未载入');
    expect(wrapper.get('[data-topology-summary]').text()).toContain('连接未完全载入');
    expect(wrapper.text()).not.toContain('完整拓扑');
  });

  it('shows the empty state for a workspace without assets', async () => {
    const empty = snapshot([], [], {
      totals: { asset_count: 0, link_count: 0 },
      graph_complete: true,
      links_complete: true,
      layout: layout([], { asset_count: 0, stored_count: 0 }),
    });
    const { wrapper } = await mountView({ snap: empty });

    expect(wrapper.find('[data-topology-empty]').exists()).toBe(true);
    expect(wrapper.text()).toContain('该工作区还没有资产');
    expect(wrapper.text()).toContain('查看工作区设备');
    expect(wrapper.find('[data-canvas-stub]').exists()).toBe(false);
  });

  it('renders an initial error and retries', async () => {
    const { wrapper } = await mountView({ failFirst: true });
    expect(wrapper.findAll('[role="alert"]').some(alert => alert.text().includes('offline'))).toBe(true);

    mocks.fetchWorkspaceTopology.mockResolvedValue(completeSnapshot());
    await button(wrapper, '重试').trigger('click');
    await flushPromises();

    expect(wrapper.find('[data-canvas-stub]').exists()).toBe(true);
    expect(wrapper.findAll('[role="alert"]')).toHaveLength(0);
  });

  it('retries the failed page and keeps the previous snapshot locked until recovery', async () => {
    const first = snapshot([asset('a')], [], { page: page({ has_more: true, next_cursor: 'wa1:next' }) });
    const second = snapshot([asset('b')], [], { page: page({ cursor: 'wa1:next' }) });
    const { wrapper, store } = await mountView({ snap: first });
    for (const [action, result] of [['下一页', second], ['刷新', second], ['第一页', first]] as const) {
      mocks.fetchWorkspaceTopology.mockRejectedValueOnce(new DOMException('Interrupted', 'AbortError'));
      await button(wrapper, action).trigger('click');
      await flushPromises();
      expect(wrapper.text()).toContain('无法加载拓扑');
      expect(wrapper.text()).not.toContain('编辑布局');
      mocks.fetchWorkspaceTopology.mockResolvedValueOnce(result);
      await button(wrapper, '重试').trigger('click');
      await flushPromises();
      expect(mocks.fetchWorkspaceTopology.mock.lastCall![1].cursor ?? null).toBe(result.page.cursor);
      expect(store.recordFor('ws-a')!.loadState).toBe('ready');
      expect(store.isLayoutEditable('ws-a')).toBe(result === first);
    }
  });

  it('hides layout editing for viewers and marks the layout read-only', async () => {
    const { wrapper } = await mountView({ viewer: true });
    expect(wrapper.text()).not.toContain('编辑布局');
    expect(wrapper.findComponent(CanvasStub).props('layoutEditable')).toBe(false);
  });

  it('shows the layout capacity notice and disables editing above 500 assets', async () => {
    const capacity = snapshot([asset('a')], [], {
      totals: { asset_count: 501, link_count: 0 },
      graph_complete: false,
      links_complete: true,
      layout: layout([{ asset_id: 'a', x: 1, y: 1 }], {
        revision: 1,
        asset_count: 501,
        stored_count: 1,
        complete: false,
      }),
    });
    const { wrapper } = await mountView({ snap: capacity });

    expect(wrapper.get('[data-layout-notice]').text()).toContain('超过 500');
    expect(wrapper.text()).not.toContain('编辑布局');
  });
});

describe('WorkspaceTopologyView layout and selection', () => {
  it('surfaces a revision conflict and reloads the server layout on demand', async () => {
    const { wrapper, store } = await mountView();
    store.setAssetPosition('ws-a', 'a', 40, 40);
    await flushPromises();
    mocks.saveWorkspaceLayout.mockRejectedValueOnce(new ApiError(409, {
      code: 'revision_conflict',
      message: 'stale',
      fields: {},
      request_id: '',
    }));
    await button(wrapper, '保存布局').trigger('click');
    await flushPromises();

    const notice = wrapper.get('[data-layout-conflict]').text();
    expect(notice).toContain('布局版本冲突');
    expect(notice).toContain('服务器布局替换本地调整');
    expect(notice).not.toMatch(/其他会话|未写入/);
    expect(wrapper.text()).not.toContain('重试保存');
    mocks.fetchWorkspaceTopology.mockRejectedValueOnce(new Error('offline'));
    await button(wrapper, '重新加载布局').trigger('click');
    await flushPromises();
    expect(wrapper.text()).toContain('offline');
    expect(wrapper.get('[data-layout-conflict]').text()).toContain('布局版本冲突');
    expect(store.recordFor('ws-a')).toMatchObject({ dirty: true, layoutRevision: 2, positions: { a: { x: 40 } } });
    expect(store.canSaveLayout('ws-a')).toBe(false);
    expect(wrapper.findAll('button').some(item => item.text() === '重试')).toBe(false);
    mocks.fetchWorkspaceTopology.mockResolvedValueOnce(snapshot(
      [asset('a'), asset('b')],
      [link('l1', 'a', 'b')],
      {
        totals: { asset_count: 2, link_count: 1 },
        graph_complete: true,
        links_complete: true,
        layout: layout(
          [
            { asset_id: 'a', x: 10, y: 10 },
            { asset_id: 'b', x: 220, y: 10 },
          ],
          { revision: 5, asset_count: 2, stored_count: 2, complete: true },
        ),
      },
    ));
    await button(wrapper, '重新加载布局').trigger('click');
    await flushPromises();

    expect(wrapper.find('[data-layout-conflict]').exists()).toBe(false);
    expect(store.recordFor('ws-a')!.layoutRevision).toBe(5);
  });

  it.each([404, 410])('keeps the graph and offers the directory after a %i save failure', async status => {
    const { wrapper, store, router } = await mountView();
    store.setAssetPosition('ws-a', 'a', 40, 40);
    await flushPromises();
    mocks.saveWorkspaceLayout.mockRejectedValueOnce(new ApiError(status, {
      code: 'not_found',
      message: 'missing',
      fields: {},
      request_id: '',
    }));
    await button(wrapper, '保存布局').trigger('click');
    await flushPromises();

    expect(wrapper.text()).toContain('工作区不存在或已被删除');
    expect(wrapper.findComponent(CanvasStub).exists()).toBe(true);
    expect(wrapper.text()).not.toContain('编辑布局');
    const refreshButton = button(wrapper, '刷新');
    expect(refreshButton.attributes('disabled')).toBeUndefined();
    expect(wrapper.text()).not.toContain('重试保存');
    await wrapper.get('[role="alert"] a').trigger('click');
    await flushPromises();
    expect(router.currentRoute.value.name).toBe('workspaces');
    expect(mocks.saveWorkspaceLayout).toHaveBeenCalledTimes(1);
  });

  it('lets a newly read-only user discard an unsent edit without issuing a write', async () => {
    const { wrapper, store, auth } = await mountView();
    store.setAssetPosition('ws-a', 'a', 40, 40);
    auth.user!.capabilities = ['read'];
    await flushPromises();
    expect(wrapper.text()).not.toContain('保存布局');
    await button(wrapper, '重新加载布局').trigger('click');
    await flushPromises();
    expect(mocks.saveWorkspaceLayout).not.toHaveBeenCalled();
    expect(store.recordFor('ws-a')!.positions.a.x).toBe(10);
    expect(wrapper.text()).not.toContain('编辑布局');
    expect(button(wrapper, '刷新').attributes('disabled')).toBeUndefined();
  });

  it('requires explicit retry even when finishing edits after an interrupted save', async () => {
    const { wrapper, store } = await mountView();
    await button(wrapper, '编辑布局').trigger('click');
    store.setAssetPosition('ws-a', 'a', 40, 40);
    mocks.saveWorkspaceLayout.mockRejectedValueOnce(new DOMException('Interrupted', 'AbortError'));
    await store.saveLayout('ws-a');
    store.setAssetPosition('ws-a', 'a', 50, 50);
    await button(wrapper, '完成编辑').trigger('click');
    expect(wrapper.text()).toContain('保存结果尚未确认');
    expect(mocks.saveWorkspaceLayout).toHaveBeenCalledTimes(1);
    await button(wrapper, '重试保存').trigger('click');
    await flushPromises();
    expect(mocks.saveWorkspaceLayout).toHaveBeenCalledTimes(2);
    expect(mocks.saveWorkspaceLayout.mock.lastCall![1].positions[0].x).toBe(50);
  });

  it('retries only a writable workspace and preserves its revision across navigation', async () => {
    const { wrapper, store, router, auth } = await mountView();
    store.setAssetPosition('ws-a', 'a', 40, 40);
    mocks.saveWorkspaceLayout.mockRejectedValueOnce(new Error('offline'));
    await store.saveLayout('ws-a');
    await flushPromises();
    expect(wrapper.text()).toContain('重试保存');
    auth.user!.capabilities = ['read'];
    await flushPromises();
    expect(wrapper.text()).not.toContain('重试保存');
    expect(wrapper.text()).toContain('重新加载布局');
    auth.user!.capabilities = ['read', 'configure'];
    await router.push('/workspaces/ws-b/topology');
    await flushPromises();
    expect(wrapper.text()).not.toContain('重试保存');
    await router.push('/workspaces/ws-a/topology');
    await flushPromises();
    await button(wrapper, '重试保存').trigger('click');
    await flushPromises();
    expect(mocks.saveWorkspaceLayout.mock.calls.map(([id, body]) => [id, body.expected_revision]))
      .toEqual([['ws-a', 2], ['ws-a', 2]]);
    expect(wrapper.text()).not.toContain('重试保存');
  });

  it.each([
    [403, 'forbidden', '重新加载页面以更新权限'],
    [409, 'layout_capacity_exceeded', '重新加载布局'],
    [422, 'invalid_data', '重新加载布局'],
  ] as const)('offers a read instead of replaying a %i rejection', async (status, code, action) => {
    const { wrapper, store } = await mountView();
    store.setAssetPosition('ws-a', 'a', 40, 40);
    mocks.saveWorkspaceLayout.mockRejectedValueOnce(new ApiError(status, {
      code, message: 'rejected', fields: {}, request_id: '',
    }));
    await store.saveLayout('ws-a');
    await flushPromises();
    expect(wrapper.text()).toContain(action);
    expect(wrapper.text()).not.toContain('重试保存');
    expect(wrapper.text()).not.toContain('编辑布局');
    await store.saveLayout('ws-a');
    expect(mocks.saveWorkspaceLayout).toHaveBeenCalledTimes(1);
  });

  it('keeps ?asset= in sync with asset and link selection', async () => {
    const { wrapper, router, store } = await mountView();
    const canvas = wrapper.findComponent(CanvasStub);

    canvas.vm.$emit('select-asset', 'a');
    await flushPromises();
    expect(router.currentRoute.value.query.asset).toBe('a');
    expect(store.recordFor('ws-a')!.selectedAssetId).toBe('a');
    expect(wrapper.get('[data-topology-status]').text()).toContain('Asset a');

    canvas.vm.$emit('select-link', 'l1');
    await flushPromises();
    expect(router.currentRoute.value.query.asset).toBeUndefined();
    expect(store.recordFor('ws-a')!.selectedLinkId).toBe('l1');
    expect(wrapper.get('[data-topology-status]').text()).toContain('连接已选择');
    expect(wrapper.get('[data-topology-status]').text()).toContain('非已验证状态');
  });

  it('restores a deep-linked asset and reports one that is not in the graph', async () => {
    const linked = await mountView({ path: '/workspaces/ws-a/topology?asset=b' });
    expect(linked.store.recordFor('ws-a')!.selectedAssetId).toBe('b');

    const missing = await mountView({ path: '/workspaces/ws-a/topology?asset=missing' });
    expect(missing.wrapper.get('[data-asset-notice]').text()).toContain('不在当前工作区');
    expect(missing.store.recordFor('ws-a')!.selectedAssetId).toBeNull();
  });

  it('reports a deep-linked asset that is not on the partial page', async () => {
    const partial = snapshot([asset('a')], [], {
      page: page({ next_cursor: 'wa1:next', has_more: true }),
      totals: { asset_count: 5, link_count: 4 },
      graph_complete: false,
    });
    const { wrapper, store } = await mountView({
      path: '/workspaces/ws-a/topology?asset=missing',
      snap: partial,
    });
    expect(wrapper.get('[data-asset-notice]').text()).toContain('不在当前页面');
    expect(store.recordFor('ws-a')!.selectedAssetId).toBeNull();
  });

  it('clears selection and query when the page changes, replacing the page', async () => {
    const first = snapshot([asset('a')], [], {
      page: page({ next_cursor: 'wa1:next', has_more: true }),
      totals: { asset_count: 2, link_count: 0 },
      graph_complete: false,
    });
    const second = snapshot([asset('b')], [], {
      page: page({ cursor: 'wa1:next' }),
      totals: { asset_count: 2, link_count: 0 },
      graph_complete: false,
    });
    const { wrapper, router, store } = await mountView({ snap: first });
    wrapper.findComponent(CanvasStub).vm.$emit('select-asset', 'a');
    await flushPromises();
    expect(router.currentRoute.value.query.asset).toBe('a');

    mocks.fetchWorkspaceTopology.mockResolvedValue(second);
    await button(wrapper, '下一页').trigger('click');
    await flushPromises();

    expect(router.currentRoute.value.query.asset).toBeUndefined();
    expect(store.recordFor('ws-a')!.assets.map(item => item.asset_id)).toEqual(['b']);
    expect(store.recordFor('ws-a')!.selectedAssetId).toBeNull();
    expect(store.recordFor('ws-a')!.writable).toBe(false);
    expect(wrapper.text()).not.toContain('编辑布局');
    expect(wrapper.text()).toContain('已显示 1 / 2');
  });

  it('isolates workspace B from a workspace A request still in flight', async () => {
    const pendingA = deferred<TopologySnapshot>();
    const { wrapper, router, store } = await mountView({ load: pendingA.promise });
    const snapB = snapshot([asset('b', { workspace_id: 'ws-b' })], [], {
      workspace_id: 'ws-b',
      totals: { asset_count: 1, link_count: 0 },
      graph_complete: true,
      links_complete: true,
      layout: layout([], { asset_count: 1, stored_count: 0 }),
    });
    mocks.fetchWorkspaceTopology.mockResolvedValue(snapB);
    mocks.fetchWorkspaceLayout.mockResolvedValue(fullLayoutOf(snapB));
    await router.push('/workspaces/ws-b/topology');
    await flushPromises();

    pendingA.resolve(completeSnapshot());
    await flushPromises();

    expect(store.recordFor('ws-a')!.assets).toEqual([]);
    expect(store.recordFor('ws-b')!.assets.map(item => item.asset_id)).toEqual(['b']);
    expect(wrapper.findComponent(CanvasStub).props('record').workspaceId).toBe('ws-b');
  });

  it('reloads A on re-entry after its initial request was released', async () => {
    const pendingA = deferred<TopologySnapshot>();
    const { router, store } = await mountView({ load: pendingA.promise });
    expect(store.recordFor('ws-a')!.loadState).toBe('loading');

    const snapB = snapshot([asset('b', { workspace_id: 'ws-b' })], [], {
      workspace_id: 'ws-b',
      totals: { asset_count: 1, link_count: 0 },
      graph_complete: true,
      links_complete: true,
    });
    const snapA2 = snapshot([asset('a2')], [], {
      totals: { asset_count: 1, link_count: 0 },
      graph_complete: true,
      links_complete: true,
    });
    mocks.fetchWorkspaceTopology
      .mockResolvedValueOnce(snapB)
      .mockResolvedValueOnce(snapA2);

    await router.push('/workspaces/ws-b/topology');
    await flushPromises();
    expect(store.recordFor('ws-b')!.assets.map(item => item.asset_id)).toEqual(['b']);

    await router.push('/workspaces/ws-a/topology');
    await flushPromises();
    expect(store.recordFor('ws-a')!.loadState).toBe('ready');
    expect(store.recordFor('ws-a')!.assets.map(item => item.asset_id)).toEqual(['a2']);

    pendingA.resolve(completeSnapshot());
    await flushPromises();
    expect(store.recordFor('ws-a')!.assets.map(item => item.asset_id)).toEqual(['a2']);
  });

  it('drops topology state when the authenticated session ends', async () => {
    const { wrapper, auth, store } = await mountView();
    expect(store.recordFor('ws-a')).toBeDefined();

    auth.expireFromWebSocket();
    await flushPromises();

    expect(store.byWorkspace).toEqual({});
    expect(wrapper.find('[data-canvas-stub]').exists()).toBe(false);
  });
});
