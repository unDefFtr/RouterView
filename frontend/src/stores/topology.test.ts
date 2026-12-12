import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createPinia, setActivePinia } from 'pinia';
import { flushPromises } from '@vue/test-utils';
import { ApiError, type WorkspaceLayout } from '@/api';
import { deferred } from '@/test/deferred';
import {
  asset,
  layout,
  link,
  page,
  reference,
  snapshot,
} from '@/test/topologyFixtures';
import { useAuthStore } from './auth';
import { useDeviceRegistryStore } from './deviceRegistry';
import { useTopologyStore } from './topology';

const mocks = vi.hoisted(() => ({
  fetchWorkspaceTopology: vi.fn(),
  saveWorkspaceLayout: vi.fn(),
}));
vi.mock('@/api', async (original) => ({
  ...await original<Record<string, unknown>>(),
  ...mocks,
}));

function conflict(): ApiError {
  return new ApiError(409, {
    code: 'revision_conflict',
    message: 'stale revision',
    fields: {},
    request_id: '',
  });
}

function authenticate(): void {
  const auth = useAuthStore();
  auth.state = 'authenticated';
  auth.user = {
    username: 'admin',
    display_name: 'Admin',
    role: 'admin',
    session_kind: 'standard',
    auth_method: 'password',
    provider_name: null,
    capabilities: ['read', 'configure', 'manage_devices'],
  };
}

let store: ReturnType<typeof useTopologyStore>;
let auth: ReturnType<typeof useAuthStore>;

beforeEach(() => {
  const pinia = createPinia();
  setActivePinia(pinia);
  authenticate();
  auth = useAuthStore();
  store = useTopologyStore();
  for (const mock of Object.values(mocks)) mock.mockReset();
  mocks.saveWorkspaceLayout.mockResolvedValue(layout([]));
});

afterEach(() => {
  store.clear();
  vi.useRealTimers();
});

describe('topology store loading', () => {
  it('loads the snapshot, full layout and page metadata into one workspace record', async () => {
    const fullLayout = layout(
      [
        { asset_id: 'a', x: 1, y: 2 },
        { asset_id: 'z', x: 3, y: 4 },
      ],
      {
        revision: 7,
        viewport: { x: 10, y: 20, zoom: 1.5 },
        stored_count: 2,
        asset_count: 3,
        complete: false,
      },
    );
    mocks.fetchWorkspaceTopology.mockResolvedValue(snapshot(
      [asset('a'), asset('b')],
      [link('l1', 'a', 'b')],
      {
        workspace_id: 'ws-a',
        page: page({ next_cursor: 'wa1:next', has_more: true }),
        totals: { asset_count: 3, link_count: 2 },
        asset_refs: [reference('z')],
        links_complete: false,
        layout: fullLayout,
      },
    ));
    await store.load('ws-a');

    const record = store.recordFor('ws-a')!;
    expect(record.assets.map(item => item.asset_id)).toEqual(['a', 'b']);
    expect(record.links.map(item => item.link_id)).toEqual(['l1']);
    expect(record.assetRefs.map(item => item.asset_id)).toEqual(['z']);
    expect(record.totals).toEqual({ asset_count: 3, link_count: 2 });
    expect(record.page?.next_cursor).toBe('wa1:next');
    expect(record.graphComplete).toBe(false);
    expect(record.linksComplete).toBe(false);
    expect(record.layoutRevision).toBe(7);
    expect(record.positions.z).toEqual({ asset_id: 'z', x: 3, y: 4 });
    expect(record.viewport).toEqual({ x: 10, y: 20, zoom: 1.5 });
    expect(record.loadState).toBe('ready');
    expect(mocks.fetchWorkspaceTopology).toHaveBeenCalledWith(
      'ws-a',
      { limit: 500, link_limit: 2000, cursor: null },
      expect.anything(),
    );
  });

  it('replaces pages instead of accumulating and preserves opaque cursors', async () => {
    const first = snapshot([asset('a')], [], {
      page: page({ next_cursor: 'wa1:opaque', has_more: true }),
    });
    const second = snapshot([asset('b')], [], {
      page: page({ cursor: 'wa1:opaque' }),
    });
    mocks.fetchWorkspaceTopology
      .mockResolvedValueOnce(first)
      .mockResolvedValueOnce(second)
      .mockResolvedValueOnce(first);

    await store.load('ws-a');
    await store.nextPage('ws-a');

    const record = store.recordFor('ws-a')!;
    expect(mocks.fetchWorkspaceTopology.mock.calls[1][1]).toMatchObject({
      cursor: 'wa1:opaque',
    });
    expect(record.assets.map(item => item.asset_id)).toEqual(['b']);


  });

  it('does not apply a released workspace read to the newly active workspace', async () => {
    const topology = deferred<ReturnType<typeof snapshot>>();
    mocks.fetchWorkspaceTopology
      .mockReturnValueOnce(topology.promise)
      .mockResolvedValueOnce(snapshot([asset('b', { workspace_id: 'ws-b' })], [], {
        workspace_id: 'ws-b',
      }));

    const pending = store.load('ws-a');
    store.releaseWorkspace('ws-a');
    await store.load('ws-b');
    topology.resolve(snapshot([asset('a')]));
    await pending;
    await flushPromises();

    expect(store.recordFor('ws-a')!.assets).toEqual([]);
    expect(store.recordFor('ws-b')!.assets.map(item => item.asset_id)).toEqual(['b']);
  });

  it('releases a stranded loading record into a reloadable state', async () => {
    const pending = deferred<ReturnType<typeof snapshot>>();
    mocks.fetchWorkspaceTopology.mockReturnValueOnce(pending.promise);

    const loading = store.load('ws-a');
    expect(store.recordFor('ws-a')!.loadState).toBe('loading');
    store.releaseWorkspace('ws-a');
    expect(store.recordFor('ws-a')!.loadState).toBe('idle');

    pending.resolve(snapshot([asset('stale')]));
    await loading;
    await flushPromises();
    expect(store.recordFor('ws-a')!.assets).toEqual([]);
    expect(store.recordFor('ws-a')!.loadState).toBe('idle');
  });
});

