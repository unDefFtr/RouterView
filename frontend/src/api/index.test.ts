import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
  API_UNAUTHORIZED_EVENT,
  ApiError,
  ApiSchemaError,
  __resetApiStateForTests,
  createPairing,
  deleteManagedDevice,
  fetchAuthStatus,
  fetchDeviceOverrides,
  fetchManagedDevice,
  fetchManagedDeviceConfig,
  fetchHealth,
  fetchMe,
  fetchOuiEntries,
  fetchServiceConfig,
  fetchSessions,
  fetchTrafficHistory,
  fetchTrafficRouters,
  invalidateManagedDeviceConfig,
  invalidateQueuedManagedDeviceConfig,
  listManagedDevices,
  registerManagedDevice,
  resetConfigState,
  setupAdmin,
  testManagedDeviceDraft,
  testManagedDeviceSaved,
  updateManagedDeviceConfig,
  updateDeviceOverride,
  updateServiceConfig,
} from './index';
import { deferred } from '@/test/deferred';
import { errorResponse, jsonResponse } from '@/test/apiResponses';

const configFixture = (revision: number) => ({
  revision,
  probe_interval_secs: 60,
  db_raw_retention_days: 7,
  db_total_retention_days: 90,
  latency_good_ms: 30,
  latency_poor_ms: 100,
  theme: 'system',
  allow_insecure_router_http: false,
});

const deviceSummaryFixture = (deviceId: string, revision = 0, complete = false) => ({
  device_id: deviceId,
  display_name: null,
  lifecycle: 'managed',
  hardware_identity: null,
  configured: true,
  onboarding_complete: complete,
  config_revision: revision,
  poll_interval_secs: 3,
  deleted_at_ms: null,
  workspace_id: 'workspace-a',
  asset_id: null,
  readiness: {
    state: 'degraded',
    reason: 'degraded',
    fresh: false,
    router_connected: false,
    consecutive_failures: 1,
    last_successful_poll: null,
    stale_after_secs: 15,
    last_error: null,
  },
});

const deviceConfigFixture = (deviceId: string, revision = 0) => ({
  device_id: deviceId,
  display_name: null,
  revision,
  router_type: 'routeros',
  router_host: '192.168.88.1',
  router_port: 443,
  router_scheme: 'https',
  router_username: 'admin',
  password_set: true,
  accept_invalid_certs: false,
  poll_interval_secs: 3,
  onboarding_state: 'pending',
  wizard_completed: false,
  allow_insecure_router_http: false,
});

beforeEach(() => {
  __resetApiStateForTests();
  document.cookie = '__Host-routerview_csrf=; Max-Age=0; Secure; Path=/';
});

afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

