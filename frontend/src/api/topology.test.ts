import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
  ApiSchemaError,
  __resetApiStateForTests,
  createWorkspaceAsset,
  createWorkspaceLink,
  createWorkspacePort,
  deleteWorkspaceAsset,
  deleteWorkspaceLink,
  deleteWorkspacePort,
  fetchWorkspaceAsset,
  fetchWorkspaceLayout,
  fetchWorkspaceOverview,
  fetchWorkspaceTopology,
  listWorkspaceAssets,
  listWorkspacePorts,
  saveWorkspaceLayout,
  updateWorkspaceAsset,
  updateWorkspaceLink,
  updateWorkspacePort,
} from './index';

const workspaceId = '8f5b8f5a-3f4d-41ca-9f39-2f3f4d41ca9f';
const otherWorkspaceId = '5d4c3b2a-1f0e-4d3c-8b7a-696857463524';
const assetId = '0b6f5f21-6e43-4f7c-9c0a-9a5f6d1a2b3c';
const otherAssetId = '7c8d9e0f-1a2b-4c3d-8e4f-5a6b7c8d9e0f';
const portId = 'd1e2f3a4-b5c6-4d7e-8f90-1a2b3c4d5e6f';
const linkId = 'f0e1d2c3-b4a5-4968-8776-655443322110';

function pageInfo(overrides: Record<string, unknown> = {}) {
  return {
    limit: 500,
    cursor: null,
    next_cursor: null,
    has_more: false,
    ...overrides,
  };
}

function assetRecord(overrides: Record<string, unknown> = {}) {
  return {
    asset_id: assetId,
    workspace_id: workspaceId,
    kind: 'switch',
    name: 'Core switch',
    description: null,
    vendor: 'Ubiquiti',
    model: 'USW-24',
    serial: null,
    management_address: '192.0.2.10',
    managed: false,
    device_id: null,
    revision: 0,
    created_at_ms: 1_700_000_000_000,
    updated_at_ms: 1_700_000_000_000,
    ...overrides,
  };
}

function portRecord(overrides: Record<string, unknown> = {}) {
  return {
    port_id: portId,
    asset_id: assetId,
    label: 'Port 1',
    medium: 'copper',
    observed: false,
    active: true,
    interface_key: null,
    notes: null,
    revision: 0,
    ...overrides,
  };
}

