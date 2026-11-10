import { defineStore } from 'pinia';
import { computed, ref, watch } from 'vue';
import {
  ApiError,
  getAuthenticationGeneration,
  createWorkspace as apiCreateWorkspace,
  deleteWorkspace as apiDeleteWorkspace,
  fetchWorkspace,
  listWorkspaces,
  updateWorkspace as apiUpdateWorkspace,
  type WorkspaceCreateRequest,
  type WorkspaceDetail,
  type WorkspaceMetadataPatch,
  type WorkspaceSummary,
} from '@/api';
import { useAuthStore } from './auth';

export type WorkspaceRegistryState = 'idle' | 'loading' | 'ready' | 'error';

/**
 * A create response is a committed backend creation, but it is applicable to
 * this client lifecycle only while no later deletion tombstone exists.
 */
export interface WorkspaceCreateOutcome {
  workspace: WorkspaceDetail;
  applied: boolean;
}

/** Resolution of the workspace id carried by the current URL. */
export type WorkspaceResolutionState =
  | 'idle'
  | 'resolving'
  | 'selected'
  | 'unknown'
  | 'deleted'
  | 'error';

const TERMINAL_RESOLUTIONS: WorkspaceResolutionState[] = [
  'selected',
  'unknown',
  'deleted',
  'error',
];

const WORKSPACE_LIST_ERROR = '工作区列表加载失败';
const WORKSPACE_DETAIL_MISSING = '工作区不在当前目录中，请刷新后重试';

function sortWorkspaces(list: WorkspaceSummary[]): WorkspaceSummary[] {
  return [...list].sort((left, right) => {
    const byName = left.name.localeCompare(right.name, undefined, { sensitivity: 'base' });
    return byName !== 0
      ? byName
      : left.workspace_id.localeCompare(right.workspace_id);
  });
}

// Metadata revision does not version membership. Only directory reads own the
// counts; metadata reads/writes merge their fields into that independent state.
function mergeMetadata(current: WorkspaceSummary, metadata: WorkspaceDetail): WorkspaceSummary {
  return {
    ...current,
    name: metadata.name,
    description: metadata.description,
    revision: metadata.revision,
    updated_at_ms: metadata.updated_at_ms,
  };
}

/**
 * Workspace directory and the resolution of the workspace id in the URL. This
 * is the only workspace-scope authority and, like the device registry, it never
 * writes a route. The route supplies the selected identity: the store resolves
 * that id and refuses to substitute another workspace.
 *
 * Loads and resolutions capture an immutable workspace id, a session epoch and
 * a generation before every await. Results are applied only when those still
 * match, so a late response cannot repopulate a cleared session, overwrite a
 * newer directory, or select a workspace the route no longer names.
 */