describe('central API client', () => {
  it('uses same-origin credentials, encodes queries, and forwards cancellation', async () => {
    const fetchMock = vi.fn().mockResolvedValue(jsonResponse({ points: [], interval_secs: 5 }));
    vi.stubGlobal('fetch', fetchMock);
    const controller = new AbortController();

    await fetchTrafficHistory(
      100,
      200,
      { routerId: 'router-uuid', wanName: 'wan/a + backup' },
      controller.signal,
    );

    const [url, options] = fetchMock.mock.calls[0] as [string, RequestInit];
    expect(url).toBe(
      '/api/traffic?start=100&end=200&router_id=router-uuid&wan_name=wan%2Fa+%2B+backup',
    );
    expect(options.credentials).toBe('same-origin');
    expect(options.method).toBe('GET');
    expect(options.signal).toBeInstanceOf(AbortSignal);
  });

  it('keeps caller cancellation connected while the response body is being read', async () => {
    const controller = new AbortController();
    let bodyStarted!: () => void;
    const started = new Promise<void>(resolve => { bodyStarted = resolve; });
    vi.stubGlobal('fetch', vi.fn((_url: string, options: RequestInit) => {
      const signal = options.signal as AbortSignal;
      return Promise.resolve({
        ok: true,
        status: 200,
        text: () => {
          bodyStarted();
          return new Promise<string>((_resolve, reject) => {
            const rejectAbort = () => reject(signal.reason);
            if (signal.aborted) rejectAbort();
            else signal.addEventListener('abort', rejectAbort, { once: true });
          });
        },
      } as Response);
    }));

    const request = fetchTrafficHistory(100, 200, { routerId: 'router-uuid' }, controller.signal);
    const rejection = expect(request).rejects.toMatchObject({ name: 'AbortError' });
    await started;
    controller.abort();

    await rejection;
  });

  it('keeps the request timeout active while the response body is being read', async () => {
    vi.useFakeTimers();
    let bodyStarted!: () => void;
    const started = new Promise<void>(resolve => { bodyStarted = resolve; });
    vi.stubGlobal('fetch', vi.fn((_url: string, options: RequestInit) => {
      const signal = options.signal as AbortSignal;
      return Promise.resolve({
        ok: true,
        status: 200,
        text: () => {
          bodyStarted();
          return new Promise<string>((_resolve, reject) => {
            signal.addEventListener('abort', () => reject(signal.reason), { once: true });
          });
        },
      } as Response);
    }));

    const request = fetchTrafficHistory(100, 200, { routerId: 'router-uuid' });
    const rejection = expect(request).rejects.toMatchObject({ name: 'TimeoutError' });
    await started;
    await vi.advanceTimersByTimeAsync(15_000);

    await rejection;
  });

  it.each(['headers', 'body'])('uses the signal reason when %s reject with a generic AbortError', async phase => {
    vi.useFakeTimers();
    const started = deferred<void>();
    vi.stubGlobal('fetch', vi.fn((_path: string, init: RequestInit) => {
      const pending = deferred<never>();
      const interrupt = () => {
        init.signal!.addEventListener('abort', () => pending.reject(new DOMException('Aborted', 'AbortError')));
        started.resolve();
        return pending.promise;
      };
      return phase === 'headers' ? interrupt() : Promise.resolve({ status: 200, text: interrupt });
    }));
    const caller = new AbortController();
    const rejection = expect(fetchDeviceOverrides('device-a', caller.signal)).rejects.toMatchObject({ name: 'TimeoutError' });
    await started.promise;
    await vi.advanceTimersByTimeAsync(15_000);
    await rejection;
    expect(caller.signal.aborted).toBe(false);
  });

  it.each(['headers', 'body'])('reports an unsolicited AbortError during %s as a transport failure', async phase => {
    const cause = new DOMException('Interrupted', 'AbortError');
    vi.stubGlobal('fetch', vi.fn(async () => {
      if (phase === 'headers') throw cause;
      return new Response(new ReadableStream({ start(controller) { controller.error(cause); } }));
    }));
    await expect(fetchHealth()).rejects.toMatchObject({ name: 'TypeError', cause });
  });

  it('reads only the exact CSRF cookie name for mutations', async () => {
    document.cookie = 'prefix__Host-routerview_csrf=wrong; Secure; Path=/';
    document.cookie = '__Host-routerview_csrf=correct-token; Secure; Path=/';
    const fetchMock = vi.fn().mockResolvedValue(jsonResponse([]));
    vi.stubGlobal('fetch', fetchMock);

    await updateDeviceOverride('device-a', 'AA:BB', { custom_name: 'AP' });

    const [url, options] = fetchMock.mock.calls[0] as [string, RequestInit];
    expect(url).toBe('/api/devices/AA%3ABB?device_id=device-a');
    expect(new Headers(options.headers).get('X-CSRF-Token')).toBe('correct-token');
    expect(options.credentials).toBe('same-origin');
  });

  it('publishes a unified event and preserves the standard 401 envelope', async () => {
    vi.stubGlobal('fetch', vi.fn().mockResolvedValue(errorResponse(401, 'unauthorized')));
    const listener = vi.fn();
    window.addEventListener(API_UNAUTHORIZED_EVENT, listener);

    await expect(fetchServiceConfig()).rejects.toMatchObject({
      status: 401,
      detail: { code: 'unauthorized', request_id: 'request-1' },
    });
    expect(listener).toHaveBeenCalledOnce();
    window.removeEventListener(API_UNAUTHORIZED_EVENT, listener);
  });

  it('does not invalidate an authenticated administrator for a pairing reauthentication failure', async () => {
    const fetchMock = vi.fn()
      .mockResolvedValueOnce(errorResponse(401, 'invalid_password'))
      .mockResolvedValueOnce(jsonResponse({ setup_required: false, authenticated: true, oidc: null }));
    vi.stubGlobal('fetch', fetchMock);
    const listener = vi.fn();
    window.addEventListener(API_UNAUTHORIZED_EVENT, listener);

    await expect(createPairing('Wall display', 'admin', 'wrong-password'))
      .rejects.toMatchObject({ status: 401, detail: { code: 'invalid_password' } });
    expect(fetchMock.mock.calls.map(([url]) => url)).toEqual([
      '/api/auth/pairings',
      '/api/auth/status',
    ]);
    expect(listener).not.toHaveBeenCalled();
    window.removeEventListener(API_UNAUTHORIZED_EVENT, listener);
  });

  it('invalidates authentication when a pairing 401 belongs to an expired session', async () => {
    const fetchMock = vi.fn()
      .mockResolvedValueOnce(errorResponse(401, 'invalid_password'))
      .mockResolvedValueOnce(jsonResponse({ setup_required: false, authenticated: false, oidc: null }));
    vi.stubGlobal('fetch', fetchMock);
    const listener = vi.fn();
    window.addEventListener(API_UNAUTHORIZED_EVENT, listener);

    await expect(createPairing('Wall display', 'viewer', 'stale-password'))
      .rejects.toMatchObject({ status: 401, detail: { code: 'invalid_password' } });
    expect(listener).toHaveBeenCalledOnce();
    window.removeEventListener(API_UNAUTHORIZED_EVENT, listener);
  });

  it('normalizes an omitted OUI vendor without discarding other lookup results', async () => {
    vi.stubGlobal('fetch', vi.fn().mockResolvedValue(jsonResponse({
      entries: [
        { mac: 'AA:BB:CC:00:00:01', vendor: 'Example Networks' },
        { mac: '00:11:22:33:44:55' },
      ],
    })));

    await expect(fetchOuiEntries(['AA:BB:CC:00:00:01', '00:11:22:33:44:55']))
      .resolves.toEqual([
        { mac: 'AA:BB:CC:00:00:01', vendor: 'Example Networks' },
        { mac: '00:11:22:33:44:55', vendor: null },
      ]);
  });

  it('rejects successful responses that do not match their runtime schema', async () => {
    vi.stubGlobal('fetch', vi.fn().mockResolvedValue(jsonResponse({ status: 'ok', version: 12 })));
    await expect(fetchHealth()).rejects.toBeInstanceOf(ApiSchemaError);
  });
});