describe('topology store layout writes', () => {
  async function loadLayout(
    stored: Array<{ asset_id: string; x: number; y: number }>,
    overrides: Partial<WorkspaceLayout> = {},
  ): Promise<void> {
    const fullLayout = layout(stored, {
      revision: 3,
      asset_count: 3,
      stored_count: stored.length,
      ...overrides,
    });
    mocks.fetchWorkspaceTopology.mockResolvedValue(snapshot(
      [asset('a'), asset('b')],
      [],
      { totals: { asset_count: 3, link_count: 0 }, layout: fullLayout },
    ));
    await store.load('ws-a');
  }

  it('materializes unplaced positions once so editing one node cannot move another', async () => {
    await loadLayout([]);
    const record = store.recordFor('ws-a')!;
    expect(record.positions.a).toEqual({ asset_id: 'a', x: 80, y: 80 });
    expect(record.positions.b).toEqual({ asset_id: 'b', x: 288, y: 80 });

    store.setAssetPosition('ws-a', 'a', 500, 500);

    expect(record.positions.a).toEqual({ asset_id: 'a', x: 500, y: 500 });
    expect(record.positions.b).toEqual({ asset_id: 'b', x: 288, y: 80 });
  });

  it('refuses a refresh while local edits are dirty', async () => {
    await loadLayout([{ asset_id: 'a', x: 1, y: 1 }]);
    store.setAssetPosition('ws-a', 'a', 50, 60);
    mocks.fetchWorkspaceTopology.mockClear();

    await store.refresh('ws-a');

    const record = store.recordFor('ws-a')!;
    expect(mocks.fetchWorkspaceTopology).not.toHaveBeenCalled();
    expect(record.positions.a).toEqual({ asset_id: 'a', x: 50, y: 60 });
    expect(record.dirty).toBe(true);
  });

  it('rejects layout and viewport edits while a refresh snapshot is loading', async () => {
    await loadLayout([{ asset_id: 'a', x: 1, y: 1 }]);
    const pending = deferred<ReturnType<typeof snapshot>>();
    mocks.fetchWorkspaceTopology.mockReturnValueOnce(pending.promise);

    const refreshing = store.refresh('ws-a');
    const record = store.recordFor('ws-a')!;
    expect(record.loadState).toBe('loading');
    const viewportBefore = { ...record.viewport };
    const revisionBefore = record.localRevision;

    store.setAssetPosition('ws-a', 'a', 500, 500);
    store.setViewport('ws-a', { x: 4, y: 5, zoom: 2 }, true);
    store.setViewport('ws-a', { x: 6, y: 7, zoom: 1.5 }, false);
    expect(record.positions.a).toEqual({ asset_id: 'a', x: 1, y: 1 });
    expect(record.viewport).toEqual(viewportBefore);
    expect(record.dirty).toBe(false);
    expect(record.saving).toBe(false);
    expect(record.localRevision).toBe(revisionBefore);
    expect(record.saveError).toBeNull();
    expect(mocks.saveWorkspaceLayout).not.toHaveBeenCalled();

    pending.resolve(snapshot(
      [asset('a'), asset('b')],
      [],
      {
        totals: { asset_count: 2, link_count: 0 },
        layout: layout(
          [{ asset_id: 'a', x: 9, y: 9 }, { asset_id: 'b', x: 8, y: 8 }],
          { revision: 4, asset_count: 2, stored_count: 2 },
        ),
      },
    ));
    await refreshing;
    await flushPromises();
    expect(record.loadState).toBe('ready');
    expect(record.positions.a).toEqual({ asset_id: 'a', x: 9, y: 9 });
    expect(record.dirty).toBe(false);

    store.setViewport('ws-a', { x: 6, y: 7, zoom: 1.5 }, false);
    expect(record.viewport).toEqual({ x: 6, y: 7, zoom: 1.5 });
    expect(record.dirty).toBe(false);

    store.setViewport('ws-a', { x: 4, y: 5, zoom: 2 }, true);
    expect(record.viewport).toEqual({ x: 4, y: 5, zoom: 2 });
    expect(record.dirty).toBe(true);

    store.setAssetPosition('ws-a', 'a', 7, 8);
    expect(record.dirty).toBe(true);
  });

  it('does not start a snapshot load that would discard dirty positions', async () => {
    await loadLayout([{ asset_id: 'a', x: 1, y: 1 }]);
    store.setAssetPosition('ws-a', 'a', 50, 60);
    mocks.fetchWorkspaceTopology.mockClear();

    await store.load('ws-a');

    const record = store.recordFor('ws-a')!;
    expect(mocks.fetchWorkspaceTopology).not.toHaveBeenCalled();
    expect(record.positions.a).toEqual({ asset_id: 'a', x: 50, y: 60 });
    expect(record.dirty).toBe(true);
  });

  it('sends a full replacement that preserves off-page stored positions', async () => {
    await loadLayout([{ asset_id: 'z', x: 7, y: 8 }]);
    store.setAssetPosition('ws-a', 'a', 123, 45);
    expect(store.recordFor('ws-a')!.dirty).toBe(true);

    const saved = layout(
      [
        { asset_id: 'a', x: 123, y: 45 },
        { asset_id: 'b', x: 288, y: 80 },
        { asset_id: 'z', x: 7, y: 8 },
      ],
      { revision: 4, viewport: { x: 5, y: 6, zoom: 1.2 }, asset_count: 3, stored_count: 3 },
    );
    mocks.saveWorkspaceLayout.mockResolvedValue(saved);

    await store.saveLayout('ws-a');

    const payload = mocks.saveWorkspaceLayout.mock.calls[0][1];
    expect(payload.expected_revision).toBe(3);
    expect(payload.positions).toEqual(saved.positions);
    const record = store.recordFor('ws-a')!;
    expect(record.dirty).toBe(false);
    expect(record.layoutRevision).toBe(4);
    expect(record.positions.z).toEqual({ asset_id: 'z', x: 7, y: 8 });
    expect(record.viewport).toEqual(saved.viewport);
    expect(record.saving).toBe(false);
  });

  it('surfaces a revision conflict without overwriting and adopts on explicit reload', async () => {
    await loadLayout([{ asset_id: 'a', x: 1, y: 1 }]);
    store.setAssetPosition('ws-a', 'a', 50, 60);
    mocks.saveWorkspaceLayout.mockRejectedValueOnce(conflict());

    await store.saveLayout('ws-a');
    const record = store.recordFor('ws-a')!;
    expect(record.saveError?.kind).toBe('conflict');
    expect(store.canSaveLayout('ws-a')).toBe(false);
    await store.saveLayout('ws-a');
    expect(record.dirty).toBe(true);
    expect(record.layoutRevision).toBe(3);
    expect(record.positions.a).toEqual({ asset_id: 'a', x: 50, y: 60 });
    expect(mocks.saveWorkspaceLayout).toHaveBeenCalledTimes(1);

    mocks.fetchWorkspaceTopology.mockResolvedValueOnce(snapshot(
      [asset('a'), asset('b')],
      [],
      {
        totals: { asset_count: 2, link_count: 0 },
        layout: layout(
          [
            { asset_id: 'a', x: 9, y: 9 },
            { asset_id: 'b', x: 8, y: 8 },
          ],
          { revision: 5, viewport: { x: 1, y: 2, zoom: 2 }, asset_count: 2, stored_count: 2 },
        ),
      },
    ));
    await store.reloadLayout('ws-a');
    expect(record.saveError).toBeNull();
    expect(record.dirty).toBe(false);
    expect(record.layoutRevision).toBe(5);
    expect(record.positions.a).toEqual({ asset_id: 'a', x: 9, y: 9 });
    expect(record.viewport).toEqual({ x: 1, y: 2, zoom: 2 });
  });

  it('keeps optimistic positions after a failed save and retries with the same revision', async () => {
    await loadLayout([{ asset_id: 'a', x: 1, y: 1 }]);
    store.setAssetPosition('ws-a', 'a', 50, 60);
    mocks.saveWorkspaceLayout.mockRejectedValueOnce(new Error('offline'));

    await store.saveLayout('ws-a');
    const record = store.recordFor('ws-a')!;
    expect(record.saveError).toEqual({ kind: 'retry', message: expect.stringContaining('保存结果尚未确认') });
    expect(store.canSaveLayout('ws-a')).toBe(true);
    expect(record.dirty).toBe(true);
    expect(record.positions.a).toEqual({ asset_id: 'a', x: 50, y: 60 });

    mocks.saveWorkspaceLayout.mockResolvedValueOnce(layout(
      [{ asset_id: 'a', x: 50, y: 60 }],
      { revision: 4, asset_count: 1, stored_count: 1 },
    ));
    await store.saveLayout('ws-a');
    expect(mocks.saveWorkspaceLayout.mock.calls[1][1].expected_revision).toBe(3);
    expect(record.dirty).toBe(false);
    expect(record.layoutRevision).toBe(4);
  });

  it('refuses layout writes above the 500-asset capacity', async () => {
    const fullLayout = layout([], {
      revision: 1,
      asset_count: 501,
      stored_count: 0,
      complete: false,
    });
    mocks.fetchWorkspaceTopology.mockResolvedValue(snapshot([asset('a')], [], {
      totals: { asset_count: 501, link_count: 0 },
      layout: fullLayout,
    }));
    await store.load('ws-a');

    expect(store.isLayoutEditable('ws-a')).toBe(false);
    store.setAssetPosition('ws-a', 'a', 20, 20);
    await store.saveLayout('ws-a');
    expect(store.recordFor('ws-a')!.dirty).toBe(false);
    expect(mocks.saveWorkspaceLayout).not.toHaveBeenCalled();
  });

  it('disables writes and clears dirty after a backend capacity conflict', async () => {
    await loadLayout([]);
    store.setAssetPosition('ws-a', 'a', 20, 20);
    mocks.saveWorkspaceLayout.mockRejectedValueOnce(new ApiError(409, {
      code: 'layout_capacity_exceeded',
      message: 'capacity',
      fields: {},
      request_id: '',
    }));

    await store.saveLayout('ws-a');

    const record = store.recordFor('ws-a')!;
    expect(record.saveError?.kind).toBe('reload');
    expect(record.saveError?.message).toContain('500');
    expect(record.writable).toBe(false);
    expect(record.dirty).toBe(false);
    expect(store.isLayoutEditable('ws-a')).toBe(false);
  });

  it('discards a pending save response after the workspace is released', async () => {
    await loadLayout([{ asset_id: 'a', x: 1, y: 1 }]);
    store.setAssetPosition('ws-a', 'a', 50, 60);
    const saved = deferred<WorkspaceLayout>();
    mocks.saveWorkspaceLayout.mockReturnValueOnce(saved.promise);

    const saving = store.saveLayout('ws-a');
    store.releaseWorkspace('ws-a');
    saved.resolve(layout(
      [{ asset_id: 'a', x: 50, y: 60 }],
      { revision: 9, asset_count: 1, stored_count: 1 },
    ));
    await saving;

    const record = store.recordFor('ws-a')!;
    expect(record.layoutRevision).toBe(3);
    expect(record.saving).toBe(false);
    expect(record.dirty).toBe(true);
  });

  it('keeps a reloaded layout when the previous save settles late', async () => {
    await loadLayout([]);
    store.setAssetPosition('ws-a', 'a', 50, 60);
    const pending = deferred<WorkspaceLayout>();
    mocks.saveWorkspaceLayout.mockReturnValueOnce(pending.promise);
    const saving = store.saveLayout('ws-a');
    mocks.fetchWorkspaceTopology.mockResolvedValueOnce(snapshot([asset('a')], [], {
      layout: layout([{ asset_id: 'a', x: 10, y: 20 }], { revision: 5 }),
    }));
    await store.reloadLayout('ws-a');
    pending.resolve(layout([{ asset_id: 'a', x: 50, y: 60 }], { revision: 4 }));
    await saving;

    const record = store.recordFor('ws-a')!;
    expect(record.layoutRevision).toBe(5);
    expect(record.positions.a).toMatchObject({ x: 10, y: 20 });
    expect(record.dirty).toBe(false);
  });

  it('keeps the newest A response when an older A request settles last', async () => {
    const oldA = deferred<ReturnType<typeof snapshot>>();
    const newA = snapshot([asset('a2')], [], { totals: { asset_count: 1, link_count: 0 } });
    mocks.fetchWorkspaceTopology
      .mockReturnValueOnce(oldA.promise)
      .mockResolvedValueOnce(snapshot([asset('b', { workspace_id: 'ws-b' })], [], {
        workspace_id: 'ws-b',
        totals: { asset_count: 1, link_count: 0 },
      }))
      .mockResolvedValueOnce(newA);

    const pendingOld = store.load('ws-a');
    await store.load('ws-b');
    await store.load('ws-a');
    oldA.resolve(snapshot([asset('a1')], [], { totals: { asset_count: 1, link_count: 0 } }));
    await pendingOld;
    await flushPromises();

    expect(store.recordFor('ws-a')!.assets.map(item => item.asset_id)).toEqual(['a2']);
    expect(store.recordFor('ws-b')!.assets.map(item => item.asset_id)).toEqual(['b']);
  });

  it('does not apply a save that was pending when the workspace was deleted', async () => {
    await loadLayout([]);
    store.setAssetPosition('ws-a', 'a', 50, 60);
    mocks.saveWorkspaceLayout.mockRejectedValueOnce(new ApiError(404, {
      code: 'not_found',
      message: 'missing',
      fields: {},
      request_id: '',
    }));

    await store.saveLayout('ws-a');

    const record = store.recordFor('ws-a')!;
    expect(record.saveError).toEqual({ kind: 'missing', message: '工作区不存在或已被删除。' });
    expect(record.writable).toBe(false);
    expect(record.dirty).toBe(false);
    expect(store.isLayoutEditable('ws-a')).toBe(false);
  });

  it('rechecks configure permission at dispatch and keeps a 403 read-only across snapshot reads', async () => {
    vi.useFakeTimers();
    await loadLayout([]);
    store.setAssetPosition('ws-a', 'a', 12, 21);
    auth.user!.capabilities = ['read'];
    await vi.advanceTimersByTimeAsync(600);
    await store.saveLayout('ws-a');
    expect(mocks.saveWorkspaceLayout).not.toHaveBeenCalled();
    auth.user!.capabilities = ['read', 'configure'];
    mocks.saveWorkspaceLayout.mockRejectedValueOnce(new ApiError(403, {
      code: 'forbidden', message: 'denied', fields: {}, request_id: '',
    }));
    await store.saveLayout('ws-a');
    await store.refresh('ws-a');
    expect(store.recordFor('ws-a')!.saveError?.kind).toBe('forbidden');
    expect(store.isLayoutEditable('ws-a')).toBe(false);
    store.setAssetPosition('ws-a', 'a', 100, 200);
    await store.saveLayout('ws-a');
    expect(mocks.saveWorkspaceLayout).toHaveBeenCalledTimes(1);
    expect(auth.authenticated).toBe(true);
  });

  it('holds queued edits after a failed write and drains newer edits after a successful retry', async () => {
    vi.useFakeTimers();
    await loadLayout([]);
    const first = deferred<WorkspaceLayout>();
    mocks.saveWorkspaceLayout.mockReturnValueOnce(first.promise);
    store.setAssetPosition('ws-a', 'a', 10, 20);
    const saving = store.saveLayout('ws-a');
    store.setAssetPosition('ws-a', 'a', 30, 40);
    first.reject(new Error('offline'));
    await saving;
    await vi.advanceTimersByTimeAsync(600);
    expect(mocks.saveWorkspaceLayout).toHaveBeenCalledTimes(1);
    const second = deferred<WorkspaceLayout>();
    mocks.saveWorkspaceLayout.mockReturnValueOnce(second.promise);
    const retry = store.saveLayout('ws-a');
    expect(store.canSaveLayout('ws-a')).toBe(false);
    store.setAssetPosition('ws-a', 'a', 50, 60);
    second.resolve(layout([], { revision: 4 }));
    await retry;
    await vi.advanceTimersByTimeAsync(600);
    expect(mocks.saveWorkspaceLayout.mock.calls.map(([, body]) => [body.expected_revision, body.positions[0].x]))
      .toEqual([[3, 10], [3, 30], [4, 50]]);
  });

  it('drops a late denial after session replacement', async () => {
    await loadLayout([]);
    const first = deferred<WorkspaceLayout>();
    mocks.saveWorkspaceLayout.mockReturnValueOnce(first.promise);
    store.setAssetPosition('ws-a', 'a', 10, 20);
    const saving = store.saveLayout('ws-a');
    auth.expireFromWebSocket();
    authenticate();
    await loadLayout([], { revision: 9 });
    first.reject(new ApiError(403, { code: 'forbidden', message: 'denied', fields: {}, request_id: '' }));
    await saving;
    expect(store.recordFor('ws-a')!.layoutRevision).toBe(9);
    expect(store.recordFor('ws-a')!.saveError).toBeNull();
    expect(store.isLayoutEditable('ws-a')).toBe(true);
  });

  it('saves a viewport change after the debounce delay', async () => {
    vi.useFakeTimers();
    await loadLayout([{ asset_id: 'a', x: 1, y: 1 }]);
    mocks.saveWorkspaceLayout.mockResolvedValue(layout(
      [{ asset_id: 'a', x: 1, y: 1 }],
      { revision: 4, viewport: { x: 5, y: 6, zoom: 2 }, asset_count: 1, stored_count: 1 },
    ));

    store.setViewport('ws-a', { x: 5, y: 6, zoom: 2 }, true);
    expect(store.recordFor('ws-a')!.dirty).toBe(true);
    expect(mocks.saveWorkspaceLayout).not.toHaveBeenCalled();

    await vi.advanceTimersByTimeAsync(600);
    await Promise.resolve();
    await Promise.resolve();
    expect(mocks.saveWorkspaceLayout).toHaveBeenCalledTimes(1);
    expect(mocks.saveWorkspaceLayout.mock.calls[0][1].viewport).toEqual({
      x: 5,
      y: 6,
      zoom: 2,
    });
  });
});

