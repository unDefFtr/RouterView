import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createPinia, setActivePinia } from 'pinia';
import { __resetApiStateForTests, createPairing, listWorkspaces } from './index';
import type { AuthUser, WorkspaceSummary } from './index';
import { useAuthStore } from '@/stores/auth';
import { useWorkspaceRegistryStore } from '@/stores/workspaceRegistry';
import { deferred } from '@/test/deferred';

function json(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), { status, headers: { 'Content-Type': 'application/json' } });
}
function user(username: string): AuthUser {
  return { username, display_name: username, role: 'admin', session_kind: 'standard',
    auth_method: 'password', provider_name: null,
    capabilities: ['read', 'configure', 'manage_devices', 'manage_sessions'] };
}
function viewer(username: string): AuthUser {
  return { ...user(username), role: 'viewer', capabilities: ['read'] };
}
function loginCalls(): unknown[][] {
  return fetchMock.mock.calls.filter(([path]) => path === '/api/auth/login');
}
function workspace(id: string): WorkspaceSummary {
  return { workspace_id: id, name: id, description: null, revision: 0,
    device_count: 0, asset_count: 0, created_at_ms: 0, updated_at_ms: 0 };
}
function rejection(status = 401): Response {
  return json({ error: { code: status === 401 ? 'unauthorized' : 'forbidden',
    message: 'request denied', fields: {}, request_id: 'test' } }, status);
}

const fetchMock = vi.fn();
let auth = useAuthStore(createPinia());
beforeEach(() => {
  __resetApiStateForTests();
  setActivePinia(createPinia());
  auth = useAuthStore();
  auth.startUnauthorizedListener();
  fetchMock.mockReset();
  fetchMock.mockImplementation((path: string, options: RequestInit) => {
    if (path === '/api/auth/login') {
      return Promise.resolve(json(user(JSON.parse(options.body as string).username)));
    }
    if (path === '/api/auth/logout') return Promise.resolve(new Response(null, { status: 204 }));
    throw new Error(`Unexpected request: ${path}`);
  });
  vi.stubGlobal('fetch', fetchMock);
});
afterEach(() => {
  auth.stopUnauthorizedListener();
  vi.unstubAllGlobals();
});

