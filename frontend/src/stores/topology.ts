import { defineStore } from 'pinia';
import { ref, watch } from 'vue';
import {
  ApiError,
  fetchWorkspaceTopology,
  saveWorkspaceLayout,
  type AssetReference,
  type LayoutPosition,
  type LayoutViewport,
  type PageInfo,
  type TopologyTotals,
  type WorkspaceAsset,
  type WorkspaceLink,
} from '@/api';
import { useAuthStore } from './auth';
import {
  initialZoom,
  normalizeViewport,
  pageAssetPositions,
  roundCoordinate,
  TOPOLOGY_LINK_LIMIT,
  TOPOLOGY_LAYOUT_LIMIT,
  TOPOLOGY_PAGE_LIMIT,
  TOPOLOGY_SAVE_DELAY_MS,
} from '@/utils/topologyLayout';

export type TopologyLoadState = 'idle' | 'loading' | 'ready' | 'error';

interface LayoutSaveError {
  kind: 'retry' | 'conflict' | 'reload' | 'missing' | 'forbidden';
  message: string;
}

export interface TopologyWorkspaceState {
  workspaceId: string;
  assets: WorkspaceAsset[];
  links: WorkspaceLink[];
  assetRefs: AssetReference[];
  totals: TopologyTotals;
  page: PageInfo | null;
  graphComplete: boolean;
  linksComplete: boolean;
  loadState: TopologyLoadState;
  error: string | null;
  failedLoad: LoadOptions | null;
  selectedAssetId: string | null;
  selectedLinkId: string | null;
  writable: boolean;
  layoutRevision: number;
  positions: Record<string, LayoutPosition>;
  viewport: LayoutViewport;
  saving: boolean;
  dirty: boolean;
  localRevision: number;
  saveError: LayoutSaveError | null;
}

interface LoadOptions {
  cursor?: string | null;
  resetViewport?: boolean;
}

const LOAD_ERROR = '拓扑加载失败';
const LAYOUT_ERROR = '布局保存失败';

function createRecord(workspaceId: string): TopologyWorkspaceState {
  return {
    workspaceId,
    assets: [],
    links: [],
    assetRefs: [],
    totals: { asset_count: 0, link_count: 0 },
    page: null,
    graphComplete: false,
    linksComplete: false,
    loadState: 'idle',
    error: null,
    failedLoad: null,
    selectedAssetId: null,
    selectedLinkId: null,
    writable: false,
    layoutRevision: 0,
    positions: {},
    viewport: { x: 0, y: 0, zoom: 1 },
    saving: false,
    dirty: false,
    localRevision: 0,
    saveError: null,
  };
}

const ERROR_MESSAGES: Record<string, string> = {
  not_found: '工作区不存在或已被删除。',
  forbidden: '该操作需要管理员权限。',
  revision_conflict: '布局版本冲突，已暂停保存。重新加载将用服务器布局替换本地调整。',
  layout_capacity_exceeded: `资产数量超过布局编辑上限（${TOPOLOGY_LAYOUT_LIMIT}）。`,
};

function describeError(caught: unknown, fallback: string): string {
  if (!(caught instanceof ApiError)) {
    return caught instanceof Error ? caught.message : fallback;
  }
  return ERROR_MESSAGES[caught.detail.code] ?? caught.detail.message ?? fallback;
}

function layoutSaveError(caught: unknown): LayoutSaveError {
  const message = describeError(caught, LAYOUT_ERROR);
  if (caught instanceof ApiError) {
    const { status, detail } = caught;
    if (status === 404 || status === 410) return { kind: 'missing', message };
    if (status === 403) return { kind: 'forbidden', message };
    if (status === 409 && detail.code === 'revision_conflict') return { kind: 'conflict', message };
    if (status >= 400 && status < 500 && status !== 408 && status !== 429) {
      return { kind: 'reload', message };
    }
  }
  return { kind: 'retry', message: '布局保存结果尚未确认。已保留本地调整，自动保存已暂停。' };
}

function positionsFrom(rows: readonly LayoutPosition[]): Record<string, LayoutPosition> {
  const positions: Record<string, LayoutPosition> = {};
  for (const row of rows) positions[row.asset_id] = row;
  return positions;
}