describe('authentication schemas', () => {
  it('creates the first administrator without broadcasting an invalid setup token as session expiry', async () => {
    const user = {
      username: 'admin',
      display_name: 'Local administrator',
      role: 'admin',
      session_kind: 'standard',
      auth_method: 'password',
      provider_name: null,
      capabilities: ['read', 'configure', 'manage_devices', 'manage_sessions'],
    };
    const fetchMock = vi.fn()
      .mockResolvedValueOnce(errorResponse(401, 'invalid_setup_token'))
      .mockResolvedValueOnce(jsonResponse(user, 201));
    vi.stubGlobal('fetch', fetchMock);
    const listener = vi.fn();
    window.addEventListener(API_UNAUTHORIZED_EVENT, listener);

    await expect(setupAdmin('invalid', 'admin', 'correct-horse-battery'))
      .rejects.toMatchObject({ status: 401, detail: { code: 'invalid_setup_token' } });
    await expect(setupAdmin('a'.repeat(43), 'admin', 'correct-horse-battery'))
      .resolves.toEqual(user);

    expect(listener).not.toHaveBeenCalled();
    const [url, options] = fetchMock.mock.calls[1] as [string, RequestInit];
    expect(url).toBe('/api/auth/setup');
    expect(options.method).toBe('POST');
    expect(JSON.parse(options.body as string)).toEqual({
      token: 'a'.repeat(43),
      username: 'admin',
      password: 'correct-horse-battery',
    });
    window.removeEventListener(API_UNAUTHORIZED_EVENT, listener);
  });

  it('parses the public OIDC status without exposing provider configuration', async () => {
    vi.stubGlobal('fetch', vi.fn().mockResolvedValue(jsonResponse({
      setup_required: false,
      authenticated: false,
      oidc: { provider_name: 'Example Identity', available: true },
    })));

    await expect(fetchAuthStatus()).resolves.toEqual({
      setup_required: false,
      authenticated: false,
      oidc: { provider_name: 'Example Identity', available: true },
    });
  });

  it('rejects malformed OIDC availability and authentication methods', async () => {
    const fetchMock = vi.fn()
      .mockResolvedValueOnce(jsonResponse({
        setup_required: false,
        authenticated: false,
        oidc: { provider_name: 'Example Identity', available: 'yes' },
      }))
      .mockResolvedValueOnce(jsonResponse({
        username: 'admin',
        display_name: 'Administrator',
        role: 'admin',
        session_kind: 'standard',
        auth_method: 'saml',
        provider_name: null,
        capabilities: ['read'],
      }));
    vi.stubGlobal('fetch', fetchMock);

    await expect(fetchAuthStatus()).rejects.toBeInstanceOf(ApiSchemaError);
    await expect(fetchMe()).rejects.toBeInstanceOf(ApiSchemaError);
  });

  it('parses identity and authentication source for users and sessions', async () => {
    const identity = {
      username: 'alice@example.test',
      display_name: 'Alice Example',
      role: 'admin',
      session_kind: 'standard',
      auth_method: 'oidc',
      provider_name: 'Example Identity',
    };
    const fetchMock = vi.fn()
      .mockResolvedValueOnce(jsonResponse({
        ...identity,
        capabilities: ['read', 'manage_sessions'],
      }))
      .mockResolvedValueOnce(jsonResponse({
        sessions: [{
          id: 'session-1',
          ...identity,
          label: null,
          created_at: 1,
          last_seen_at: 2,
          expires_at: 3,
          active: true,
        }],
      }));
    vi.stubGlobal('fetch', fetchMock);

    await expect(fetchMe()).resolves.toEqual({
      ...identity,
      capabilities: ['read', 'manage_sessions'],
    });
    await expect(fetchSessions()).resolves.toEqual([expect.objectContaining(identity)]);
  });
});

describe('configuration revisions', () => {
  it('parses service config strictly and serializes writes with the latest revision', async () => {
    const fetchMock = vi.fn()
      .mockResolvedValueOnce(jsonResponse(configFixture(3)))
      .mockResolvedValueOnce(jsonResponse({ saved: ['theme'], requires_restart: [], revision: 4 }))
      .mockResolvedValueOnce(jsonResponse({ saved: ['probe_interval_secs'], requires_restart: [], revision: 5 }));
    vi.stubGlobal('fetch', fetchMock);

    const config = await fetchServiceConfig();
    expect(config.probe_interval_secs).toBe(60);
    const first = updateServiceConfig({ theme: 'dark' });
    const second = updateServiceConfig({ probe_interval_secs: 120 });
    await Promise.all([first, second]);

    const firstBody = JSON.parse(String((fetchMock.mock.calls[1][1] as RequestInit).body));
    const secondBody = JSON.parse(String((fetchMock.mock.calls[2][1] as RequestInit).body));
    expect(firstBody.expected_revision).toBe(3);
    expect(secondBody.expected_revision).toBe(4);
    expect('router_host' in firstBody).toBe(false);
  });

  it('omits device fields from the service configuration', async () => {
    vi.stubGlobal('fetch', vi.fn().mockResolvedValue(jsonResponse({
      ...configFixture(1),
      router_host: '192.168.88.1',
      poll_interval_secs: 3,
    })));
    const config = await fetchServiceConfig();
    expect('router_host' in config).toBe(false);
    expect('poll_interval_secs' in config).toBe(false);
  });

  it('reloads after a conflict without retrying the mutation', async () => {
    const fetchMock = vi.fn()
      .mockResolvedValueOnce(jsonResponse(configFixture(8)))
      .mockResolvedValueOnce(errorResponse(409, 'conflict'))
      .mockResolvedValueOnce(jsonResponse(configFixture(9)));
    vi.stubGlobal('fetch', fetchMock);
    await fetchServiceConfig();

    await expect(updateServiceConfig({ theme: 'dark' })).rejects.toBeInstanceOf(ApiError);

    expect(fetchMock).toHaveBeenCalledTimes(3);
    expect(fetchMock.mock.calls.filter(([, init]) => (init as RequestInit).method === 'PUT')).toHaveLength(1);
  });

  it('rejects mutations queued before a conflict without sending them', async () => {
    const conflict = deferred<Response>();
    const fetchMock = vi.fn()
      .mockResolvedValueOnce(jsonResponse(configFixture(8)))
      .mockReturnValueOnce(conflict.promise)
      .mockResolvedValueOnce(jsonResponse(configFixture(9)));
    vi.stubGlobal('fetch', fetchMock);
    await fetchServiceConfig();

    const first = updateServiceConfig({ theme: 'dark' });
    const queuedBeforeConflict = updateServiceConfig({ probe_interval_secs: 120 });
    await Promise.resolve();
    expect(fetchMock).toHaveBeenCalledTimes(2);

    conflict.resolve(errorResponse(409, 'conflict'));
    await expect(first).rejects.toMatchObject({ status: 409 });
    await expect(queuedBeforeConflict).rejects.toMatchObject({
      status: 409,
      detail: { code: 'stale_config_mutation' },
    });

    const putCalls = fetchMock.mock.calls.filter(([, init]) => (init as RequestInit).method === 'PUT');
    expect(putCalls).toHaveLength(1);
    expect(fetchMock).toHaveBeenCalledTimes(3);
  });
});

