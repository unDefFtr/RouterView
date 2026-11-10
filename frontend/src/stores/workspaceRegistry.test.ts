import { beforeEach, describe, expect, it, vi } from 'vitest';
import { createPinia, setActivePinia } from 'pinia';
import { ApiError, type WorkspaceSummary } from '@/api';
import { useWorkspaceRegistryStore } from './workspaceRegistry';
import { deferred } from '@/test/deferred';

const apiMocks = vi.hoisted(() => ({
  listWorkspaces: vi.fn(),
  fetchWorkspace: vi.fn(),
  createWorkspace: vi.fn(),
  updateWorkspace: vi.fn(),
  deleteWorkspace: vi.fn(),
}));

vi.mock('@/api', async (importOriginal) => {
  const actual = await importOriginal<Record<string, unknown>>();
  return { ...actual, ...apiMocks };
});

const workspaceA = 'a0000000-0000-4000-8000-000000000001';
const workspaceB = 'b0000000-0000-4000-8000-000000000002';

function summary(
  workspaceId: string,
  name: string,
  overrides: Partial<WorkspaceSummary> = {},
): WorkspaceSummary {
  return {
    workspace_id: workspaceId,
    name,
    description: null,
    revision: 0,
    device_count: 0,
    asset_count: 0,
    created_at_ms: 1_700_000_000_000,
    updated_at_ms: 1_700_000_000_000,
    ...overrides,
  };
}

function apiError(status: number, code: string): ApiError {
  return new ApiError(status, {
    code,
    message: code,
    fields: {},
    request_id: '',
  });
}

