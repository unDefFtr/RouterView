import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createPinia, setActivePinia } from 'pinia';
import { useAuthStore } from './auth';
import { deferred } from '@/test/deferred';
import type { AuthStatus, AuthUser } from '@/api';

const api = vi.hoisted(() => ({
  fetchAuthStatus: vi.fn(),
  fetchMe: vi.fn(),
  login: vi.fn(),
  logout: vi.fn(),
  pair: vi.fn(),
  setupAdmin: vi.fn(),
  generation: 0,
}));

vi.mock('@/api', () => ({
  API_UNAUTHORIZED_EVENT: 'routerview:unauthorized',
  getAuthenticationGeneration: () => api.generation,
  advanceAuthenticationGeneration: () => { api.generation += 1; return api.generation; },
  ...api,
}));

const admin: AuthUser = {
  username: 'admin',
  display_name: 'Local administrator',
  role: 'admin' as const,
  session_kind: 'standard',
  auth_method: 'password',
  provider_name: null,
  capabilities: ['read', 'configure', 'manage_devices', 'manage_sessions'],
};
const viewer: AuthUser = {
  username: 'admin',
  display_name: 'Hall display',
  role: 'viewer' as const,
  session_kind: 'fixed',
  auth_method: 'pairing',
  provider_name: null,
  capabilities: ['read'],
};

let store: ReturnType<typeof useAuthStore>;

beforeEach(() => {
  api.generation = 0;
  setActivePinia(createPinia());
  store = useAuthStore();
});

afterEach(() => store.stopUnauthorizedListener());

describe('auth store', () => {
  it('represents setup-required without requesting a protected identity', async () => {
    api.fetchAuthStatus.mockResolvedValue({ setup_required: true, authenticated: false, oidc: null });
    await store.initialize();
    expect(store.state).toBe('setup_required');
    expect(store.authenticated).toBe(false);
    expect(api.fetchMe).not.toHaveBeenCalled();
  });

  it('loads an authenticated viewer and enforces its capabilities', async () => {
    api.fetchAuthStatus.mockResolvedValue({
      setup_required: false,
      authenticated: true,
      oidc: { provider_name: 'Example Identity', available: true },
    });
    api.fetchMe.mockResolvedValue(viewer);
    await store.initialize();
    expect(store.authenticated).toBe(true);
    expect(store.can('read')).toBe(true);
    expect(store.can('manage_devices')).toBe(false);
    expect(store.isAdmin).toBe(false);
    expect(store.oidc).toEqual({ provider_name: 'Example Identity', available: true });
  });

  it('refreshes provider availability without changing the current session state', async () => {
    store.state = 'authenticated';
    store.user = admin;
    api.fetchAuthStatus.mockResolvedValue({
      setup_required: false,
      authenticated: true,
      oidc: { provider_name: 'Example Identity', available: false },
    });

    await store.refreshOidcStatus();

    expect(store.state).toBe('authenticated');
    expect(store.user).toEqual(admin);
    expect(store.oidc).toEqual({ provider_name: 'Example Identity', available: false });
  });

  it('adopts login and pairing responses as the current session', async () => {
    api.login.mockResolvedValue(admin);
    await store.login(' admin ', 'secret');
    expect(api.login).toHaveBeenCalledWith('admin', 'secret');
    expect(store.isAdmin).toBe(true);

    api.pair.mockResolvedValue(viewer);
    await store.pair(' pairing-code ');
    expect(api.pair).toHaveBeenCalledWith('pairing-code');
    expect(store.user?.role).toBe('viewer');
  });

  it('adopts the setup response and normalizes token and username inputs', async () => {
    api.setupAdmin.mockResolvedValue(admin);

    await store.setup(`  ${'a'.repeat(43)}  `, ' Admin ', 'correct-horse-battery');

    expect(api.setupAdmin).toHaveBeenCalledWith(
      'a'.repeat(43),
      'admin',
      'correct-horse-battery',
    );
    expect(store.user).toEqual(admin);
    expect(store.authenticated).toBe(true);
  });

  it('does not Unicode case-fold setup usernames', async () => {
    api.setupAdmin.mockResolvedValue(admin);

    await store.setup('a'.repeat(43), ' Kaa ', 'correct-horse-battery');

    expect(api.setupAdmin).toHaveBeenCalledWith(
      'a'.repeat(43),
      'Kaa',
      'correct-horse-battery',
    );
  });

  it('invalidates an active session when the central client reports a 401', () => {
    store.state = 'authenticated';
    store.user = admin;
    api.generation = 4;
    store.startUnauthorizedListener();
    window.dispatchEvent(new CustomEvent('routerview:unauthorized', { detail: { generation: 4 } }));
    expect(store.state).toBe('anonymous');
    expect(store.user).toBeNull();
    expect(store.lastInvalidation).toBe('http');
  });

  it('ignores a late refresh response after a replacement session', async () => {
    const status = deferred<{ setup_required: boolean; authenticated: boolean; oidc: null }>();
    api.fetchAuthStatus.mockReturnValueOnce(status.promise);
    const refresh = store.refresh();
    api.login.mockResolvedValueOnce(admin);
    await store.login('admin', 'synthetic-password');
    status.resolve({ setup_required: false, authenticated: false, oidc: null });
    await refresh;
    expect(store.user).toEqual(admin);
    expect(store.authenticated).toBe(true);
  });

  it.each([{ fails: false }, { fails: true }])('ignores an obsolete logout completion (fails: $fails)', async ({ fails }) => {
    const pending = deferred<void>();
    api.logout.mockReturnValueOnce(pending.promise);
    const logout = store.logout();
    api.login.mockResolvedValueOnce(admin);
    await store.login('admin', 'synthetic-password');
    if (fails) pending.reject(new Error('obsolete logout failed'));
    else pending.resolve();
    await logout;
    expect(store.user).toEqual(admin);
    expect(store.authenticated).toBe(true);
  });

  it('does not let an older initialize completion clear a replacement refresh', async () => {
    const older = deferred<AuthStatus>();
    const newer = deferred<AuthStatus>();
    api.fetchAuthStatus.mockReturnValueOnce(older.promise).mockReturnValueOnce(newer.promise);
    api.fetchMe.mockResolvedValueOnce(viewer);
    const initializing = store.initialize();
    const replacement = store.refresh();
    older.resolve({ setup_required: false, authenticated: false, oidc: null });
    await initializing;
    const joined = store.initialize();
    newer.resolve({ setup_required: false, authenticated: true, oidc: null });
    await Promise.all([replacement, joined]);
    expect(store.authenticated).toBe(true);
    expect(store.user).toEqual(viewer);
  });
});
