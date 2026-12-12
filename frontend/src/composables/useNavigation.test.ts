import { beforeEach, describe, expect, it, vi } from 'vitest';
import { createPinia, setActivePinia } from 'pinia';
import { useNavigation } from './useNavigation';
import { useAuthStore } from '@/stores/auth';
import { enterDevice } from '@/test/deviceRoute';

const navMocks = vi.hoisted(() => ({
  route: { name: 'device-dashboard' as string | undefined, meta: { workspaceScoped: false } },
}));

vi.mock('vue-router', () => ({
  useRoute: () => navMocks.route,
}));

function authenticateAsAdmin(): void {
  const auth = useAuthStore();
  auth.state = 'authenticated';
  auth.user = {
    username: 'admin',
    display_name: 'Local administrator',
    role: 'admin',
    session_kind: 'standard',
    auth_method: 'password',
    provider_name: null,
    capabilities: ['read', 'configure', 'manage_devices', 'manage_sessions'],
  };
}

describe('useNavigation', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    navMocks.route.name = 'device-dashboard';
  });

  it('offers the global directories and service settings outside device routes', () => {
    authenticateAsAdmin();
    const { items } = useNavigation();

    expect(items.value.map(item => item.route)).toEqual([
      '/workspaces',
      '/managed-devices',
      '/settings',
    ]);
  });

  it('builds section routes from the selected device', () => {
    authenticateAsAdmin();
    enterDevice('device-a');

    const { items } = useNavigation();

    expect(items.value.map(item => item.route)).toEqual([
      '/workspaces',
      '/managed-devices/device-a/dashboard',
      '/managed-devices/device-a/terminals',
      '/managed-devices/device-a/traffic',
      '/managed-devices/device-a/settings',
    ]);
  });

  it('highlights the active directory or device section', () => {
    navMocks.route.name = 'device-dashboard';
    expect(useNavigation().activeId.value).toBe('device-dashboard');

    navMocks.route.name = 'device-terminals';
    expect(useNavigation().activeId.value).toBe('device-terminals');

    navMocks.route.name = 'device-settings';
    expect(useNavigation().activeId.value).toBe('settings');

    navMocks.route.name = 'managed-devices';
    expect(useNavigation().activeId.value).toBe('managed-devices');
  });

  it('shows settings only for a capability that may configure it', () => {
    const { items } = useNavigation();
    expect(items.value.some(item => item.id === 'settings')).toBe(false);

    authenticateAsAdmin();
    expect(items.value.some(item => item.id === 'settings')).toBe(true);
  });

});
