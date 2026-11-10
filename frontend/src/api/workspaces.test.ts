import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
  ApiError,
  ApiSchemaError,
  __resetApiStateForTests,
  createWorkspace,
  deleteWorkspace,
  fetchWorkspace,
  listWorkspaceDevices,
  listWorkspaces,
  moveWorkspaceDevice,
  registerManagedDevice,
  updateWorkspace,
} from './index';

const workspaceId = '8f5b8f5a-3f4d-41ca-9f39-2f3f4d41ca9f';
const otherWorkspaceId = '5d4c3b2a-1f0e-4d3c-8b7a-696857463524';
const deviceId = 'device-aaaa';

function workspace(overrides: Record<string, unknown> = {}) {
  return {
    workspace_id: workspaceId,
    name: 'Default',
    description: null,
    revision: 0,
    device_count: 0,
    asset_count: 0,
    created_at_ms: 1_700_000_000_000,
    updated_at_ms: 1_700_000_000_000,
    ...overrides,
  };
}

function member(overrides: Record<string, unknown> = {}) {
  return {
    device_id: deviceId,
    display_name: null,
    lifecycle: 'managed',
    hardware_identity: null,
    configured: true,
    onboarding_complete: true,
    config_revision: 0,
    poll_interval_secs: 3,
    deleted_at_ms: null,
    workspace_id: workspaceId,
    asset_id: null,
    added_at_ms: 1_700_000_000_100,
    readiness: null,
    ...overrides,
  };
}

function pageInfo(overrides: Record<string, unknown> = {}) {
  return {
    limit: 200,
    cursor: null,
    next_cursor: null,
    has_more: false,
    ...overrides,
  };
}

function jsonResponse(body: unknown, status = 200) {
  return new Response(JSON.stringify(body), {
    status,
    headers: { 'Content-Type': 'application/json' },
  });
}

function errorResponse(status: number, code: string, message = code) {
  return jsonResponse({
    error: { code, message, fields: {}, request_id: 'request-1' },
  }, status);
}

function stubFetch(body: unknown, status = 200) {
  const fetchMock = vi.fn().mockImplementation(() => Promise.resolve(jsonResponse(body, status)));
  vi.stubGlobal('fetch', fetchMock);
  return fetchMock;
}

beforeEach(() => {
  __resetApiStateForTests();
  document.cookie = '__Host-routerview_csrf=; Max-Age=0; Secure; Path=/';
});

afterEach(() => {
  vi.unstubAllGlobals();
});