describe('workspace registry', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    for (const mock of Object.values(apiMocks)) mock.mockReset();
  });

  it('loads the directory and resolves the route-selected workspace', async () => {
    apiMocks.listWorkspaces.mockResolvedValue([
      summary(workspaceB, 'Branch'),
      summary(workspaceA, 'Alpha'),
    ]);
    const registry = useWorkspaceRegistryStore();

    expect(await registry.load()).toBe(true);
    expect(registry.state).toBe('ready');
    expect(registry.workspaces.map(workspace => workspace.workspace_id))
      .toEqual([workspaceA, workspaceB]);

    expect(await registry.resolveWorkspaceRoute(workspaceB)).toBe('selected');
    expect(registry.routeWorkspaceId).toBe(workspaceB);
    expect(registry.routeWorkspaceState).toBe('selected');
    expect(registry.currentWorkspace?.name).toBe('Branch');
  });

  it('reports a directory failure and retries only on an explicit load', async () => {
    apiMocks.listWorkspaces.mockRejectedValueOnce(new Error('offline'));
    const registry = useWorkspaceRegistryStore();

    expect(await registry.load()).toBe(false);
    expect(registry.state).toBe('error');
    expect(registry.error).toBe('工作区列表加载失败');

    apiMocks.listWorkspaces.mockResolvedValue([summary(workspaceA, 'Alpha')]);
    expect(await registry.ensureLoaded()).toBe(false);
    expect(apiMocks.listWorkspaces).toHaveBeenCalledTimes(1);

    expect(await registry.load()).toBe(true);
    expect(registry.state).toBe('ready');
  });

  it('never falls back to the first workspace for an unknown route id', async () => {
    apiMocks.listWorkspaces.mockResolvedValue([summary(workspaceA, 'Alpha')]);
    apiMocks.fetchWorkspace.mockRejectedValue(apiError(404, 'not_found'));
    const registry = useWorkspaceRegistryStore();

    expect(await registry.resolveWorkspaceRoute(workspaceB)).toBe('unknown');
    expect(registry.routeWorkspaceId).toBe(workspaceB);
    expect(registry.currentWorkspace).toBeNull();
    expect(registry.routeWorkspaceState).toBe('unknown');
    expect(registry.state).toBe('ready');
    expect(registry.workspaces).toHaveLength(1);
  });

  it('treats a malformed workspace path as unknown rather than selecting another', async () => {
    apiMocks.listWorkspaces.mockResolvedValue([summary(workspaceA, 'Alpha')]);
    apiMocks.fetchWorkspace.mockRejectedValue(apiError(400, 'invalid_path'));
    const registry = useWorkspaceRegistryStore();

    expect(await registry.resolveWorkspaceRoute('not-a-uuid')).toBe('unknown');
    expect(registry.currentWorkspace).toBeNull();
  });

  it('reports a selected workspace that disappears from a refresh as deleted', async () => {
    apiMocks.listWorkspaces.mockResolvedValue([summary(workspaceA, 'Alpha')]);
    const registry = useWorkspaceRegistryStore();
    await registry.load();
    await registry.resolveWorkspaceRoute(workspaceA);

    apiMocks.listWorkspaces.mockResolvedValue([]);
    expect(await registry.load()).toBe(true);

    expect(registry.routeResolution).toBe('selected');
    expect(registry.routeWorkspaceId).toBe(workspaceA);
    expect(registry.routeWorkspaceState).toBe('deleted');
    expect(registry.currentWorkspace).toBeNull();
  });

  it('keeps the latest workspace route when A to B to A resolves out of order', async () => {
    const first = deferred<WorkspaceSummary[]>();
    apiMocks.listWorkspaces.mockReturnValueOnce(first.promise);
    const registry = useWorkspaceRegistryStore();

    const resolveA = registry.resolveWorkspaceRoute(workspaceA);
    const resolveB = registry.resolveWorkspaceRoute(workspaceB);
    const resolveNewA = registry.resolveWorkspaceRoute(workspaceA);
    first.resolve([summary(workspaceA, 'Alpha'), summary(workspaceB, 'Branch')]);
    await Promise.all([resolveA, resolveB, resolveNewA]);

    expect(registry.routeWorkspaceId).toBe(workspaceA);
    expect(registry.routeWorkspaceState).toBe('selected');
    expect(registry.currentWorkspace?.workspace_id).toBe(workspaceA);
  });

  it('drops an out-of-order directory response from an older load', async () => {
    const first = deferred<WorkspaceSummary[]>();
    const second = deferred<WorkspaceSummary[]>();
    apiMocks.listWorkspaces.mockReturnValueOnce(first.promise);
    const registry = useWorkspaceRegistryStore();
    const firstLoad = registry.load();

    apiMocks.listWorkspaces.mockReturnValueOnce(second.promise);
    const secondLoad = registry.load();
    second.resolve([summary(workspaceB, 'Branch')]);
    expect(await secondLoad).toBe(true);
    expect(registry.workspaces.map(workspace => workspace.workspace_id)).toEqual([workspaceB]);

    first.resolve([summary(workspaceA, 'Alpha')]);
    expect(await firstLoad).toBe(false);
    expect(registry.workspaces.map(workspace => workspace.workspace_id)).toEqual([workspaceB]);
  });

  it('creates a workspace into the directory without a refresh round trip', async () => {
    apiMocks.listWorkspaces.mockResolvedValue([]);
    apiMocks.createWorkspace.mockResolvedValue(summary(workspaceB, 'Branch', { revision: 0 }));
    const registry = useWorkspaceRegistryStore();
    await registry.load();

    const created = await registry.createWorkspace({ name: 'Branch', description: null });

    expect(created.applied).toBe(true);
    expect(created.workspace.workspace_id).toBe(workspaceB);
    expect(apiMocks.createWorkspace).toHaveBeenCalledWith({
      name: 'Branch',
      description: null,
    });
    expect(registry.workspaces.map(workspace => workspace.workspace_id)).toEqual([workspaceB]);
    expect(registry.state).toBe('ready');
  });

  it('does not let a delayed create response resurrect a deleted workspace', async () => {
    apiMocks.listWorkspaces.mockResolvedValue([]);
    const creation = deferred<WorkspaceSummary>();
    apiMocks.createWorkspace.mockReturnValueOnce(creation.promise);
    apiMocks.deleteWorkspace.mockResolvedValue(undefined);
    const registry = useWorkspaceRegistryStore();
    await registry.load();

    const creating = registry.createWorkspace({ name: 'Alpha', description: null });
    apiMocks.listWorkspaces.mockResolvedValue([summary(workspaceA, 'Alpha')]);
    await registry.load();
    expect(registry.knownIds.has(workspaceA)).toBe(true);
    await registry.removeWorkspace(workspaceA);

    creation.resolve(summary(workspaceA, 'Alpha'));
    const outcome = await creating;

    expect(outcome).toMatchObject({
      workspace: { workspace_id: workspaceA },
      applied: false,
    });
    expect(registry.knownIds.has(workspaceA)).toBe(false);
    expect(registry.workspaces).toEqual([]);

    apiMocks.listWorkspaces.mockResolvedValue([summary(workspaceA, 'Alpha')]);
    await registry.load();
    expect(registry.knownIds.has(workspaceA)).toBe(false);
  });

  it('keeps newer directory state when a delayed create response arrives', async () => {
    apiMocks.listWorkspaces.mockResolvedValue([]);
    const creation = deferred<WorkspaceSummary>();
    apiMocks.createWorkspace.mockReturnValueOnce(creation.promise);
    const registry = useWorkspaceRegistryStore();
    await registry.load();

    const creating = registry.createWorkspace({ name: 'Stale name', description: null });
    apiMocks.listWorkspaces.mockResolvedValue([
      summary(workspaceA, 'Directory name', { revision: 7, device_count: 3 }),
    ]);
    await registry.load();

    creation.resolve(summary(workspaceA, 'Stale name', { revision: 0 }));
    const outcome = await creating;

    expect(outcome.applied).toBe(true);
    expect(outcome.workspace).toMatchObject({
      workspace_id: workspaceA,
      name: 'Directory name',
      revision: 7,
      device_count: 3,
    });
    expect(registry.workspaces[0]).toMatchObject({
      name: 'Directory name',
      revision: 7,
      device_count: 3,
    });
  });

  it('sends the cached revision and applies the updated metadata', async () => {
    apiMocks.listWorkspaces.mockResolvedValue([
      summary(workspaceA, 'Alpha', { revision: 2, description: 'old' }),
    ]);
    apiMocks.updateWorkspace.mockResolvedValue(
      summary(workspaceA, 'Renamed', { revision: 3, description: null }),
    );
    const registry = useWorkspaceRegistryStore();
    await registry.load();

    await registry.updateWorkspaceMetadata(workspaceA, {
      name: 'Renamed',
      description: null,
    });

    expect(apiMocks.updateWorkspace).toHaveBeenCalledWith(workspaceA, {
      name: 'Renamed',
      description: null,
      expected_revision: 2,
    });
    expect(registry.workspaces[0]).toMatchObject({
      name: 'Renamed',
      revision: 3,
      description: null,
    });
  });

  it('surfaces a revision conflict and refreshes the revision without retrying', async () => {
    apiMocks.listWorkspaces.mockResolvedValue([
      summary(workspaceA, 'Alpha', { revision: 2 }),
    ]);
    apiMocks.updateWorkspace.mockRejectedValue(apiError(409, 'revision_conflict'));
    apiMocks.fetchWorkspace.mockResolvedValue(
      summary(workspaceA, 'Alpha', { revision: 5 }),
    );
    const registry = useWorkspaceRegistryStore();
    await registry.load();

    await expect(registry.updateWorkspaceMetadata(workspaceA, { name: 'Renamed' }))
      .rejects.toMatchObject({ status: 409, detail: { code: 'revision_conflict' } });
    expect(registry.workspaces[0].revision).toBe(2);
    expect(apiMocks.updateWorkspace).toHaveBeenCalledTimes(1);

    const latest = await registry.refreshWorkspace(workspaceA);
    expect(latest).toMatchObject({ revision: 5 });
    expect(registry.workspaces[0].revision).toBe(5);
  });

  it('deletes the selected workspace without selecting another one', async () => {
    apiMocks.listWorkspaces.mockResolvedValue([
      summary(workspaceA, 'Alpha'),
      summary(workspaceB, 'Branch'),
    ]);
    apiMocks.deleteWorkspace.mockResolvedValue(undefined);
    const registry = useWorkspaceRegistryStore();
    await registry.load();
    await registry.resolveWorkspaceRoute(workspaceA);

    await registry.removeWorkspace(workspaceA);

    expect(apiMocks.deleteWorkspace).toHaveBeenCalledWith(workspaceA, 0);
    expect(registry.workspaces.map(workspace => workspace.workspace_id)).toEqual([workspaceB]);
    expect(registry.routeWorkspaceId).toBe(workspaceA);
    expect(registry.routeWorkspaceState).toBe('deleted');
    expect(registry.currentWorkspace).toBeNull();
  });

  it('does not resurrect a deleted workspace from a late mutation response', async () => {
    apiMocks.listWorkspaces.mockResolvedValue([summary(workspaceA, 'Alpha', { revision: 1 })]);
    const update = deferred<WorkspaceSummary>();
    apiMocks.updateWorkspace.mockReturnValueOnce(update.promise);
    apiMocks.deleteWorkspace.mockResolvedValue(undefined);
    const registry = useWorkspaceRegistryStore();
    await registry.load();
    await registry.resolveWorkspaceRoute(workspaceA);

    const updating = registry.updateWorkspaceMetadata(workspaceA, { name: 'Renamed' });
    await registry.removeWorkspace(workspaceA);
    update.resolve(summary(workspaceA, 'Renamed', { revision: 2 }));
    await updating;

    expect(registry.workspaces).toHaveLength(0);
    expect(registry.routeWorkspaceState).toBe('deleted');
  });

  it('drops a directory load that was in flight when a delete applied', async () => {
    apiMocks.listWorkspaces.mockResolvedValue([summary(workspaceA, 'Alpha')]);
    const registry = useWorkspaceRegistryStore();
    await registry.load();

    const pending = deferred<WorkspaceSummary[]>();
    apiMocks.listWorkspaces.mockReturnValueOnce(pending.promise);
    const loading = registry.load();
    apiMocks.deleteWorkspace.mockResolvedValue(undefined);
    await registry.removeWorkspace(workspaceA);

    pending.resolve([summary(workspaceA, 'Alpha')]);
    expect(await loading).toBe(false);
    expect(registry.workspaces).toHaveLength(0);
  });

  it('drops a late response after the session is cleared', async () => {
    const pending = deferred<WorkspaceSummary[]>();
    apiMocks.listWorkspaces.mockReturnValueOnce(pending.promise);
    const registry = useWorkspaceRegistryStore();
    const loading = registry.load();

    registry.clear();
    pending.resolve([summary(workspaceA, 'Alpha')]);

    expect(await loading).toBe(false);
    expect(registry.state).toBe('idle');
    expect(registry.workspaces).toHaveLength(0);
    expect(registry.routeWorkspaceId).toBeNull();
  });

  it('clears route resolution when leaving workspace scope without dropping the directory', async () => {
    apiMocks.listWorkspaces.mockResolvedValue([summary(workspaceA, 'Alpha')]);
    const registry = useWorkspaceRegistryStore();
    await registry.load();
    await registry.resolveWorkspaceRoute(workspaceA);

    registry.clearRouteResolution();

    expect(registry.routeWorkspaceId).toBeNull();
    expect(registry.routeResolution).toBe('idle');
    expect(registry.workspaces).toHaveLength(1);
  });

  it.each([{ newerFirst: false }, { newerFirst: true }])(
    'accepts only the latest same-workspace metadata refresh (newer first: $newerFirst)',
    async ({ newerFirst }) => {
      apiMocks.listWorkspaces.mockResolvedValue([summary(workspaceA, 'Alpha', { revision: 3 })]);
      const registry = useWorkspaceRegistryStore();
      await registry.load();
      const older = deferred<WorkspaceSummary>();
      const newer = deferred<WorkspaceSummary>();
      apiMocks.fetchWorkspace.mockReturnValueOnce(older.promise).mockReturnValueOnce(newer.promise);
      const first = registry.refreshWorkspace(workspaceA);
      const second = registry.refreshWorkspace(workspaceA);
      if (newerFirst) {
        newer.resolve(summary(workspaceA, 'Latest', { revision: 5 }));
        await second;
        older.resolve(summary(workspaceA, 'Old', { revision: 4 }));
      } else {
        older.resolve(summary(workspaceA, 'Old', { revision: 4 }));
        await first;
        newer.resolve(summary(workspaceA, 'Latest', { revision: 5 }));
      }
      expect(await first).toBeNull();
      expect(await second).toMatchObject({ name: 'Latest', revision: 5 });
      expect(registry.workspaces[0]).toMatchObject({ name: 'Latest', revision: 5 });
    },
  );

  it('does not let one Workspace metadata refresh suppress another Workspace', async () => {
    apiMocks.listWorkspaces.mockResolvedValue([summary(workspaceA, 'Alpha'), summary(workspaceB, 'Beta')]);
    const registry = useWorkspaceRegistryStore();
    await registry.load();
    const first = deferred<WorkspaceSummary>();
    const second = deferred<WorkspaceSummary>();
    apiMocks.fetchWorkspace.mockReturnValueOnce(first.promise).mockReturnValueOnce(second.promise);
    const refreshA = registry.refreshWorkspace(workspaceA);
    const refreshB = registry.refreshWorkspace(workspaceB);
    first.resolve(summary(workspaceA, 'New Alpha', { revision: 1 }));
    await refreshA;
    second.resolve(summary(workspaceB, 'New Beta', { revision: 1 }));
    await refreshB;
    expect(registry.workspaces.map(item => item.name)).toEqual(['New Alpha', 'New Beta']);
  });

  it('does not accept a refresh after its view is cancelled or Workspace deleted', async () => {
    apiMocks.listWorkspaces.mockResolvedValue([summary(workspaceA, 'Alpha')]);
    const registry = useWorkspaceRegistryStore();
    await registry.load();
    const pending = deferred<WorkspaceSummary>();
    apiMocks.fetchWorkspace.mockReturnValue(pending.promise);
    const controller = new AbortController();
    const refreshing = registry.refreshWorkspace(workspaceA, controller.signal);
    controller.abort();
    apiMocks.deleteWorkspace.mockResolvedValue(undefined);
    await registry.removeWorkspace(workspaceA);
    pending.resolve(summary(workspaceA, 'Late'));
    expect(await refreshing).toBeNull();
    expect(registry.knownIds.has(workspaceA)).toBe(false);
  });

  it.each([{ before: 0, after: 1 }, { before: 2, after: 1 }])(
    'preserves membership counts refreshed behind an equal-revision metadata response: $before -> $after',
    async ({ before, after }) => {
      apiMocks.listWorkspaces.mockResolvedValue([summary(workspaceA, 'Alpha', { revision: 4, device_count: before })]);
      const registry = useWorkspaceRegistryStore();
      await registry.load();
      const response = deferred<WorkspaceSummary>();
      apiMocks.updateWorkspace.mockReturnValueOnce(response.promise);
      const updating = registry.updateWorkspaceMetadata(workspaceA, { name: 'Renamed' });
      apiMocks.listWorkspaces.mockResolvedValue([summary(workspaceA, 'Renamed', { revision: 5, device_count: after })]);
      await registry.load();
      response.resolve(summary(workspaceA, 'Renamed', { revision: 5, device_count: before }));
      await updating;
      expect(registry.workspaces[0]).toMatchObject({ name: 'Renamed', revision: 5, device_count: after });
    },
  );

  it('keeps metadata when an older directory response supplies fresh membership counts', async () => {
    apiMocks.listWorkspaces.mockResolvedValue([summary(workspaceA, 'Alpha', { revision: 4 })]);
    const registry = useWorkspaceRegistryStore();
    await registry.load();
    const pending = deferred<WorkspaceSummary[]>();
    apiMocks.listWorkspaces.mockReturnValueOnce(pending.promise);
    const loading = registry.load();
    apiMocks.updateWorkspace.mockResolvedValue(summary(workspaceA, 'Renamed', { revision: 5 }));
    await registry.updateWorkspaceMetadata(workspaceA, { name: 'Renamed' });
    pending.resolve([summary(workspaceA, 'Alpha', { revision: 4, device_count: 1 })]);
    await loading;
    expect(registry.workspaces[0]).toMatchObject({ name: 'Renamed', revision: 5, device_count: 1 });
  });

  it('keeps newer directory counts when a metadata refresh returns', async () => {
    apiMocks.listWorkspaces.mockResolvedValue([summary(workspaceA, 'Alpha', { revision: 4 })]);
    const registry = useWorkspaceRegistryStore();
    await registry.load();
    const response = deferred<WorkspaceSummary>();
    apiMocks.fetchWorkspace.mockReturnValueOnce(response.promise);
    const refreshing = registry.refreshWorkspace(workspaceA);
    apiMocks.listWorkspaces.mockResolvedValue([summary(workspaceA, 'Alpha', { revision: 4, device_count: 1 })]);
    await registry.load();
    response.resolve(summary(workspaceA, 'Renamed', { revision: 5 }));
    expect(await refreshing).toMatchObject({ name: 'Renamed', device_count: 1 });
    expect(registry.workspaces[0]).toMatchObject({ name: 'Renamed', device_count: 1 });
  });

  it('resolves A from a ready directory after deleting B supersedes the joined load', async () => {
    apiMocks.listWorkspaces.mockResolvedValue([summary(workspaceA, 'Alpha'), summary(workspaceB, 'Beta')]);
    const registry = useWorkspaceRegistryStore();
    await registry.load();
    const removal = deferred<void>();
    apiMocks.deleteWorkspace.mockReturnValueOnce(removal.promise);
    const removing = registry.removeWorkspace(workspaceB);
    const pending = deferred<WorkspaceSummary[]>();
    apiMocks.listWorkspaces.mockReturnValueOnce(pending.promise);
    const loading = registry.load();
    const resolving = registry.resolveWorkspaceRoute(workspaceA);
    removal.resolve();
    await removing;
    pending.resolve([summary(workspaceA, 'Alpha'), summary(workspaceB, 'Beta')]);
    await loading;
    expect(await resolving).toBe('selected');
    expect(registry.currentWorkspace?.workspace_id).toBe(workspaceA);
    expect(registry.routeError).toBeNull();
  });

  it('joins a replacement directory request and surfaces its genuine failure', async () => {
    const original = deferred<WorkspaceSummary[]>();
    const replacement = deferred<WorkspaceSummary[]>();
    apiMocks.listWorkspaces.mockReturnValueOnce(original.promise).mockReturnValueOnce(replacement.promise);
    const registry = useWorkspaceRegistryStore();
    const resolving = registry.resolveWorkspaceRoute(workspaceA);
    const loading = registry.load();
    original.resolve([summary(workspaceA, 'Alpha')]);
    await Promise.resolve();
    replacement.reject(new Error('offline'));
    await loading;
    expect(await resolving).toBe('error');
    expect(registry.currentWorkspace).toBeNull();
    expect(apiMocks.listWorkspaces).toHaveBeenCalledTimes(2);
  });

  it('does not restore a route after logout cancels its directory request', async () => {
    const pending = deferred<WorkspaceSummary[]>();
    apiMocks.listWorkspaces.mockReturnValueOnce(pending.promise);
    const registry = useWorkspaceRegistryStore();
    const resolving = registry.resolveWorkspaceRoute(workspaceA);
    registry.clear();
    pending.resolve([summary(workspaceA, 'Alpha')]);
    await resolving;
    expect(registry.routeWorkspaceId).toBeNull();
    expect(registry.routeWorkspaceState).toBe('idle');
    expect(registry.workspaces).toEqual([]);
  });

  it('keeps deletion terminal while resolving that same Workspace', async () => {
    apiMocks.listWorkspaces.mockResolvedValue([summary(workspaceA, 'Alpha'), summary(workspaceB, 'Beta')]);
    const registry = useWorkspaceRegistryStore();
    await registry.load();
    const pending = deferred<WorkspaceSummary[]>();
    apiMocks.listWorkspaces.mockReturnValueOnce(pending.promise);
    const loading = registry.load();
    const resolving = registry.resolveWorkspaceRoute(workspaceA);
    apiMocks.deleteWorkspace.mockResolvedValue(undefined);
    await registry.removeWorkspace(workspaceA);
    pending.resolve([summary(workspaceA, 'Alpha')]);
    await Promise.all([loading, resolving]);
    expect(registry.routeWorkspaceState).toBe('deleted');
    expect(registry.currentWorkspace).toBeNull();
  });

  it('joins a successful replacement directory instead of failing the route', async () => {
    const original = deferred<WorkspaceSummary[]>();
    const replacement = deferred<WorkspaceSummary[]>();
    apiMocks.listWorkspaces.mockReturnValueOnce(original.promise).mockReturnValueOnce(replacement.promise);
    const registry = useWorkspaceRegistryStore();
    const resolving = registry.resolveWorkspaceRoute(workspaceA);
    const loading = registry.load();
    original.reject(new DOMException('Superseded', 'AbortError'));
    replacement.resolve([summary(workspaceA, 'Alpha')]);
    await loading;
    expect(await resolving).toBe('selected');
    expect(registry.currentWorkspace?.workspace_id).toBe(workspaceA);
    expect(apiMocks.listWorkspaces).toHaveBeenCalledTimes(2);
  });

  it('replaces a cancelled view-owned read once without inheriting its signal', async () => {
    const original = deferred<WorkspaceSummary[]>();
    const replacement = deferred<WorkspaceSummary[]>();
    apiMocks.listWorkspaces.mockReturnValueOnce(original.promise).mockReturnValueOnce(replacement.promise);
    const registry = useWorkspaceRegistryStore();
    const controller = new AbortController();
    const loading = registry.load(controller.signal);
    const resolving = registry.resolveWorkspaceRoute(workspaceA);
    controller.abort();
    original.reject(new DOMException('View unmounted', 'AbortError'));
    replacement.resolve([summary(workspaceA, 'Alpha')]);
    await loading;
    expect(await resolving).toBe('selected');
    expect(registry.currentWorkspace?.workspace_id).toBe(workspaceA);
    expect(apiMocks.listWorkspaces).toHaveBeenCalledTimes(2);
  });

  it('cannot merge prior-session metadata reads or writes into a replacement directory', async () => {
    apiMocks.listWorkspaces.mockResolvedValue([summary(workspaceA, 'Old account')]);
    const registry = useWorkspaceRegistryStore();
    await registry.load();
    const update = deferred<WorkspaceSummary>();
    const refresh = deferred<WorkspaceSummary>();
    apiMocks.updateWorkspace.mockReturnValueOnce(update.promise);
    apiMocks.fetchWorkspace.mockReturnValueOnce(refresh.promise);
    const writing = registry.updateWorkspaceMetadata(workspaceA, { name: 'Old write' });
    const reading = registry.refreshWorkspace(workspaceA);
    registry.clear();
    apiMocks.listWorkspaces.mockResolvedValue([summary(workspaceA, 'New account', { revision: 5, device_count: 1 })]);
    await registry.load();
    update.resolve(summary(workspaceA, 'Old write', { revision: 6 }));
    refresh.resolve(summary(workspaceA, 'Old read', { revision: 7 }));
    expect(await writing).toBeNull();
    expect(await reading).toBeNull();
    expect(registry.workspaces[0]).toMatchObject({ name: 'New account', revision: 5, device_count: 1 });
  });
});
