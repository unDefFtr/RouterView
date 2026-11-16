import type { LayoutPosition, LayoutViewport } from '@/api';

/** Canvas presentation constants shared by the view, canvas and store. */
export const TOPOLOGY_NODE_WIDTH = 168;
export const TOPOLOGY_NODE_HEIGHT = 58;
export const TOPOLOGY_REF_WIDTH = 168;
export const TOPOLOGY_REF_HEIGHT = 44;
export const TOPOLOGY_GRID_GAP_X = 40;
export const TOPOLOGY_GRID_GAP_Y = 36;
export const TOPOLOGY_MIN_ZOOM = 0.1;
export const TOPOLOGY_MAX_ZOOM = 8;
export const TOPOLOGY_COORDINATE_LIMIT = 10_000_000;
export const TOPOLOGY_PAGE_LIMIT = 500;
export const TOPOLOGY_LINK_LIMIT = 2000;
export const TOPOLOGY_LAYOUT_LIMIT = 500;
export const TOPOLOGY_SAVE_DELAY_MS = 600;

export const ASSET_KIND_LABELS = {
  router: '路由器',
  switch: '交换机',
  access_point: '无线接入点',
  server: '服务器',
  host: '主机',
  unknown: '未知设备',
} as const;

const ORIGIN = 80;
const UNPLACED_GAP = 96;

export interface Point {
  x: number;
  y: number;
}

export function clampCoordinate(value: number): number {
  if (!Number.isFinite(value)) return 0;
  return Math.max(-TOPOLOGY_COORDINATE_LIMIT, Math.min(TOPOLOGY_COORDINATE_LIMIT, value));
}

export function clampZoom(value: number): number {
  if (!Number.isFinite(value)) return 1;
  return Math.max(TOPOLOGY_MIN_ZOOM, Math.min(TOPOLOGY_MAX_ZOOM, value));
}

/** A readable first view for unplaced pages without measuring the container. */
export function initialZoom(assetCount: number): number {
  return assetCount > 200 ? 0.15 : assetCount > 50 ? 0.3 : 1;
}

export function normalizeViewport(viewport: LayoutViewport): LayoutViewport {
  return {
    x: clampCoordinate(viewport.x),
    y: clampCoordinate(viewport.y),
    zoom: clampZoom(viewport.zoom),
  };
}

export function roundCoordinate(value: number): number {
  return Math.round(clampCoordinate(value) * 10) / 10;
}

function gridColumns(count: number): number {
  return Math.min(24, Math.max(4, Math.ceil(Math.sqrt(Math.max(1, count)))));
}

function gridPoint(index: number, count: number, originX: number, originY: number): Point {
  const columns = gridColumns(count);
  return {
    x: roundCoordinate(originX + (index % columns) * (TOPOLOGY_NODE_WIDTH + TOPOLOGY_GRID_GAP_X)),
    y: roundCoordinate(originY + Math.floor(index / columns) * (TOPOLOGY_NODE_HEIGHT + TOPOLOGY_GRID_GAP_Y)),
  };
}

/**
 * Positions for a page's assets. Stored positions always win; assets without a
 * stored row are placed deterministically by sorted `asset_id`, below the
 * stored set so an unplaced node cannot cover a persisted one.
 */
export function pageAssetPositions(
  assets: readonly { asset_id: string }[],
  stored: Record<string, LayoutPosition>,
): Map<string, Point> {
  const ids = assets.map(asset => asset.asset_id).sort();
  const result = new Map<string, Point>();
  const unplaced: string[] = [];
  let minX = Number.POSITIVE_INFINITY;
  let maxY = Number.NEGATIVE_INFINITY;
  for (const id of ids) {
    const position = stored[id];
    if (position === undefined) {
      unplaced.push(id);
      continue;
    }
    result.set(id, { x: position.x, y: position.y });
    minX = Math.min(minX, position.x);
    maxY = Math.max(maxY, position.y + TOPOLOGY_NODE_HEIGHT);
  }
  if (unplaced.length === 0) return result;
  const placed = result.size > 0;
  const originX = placed ? minX : ORIGIN;
  const originY = placed ? maxY + UNPLACED_GAP : ORIGIN;
  for (const [index, id] of unplaced.entries()) {
    result.set(id, gridPoint(index, unplaced.length, originX, originY));
  }
  return result;
}

/** Off-page endpoints are presentation-only and keep a deterministic rail. */
export function pageReferencePositions(
  references: readonly { asset_id: string }[],
  assetPositions: ReadonlyMap<string, Point>,
): Map<string, Point> {
  const ids = references.map(reference => reference.asset_id).sort();
  if (ids.length === 0) return new Map();
  let minX = Number.POSITIVE_INFINITY;
  let maxY = Number.NEGATIVE_INFINITY;
  for (const point of assetPositions.values()) {
    minX = Math.min(minX, point.x);
    maxY = Math.max(maxY, point.y + TOPOLOGY_NODE_HEIGHT);
  }
  if (!Number.isFinite(minX)) {
    minX = ORIGIN;
    maxY = ORIGIN;
  }
  const columns = Math.min(6, Math.max(2, Math.ceil(Math.sqrt(ids.length))));
  const result = new Map<string, Point>();
  for (const [index, id] of ids.entries()) {
    result.set(id, {
      x: roundCoordinate(minX + (index % columns) * (TOPOLOGY_REF_WIDTH + 24)),
      y: roundCoordinate(maxY + UNPLACED_GAP + Math.floor(index / columns) * (TOPOLOGY_REF_HEIGHT + 20)),
    });
  }
  return result;
}

/** Zooms about a screen point, keeping the graph point under it fixed. */
export function zoomAt(
  viewport: LayoutViewport,
  screenX: number,
  screenY: number,
  factor: number,
): LayoutViewport {
  const zoom = clampZoom(viewport.zoom * factor);
  const graphX = (screenX - viewport.x) / viewport.zoom;
  const graphY = (screenY - viewport.y) / viewport.zoom;
  return normalizeViewport({
    x: screenX - graphX * zoom,
    y: screenY - graphY * zoom,
    zoom,
  });
}

export function panBy(viewport: LayoutViewport, dx: number, dy: number): LayoutViewport {
  return normalizeViewport({ x: viewport.x + dx, y: viewport.y + dy, zoom: viewport.zoom });
}

export function displayName(value: string, max = 18): string {
  const characters = Array.from(value);
  return characters.length <= max ? value : `${characters.slice(0, Math.max(1, max - 1)).join('')}…`;
}