function linkRecord(overrides: Record<string, unknown> = {}) {
  return {
    link_id: linkId,
    workspace_id: workspaceId,
    source: { asset_id: assetId, port_id: null },
    target: { asset_id: otherAssetId, port_id: null },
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

function layoutRecord(overrides: Record<string, unknown> = {}) {
  return {
    layout_id: '11111111-2222-4333-8444-555555555555',
    revision: 0,
    viewport: { x: 0, y: 0, zoom: 1 },
    positions: [],
    stored_count: 0,
    asset_count: 0,
    complete: true,
    ...overrides,
  };
}

function snapshotRecord(overrides: Record<string, unknown> = {}) {
  return {
    workspace_id: workspaceId,
    page: pageInfo(),
    totals: { asset_count: 1, link_count: 0 },
    graph_complete: true,
    assets: [assetRecord()],
    links: [],
    asset_refs: [],
    links_complete: true,
    layout: layoutRecord({
      asset_count: 1,
      stored_count: 1,
      positions: [{ asset_id: assetId, x: 10, y: 20 }],
    }),
    ...overrides,
  };
}

function overviewRecord(overrides: Record<string, unknown> = {}) {
  return {
    workspace_id: workspaceId,
    asset_counts: {
      router: 1,
      switch: 2,
      access_point: 0,
      server: 0,
      host: 0,
      unknown: 0,
    },
    managed_device_counts: { ready: 1, degraded: 0, starting: 0, stopped: 0 },
    unmonitored_asset_count: 2,
    link_counts: { manual: 3, observed: 0, inferred: 0 },
    ...overrides,
  };
}

function jsonResponse(body: unknown, status = 200) {
  if (status === 204) {
    return new Response(null, { status });
  }
  return new Response(JSON.stringify(body), {
    status,
    headers: { 'Content-Type': 'application/json' },
  });
}

function stubFetch(body: unknown, status = 200) {
  const fetchMock = vi.fn().mockImplementation(() => Promise.resolve(jsonResponse(body, status)));
  vi.stubGlobal('fetch', fetchMock);
  return fetchMock;
}

interface FetchCallRecorder {
  mock: { calls: unknown[][] };
}

function firstRequest(fetchMock: FetchCallRecorder): [string, RequestInit] {
  return fetchMock.mock.calls[0] as [string, RequestInit];
}

beforeEach(() => {
  __resetApiStateForTests();
  document.cookie = '__Host-routerview_csrf=; Max-Age=0; Secure; Path=/';
});

afterEach(() => {
  vi.unstubAllGlobals();
});

describe('workspace topology API client', () => {
  it('lists workspace assets with limit and cursor', async () => {
    const fetchMock = stubFetch({
      assets: [assetRecord()],
      total: 2,
      page: pageInfo({ limit: 1, next_cursor: 'wa1:abc', has_more: true }),
    });

    const page = await listWorkspaceAssets(workspaceId, {
      limit: 1,
      cursor: 'wa1:abc',
    });

    expect(page.total).toBe(2);
    expect(page.assets[0]).toMatchObject({ asset_id: assetId, managed: false });
    expect(page.page.has_more).toBe(true);
    const [url, options] = firstRequest(fetchMock);
    expect(options.method).toBe('GET');
    const parsed = new URL(url, 'http://localhost');
    expect(parsed.pathname).toBe(`/api/workspaces/${workspaceId}/assets`);
    expect(parsed.searchParams.get('limit')).toBe('1');
    expect(parsed.searchParams.get('cursor')).toBe('wa1:abc');
  });

  it('creates, updates and deletes an asset with encoded paths', async () => {
    const created = stubFetch(assetRecord({ name: 'New switch' }), 201);
    await createWorkspaceAsset(workspaceId, {
      kind: 'switch',
      name: 'New switch',
      description: null,
    });
    let [url, options] = firstRequest(created);
    expect(url).toBe(`/api/workspaces/${workspaceId}/assets`);
    expect(options.method).toBe('POST');
    expect(JSON.parse(options.body as string)).toEqual({
      kind: 'switch',
      name: 'New switch',
      description: null,
    });

    vi.unstubAllGlobals();
    const updated = stubFetch(assetRecord({ revision: 1 }));
    await updateWorkspaceAsset(workspaceId, assetId, {
      name: 'Renamed',
      expected_revision: 0,
    });
    [url, options] = firstRequest(updated);
    expect(url).toBe(`/api/workspaces/${workspaceId}/assets/${assetId}`);
    expect(options.method).toBe('PUT');
    expect(JSON.parse(options.body as string)).toEqual({
      name: 'Renamed',
      expected_revision: 0,
    });

    vi.unstubAllGlobals();
    const deleted = stubFetch(null, 204);
    await deleteWorkspaceAsset(workspaceId, assetId, 1);
    [url, options] = firstRequest(deleted);
    expect(url).toBe(
      `/api/workspaces/${workspaceId}/assets/${assetId}?expected_revision=1`,
    );
    expect(options.method).toBe('DELETE');
  });

  it('rejects asset responses for another workspace or identity', async () => {
    stubFetch(assetRecord({ workspace_id: otherWorkspaceId }));
    await expect(fetchWorkspaceAsset(workspaceId, assetId)).rejects.toBeInstanceOf(
      ApiSchemaError,
    );

    vi.unstubAllGlobals();
    stubFetch(assetRecord({ asset_id: otherAssetId }));
    await expect(fetchWorkspaceAsset(workspaceId, assetId)).rejects.toBeInstanceOf(
      ApiSchemaError,
    );

    vi.unstubAllGlobals();
    stubFetch(assetRecord({ kind: 'bridge' }));
    await expect(listWorkspaceAssets(workspaceId)).rejects.toBeInstanceOf(ApiSchemaError);
  });

  it('parses port pages and rejects ports from another asset', async () => {
    stubFetch({
      ports: [portRecord()],
      total: 1,
      page: pageInfo({ limit: 200 }),
    });
    const page = await listWorkspacePorts(workspaceId, assetId, { limit: 200 });
    expect(page.ports[0]).toMatchObject({
      port_id: portId,
      observed: false,
      medium: 'copper',
    });

    vi.unstubAllGlobals();
    stubFetch({
      ports: [portRecord({ asset_id: otherAssetId })],
      total: 1,
      page: pageInfo(),
    });
    await expect(listWorkspacePorts(workspaceId, assetId)).rejects.toBeInstanceOf(
      ApiSchemaError,
    );
  });

  it('creates, updates and deletes ports and links', async () => {
    const createdPort = stubFetch(portRecord(), 201);
    await createWorkspacePort(workspaceId, assetId, {
      label: 'Port 1',
      medium: 'copper',
    });
    let [url, options] = firstRequest(createdPort);
    expect(url).toBe(`/api/workspaces/${workspaceId}/assets/${assetId}/ports`);
    expect(options.method).toBe('POST');
    expect(JSON.parse(options.body as string)).toEqual({
      label: 'Port 1',
      medium: 'copper',
    });

    vi.unstubAllGlobals();
    const updatedPort = stubFetch(portRecord({ revision: 1 }));
    await updateWorkspacePort(workspaceId, assetId, portId, {
      label: 'Port one',
      expected_revision: 0,
    });
    [url, options] = firstRequest(updatedPort);
    expect(url).toBe(
      `/api/workspaces/${workspaceId}/assets/${assetId}/ports/${portId}`,
    );
    expect(options.method).toBe('PUT');
    expect(JSON.parse(options.body as string)).toEqual({
      label: 'Port one',
      expected_revision: 0,
    });

    vi.unstubAllGlobals();
    const deletedPort = stubFetch(null, 204);
    await deleteWorkspacePort(workspaceId, assetId, portId, 1);
    [url, options] = firstRequest(deletedPort);
    expect(url).toBe(
      `/api/workspaces/${workspaceId}/assets/${assetId}/ports/${portId}?expected_revision=1`,
    );
    expect(options.method).toBe('DELETE');

    vi.unstubAllGlobals();
    const createdLink = stubFetch(linkRecord(), 201);
    await createWorkspaceLink(workspaceId, {
      source: { asset_id: assetId, port_id: null },
      target: { asset_id: otherAssetId, port_id: null },
      relation: 'physical',
    });
    [url, options] = firstRequest(createdLink);
    expect(url).toBe(`/api/workspaces/${workspaceId}/links`);
    expect(options.method).toBe('POST');
    // Manual connectivity is declared: the client never sends provenance.
    expect(JSON.parse(options.body as string)).toEqual({
      source: { asset_id: assetId, port_id: null },
      target: { asset_id: otherAssetId, port_id: null },
      relation: 'physical',
    });

    vi.unstubAllGlobals();
    const updatedLink = stubFetch(linkRecord({ revision: 1 }));
    await updateWorkspaceLink(workspaceId, linkId, {
      label: 'uplink',
      expected_revision: 0,
    });
    [url, options] = firstRequest(updatedLink);
    expect(url).toBe(`/api/workspaces/${workspaceId}/links/${linkId}`);
    expect(options.method).toBe('PUT');
    expect(JSON.parse(options.body as string)).toEqual({
      label: 'uplink',
      expected_revision: 0,
    });

    vi.unstubAllGlobals();
    const deletedLink = stubFetch(null, 204);
    await deleteWorkspaceLink(workspaceId, linkId, 1);
    [url, options] = firstRequest(deletedLink);
    expect(url).toBe(
      `/api/workspaces/${workspaceId}/links/${linkId}?expected_revision=1`,
    );
    expect(options.method).toBe('DELETE');
  });

  it('fetches a paged snapshot and keeps completeness claims honest', async () => {
    const fetchMock = stubFetch(
      snapshotRecord({
        page: pageInfo({ limit: 2, next_cursor: 'wa1:next', has_more: true }),
        totals: { asset_count: 2, link_count: 1 },
        graph_complete: false,
        assets: [assetRecord()],
        links: [linkRecord()],
        asset_refs: [
          { asset_id: otherAssetId, name: 'Other', kind: 'host', managed: false },
        ],
      }),
    );

    const snapshot = await fetchWorkspaceTopology(workspaceId, {
      limit: 2,
      link_limit: 1,
      cursor: 'wa1:start',
    });

    expect(snapshot.graph_complete).toBe(false);
    expect(snapshot.asset_refs[0].asset_id).toBe(otherAssetId);
    expect(snapshot.links[0].source.asset_id).toBe(assetId);
    const [url] = firstRequest(fetchMock);
    const parsed = new URL(url, 'http://localhost');
    expect(parsed.pathname).toBe(`/api/workspaces/${workspaceId}/topology`);
    expect(parsed.searchParams.get('limit')).toBe('2');
    expect(parsed.searchParams.get('link_limit')).toBe('1');
    expect(parsed.searchParams.get('cursor')).toBe('wa1:start');
    expect(snapshot.page.has_more).toBe(true);

    const broken = [
      snapshotRecord({
        page: pageInfo({ next_cursor: 'wa1:next', has_more: true }),
      }),
      snapshotRecord({ links_complete: false }),
      snapshotRecord({ totals: { asset_count: 2, link_count: 0 } }),
      // A complete graph must return every link the workspace totals claim.
      snapshotRecord({
        totals: { asset_count: 1, link_count: 1 },
        links: [],
      }),
      snapshotRecord({
        totals: { asset_count: 1, link_count: 0 },
        assets: [assetRecord({ kind: 'bridge' })],
      }),
      snapshotRecord({
        page: pageInfo({ next_cursor: 'wa1:next', has_more: true }),
        totals: { asset_count: 2, link_count: 1 },
        links: [linkRecord()],
        asset_refs: [],
        links_complete: true,
      }),
      snapshotRecord({
        layout: layoutRecord({
          asset_count: 1,
          stored_count: 1,
          positions: [{ asset_id: otherAssetId, x: 0, y: 0 }],
        }),
      }),
      snapshotRecord({ workspace_id: otherWorkspaceId }),
    ];
    for (const value of broken) {
      vi.unstubAllGlobals();
      stubFetch(value);
      await expect(fetchWorkspaceTopology(workspaceId)).rejects.toBeInstanceOf(
        ApiSchemaError,
      );
    }

    // A partial page may omit links beyond its own page, provided it does not
    // claim completeness.
    vi.unstubAllGlobals();
    stubFetch(
      snapshotRecord({
        page: pageInfo({ next_cursor: 'wa1:next', has_more: true }),
        totals: { asset_count: 2, link_count: 2 },
        graph_complete: false,
        links_complete: false,
        assets: [assetRecord()],
        links: [linkRecord()],
        asset_refs: [
          { asset_id: otherAssetId, name: 'Other', kind: 'host', managed: false },
        ],
      }),
    );
    const partial = await fetchWorkspaceTopology(workspaceId, { limit: 1 });
    expect(partial.graph_complete).toBe(false);
    expect(partial.links_complete).toBe(false);
    expect(partial.links).toHaveLength(1);
    expect(partial.totals.link_count).toBe(2);
  });

  it('rejects completeness claims over duplicated or off-page assets', async () => {
    // Two asset rows but one distinct identity: the response cannot be the
    // complete two-asset graph even though the row count matches the totals.
    stubFetch(
      snapshotRecord({
        totals: { asset_count: 2, link_count: 1 },
        assets: [assetRecord(), assetRecord()],
        links: [linkRecord()],
        asset_refs: [
          { asset_id: otherAssetId, name: 'Other', kind: 'host', managed: false },
        ],
        layout: layoutRecord({
          asset_count: 2,
          stored_count: 1,
          positions: [{ asset_id: assetId, x: 10, y: 20 }],
        }),
      }),
    );
    await expect(fetchWorkspaceTopology(workspaceId)).rejects.toThrow(
      /response\.graph_complete/,
    );

    // The same duplicate without off-page refs must fail on the distinct
    // asset identity check alone.
    vi.unstubAllGlobals();
    stubFetch(
      snapshotRecord({
        totals: { asset_count: 2, link_count: 0 },
        assets: [assetRecord(), assetRecord()],
        links: [],
      }),
    );
    await expect(fetchWorkspaceTopology(workspaceId)).rejects.toThrow(
      /response\.graph_complete/,
    );

    // An off-page endpoint contradicts completeness even when the returned
    // asset and link identities are unique.
    vi.unstubAllGlobals();
    stubFetch(
      snapshotRecord({
        totals: { asset_count: 1, link_count: 1 },
        links: [linkRecord()],
        asset_refs: [
          { asset_id: otherAssetId, name: 'Other', kind: 'host', managed: false },
        ],
      }),
    );
    await expect(fetchWorkspaceTopology(workspaceId)).rejects.toThrow(
      /response\.graph_complete/,
    );

    // A claimed-complete graph that omits its declared links stays invalid.
    vi.unstubAllGlobals();
    stubFetch(
      snapshotRecord({ totals: { asset_count: 1, link_count: 1 }, links: [] }),
    );
    await expect(fetchWorkspaceTopology(workspaceId)).rejects.toThrow(
      /response\.graph_complete/,
    );

    // Unique assets with every incident link and no off-page refs are valid.
    vi.unstubAllGlobals();
    stubFetch(
      snapshotRecord({
        totals: { asset_count: 2, link_count: 1 },
        assets: [
          assetRecord(),
          assetRecord({ asset_id: otherAssetId, name: 'Host' }),
        ],
        links: [linkRecord()],
        layout: layoutRecord({
          asset_count: 2,
          stored_count: 2,
          positions: [
            { asset_id: assetId, x: 10, y: 20 },
            { asset_id: otherAssetId, x: 30, y: 40 },
          ],
        }),
      }),
    );
    const complete = await fetchWorkspaceTopology(workspaceId);
    expect(complete.graph_complete).toBe(true);
    expect(complete.assets).toHaveLength(2);
    expect(complete.asset_refs).toHaveLength(0);

    // An empty workspace is a valid complete snapshot.
    vi.unstubAllGlobals();
    stubFetch(
      snapshotRecord({
        totals: { asset_count: 0, link_count: 0 },
        assets: [],
        links: [],
        layout: layoutRecord({ asset_count: 0 }),
      }),
    );
    const empty = await fetchWorkspaceTopology(workspaceId);
    expect(empty.graph_complete).toBe(true);
    expect(empty.assets).toHaveLength(0);

    // A partial page keeps its genuine off-page references.
    vi.unstubAllGlobals();
    stubFetch(
      snapshotRecord({
        page: pageInfo({ next_cursor: 'wa1:next', has_more: true }),
        totals: { asset_count: 2, link_count: 1 },
        graph_complete: false,
        assets: [assetRecord()],
        links: [linkRecord()],
        asset_refs: [
          { asset_id: otherAssetId, name: 'Other', kind: 'host', managed: false },
        ],
        layout: layoutRecord({ asset_count: 2, complete: false }),
      }),
    );
    const partialPage = await fetchWorkspaceTopology(workspaceId, { limit: 1 });
    expect(partialPage.graph_complete).toBe(false);
    expect(partialPage.asset_refs).toHaveLength(1);
    expect(partialPage.links[0].target.asset_id).toBe(otherAssetId);
  });

  it('fetches and saves the layout with revision validation', async () => {
    const fetchMock = stubFetch(layoutRecord());
    const layout = await fetchWorkspaceLayout(workspaceId);
    expect(layout.viewport).toEqual({ x: 0, y: 0, zoom: 1 });
    let [url, options] = firstRequest(fetchMock);
    expect(url).toBe(`/api/workspaces/${workspaceId}/layout`);
    expect(options.method).toBe('GET');

    vi.unstubAllGlobals();
    const saved = stubFetch(
      layoutRecord({
        revision: 1,
        asset_count: 1,
        stored_count: 1,
        positions: [{ asset_id: assetId, x: 5, y: 6 }],
      }),
    );
    const result = await saveWorkspaceLayout(workspaceId, {
      expected_revision: 0,
      viewport: { x: 0, y: 0, zoom: 1 },
      positions: [{ asset_id: assetId, x: 5, y: 6 }],
    });
    expect(result.revision).toBe(1);
    [url, options] = firstRequest(saved);
    expect(url).toBe(`/api/workspaces/${workspaceId}/layout`);
    expect(options.method).toBe('PUT');
    expect(JSON.parse(options.body as string)).toEqual({
      expected_revision: 0,
      viewport: { x: 0, y: 0, zoom: 1 },
      positions: [{ asset_id: assetId, x: 5, y: 6 }],
    });

    await expect(
      saveWorkspaceLayout(workspaceId, {
        expected_revision: -1,
        viewport: { x: 0, y: 0, zoom: 1 },
        positions: [],
      }),
    ).rejects.toBeInstanceOf(RangeError);
  });

  it('parses workspace overview counts and rejects incomplete shapes', async () => {
    stubFetch(overviewRecord());
    const overview = await fetchWorkspaceOverview(workspaceId);
    expect(overview.asset_counts).toEqual({
      router: 1,
      switch: 2,
      access_point: 0,
      server: 0,
      host: 0,
      unknown: 0,
    });
    expect(overview.managed_device_counts.ready).toBe(1);
    expect(overview.unmonitored_asset_count).toBe(2);
    expect(overview.link_counts.manual).toBe(3);

    vi.unstubAllGlobals();
    const missingKind = overviewRecord();
    delete (missingKind.asset_counts as Record<string, unknown>).host;
    stubFetch(missingKind);
    await expect(fetchWorkspaceOverview(workspaceId)).rejects.toBeInstanceOf(
      ApiSchemaError,
    );

    vi.unstubAllGlobals();
    stubFetch(overviewRecord({ workspace_id: otherWorkspaceId }));
    await expect(fetchWorkspaceOverview(workspaceId)).rejects.toBeInstanceOf(
      ApiSchemaError,
    );
  });

  it('rejects mutation revisions that cannot be safe JSON integers', async () => {
    for (const revision of [-1, 1.5, Number.MAX_SAFE_INTEGER + 1]) {
      await expect(
        updateWorkspaceAsset(workspaceId, assetId, {
          name: 'x',
          expected_revision: revision,
        }),
      ).rejects.toBeInstanceOf(RangeError);
      await expect(
        updateWorkspacePort(workspaceId, assetId, portId, {
          label: 'x',
          expected_revision: revision,
        }),
      ).rejects.toBeInstanceOf(RangeError);
      await expect(
        updateWorkspaceLink(workspaceId, linkId, {
          label: 'x',
          expected_revision: revision,
        }),
      ).rejects.toBeInstanceOf(RangeError);
    }
  });
});