describe('managed devices', () => {
  it('lists managed devices as a bare array with strict readiness parsing', async () => {
    const fetchMock = vi.fn().mockResolvedValue(
      jsonResponse([deviceSummaryFixture('device-a'), deviceSummaryFixture('device-b', 2, true)]),
    );
    vi.stubGlobal('fetch', fetchMock);

    const devices = await listManagedDevices();
    expect(devices.map(device => device.device_id)).toEqual(['device-a', 'device-b']);
    expect(devices[0].readiness?.state).toBe('degraded');
    expect(devices[1].onboarding_complete).toBe(true);
    expect(devices[0]).not.toHaveProperty('current');
  });

  it('seeds the device revision from registration and updates with that revision', async () => {
    const fetchMock = vi.fn()
      .mockResolvedValueOnce(jsonResponse(deviceSummaryFixture('device-a', 0)))
      .mockResolvedValueOnce(jsonResponse({ saved: ['wizard_completed'], requires_restart: [], revision: 1 }));
    vi.stubGlobal('fetch', fetchMock);

    const registered = await registerManagedDevice({
      router_host: '192.168.88.1',
      router_port: 443,
      router_scheme: 'https',
      router_username: 'admin',
      router_password: 'secret',
      accept_invalid_certs: false,
      poll_interval_secs: 3,
    });
    await updateManagedDeviceConfig(registered.device_id, { wizard_completed: true });

    const [postUrl, postInit] = fetchMock.mock.calls[0] as [string, RequestInit];
    expect(postUrl).toBe('/api/managed-devices');
    expect(postInit.method).toBe('POST');
    const [putUrl, putInit] = fetchMock.mock.calls[1] as [string, RequestInit];
    expect(putUrl).toBe('/api/managed-devices/device-a/config');
    expect(JSON.parse(String(putInit.body))).toEqual({
      wizard_completed: true,
      expected_revision: 0,
    });
  });

  it('keeps one revision queue per device and refreshes only the conflicted device', async () => {
    const fetchMock = vi.fn()
      .mockResolvedValueOnce(jsonResponse(deviceConfigFixture('device-a', 1)))
      .mockResolvedValueOnce(jsonResponse(deviceConfigFixture('device-b', 5)))
      .mockResolvedValueOnce(errorResponse(409, 'conflict'))
      .mockResolvedValueOnce(jsonResponse(deviceConfigFixture('device-a', 2)))
      .mockResolvedValueOnce(jsonResponse({ saved: ['display_name'], requires_restart: [], revision: 6 }));
    vi.stubGlobal('fetch', fetchMock);
    await fetchManagedDeviceConfig('device-a');
    await fetchManagedDeviceConfig('device-b');

    await expect(
      updateManagedDeviceConfig('device-a', { display_name: 'A' }),
    ).rejects.toMatchObject({ status: 409 });

    const calls = fetchMock.mock.calls.map(([url]) => url);
    expect(calls.slice(2)).toEqual([
      '/api/managed-devices/device-a/config',
      '/api/managed-devices/device-a/config',
    ]);

    await updateManagedDeviceConfig('device-b', { display_name: 'B' });
    const put = fetchMock.mock.calls[fetchMock.mock.calls.length - 1] as [string, RequestInit];
    expect(put[0]).toBe('/api/managed-devices/device-b/config');
    expect(JSON.parse(String(put[1].body)).expected_revision).toBe(5);
  });

  it('parses managed and deleted detail and classifies unavailable devices', async () => {
    const fetchMock = vi.fn()
      .mockResolvedValueOnce(jsonResponse(deviceSummaryFixture('device-a', 2, true)))
      .mockResolvedValueOnce(jsonResponse({
        ...deviceSummaryFixture('device-gone'),
        lifecycle: 'deleted',
        deleted_at_ms: 1_700_000_000_000,
        readiness: null,
      }))
      .mockResolvedValueOnce(errorResponse(404, 'not_found'))
      .mockResolvedValueOnce(errorResponse(409, 'not_managed'));
    vi.stubGlobal('fetch', fetchMock);

    await expect(fetchManagedDevice('device-a')).resolves.toMatchObject({
      device_id: 'device-a',
      lifecycle: 'managed',
      onboarding_complete: true,
    });
    await expect(fetchManagedDevice('device-gone')).resolves.toMatchObject({
      lifecycle: 'deleted',
      deleted_at_ms: 1_700_000_000_000,
      readiness: null,
    });
    await expect(fetchManagedDevice('device-absent')).rejects.toMatchObject({ status: 404 });
    await expect(fetchManagedDevice('device-history')).rejects.toMatchObject({
      status: 409,
      detail: { code: 'not_managed' },
    });
    expect(fetchMock.mock.calls.map(([url]) => url)).toEqual([
      '/api/managed-devices/device-a',
      '/api/managed-devices/device-gone',
      '/api/managed-devices/device-absent',
      '/api/managed-devices/device-history',
    ]);
  });

  it('deletes one device by encoded id and accepts the empty 204 body', async () => {
    const fetchMock = vi.fn().mockResolvedValue(new Response(null, { status: 204 }));
    vi.stubGlobal('fetch', fetchMock);
    document.cookie = '__Host-routerview_csrf=csrf-token; Secure; Path=/';

    await expect(deleteManagedDevice('device/a')).resolves.toBeUndefined();

    const [url, init] = fetchMock.mock.calls[0] as [string, RequestInit];
    expect(url).toBe('/api/managed-devices/device%2Fa');
    expect(init.method).toBe('DELETE');
    expect((init.headers as Headers).get('X-CSRF-Token')).toBe('csrf-token');
  });

  it('propagates a delete failure without claiming success', async () => {
    vi.stubGlobal('fetch', vi.fn().mockResolvedValue(
      errorResponse(503, 'device_drain_failed'),
    ));

    await expect(deleteManagedDevice('device-a')).rejects.toMatchObject({
      status: 503,
      detail: { code: 'device_drain_failed' },
    });
  });

  it('posts explicit drafts and saved-connection tests', async () => {
    const fetchMock = vi.fn()
      .mockResolvedValueOnce(jsonResponse({ success: true, model: 'RB5009' }))
      .mockResolvedValueOnce(jsonResponse({ success: false, error: 'unreachable' }));
    vi.stubGlobal('fetch', fetchMock);

    await expect(testManagedDeviceDraft({
      router_host: '192.168.88.1',
      router_port: 443,
      router_scheme: 'https',
      router_username: 'admin',
      router_password: 'secret',
      accept_invalid_certs: false,
    })).resolves.toEqual({ success: true, model: 'RB5009' });
    await expect(testManagedDeviceSaved('device-a')).resolves.toEqual({
      success: false,
      error: 'unreachable',
    });

    const [draftUrl, draftInit] = fetchMock.mock.calls[0] as [string, RequestInit];
    expect(draftUrl).toBe('/api/managed-devices/test-connection');
    expect(JSON.parse(String(draftInit.body)).router_host).toBe('192.168.88.1');
    const [savedUrl, savedInit] = fetchMock.mock.calls[1] as [string, RequestInit];
    expect(savedUrl).toBe('/api/managed-devices/device-a/test-connection');
    expect(JSON.parse(String(savedInit.body))).toEqual({});
  });
});