describe('real transport and authentication lifecycle', () => {
  it.each([{ account: 'second-account' }, { account: 'same-account' }])(
    'ignores two S1 401s after logout and login as $account, but rejects both callers',
    async ({ account }) => {
      await auth.login('same-account', 'synthetic-password');
      const first = deferred<Response>();
      const second = deferred<Response>();
      fetchMock.mockReturnValueOnce(first.promise).mockReturnValueOnce(second.promise);
      const firstRejected = expect(listWorkspaces()).rejects.toMatchObject({ status: 401 });
      const secondRejected = expect(listWorkspaces()).rejects.toMatchObject({ status: 401 });
      await auth.logout();
      await auth.login(account, 'synthetic-password');
      first.resolve(rejection());
      second.resolve(rejection());
      await Promise.all([firstRejected, secondRejected]);
      expect(auth.authenticated).toBe(true);
      expect(auth.user?.username).toBe(account);
      expect(auth.lastInvalidation).toBeNull();
    },
  );

  it('expires the current S2 session through the shared unauthorized event', async () => {
    await auth.login('first', 'synthetic-password');
    await auth.logout();
    await auth.login('second', 'synthetic-password');
    fetchMock.mockResolvedValueOnce(rejection());
    await expect(listWorkspaces()).rejects.toMatchObject({ status: 401 });
    expect(auth.authenticated).toBe(false);
    expect(auth.user).toBeNull();
    expect(auth.lastInvalidation).toBe('http');
  });

  it('does not expire a current session on an ordinary 403', async () => {
    await auth.login('admin', 'synthetic-password');
    fetchMock.mockResolvedValueOnce(rejection(403));
    await expect(listWorkspaces()).rejects.toMatchObject({ status: 403 });
    expect(auth.authenticated).toBe(true);
    expect(auth.lastInvalidation).toBeNull();
  });

  it.each([{ account: 'second-account' }, { account: 'same-account' }])(
    'cannot apply a delayed S1 Workspace success to S2 ($account)',
    async ({ account }) => {
      await auth.login('same-account', 'synthetic-password');
      const registry = useWorkspaceRegistryStore();
      const old = deferred<Response>();
      fetchMock.mockReturnValueOnce(old.promise);
      const oldLoad = registry.load();
      await auth.logout();
      await auth.login(account, 'synthetic-password');
      fetchMock.mockResolvedValueOnce(json([workspace('new-session-workspace')]));
      await registry.load();
      await registry.resolveWorkspaceRoute('new-session-workspace');
      old.resolve(json([workspace('old-private-workspace')]));
      await oldLoad;
      expect(auth.authenticated).toBe(true);
      expect(registry.workspaces.map(item => item.workspace_id)).toEqual(['new-session-workspace']);
      expect(registry.currentWorkspace?.workspace_id).toBe('new-session-workspace');
    },
  );

  it('captures the session before waiting for a response body', async () => {
    await auth.login('first', 'synthetic-password');
    const body = deferred<string>();
    const response = rejection();
    response.text = () => body.promise;
    fetchMock.mockResolvedValueOnce(response);
    const rejected = expect(listWorkspaces()).rejects.toMatchObject({ status: 401 });
    await Promise.resolve();
    await auth.logout();
    await auth.login('second', 'synthetic-password');
    body.resolve(JSON.stringify({ error: { code: 'unauthorized', message: 'expired', fields: {}, request_id: '' } }));
    await rejected;
    expect(auth.user?.username).toBe('second');
    expect(auth.authenticated).toBe(true);
  });

  it('does not let pairing reauthentication invalidate a replacement session', async () => {
    await auth.login('first', 'synthetic-password');
    const response = deferred<Response>();
    fetchMock.mockReturnValueOnce(response.promise);
    const denied = expect(createPairing('synthetic', 'viewer', 'synthetic-password'))
      .rejects.toMatchObject({ status: 401 });
    await auth.logout();
    await auth.login('second', 'synthetic-password');
    response.resolve(rejection());
    await denied;
    expect(auth.user?.username).toBe('second');
    expect(auth.authenticated).toBe(true);
  });

  it('preserves current-session expiry through pairing status verification', async () => {
    await auth.login('first', 'synthetic-password');
    fetchMock.mockResolvedValueOnce(rejection()).mockResolvedValueOnce(json({
      setup_required: false, authenticated: false, oidc: null,
    }));
    await expect(createPairing('synthetic', 'viewer', 'synthetic-password'))
      .rejects.toMatchObject({ status: 401 });
    expect(auth.authenticated).toBe(false);
    expect(auth.lastInvalidation).toBe('http');
  });

  it('rejects an obsolete successful login without replacing the current identity', async () => {
    const first = deferred<Response>();
    const firstStarted = deferred<void>();
    fetchMock.mockImplementationOnce(() => {
      firstStarted.resolve();
      return first.promise;
    });
    const superseded = expect(auth.login('first', 'synthetic-password'))
      .rejects.toMatchObject({ name: 'AbortError' });
    await firstStarted.promise;
    const replacement = auth.login('second', 'synthetic-password');
    await Promise.resolve();
    expect(loginCalls()).toHaveLength(1);
    first.resolve(json(user('first')));
    await superseded;
    await replacement;
    expect(auth.user?.username).toBe('second');
  });

  it('settles a dispatched logout response before dispatching a newer login', async () => {
    await auth.login('first', 'synthetic-password');
    const logoutStarted = deferred<void>();
    const logoutResponse = deferred<Response>();
    fetchMock.mockImplementationOnce(() => {
      logoutStarted.resolve();
      return logoutResponse.promise;
    });

    const loggingOut = auth.logout();
    await logoutStarted.promise;
    const loggingIn = auth.login('second', 'synthetic-password');
    await Promise.resolve();
    expect(fetchMock).toHaveBeenCalledTimes(2);

    logoutResponse.resolve(new Response(null, { status: 204 }));
    await loggingOut;
    await loggingIn;

    expect(fetchMock).toHaveBeenCalledTimes(3);
    expect(fetchMock.mock.calls[2]?.[0]).toBe('/api/auth/login');
    expect(auth.user?.username).toBe('second');
    expect(auth.authenticated).toBe(true);
  });

  it('settles a dispatched pairing response before dispatching a newer admin login', async () => {
    await auth.login('administrator', 'synthetic-password');
    const pairingStarted = deferred<void>();
    const pairingResponse = deferred<Response>();
    fetchMock.mockImplementationOnce(() => {
      pairingStarted.resolve();
      return pairingResponse.promise;
    });

    const pairing = expect(auth.pair('synthetic-code'))
      .rejects.toMatchObject({ name: 'AbortError' });
    await pairingStarted.promise;
    const loggingIn = auth.login('administrator-two', 'synthetic-password');
    await Promise.resolve();
    expect(fetchMock).toHaveBeenCalledTimes(2);

    pairingResponse.resolve(json(viewer('viewer-session')));
    await pairing;
    await loggingIn;

    expect(fetchMock).toHaveBeenCalledTimes(3);
    expect(fetchMock.mock.calls[2]?.[0]).toBe('/api/auth/login');
    expect(auth.user?.username).toBe('administrator-two');
    expect(auth.user?.role).toBe('admin');
  });

  it('skips an older login that was superseded before dispatch', async () => {
    const first = expect(auth.login('first', 'synthetic-password'))
      .rejects.toMatchObject({ name: 'AbortError' });
    const second = auth.login('second', 'synthetic-password');
    await Promise.all([first, second]);

    expect(loginCalls()).toHaveLength(1);
    const request = loginCalls()[0]?.[1] as RequestInit;
    expect(JSON.parse(request.body as string).username).toBe('second');
    expect(auth.user?.username).toBe('second');
  });

  it('releases the ordering barrier after a failed logout', async () => {
    await auth.login('first', 'synthetic-password');
    fetchMock.mockRejectedValueOnce(new Error('offline'));

    const loggingOut = auth.logout();
    const loggingIn = auth.login('second', 'synthetic-password');
    await loggingOut;
    await loggingIn;

    expect(fetchMock).toHaveBeenCalledTimes(3);
    expect(fetchMock.mock.calls[2]?.[0]).toBe('/api/auth/login');
    expect(auth.user?.username).toBe('second');
  });

  it.each([200, 401])('ignores pairing expiry verification from an old session (status: %s)', async (status) => {
    await auth.login('first', 'synthetic-password');
    const verification = deferred<Response>();
    const verificationStarted = deferred<void>();
    fetchMock.mockResolvedValueOnce(rejection()).mockImplementationOnce(() => {
      verificationStarted.resolve();
      return verification.promise;
    });
    const denied = expect(createPairing('synthetic', 'viewer', 'synthetic-password'))
      .rejects.toMatchObject({ status: 401 });
    await verificationStarted.promise;
    await auth.logout();
    await auth.login('second', 'synthetic-password');
    verification.resolve(status === 401 ? rejection() : json({
      setup_required: false, authenticated: false, oidc: null,
    }));
    await denied;
    expect(auth.authenticated).toBe(true);
    expect(auth.user?.username).toBe('second');
    expect(auth.lastInvalidation).toBeNull();
  });
});