export const useTopologyStore = defineStore('topology', () => {
  const byWorkspace = ref<Record<string, TopologyWorkspaceState>>({});
  const auth = useAuthStore();

  // Saves require a ready snapshot. A load either refuses dirty state or
  // explicitly replaces it, so only one request can own a workspace at a time.
  const requests = new Map<string, AbortController>();
  const saveTimers = new Map<string, ReturnType<typeof setTimeout>>();

  function beginRequest(workspaceId: string): AbortSignal {
    requests.get(workspaceId)?.abort();
    const controller = new AbortController();
    requests.set(workspaceId, controller);
    return controller.signal;
  }

  function recordFor(workspaceId: string): TopologyWorkspaceState | undefined {
    return byWorkspace.value[workspaceId];
  }

  function ensureRecord(workspaceId: string): TopologyWorkspaceState {
    const existing = byWorkspace.value[workspaceId];
    if (existing !== undefined) return existing;
    byWorkspace.value[workspaceId] = createRecord(workspaceId);
    // Return the reactive proxy, not the raw target, so initial load writes
    // are observable by the canvas and view.
    return byWorkspace.value[workspaceId];
  }

  function clearTimer(workspaceId: string): void {
    const timer = saveTimers.get(workspaceId);
    if (timer !== undefined) clearTimeout(timer);
    saveTimers.delete(workspaceId);
  }

  function isLayoutEditable(workspaceId: string): boolean {
    const record = recordFor(workspaceId);
    return record !== undefined
      && auth.authenticated && auth.can('configure')
      && record.writable
      && record.saveError?.kind !== 'conflict'
      && record.loadState === 'ready'
      && record.totals.asset_count <= TOPOLOGY_LAYOUT_LIMIT;
  }

  function canSaveLayout(workspaceId: string): boolean {
    const record = recordFor(workspaceId);
    return record !== undefined && record.dirty && !record.saving && isLayoutEditable(workspaceId);
  }

  function markDirty(record: TopologyWorkspaceState): void {
    record.localRevision++;
    record.dirty = true;
  }

  /** Replaces a page, never appending, while retaining scroll/viewport state. */
  async function load(workspaceId: string, options: LoadOptions = {}): Promise<void> {
    if (workspaceId === '') return;
    const record = ensureRecord(workspaceId);
    if (
      options.resetViewport !== true
      && (record.dirty || record.saving)
    ) {
      return;
    }
    clearTimer(workspaceId);
    const signal = beginRequest(workspaceId);
    const cursor = options.cursor ?? null;
    record.saving = false;
    record.loadState = 'loading';
    record.error = null;
    record.failedLoad = null;
    try {
      const snapshot = await fetchWorkspaceTopology(workspaceId, {
        limit: TOPOLOGY_PAGE_LIMIT,
        link_limit: TOPOLOGY_LINK_LIMIT,
        cursor,
      }, signal);
      if (signal.aborted) return;
      const firstLoad = record.page === null;
      record.assets = snapshot.assets;
      record.links = snapshot.links;
      record.assetRefs = snapshot.asset_refs;
      record.totals = snapshot.totals;
      record.page = snapshot.page;
      record.graphComplete = snapshot.graph_complete;
      record.linksComplete = snapshot.links_complete;
      record.layoutRevision = snapshot.layout.revision;
      const stored = positionsFrom(snapshot.layout.positions);
      for (const [assetId, point] of pageAssetPositions(snapshot.assets, stored)) {
        stored[assetId] ??= { asset_id: assetId, x: point.x, y: point.y };
      }
      record.positions = stored;
      // A topology read cannot restore a permission denied by the server.
      if (record.saveError?.kind !== 'forbidden') {
        record.writable = snapshot.page.cursor === null;
        record.saveError = null;
      }
      if (firstLoad || options.resetViewport === true) {
        const saved = snapshot.layout;
        const identity = saved.stored_count === 0
          && saved.viewport.x === 0
          && saved.viewport.y === 0
          && saved.viewport.zoom === 1;
        record.viewport = normalizeViewport({
          ...saved.viewport,
          zoom: identity ? initialZoom(snapshot.totals.asset_count) : saved.viewport.zoom,
        });
      }
      record.dirty = false;
      record.loadState = 'ready';
      if (
        record.selectedAssetId !== null
        && !record.assets.some(asset => asset.asset_id === record.selectedAssetId)
      ) {
        record.selectedAssetId = null;
      }
      if (
        record.selectedLinkId !== null
        && !record.links.some(link => link.link_id === record.selectedLinkId)
      ) {
        record.selectedLinkId = null;
      }
    } catch (caught: unknown) {
      if (signal.aborted) return;
      record.failedLoad = options;
      record.error = caught instanceof DOMException && caught.name === 'TimeoutError'
        ? '读取拓扑超时，请重试。'
        : describeError(caught, LOAD_ERROR);
      record.loadState = 'error';
    } finally {
      if (!signal.aborted) requests.delete(workspaceId);
    }
  }

  function refresh(workspaceId: string): Promise<void> {
    const record = recordFor(workspaceId);
    if (record === undefined) return load(workspaceId);
    if (record.loadState === 'loading') return Promise.resolve();
    return load(workspaceId, { cursor: record.page?.cursor ?? null });
  }

  function nextPage(workspaceId: string): Promise<void> {
    const record = recordFor(workspaceId);
    const cursor = record?.page?.next_cursor;
    if (record === undefined || record.loadState === 'loading' || cursor == null) {
      return Promise.resolve();
    }
    return load(workspaceId, { cursor });
  }

  function selectAsset(workspaceId: string, assetId: string | null): void {
    const record = recordFor(workspaceId);
    if (record === undefined) return;
    const next = assetId !== null
      && record.assets.some(asset => asset.asset_id === assetId)
      ? assetId
      : null;
    record.selectedAssetId = next;
    record.selectedLinkId = null;
  }

  function selectLink(workspaceId: string, linkId: string | null): void {
    const record = recordFor(workspaceId);
    if (record === undefined) return;
    const next = linkId !== null
      && record.links.some(link => link.link_id === linkId)
      ? linkId
      : null;
    record.selectedLinkId = next;
    record.selectedAssetId = null;
  }

  function clearSelection(workspaceId: string): void {
    const record = recordFor(workspaceId);
    if (record === undefined) return;
    record.selectedAssetId = null;
    record.selectedLinkId = null;
  }

  function setViewport(
    workspaceId: string,
    viewport: LayoutViewport,
    persist: boolean,
  ): void {
    const record = recordFor(workspaceId);
    // Loading owns the viewport until the adopted snapshot has been applied.
    // A persistent edit also requires an editable layout, so a read-only
    // Workspace can never acquire a viewport it cannot save.
    if (
      !record
      || record.loadState === 'loading'
      || (persist && !isLayoutEditable(workspaceId))
    ) {
      return;
    }
    record.viewport = normalizeViewport(viewport);
    if (persist) {
      markDirty(record);
      scheduleSave(workspaceId);
    }
  }

  function setAssetPosition(workspaceId: string, assetId: string, x: number, y: number): void {
    const record = recordFor(workspaceId);
    if (record === undefined || !isLayoutEditable(workspaceId)) return;
    if (!record.assets.some(asset => asset.asset_id === assetId)) return;
    record.positions[assetId] = {
      asset_id: assetId,
      x: roundCoordinate(x),
      y: roundCoordinate(y),
    };
    markDirty(record);
    scheduleSave(workspaceId);
  }

  /**
   * Full replacement: stored off-page positions and the materialized page
   * positions both survive, so saving a viewport cannot unplace a node.
   */
  function layoutPayload(record: TopologyWorkspaceState): LayoutPosition[] {
    return Object.values(record.positions)
      .sort((left, right) => left.asset_id.localeCompare(right.asset_id));
  }

  async function saveLayout(workspaceId: string): Promise<void> {
    const record = recordFor(workspaceId);
    if (record === undefined || !canSaveLayout(workspaceId)) return;
    clearTimer(workspaceId);
    const signal = beginRequest(workspaceId);
    const localRevision = record.localRevision;
    record.saving = true;
    record.saveError = null;
    try {
      const saved = await saveWorkspaceLayout(workspaceId, {
        expected_revision: record.layoutRevision,
        viewport: normalizeViewport(record.viewport),
        positions: layoutPayload(record),
      }, signal);
      if (signal.aborted) return;
      record.layoutRevision = saved.revision;
      if (record.localRevision === localRevision) {
        record.positions = positionsFrom(saved.positions);
        record.viewport = normalizeViewport(saved.viewport);
        record.dirty = false;
      } else {
        record.dirty = true;
      }
    } catch (caught: unknown) {
      if (signal.aborted) return;
      // A newer edit may have armed a debounce timer during this request.
      clearTimer(workspaceId);
      record.saveError = layoutSaveError(caught);
      if (record.saveError.kind !== 'retry' && record.saveError.kind !== 'conflict') {
        record.writable = false;
        record.dirty = false;
      }
    } finally {
      if (!signal.aborted) {
        requests.delete(workspaceId);
        record.saving = false;
        if (
          record.dirty
          && record.localRevision !== localRevision
          && record.saveError === null
        ) {
          scheduleSave(workspaceId, 0);
        }
      }
    }
  }

  function scheduleSave(workspaceId: string, delay = TOPOLOGY_SAVE_DELAY_MS): void {
    const record = recordFor(workspaceId);
    if (
      record === undefined
      || !record.dirty
      || record.saveError !== null
      || !isLayoutEditable(workspaceId)
    ) {
      return;
    }
    clearTimer(workspaceId);
    const timer = setTimeout(() => {
      saveTimers.delete(workspaceId);
      void saveLayout(workspaceId);
    }, delay);
    saveTimers.set(workspaceId, timer);
  }

  /** Explicitly adopts the server snapshot and its layout revision. */
  function reloadLayout(workspaceId: string): Promise<void> {
    return load(workspaceId, { resetViewport: true });
  }

  function releaseWorkspace(workspaceId: string): void {
    clearTimer(workspaceId);
    requests.get(workspaceId)?.abort();
    requests.delete(workspaceId);
    const record = recordFor(workspaceId);
    if (!record) return;
    record.saving = false;
    if (record.loadState === 'loading') record.loadState = 'idle';
  }

  function clear(): void {
    for (const controller of requests.values()) controller.abort();
    for (const timer of saveTimers.values()) clearTimeout(timer);
    requests.clear();
    saveTimers.clear();
    byWorkspace.value = {};
  }

  watch(() => auth.sessionGeneration, clear, { flush: 'sync' });

  return {
    byWorkspace,
    recordFor,
    load,
    refresh,
    nextPage,
    selectAsset,
    selectLink,
    clearSelection,
    setViewport,
    setAssetPosition,
    scheduleSave,
    saveLayout,
    reloadLayout,
    releaseWorkspace,
    isLayoutEditable,
    canSaveLayout,
    clear,
  };
});