describe('topology store lifecycle and selection', () => {
  it('clears every workspace record when the authenticated session ends', async () => {
    mocks.fetchWorkspaceTopology.mockResolvedValue(snapshot([asset('a')]));
    await store.load('ws-a');
    expect(store.recordFor('ws-a')).toBeDefined();

    auth.expireFromWebSocket();

    expect(store.byWorkspace).toEqual({});
  });

  it('drops a topology load still in flight when the session ends', async () => {
    const topology = deferred<ReturnType<typeof snapshot>>();
    mocks.fetchWorkspaceTopology.mockReturnValueOnce(topology.promise);

    const pending = store.load('ws-a');
    expect(store.recordFor('ws-a')).toBeDefined();
    auth.expireFromWebSocket();
    expect(store.byWorkspace).toEqual({});

    topology.resolve(snapshot([asset('a')]));
    await pending;
    await flushPromises();
    expect(store.byWorkspace).toEqual({});
  });

  it('keeps selection in the topology store and never selects a device', async () => {
    mocks.fetchWorkspaceTopology.mockResolvedValue(snapshot(
      [asset('a'), asset('b')],
      [link('l1', 'a', 'b')],
    ));
    await store.load('ws-a');
    const deviceRegistry = useDeviceRegistryStore();

    store.selectAsset('ws-a', 'a');
    let record = store.recordFor('ws-a')!;
    expect(record.selectedAssetId).toBe('a');
    expect(record.selectedLinkId).toBeNull();

    store.selectLink('ws-a', 'l1');
    record = store.recordFor('ws-a')!;
    expect(record.selectedLinkId).toBe('l1');
    expect(record.selectedAssetId).toBeNull();

    store.selectAsset('ws-a', 'missing');
    expect(store.recordFor('ws-a')!.selectedAssetId).toBeNull();
    expect(store.recordFor('ws-a')!.selectedLinkId).toBeNull();
    expect(deviceRegistry.selectedDeviceId).toBeNull();

    store.selectAsset('ws-a', 'b');
    store.clearSelection('ws-a');
    expect(record.selectedAssetId).toBeNull();
    expect(record.selectedLinkId).toBeNull();
  });
});