describe('traffic v4 schema', () => {
  const trafficV4Fixture = () => ({
    schema_version: 4,
    router: {
      id: 'router-uuid',
      hardware_identity: 'serial-1',
      fallback_target: '192.168.88.1',
      identity_source: 'hardware',
      first_seen_at_ms: 10,
      last_seen_at_ms: 20,
      lifecycle: 'managed',
      deleted_at_ms: null,
    },
    interface: {
      id: '*2',
      name: 'ether1',
      kind: 'wan',
      hardware_id: '*2',
      aggregate: false,
      first_seen_at_ms: 11,
      last_seen_at_ms: 20,
    },
    wan_interfaces: [{
      id: '*2',
      name: 'ether1',
      kind: 'wan',
      hardware_id: '*2',
      aggregate: false,
      first_seen_at_ms: 11,
      last_seen_at_ms: 20,
    }],
    wan_names: ['ether1'],
    points: [{
      timestamp_ms: 1_000,
      started_at_ms: 1_000,
      ended_at_ms: 2_000,
      duration_ms: 900,
      download_bps: 80,
      upload_bps: 40,
      download_bytes: '9',
      upload_bytes: '5',
      exact_download_bytes: '8',
      exact_upload_bytes: '4',
      estimated_download_bytes: '1',
      estimated_upload_bytes: '1',
      exact_duration_ms: 800,
      estimated_duration_ms: 100,
      sample_count: 2,
      estimated: true,
      complete: false,
      wan_name: 'ether1',
    }],
    totals: {
      download_bytes: '9',
      upload_bytes: '5',
      exact_download_bytes: '8',
      exact_upload_bytes: '4',
      estimated_download_bytes: '1',
      estimated_upload_bytes: '1',
      estimated: true,
      complete: false,
      coverage_ratio: 0.9,
    },
    coverage: {
      requested_duration_ms: 1_000,
      exact_duration_ms: 800,
      estimated_duration_ms: 100,
      covered_duration_ms: 900,
      completeness: 0.9,
      gap_count: 1,
    },
    bucket_size_ms: 1_000,
    interval_secs: 1,
  });

  it('parses canonical metadata and queries a stable interface id', async () => {
    const fetchMock = vi.fn().mockResolvedValue(jsonResponse(trafficV4Fixture()));
    vi.stubGlobal('fetch', fetchMock);

    const response = await fetchTrafficHistory(100, 200, {
      routerId: 'router-uuid',
      interfaceId: '*2',
    });

    expect(fetchMock.mock.calls[0][0]).toBe(
      '/api/traffic?start=100&end=200&router_id=router-uuid&interface_id=*2',
    );
    expect(response.schema_version).toBe(4);
    expect(response.router?.id).toBe('router-uuid');
    expect(response.interface?.id).toBe('*2');
    expect(response.wan_interfaces?.[0]?.id).toBe('*2');
    expect(response.coverage).toEqual(expect.objectContaining({
      exact_duration_ms: 800,
      estimated_duration_ms: 100,
      gap_count: 1,
    }));
    expect(response.points[0]).toEqual(expect.objectContaining({
      exact_download_bytes: '8',
      estimated_download_bytes: '1',
      exact_duration_ms: 800,
      estimated_duration_ms: 100,
    }));
  });

  it('parses lifecycle metadata and never invents a default traffic device', async () => {
    const fetchMock = vi.fn().mockResolvedValue(jsonResponse({
      current_router_id: null,
      routers: [
        {
          router: {
            id: 'router-a',
            hardware_identity: null,
            fallback_target: '192.168.88.1',
            identity_source: 'fallback',
            first_seen_at_ms: 1,
            last_seen_at_ms: 2,
            lifecycle: 'deleted',
            deleted_at_ms: 3,
          },
          wan_interfaces: [],
        },
      ],
    }));
    vi.stubGlobal('fetch', fetchMock);

    const sources = await fetchTrafficRouters();

    expect(fetchMock.mock.calls[0][0]).toBe('/api/traffic/routers');
    expect(sources.current_router_id).toBeNull();
    expect(sources.routers[0].router.lifecycle).toBe('deleted');
    expect(sources.routers[0].router.deleted_at_ms).toBe(3);
  });

  it('rejects an unknown router lifecycle value', async () => {
    vi.stubGlobal('fetch', vi.fn().mockResolvedValue(jsonResponse({
      current_router_id: null,
      routers: [{
        router: {
          id: 'router-a',
          hardware_identity: null,
          fallback_target: '192.168.88.1',
          identity_source: 'fallback',
          first_seen_at_ms: 1,
          last_seen_at_ms: 2,
          lifecycle: 'unknown',
          deleted_at_ms: null,
        },
        wan_interfaces: [],
      }],
    })));

    await expect(fetchTrafficRouters()).rejects.toBeInstanceOf(ApiSchemaError);
  });

  it('scopes override reads and writes to one device and forwards abort signals', async () => {
    const fetchMock = vi.fn().mockImplementation(async () => jsonResponse([]));
    vi.stubGlobal('fetch', fetchMock);
    const controller = new AbortController();

    await fetchDeviceOverrides('device-a', controller.signal);
    await updateDeviceOverride(
      'device-a',
      'aa:bb:cc:dd:ee:ff',
      { custom_name: 'AP' },
      controller.signal,
    );

    const [getUrl, getInit] = fetchMock.mock.calls[0] as [string, RequestInit];
    expect(getUrl).toBe('/api/devices?device_id=device-a');
    expect(getInit.signal).toBeInstanceOf(AbortSignal);
    const [putUrl, putInit] = fetchMock.mock.calls[1] as [string, RequestInit];
    expect(putUrl).toBe('/api/devices/aa%3Abb%3Acc%3Add%3Aee%3Aff?device_id=device-a');
    expect(putInit.method).toBe('PUT');
    expect(putInit.signal).toBeInstanceOf(AbortSignal);
    expect(JSON.parse(String(putInit.body))).toEqual({ custom_name: 'AP' });
  });

  it('propagates an override read abort to the underlying request', async () => {
    const { promise } = deferred<Response>();
    const fetchMock = vi.fn().mockReturnValue(promise);
    vi.stubGlobal('fetch', fetchMock);
    const controller = new AbortController();

    const request = fetchDeviceOverrides('device-a', controller.signal);
    request.catch(() => undefined);
    await Promise.resolve();
    const [, init] = fetchMock.mock.calls[0] as [string, RequestInit];
    const requestSignal = init.signal as AbortSignal;
    expect(requestSignal.aborted).toBe(false);

    controller.abort();

    expect(requestSignal.aborted).toBe(true);
  });

  it('rejects a schema-versioned response with missing canonical metadata', async () => {
    const fixture = trafficV4Fixture();
    const invalid = { ...fixture, coverage: undefined };
    vi.stubGlobal('fetch', vi.fn().mockResolvedValue(jsonResponse(invalid)));

    await expect(fetchTrafficHistory(100, 200, { routerId: 'router-uuid' }))
      .rejects.toBeInstanceOf(ApiSchemaError);
  });
});

