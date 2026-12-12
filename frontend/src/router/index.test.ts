import { beforeEach, describe, expect, it, vi } from 'vitest';
import { createPinia, setActivePinia } from 'pinia';
import type { RouteLocationNormalized } from 'vue-router';
import { authNavigationGuard } from './index';
import { useAuthStore } from '@/stores/auth';

const api = vi.hoisted(() => ({
  fetchAuthStatus: vi.fn(), fetchMe: vi.fn(),
  listManagedDevices: vi.fn(),
  login: vi.fn(), logout: vi.fn(), pair: vi.fn(), setupAdmin: vi.fn(),
}));

vi.mock('@/api', async (importOriginal) => ({
  ...await importOriginal<Record<string, unknown>>(),
  API_UNAUTHORIZED_EVENT: 'routerview:unauthorized',
  ...api,
}));

function route(
  name: string,
  meta: Record<string, unknown> = {},
  query: Record<string, unknown> = {},
): RouteLocationNormalized {
  return { name, meta, query, fullPath: `/${name}` } as unknown as RouteLocationNormalized;
}

function authenticateAs(role: 'admin' | 'viewer') {
  const auth = useAuthStore();
  auth.state = 'authenticated';
  auth.user = {
    username: 'admin', display_name: 'Local administrator', role,
    session_kind: 'standard', auth_method: 'password', provider_name: null,
    capabilities: role === 'admin'
      ? ['read', 'configure', 'manage_devices', 'manage_sessions']
      : ['read'],
  };
  return auth;
}

beforeEach(() => {
  setActivePinia(createPinia());
  for (const mock of Object.values(api)) mock.mockReset();
  api.listManagedDevices.mockResolvedValue([]);
});

describe('authentication navigation guard', () => {
  it('sends setup-required installations only to the setup form', async () => {
    const auth = useAuthStore();
    auth.state = 'setup_required';
    expect(await authNavigationGuard(route('workspaces', { requiresAuth: true })))
      .toEqual({ name: 'setup-required' });
  });

  it('does not let an authenticated installation return to the setup form', async () => {
    authenticateAs('admin');
    expect(await authNavigationGuard(route('setup-required'))).toEqual({ name: 'workspaces' });
  });

  it('preserves the protected destination for anonymous users', async () => {
    const auth = useAuthStore();
    auth.state = 'anonymous';
    expect(await authNavigationGuard(route('managed-devices', { requiresAuth: true })))
      .toEqual({ name: 'login', query: { redirect: '/managed-devices' } });
  });

  it('prevents a viewer from opening administrator routes', async () => {
    authenticateAs('viewer');
    expect(await authNavigationGuard(route('settings', {
      requiresAuth: true, capability: 'configure',
    }))).toEqual({ name: 'workspaces' });
  });

  it('allows administrators into service settings without reading device inventory', async () => {
    authenticateAs('admin');
    expect(await authNavigationGuard(route('settings', {
      requiresAuth: true, capability: 'configure',
    }))).toBe(true);
    expect(api.listManagedDevices).not.toHaveBeenCalled();
  });

  it('lets only the OIDC completion route initialize its own callback state', async () => {
    const auth = useAuthStore();
    expect(auth.state).toBe('unknown');

    expect(await authNavigationGuard(route('oidc-complete', { oidcCompletion: true }))).toBe(true);
    expect(api.fetchAuthStatus).not.toHaveBeenCalled();
    expect(auth.state).toBe('unknown');
  });

  it('checks setup state before showing an OIDC callback error', async () => {
    api.fetchAuthStatus.mockResolvedValue({
      setup_required: true,
      authenticated: false,
      oidc: null,
    });

    expect(await authNavigationGuard(route(
      'oidc-complete',
      { oidcCompletion: true },
      { error: 'access_denied' },
    ))).toEqual({ name: 'setup-required' });
    expect(api.fetchAuthStatus).toHaveBeenCalledOnce();
    expect(api.fetchMe).not.toHaveBeenCalled();
  });
});
