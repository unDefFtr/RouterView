import type {
  AssetReference,
  LayoutPosition,
  LayoutViewport,
  PageInfo,
  TopologySnapshot,
  WorkspaceAsset,
  WorkspaceLayout,
  WorkspaceLink,
} from '@/api';

export function asset(
  assetId: string,
  overrides: Partial<WorkspaceAsset> = {},
): WorkspaceAsset {
  return {
    asset_id: assetId,
    workspace_id: 'ws-a',
    kind: 'switch',
    name: `Asset ${assetId}`,
    description: null,
    vendor: null,
    model: null,
    serial: null,
    management_address: null,
    managed: false,
    device_id: null,
    revision: 0,
    created_at_ms: 0,
    updated_at_ms: 0,
    ...overrides,
  };
}

export function link(
  linkId: string,
  sourceAssetId: string,
  targetAssetId: string,
  overrides: Partial<WorkspaceLink> = {},
): WorkspaceLink {
  return {
    link_id: linkId,
    workspace_id: 'ws-a',
    source: { asset_id: sourceAssetId, port_id: null },
    target: { asset_id: targetAssetId, port_id: null },
    relation: 'physical',
    layer: 'physical',
    provenance: 'manual',
    confidence: null,
    evidence: null,
    label: null,
    notes: null,
    first_seen_at_ms: null,
    last_seen_at_ms: null,
    revision: 0,
    ...overrides,
  };
}

export function layout(
  positions: LayoutPosition[] = [],
  overrides: Partial<WorkspaceLayout> = {},
): WorkspaceLayout {
  return {
    layout_id: 'layout-a',
    revision: 0,
    viewport: { x: 0, y: 0, zoom: 1 },
    positions,
    stored_count: positions.length,
    asset_count: positions.length,
    complete: true,
    ...overrides,
  };
}

export function page(
  overrides: Partial<PageInfo> = {},
): PageInfo {
  return { limit: 500, cursor: null, next_cursor: null, has_more: false, ...overrides };
}

export function snapshot(
  assets: WorkspaceAsset[],
  links: WorkspaceLink[] = [],
  overrides: Partial<TopologySnapshot> = {},
): TopologySnapshot {
  return {
    workspace_id: 'ws-a',
    page: page(),
    totals: { asset_count: assets.length, link_count: links.length },
    graph_complete: false,
    assets,
    links,
    asset_refs: [],
    links_complete: true,
    layout: layout(assets.map(asset => ({
      asset_id: asset.asset_id,
      x: 10,
      y: 10,
    }))),
    ...overrides,
  };
}

export function reference(
  reference: AssetReference['asset_id'],
  overrides: Partial<AssetReference> = {},
): AssetReference {
  return {
    asset_id: reference,
    name: `Asset ${reference}`,
    kind: 'unknown',
    managed: false,
    ...overrides,
  };
}

export function viewport(overrides: Partial<LayoutViewport> = {}): LayoutViewport {
  return { x: 0, y: 0, zoom: 1, ...overrides };
}