describe('workspace API client', () => {
  it('lists workspace summaries from the directory endpoint', async () => {
    const fetchMock = stubFetch([workspace(), workspace({
      workspace_id: otherWorkspaceId,
      name: 'Branch',
      device_count: 2,
    })]);

    const result = await listWorkspaces();

    expect(result).toHaveLength(2);
    expect(result[1]).toMatchObject({
      workspace_id: otherWorkspaceId,
      name: 'Branch',
      device_count: 2,
      asset_count: 0,
    });
    const [url, options] = fetchMock.mock.calls[0] as [string, RequestInit];
    expect(url).toBe('/api/workspaces');
    expect(options.method).toBe('GET');
    expect(options.credentials).toBe('same-origin');
  });

  it('creates a workspace and parses the returned detail', async () => {
    const fetchMock = stubFetch(workspace({ name: 'New site', revision: 0 }), 201);

    const result = await createWorkspace({ name: 'New site' });

    expect(result.workspace_id).toBe(workspaceId);
    expect(result.name).toBe('New site');
    const [, options] = fetchMock.mock.calls[0] as [string, RequestInit];
    expect(options.method).toBe('POST');
    expect(JSON.parse(options.body as string)).toEqual({ name: 'New site' });
  });

  it('fetches one workspace by id with URL encoding', async () => {
    const fetchMock = stubFetch(workspace());
    await fetchWorkspace(workspaceId);

    const [url, options] = fetchMock.mock.calls[0] as [string, RequestInit];
    expect(url).toBe(`/api/workspaces/${workspaceId}`);
    expect(options.method).toBe('GET');
  });

  it('rejects detail and update responses for another workspace identity', async () => {
    stubFetch(workspace({ workspace_id: otherWorkspaceId }));
    await expect(fetchWorkspace(workspaceId)).rejects.toBeInstanceOf(ApiSchemaError);
    await expect(updateWorkspace(workspaceId, { name: 'North', expected_revision: 0 }))
      .rejects.toBeInstanceOf(ApiSchemaError);
  });

  it('sends expected_revision and preserves omitted versus explicit-null metadata', async () => {
    const fetchMock = stubFetch(workspace({ name: 'Renamed', revision: 4 }), 200);

    await updateWorkspace(workspaceId, { name: 'Renamed', expected_revision: 3 });
    let body = JSON.parse(
      (fetchMock.mock.calls[0] as [string, RequestInit])[1].body as string,
    );
    expect(body).toEqual({ name: 'Renamed', expected_revision: 3 });
    expect('description' in body).toBe(false);

    await updateWorkspace(workspaceId, { description: null, expected_revision: 4 });
    body = JSON.parse(
      (fetchMock.mock.calls[1] as [string, RequestInit])[1].body as string,
    );
    expect(body).toEqual({ description: null, expected_revision: 4 });
    expect('name' in body).toBe(false);
  });

  it('surfaces the shared revision-conflict envelope on update', async () => {
    vi.stubGlobal('fetch', vi.fn().mockResolvedValue(
      errorResponse(409, 'revision_conflict', 'workspace revision does not match'),
    ));

    await expect(updateWorkspace(workspaceId, { name: 'x', expected_revision: 1 }))
      .rejects.toMatchObject({
        name: 'ApiError',
        status: 409,
        detail: { code: 'revision_conflict' },
      });
  });

  it('deletes with the expected revision in the query string', async () => {
    const fetchMock = vi.fn().mockResolvedValue(new Response(null, { status: 204 }));
    vi.stubGlobal('fetch', fetchMock);

    await deleteWorkspace(workspaceId, 7);

    const [url, options] = fetchMock.mock.calls[0] as [string, RequestInit];
    expect(url).toBe(`/api/workspaces/${workspaceId}?expected_revision=7`);
    expect(options.method).toBe('DELETE');
  });

  it('surfaces a nonempty-workspace delete conflict', async () => {
    vi.stubGlobal('fetch', vi.fn().mockResolvedValue(
      errorResponse(409, 'workspace_not_empty', 'workspace still has 2 member devices'),
    ));

    await expect(deleteWorkspace(workspaceId, 1)).rejects.toMatchObject({
      status: 409,
      detail: { code: 'workspace_not_empty' },
    });
  });

  it('parses a membership page and forwards an opaque cursor unchanged', async () => {
    const cursor = 'wm1:ZGV2aWNlLWJiYmI';
    const fetchMock = stubFetch({
      devices: [member()],
      total: 3,
      page: pageInfo({ cursor, next_cursor: 'wm1:ZGV2aWNlLWNjY2M', has_more: true }),
    });

    const first = await listWorkspaceDevices(workspaceId);
    expect(first.devices[0]).toMatchObject({
      device_id: deviceId,
      workspace_id: workspaceId,
      asset_id: null,
      added_at_ms: 1_700_000_000_100,
    });
    expect(first.page.next_cursor).toBe('wm1:ZGV2aWNlLWNjY2M');
    expect(first.page.has_more).toBe(true);
    expect((fetchMock.mock.calls[0] as [string])[0])
      .toBe(`/api/workspaces/${workspaceId}/devices`);

    await listWorkspaceDevices(workspaceId, { limit: 50, cursor: first.page.next_cursor });
    expect((fetchMock.mock.calls[1] as [string])[0]).toBe(
      `/api/workspaces/${workspaceId}/devices?limit=50&cursor=wm1%3AZGV2aWNlLWNjY2M`,
    );
  });

  it('does not invent or retry a cursor; a server rejection is surfaced', async () => {
    vi.stubGlobal('fetch', vi.fn().mockResolvedValue(
      errorResponse(422, 'invalid_data', 'cursor is invalid'),
    ));

    await expect(listWorkspaceDevices(workspaceId, { cursor: 'wm1:malformed' }))
      .rejects.toMatchObject({
        status: 422,
        detail: { code: 'invalid_data' },
      });
  });

  it('rejects a page whose has_more disagrees with next_cursor', async () => {
    stubFetch({
      devices: [],
      total: 0,
      page: pageInfo({ has_more: true, next_cursor: null }),
    });

    await expect(listWorkspaceDevices(workspaceId)).rejects.toBeInstanceOf(ApiSchemaError);
  });

  it('rejects a member returned under another workspace scope', async () => {
    stubFetch({
      devices: [member({ workspace_id: otherWorkspaceId })],
      total: 1,
      page: pageInfo(),
    });

    await expect(listWorkspaceDevices(workspaceId)).rejects.toBeInstanceOf(ApiSchemaError);
  });

  it('moves a device with an empty body and checks the returned identity', async () => {
    const fetchMock = stubFetch({ workspace_id: otherWorkspaceId, device_id: deviceId });

    const result = await moveWorkspaceDevice(otherWorkspaceId, deviceId);

    expect(result).toEqual({ workspace_id: otherWorkspaceId, device_id: deviceId });
    const [url, options] = fetchMock.mock.calls[0] as [string, RequestInit];
    expect(url).toBe(`/api/workspaces/${otherWorkspaceId}/devices/${deviceId}`);
    expect(options.method).toBe('PUT');
    expect(JSON.parse(options.body as string)).toEqual({});
  });

  it('rejects a move response for a different membership', async () => {
    stubFetch({ workspace_id: workspaceId, device_id: deviceId });

    await expect(moveWorkspaceDevice(otherWorkspaceId, deviceId))
      .rejects.toBeInstanceOf(ApiSchemaError);
  });

  it('omits workspace_id for implicit registration and sends an explicit id unchanged', async () => {
    const fetchMock = stubFetch(member());

    await registerManagedDevice({
      router_type: 'routeros',
      router_host: '192.168.88.1',
      router_port: 443,
      router_scheme: 'https',
      router_username: 'admin',
      router_password: 'secret',
      accept_invalid_certs: false,
      poll_interval_secs: 3,
      display_name: null,
    });
    let body = JSON.parse(
      (fetchMock.mock.calls[0] as [string, RequestInit])[1].body as string,
    );
    expect('workspace_id' in body).toBe(false);

    await registerManagedDevice({
      router_type: 'routeros',
      router_host: '192.168.88.1',
      router_port: 443,
      router_scheme: 'https',
      router_username: 'admin',
      router_password: 'secret',
      accept_invalid_certs: false,
      poll_interval_secs: 3,
      display_name: null,
      workspace_id: workspaceId,
    });
    body = JSON.parse(
      (fetchMock.mock.calls[1] as [string, RequestInit])[1].body as string,
    );
    expect(body.workspace_id).toBe(workspaceId);
  });

  it('preserves additive device fields including a null asset id', async () => {
    stubFetch(member());

    const result = await registerManagedDevice({
      router_type: 'routeros',
      router_host: '192.168.88.1',
      router_port: 443,
      router_scheme: 'https',
      router_username: 'admin',
      router_password: 'secret',
      accept_invalid_certs: false,
      poll_interval_secs: 3,
    });

    expect(result.workspace_id).toBe(workspaceId);
    expect(result.asset_id).toBeNull();
  });

  it('keeps explicit null registration compatible with implicit backend resolution', async () => {
    const fetchMock = stubFetch(member());
    const result = await registerManagedDevice({
      router_type: 'routeros', router_host: '192.168.88.1', router_port: 443,
      router_scheme: 'https', router_username: 'admin', router_password: 'secret',
      accept_invalid_certs: false, poll_interval_secs: 3, workspace_id: null,
    });
    expect(result.workspace_id).toBe(workspaceId);
    expect(JSON.parse(fetchMock.mock.calls[0]![1].body).workspace_id).toBeNull();
  });

  it('rejects a registration response that ignores an explicit workspace', async () => {
    stubFetch(member({ workspace_id: otherWorkspaceId }));

    await expect(registerManagedDevice({
      router_type: 'routeros',
      router_host: '192.168.88.1',
      router_port: 443,
      router_scheme: 'https',
      router_username: 'admin',
      router_password: 'secret',
      accept_invalid_certs: false,
      poll_interval_secs: 3,
      workspace_id: workspaceId,
    })).rejects.toBeInstanceOf(ApiSchemaError);
  });
});