export const useWorkspaceRegistryStore = defineStore('workspace-registry', () => {
  const workspaces = ref<WorkspaceSummary[]>([]);
  const state = ref<WorkspaceRegistryState>('idle');
  const error = ref<string | null>(null);

  const routeWorkspaceId = ref<string | null>(null);
  const routeResolution = ref<WorkspaceResolutionState>('idle');
  const routeError = ref<string | null>(null);

  let sessionEpoch = 0;
  const metadataRefreshGenerations = new Map<string, number>();
  let loadGeneration = 0;
  let loadController: AbortController | null = null;
  let activeLoad: Promise<boolean> | null = null;
  let resolutionGeneration = 0;
  // A delete commits on the server before its response; these tombstones stop
  // a late read or mutation response from resurrecting the removed row.
  const deletedWorkspaceIds = new Set<string>();

  function captureSession(): () => boolean {
    const session = sessionEpoch;
    const authentication = getAuthenticationGeneration();
    return () => session === sessionEpoch && authentication === getAuthenticationGeneration();
  }

  const knownIds = computed(() => new Set(workspaces.value.map(workspace => workspace.workspace_id)));

  const currentWorkspace = computed(() => workspaces.value.find(
    workspace => workspace.workspace_id === routeWorkspaceId.value,
  ) ?? null);

  /**
   * A selected route whose workspace vanished from the refreshed directory is
   * reported as deleted; the route itself is left untouched.
   */
  const routeWorkspaceState = computed<WorkspaceResolutionState>(() => {
    if (
      routeResolution.value === 'selected'
      && routeWorkspaceId.value !== null
      && !knownIds.value.has(routeWorkspaceId.value)
    ) {
      return 'deleted';
    }
    return routeResolution.value;
  });

  function invalidateDirectoryRead(): void {
    loadGeneration++;
    loadController?.abort();
    loadController = null;
    activeLoad = null;
    state.value = 'ready';
    error.value = null;
  }

  async function runLoad(signal?: AbortSignal): Promise<boolean> {
    loadController?.abort();
    const controller = new AbortController();
    loadController = controller;
    const abortFromCaller = () => controller.abort(signal?.reason);
    if (signal?.aborted) abortFromCaller();
    else signal?.addEventListener('abort', abortFromCaller, { once: true });

    const generation = ++loadGeneration;
    const isSessionCurrent = captureSession();
    const previousState = state.value;
    state.value = 'loading';
    error.value = null;
    const isCurrent = () => isSessionCurrent()
      && generation === loadGeneration
      && !controller.signal.aborted;

    try {
      const list = await listWorkspaces(controller.signal);
      if (!isCurrent()) return false;
      const previous = new Map(workspaces.value.map(workspace => [workspace.workspace_id, workspace]));
      workspaces.value = sortWorkspaces(list
        .filter(workspace => !deletedWorkspaceIds.has(workspace.workspace_id))
        .map(workspace => {
          const cached = previous.get(workspace.workspace_id);
          return cached !== undefined && cached.revision > workspace.revision
            ? mergeMetadata(workspace, cached)
            : workspace;
        }));
      state.value = 'ready';
      error.value = null;
      return true;
    } catch (caught: unknown) {
      if (!isCurrent()) return false;
      void caught;
      state.value = 'error';
      error.value = WORKSPACE_LIST_ERROR;
      return false;
    } finally {
      signal?.removeEventListener('abort', abortFromCaller);
      if (
        controller.signal.aborted && isSessionCurrent()
        && generation === loadGeneration
      ) {
        state.value = previousState === 'loading' ? 'idle' : previousState;
      }
      if (loadController === controller) loadController = null;
    }
  }

  /** Refreshes the workspace directory, aborting a previous load. */
  function load(signal?: AbortSignal): Promise<boolean> {
    const promise = runLoad(signal);
    activeLoad = promise;
    const settle = () => {
      if (activeLoad === promise) activeLoad = null;
    };
    void promise.then(settle, settle);
    return promise;
  }

  /** Joins a startup or route-guard load instead of aborting it. */
  function ensureLoaded(): Promise<boolean> {
    if (state.value === 'ready') return Promise.resolve(true);
    if (state.value === 'error') return Promise.resolve(false);
    if (activeLoad !== null) return activeLoad;
    return load();
  }

  // A false request result may mean supersession, not failure. Follow existing
  // replacement work or a newer ready cache; never retry a failed HTTP request.
  async function settleDirectory(
    pending: Promise<boolean>,
    isCurrent: () => boolean,
  ): Promise<boolean> {
    let observed = pending;
    let restartedCancelledRead = false;
    while (isCurrent()) {
      await observed;
      if (!isCurrent()) return false;
      if (state.value === 'ready') return true;
      if (activeLoad !== null && activeLoad !== observed) {
        observed = activeLoad;
        continue;
      }
      // A view-owned cancellation may have left no usable cache. The route
      // takes ownership of one replacement read, without the old view's signal.
      if (state.value === 'idle' && !restartedCancelledRead) {
        restartedCancelledRead = true;
        observed = load();
        continue;
      }
      return false;
    }
    return false;
  }

  /**
   * Resolves the workspace id carried by a workspace route. A single workspace
   * is never chosen as a fallback: an absent or invalid id stays unresolved
   * until the route names a known workspace. Never writes a route.
   */
  async function resolveWorkspaceRoute(
    workspaceId: string,
    options: { force?: boolean } = {},
  ): Promise<WorkspaceResolutionState> {
    if (typeof workspaceId !== 'string' || workspaceId.length === 0) {
      routeWorkspaceId.value = null;
      routeResolution.value = 'unknown';
      routeError.value = null;
      return 'unknown';
    }
    if (
      !(options.force ?? false)
      && routeWorkspaceId.value === workspaceId
      && TERMINAL_RESOLUTIONS.includes(routeResolution.value)
    ) {
      return routeWorkspaceState.value;
    }

    const generation = ++resolutionGeneration;
    const isSessionCurrent = captureSession();
    const wasKnown = knownIds.value.has(workspaceId) || deletedWorkspaceIds.has(workspaceId);
    routeWorkspaceId.value = workspaceId;
    routeResolution.value = 'resolving';
    routeError.value = null;
    const isCurrent = () => generation === resolutionGeneration
      && routeWorkspaceId.value === workspaceId
      && isSessionCurrent();

    const loaded = await settleDirectory(options.force ? load() : ensureLoaded(), isCurrent);
    if (!isCurrent()) return routeResolution.value;
    if (!loaded) {
      routeError.value = error.value ?? WORKSPACE_LIST_ERROR;
      routeResolution.value = 'error';
      return 'error';
    }
    if (knownIds.value.has(workspaceId)) {
      routeResolution.value = 'selected';
      return 'selected';
    }

    // A workspace created in another session may postdate the list this store
    // already trusts. Re-read once before treating the id as unknown.
    const reloaded = await settleDirectory(load(), isCurrent);
    if (!isCurrent()) return routeResolution.value;
    if (!reloaded) {
      routeError.value = error.value ?? WORKSPACE_LIST_ERROR;
      routeResolution.value = 'error';
      return 'error';
    }
    if (knownIds.value.has(workspaceId)) {
      routeResolution.value = 'selected';
      return 'selected';
    }

    let detail: WorkspaceDetail;
    try {
      detail = await fetchWorkspace(workspaceId);
    } catch (caught: unknown) {
      if (!isCurrent()) return routeResolution.value;
      if (
        caught instanceof ApiError
        && (caught.status === 404 || (caught.status === 400 && caught.detail.code === 'invalid_path'))
      ) {
        routeResolution.value = wasKnown ? 'deleted' : 'unknown';
        return routeResolution.value;
      }
      routeError.value = caught instanceof Error ? caught.message : '工作区状态读取失败';
      routeResolution.value = 'error';
      return 'error';
    }
    if (!isCurrent()) return routeResolution.value;

    // The detail read is authoritative for this id. The workspace exists even
    // though the earlier list page did not contain it.
    invalidateDirectoryRead();
    deletedWorkspaceIds.delete(detail.workspace_id);
    workspaces.value = sortWorkspaces([
      ...workspaces.value.filter(workspace => workspace.workspace_id !== detail.workspace_id),
      detail,
    ]);
    state.value = 'ready';
    error.value = null;
    routeResolution.value = 'selected';
    return 'selected';
  }

  async function createWorkspace(payload: WorkspaceCreateRequest): Promise<WorkspaceCreateOutcome> {
    const isSessionCurrent = captureSession();
    const directoryGenerationAtStart = loadGeneration;
    const detail = await apiCreateWorkspace(payload);
    if (
      !isSessionCurrent()
      || deletedWorkspaceIds.has(detail.workspace_id)
    ) {
      // The backend creation committed, but a later deletion owns this id now.
      // Never clear its tombstone or resurrect the row from this older result.
      return { workspace: detail, applied: false };
    }

    // A directory or metadata response settled while this create was in
    // flight. Keep that newer authoritative entry instead of regressing it.
    const existing = workspaces.value.find(
      workspace => workspace.workspace_id === detail.workspace_id,
    );
    if (existing !== undefined) {
      return { workspace: existing, applied: true };
    }

    // Preserve a directory read that started after this create; it is newer
    // client intent and may already contain authoritative membership counts.
    if (loadGeneration === directoryGenerationAtStart) invalidateDirectoryRead();
    workspaces.value = sortWorkspaces([...workspaces.value, detail]);
    state.value = 'ready';
    error.value = null;
    return { workspace: detail, applied: true };
  }

  /**
   * Metadata reads are sequenced per id, not by directory/count freshness.
   * Null means the response was not accepted; consumers must not report it as
   * a successful reload. A view supplies its own lifetime cancellation signal.
   */
  async function refreshWorkspace(
    workspaceId: string,
    signal?: AbortSignal,
  ): Promise<WorkspaceDetail | null> {
    const isSessionCurrent = captureSession();
    const generation = (metadataRefreshGenerations.get(workspaceId) ?? 0) + 1;
    metadataRefreshGenerations.set(workspaceId, generation);
    const isCurrent = () => isSessionCurrent()
      && metadataRefreshGenerations.get(workspaceId) === generation
      && !signal?.aborted
      && !deletedWorkspaceIds.has(workspaceId);
    let detail: WorkspaceDetail;
    try {
      detail = await fetchWorkspace(workspaceId, signal);
    } catch (caught: unknown) {
      if (!isCurrent()) return null;
      throw caught;
    }
    if (!isCurrent()) return null;
    const index = workspaces.value.findIndex(workspace => workspace.workspace_id === workspaceId);
    if (index < 0 || detail.revision < workspaces.value[index].revision) return null;
    const merged = mergeMetadata(workspaces.value[index], detail);
    const next = [...workspaces.value];
    next[index] = merged;
    workspaces.value = next;
    return merged;
  }

  /**
   * Applies a metadata patch with the cached revision. A revision conflict is
   * surfaced unchanged; this store never retries a CAS mutation implicitly.
   */
  async function updateWorkspaceMetadata(
    workspaceId: string,
    patch: WorkspaceMetadataPatch,
    expectedRevision?: number,
  ): Promise<WorkspaceDetail | null> {
    const cached = workspaces.value.find(workspace => workspace.workspace_id === workspaceId);
    if (cached === undefined || deletedWorkspaceIds.has(workspaceId)) {
      throw new ApiError(404, {
        code: 'not_found',
        message: WORKSPACE_DETAIL_MISSING,
        fields: {},
        request_id: '',
      });
    }
    const isSessionCurrent = captureSession();
    const detail = await apiUpdateWorkspace(workspaceId, {
      ...patch,
      expected_revision: expectedRevision ?? cached.revision,
    });
    if (!isSessionCurrent() || deletedWorkspaceIds.has(workspaceId)) return null;
    const index = workspaces.value.findIndex(workspace => workspace.workspace_id === workspaceId);
    if (index < 0 || detail.revision < workspaces.value[index].revision) return null;
    const merged = mergeMetadata(workspaces.value[index], detail);
    const next = [...workspaces.value];
    next[index] = merged;
    workspaces.value = next;
    return merged;
  }

  /**
   * Deletes an empty workspace with its cached revision. Deleting the workspace
   * named by the current route resolves that route as deleted and leaves every
   * other identity alone.
   */
  async function removeWorkspace(workspaceId: string, expectedRevision?: number): Promise<void> {
    const cached = workspaces.value.find(workspace => workspace.workspace_id === workspaceId);
    if (cached === undefined) {
      throw new ApiError(404, {
        code: 'not_found',
        message: WORKSPACE_DETAIL_MISSING,
        fields: {},
        request_id: '',
      });
    }
    const isSessionCurrent = captureSession();
    await apiDeleteWorkspace(workspaceId, expectedRevision ?? cached.revision);
    if (!isSessionCurrent()) return;
    deletedWorkspaceIds.add(workspaceId);
    invalidateDirectoryRead();
    workspaces.value = workspaces.value.filter(
      workspace => workspace.workspace_id !== workspaceId,
    );
    if (routeWorkspaceId.value === workspaceId) {
      resolutionGeneration++;
      routeResolution.value = 'deleted';
      routeError.value = null;
    }
  }

  /** Route guards for non-workspace pages release the workspace-scoped URL state. */
  function clearRouteResolution(): void {
    resolutionGeneration++;
    routeWorkspaceId.value = null;
    routeResolution.value = 'idle';
    routeError.value = null;
  }

  function clear(): void {
    sessionEpoch++;
    loadGeneration++;
    resolutionGeneration++;
    loadController?.abort();
    loadController = null;
    activeLoad = null;
    workspaces.value = [];
    state.value = 'idle';
    error.value = null;
    routeWorkspaceId.value = null;
    routeResolution.value = 'idle';
    routeError.value = null;
    deletedWorkspaceIds.clear();
    metadataRefreshGenerations.clear();
  }

  // Session replacement can keep authenticated=true (including the same
  // account). Clear organizational state on identity lifetime, not just logout.
  const auth = useAuthStore();
  watch(() => auth.sessionGeneration, clear, { flush: 'sync' });

  return {
    workspaces,
    state,
    error,
    knownIds,
    currentWorkspace,
    routeWorkspaceId,
    routeResolution,
    routeError,
    routeWorkspaceState,
    load,
    ensureLoaded,
    resolveWorkspaceRoute,
    createWorkspace,
    refreshWorkspace,
    updateWorkspaceMetadata,
    removeWorkspace,
    clearRouteResolution,
    clear,
  };
});