describe('device configuration isolation', () => {
  async function settleMicrotasks(depth = 6): Promise<void> {
    for (let step = 0; step < depth; step++) await Promise.resolve();
  }

  const putCalls = (fetchMock: ReturnType<typeof vi.fn>) =>
    fetchMock.mock.calls.filter(([, init]) => (init as RequestInit).method === 'PUT');

  it('serializes queued device mutations and advances only their own revision', async () => {
    const firstPut = deferred<Response>();
    const fetchMock = vi.fn()
      .mockResolvedValueOnce(jsonResponse(deviceConfigFixture('device-a', 1)))
      .mockImplementationOnce(() => firstPut.promise)
      .mockResolvedValueOnce(jsonResponse({ saved: ['display_name'], requires_restart: [], revision: 3 }));
    vi.stubGlobal('fetch', fetchMock);
    await fetchManagedDeviceConfig('device-a');

    const first = updateManagedDeviceConfig('device-a', { display_name: 'A1' });
    const second = updateManagedDeviceConfig('device-a', { display_name: 'A2' });
    await settleMicrotasks();
    expect(putCalls(fetchMock)).toHaveLength(1);

    firstPut.resolve(jsonResponse({ saved: ['display_name'], requires_restart: [], revision: 3 }));
    await expect(first).resolves.toMatchObject({ revision: 3 });
    await expect(second).resolves.toMatchObject({ revision: 3 });

    const puts = putCalls(fetchMock);
    expect(puts).toHaveLength(2);
    expect(JSON.parse(String((puts[1][1] as RequestInit).body))).toEqual({
      display_name: 'A2',
      expected_revision: 3,
    });
  });

  it('runs a blocked device mutation without blocking another device', async () => {
    const blockedPut = deferred<Response>();
    const fetchMock = vi.fn()
      .mockResolvedValueOnce(jsonResponse(deviceConfigFixture('device-a', 1)))
      .mockResolvedValueOnce(jsonResponse(deviceConfigFixture('device-b', 4)))
      .mockImplementationOnce(() => blockedPut.promise)
      .mockResolvedValueOnce(jsonResponse({ saved: ['display_name'], requires_restart: [], revision: 5 }));
    vi.stubGlobal('fetch', fetchMock);
    await fetchManagedDeviceConfig('device-a');
    await fetchManagedDeviceConfig('device-b');

    const blocked = updateManagedDeviceConfig('device-a', { display_name: 'A' });
    await settleMicrotasks();
    const independent = updateManagedDeviceConfig('device-b', { display_name: 'B' });
    await expect(independent).resolves.toMatchObject({ revision: 5 });

    const puts = putCalls(fetchMock);
    expect(puts.map(([url]) => url)).toEqual([
      '/api/managed-devices/device-a/config',
      '/api/managed-devices/device-b/config',
    ]);
    expect(JSON.parse(String((puts[1][1] as RequestInit).body)).expected_revision).toBe(4);

    blockedPut.resolve(jsonResponse({ saved: ['display_name'], requires_restart: [], revision: 2 }));
    await expect(blocked).resolves.toMatchObject({ revision: 2 });
  });

  it('rejects device mutations queued before a device conflict', async () => {
    const fetchMock = vi.fn()
      .mockResolvedValueOnce(jsonResponse(deviceConfigFixture('device-a', 1)))
      .mockResolvedValueOnce(errorResponse(409, 'conflict'))
      .mockResolvedValueOnce(jsonResponse(deviceConfigFixture('device-a', 2)));
    vi.stubGlobal('fetch', fetchMock);
    await fetchManagedDeviceConfig('device-a');

    const first = updateManagedDeviceConfig('device-a', { display_name: 'A1' });
    const queuedBeforeConflict = updateManagedDeviceConfig('device-a', { display_name: 'A2' });

    await expect(first).rejects.toMatchObject({ status: 409 });
    await expect(queuedBeforeConflict).rejects.toMatchObject({
      status: 409,
      detail: { code: 'stale_config_mutation' },
    });

    expect(putCalls(fetchMock)).toHaveLength(1);
    expect(fetchMock.mock.calls.map(([url]) => url)).toEqual([
      '/api/managed-devices/device-a/config',
      '/api/managed-devices/device-a/config',
      '/api/managed-devices/device-a/config',
    ]);
  });

  it('never regresses a device revision when an older read finishes after a newer write', async () => {
    const staleRead = deferred<Response>();
    const fetchMock = vi.fn()
      .mockResolvedValueOnce(jsonResponse(deviceConfigFixture('device-a', 1)))
      .mockImplementationOnce(() => staleRead.promise)
      .mockResolvedValueOnce(jsonResponse({ saved: ['display_name'], requires_restart: [], revision: 2 }))
      .mockResolvedValueOnce(jsonResponse({ saved: ['display_name'], requires_restart: [], revision: 3 }));
    vi.stubGlobal('fetch', fetchMock);
    await fetchManagedDeviceConfig('device-a');

    const stale = fetchManagedDeviceConfig('device-a');
    await settleMicrotasks();
    await expect(
      updateManagedDeviceConfig('device-a', { display_name: 'A' }),
    ).resolves.toMatchObject({ revision: 2 });

    staleRead.resolve(jsonResponse(deviceConfigFixture('device-a', 1)));
    await expect(stale).resolves.toMatchObject({ revision: 1 });

    await updateManagedDeviceConfig('device-a', { display_name: 'B' });
    const puts = putCalls(fetchMock);
    expect(puts).toHaveLength(2);
    expect(JSON.parse(String((puts[1][1] as RequestInit).body)).expected_revision).toBe(2);
  });

  it('keeps a late in-flight write bound to its captured device after queued-edit invalidation', async () => {
    const blockedPut = deferred<Response>();
    const fetchMock = vi.fn()
      .mockResolvedValueOnce(jsonResponse(deviceConfigFixture('device-a', 1)))
      .mockResolvedValueOnce(jsonResponse(deviceConfigFixture('device-b', 4)))
      .mockImplementationOnce(() => blockedPut.promise);
    vi.stubGlobal('fetch', fetchMock);
    await fetchManagedDeviceConfig('device-a');
    await fetchManagedDeviceConfig('device-b');

    const inFlight = updateManagedDeviceConfig('device-a', { display_name: 'A1' });
    await settleMicrotasks();
    const queued = updateManagedDeviceConfig('device-a', { display_name: 'A2' });
    invalidateQueuedManagedDeviceConfig('device-a');

    blockedPut.resolve(jsonResponse({ saved: ['display_name'], requires_restart: [], revision: 2 }));
    await expect(inFlight).resolves.toMatchObject({ revision: 2 });
    await expect(queued).rejects.toMatchObject({
      status: 409,
      detail: { code: 'stale_config_mutation' },
    });

    expect(putCalls(fetchMock)).toHaveLength(1);
    expect(fetchMock.mock.calls.map(([url]) => url)).toEqual([
      '/api/managed-devices/device-a/config',
      '/api/managed-devices/device-b/config',
      '/api/managed-devices/device-a/config',
    ]);
  });

  it('invalidates queued and future mutations when a device is deleted', async () => {
    const blockedPut = deferred<Response>();
    const fetchMock = vi.fn()
      .mockResolvedValueOnce(jsonResponse(deviceConfigFixture('device-a', 1)))
      .mockImplementationOnce(() => blockedPut.promise);
    vi.stubGlobal('fetch', fetchMock);
    await fetchManagedDeviceConfig('device-a');

    const inFlight = updateManagedDeviceConfig('device-a', { display_name: 'A1' });
    await settleMicrotasks();
    const queued = updateManagedDeviceConfig('device-a', { display_name: 'A2' });
    invalidateManagedDeviceConfig('device-a');

    blockedPut.resolve(jsonResponse({ saved: ['display_name'], requires_restart: [], revision: 2 }));
    await expect(inFlight).resolves.toMatchObject({ revision: 2 });
    await expect(queued).rejects.toMatchObject({
      status: 409,
      detail: { code: 'stale_config_mutation' },
    });

    const callsBefore = fetchMock.mock.calls.length;
    await expect(
      updateManagedDeviceConfig('device-a', { display_name: 'A3' }),
    ).rejects.toMatchObject({ status: 409, detail: { code: 'device_config_invalidated' } });
    await expect(fetchManagedDeviceConfig('device-a')).rejects.toMatchObject({
      status: 409,
      detail: { code: 'device_config_invalidated' },
    });
    expect(fetchMock).toHaveBeenCalledTimes(callsBefore);
  });

  it('does not recreate evicted device state from a late read after deletion', async () => {
    const lateRead = deferred<Response>();
    const fetchMock = vi.fn().mockImplementationOnce(() => lateRead.promise);
    vi.stubGlobal('fetch', fetchMock);

    const pending = fetchManagedDeviceConfig('device-a');
    await settleMicrotasks();
    invalidateManagedDeviceConfig('device-a');
    lateRead.resolve(jsonResponse(deviceConfigFixture('device-a', 5)));
    await expect(pending).resolves.toMatchObject({ revision: 5 });

    const callsBefore = fetchMock.mock.calls.length;
    await expect(
      updateManagedDeviceConfig('device-a', { display_name: 'A' }),
    ).rejects.toMatchObject({ detail: { code: 'device_config_invalidated' } });
    expect(fetchMock).toHaveBeenCalledTimes(callsBefore);
  });

  it('resetConfigState clears every configuration session without regressing a later fetch', async () => {
    const blockedPut = deferred<Response>();
    const fetchMock = vi.fn()
      .mockResolvedValueOnce(jsonResponse(configFixture(8)))
      .mockResolvedValueOnce(jsonResponse(deviceConfigFixture('device-a', 1)))
      .mockImplementationOnce(() => blockedPut.promise)
      .mockResolvedValueOnce(jsonResponse(deviceConfigFixture('device-a', 6)))
      .mockResolvedValueOnce(jsonResponse({ saved: ['display_name'], requires_restart: [], revision: 7 }));
    vi.stubGlobal('fetch', fetchMock);
    await fetchServiceConfig();
    await fetchManagedDeviceConfig('device-a');

    const inFlight = updateManagedDeviceConfig('device-a', { display_name: 'A1' });
    await settleMicrotasks();
    const queued = updateManagedDeviceConfig('device-a', { display_name: 'A2' });
    resetConfigState();

    blockedPut.resolve(jsonResponse({ saved: ['display_name'], requires_restart: [], revision: 2 }));
    await expect(inFlight).resolves.toMatchObject({ revision: 2 });
    await expect(queued).rejects.toMatchObject({
      status: 409,
      detail: { code: 'stale_config_mutation' },
    });

    await expect(fetchManagedDeviceConfig('device-a')).resolves.toMatchObject({ revision: 6 });
    await updateManagedDeviceConfig('device-a', { display_name: 'B' });
    const puts = putCalls(fetchMock);
    expect(puts).toHaveLength(2);
    expect(JSON.parse(String((puts[1][1] as RequestInit).body)).expected_revision).toBe(6);
  });

  it('does not dispatch an edit after its initial revision read crosses a session reset', async () => {
    const initial = deferred<Response>();
    const fetchMock = vi.fn().mockReturnValueOnce(initial.promise);
    vi.stubGlobal('fetch', fetchMock);
    const edit = updateServiceConfig({ theme: 'dark' });
    await Promise.resolve();
    resetConfigState();
    initial.resolve(jsonResponse(configFixture(8)));
    await expect(edit).rejects.toMatchObject({ detail: { code: 'stale_config_mutation' } });
    expect(putCalls(fetchMock)).toHaveLength(0);
  });

  it('keeps service configuration revisions independent of device invalidation', async () => {
    const fetchMock = vi.fn()
      .mockResolvedValueOnce(jsonResponse(configFixture(8)))
      .mockResolvedValueOnce(jsonResponse(deviceConfigFixture('device-a', 1)))
      .mockResolvedValueOnce(jsonResponse({ saved: ['theme'], requires_restart: [], revision: 9 }));
    vi.stubGlobal('fetch', fetchMock);
    await fetchServiceConfig();
    await fetchManagedDeviceConfig('device-a');

    invalidateManagedDeviceConfig('device-a');
    const callsBefore = fetchMock.mock.calls.length;
    await expect(updateServiceConfig({ theme: 'dark' })).resolves.toMatchObject({ revision: 9 });

    expect(fetchMock).toHaveBeenCalledTimes(callsBefore + 1);
    const [url, init] = fetchMock.mock.calls[callsBefore] as [string, RequestInit];
    expect(url).toBe('/api/config');
    expect(JSON.parse(String(init.body)).expected_revision).toBe(8);
  });

  it('sends each queued mutation to its explicit device endpoint', async () => {
    const fetchMock = vi.fn()
      .mockResolvedValueOnce(jsonResponse(deviceConfigFixture('device-a', 1)))
      .mockResolvedValueOnce(jsonResponse(deviceConfigFixture('device-b', 4)))
      .mockResolvedValueOnce(jsonResponse({ saved: ['display_name'], requires_restart: [], revision: 2 }))
      .mockResolvedValueOnce(jsonResponse({ saved: ['display_name'], requires_restart: [], revision: 5 }));
    vi.stubGlobal('fetch', fetchMock);
    await fetchManagedDeviceConfig('device-a');
    await fetchManagedDeviceConfig('device-b');

    await Promise.all([
      updateManagedDeviceConfig('device-a', { display_name: 'A' }),
      updateManagedDeviceConfig('device-b', { display_name: 'B' }),
    ]);

    const puts = putCalls(fetchMock);
    expect(puts.map(([url]) => url)).toEqual([
      '/api/managed-devices/device-a/config',
      '/api/managed-devices/device-b/config',
    ]);
    expect(JSON.parse(String((puts[0][1] as RequestInit).body))).toEqual({
      display_name: 'A',
      expected_revision: 1,
    });
    expect(JSON.parse(String((puts[1][1] as RequestInit).body))).toEqual({
      display_name: 'B',
      expected_revision: 4,
    });
  });
});
