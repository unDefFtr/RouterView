import { beforeEach, describe, expect, it, vi } from 'vitest';
import { createPinia, setActivePinia } from 'pinia';
import { useNavigation } from './useNavigation';
import { useAuthStore } from '@/stores/auth';
import { useDeviceRegistryStore } from '@/stores/deviceRegistry';
import type { ManagedDeviceSummary } from '@/api';

const navMocks = vi.hoisted(() => ({
  route: { name: 'device-dashboard' as string | undefined },
}));

vi.mock('vue-router', () => ({
  useRoute: () => navMocks.route,
}));

function managedDevice(deviceId: string): ManagedDeviceSummary {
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
    workspace_id: 'workspace-a',
    asset_id: null,
    readiness: null,
  };
}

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

  it('points every device section at the directory without a selection', () => {
    authenticateAsAdmin();
    const { items } = useNavigation();

    expect(items.value.map(item => item.route)).toEqual([
      '/workspaces',
      '/managed-devices',
      '/managed-devices',
      '/managed-devices',
      '/settings',
    ]);
  });

  it('builds section routes from the selected device', () => {
    authenticateAsAdmin();
    const registry = useDeviceRegistryStore();
    registry.devices = [managedDevice('device-a')];
    registry.state = 'ready';
    expect(registry.selectDevice('device-a')).toBe(true);

    const { items } = useNavigation();

    expect(items.value.map(item => item.route)).toEqual([
      '/workspaces',
      '/managed-devices/device-a/dashboard',
      '/managed-devices/device-a/terminals',
      '/managed-devices/device-a/traffic',
      '/settings',
    ]);
  });

  it('maps canonical route names to section ids and leaves others unhighlighted', () => {
    navMocks.route.name = 'device-dashboard';
    expect(useNavigation().activeId.value).toBe('overview');

    navMocks.route.name = 'device-terminals';
    expect(useNavigation().activeId.value).toBe('devices');

    navMocks.route.name = 'device-settings';
    expect(useNavigation().activeId.value).toBe('settings');

    navMocks.route.name = 'managed-devices';
    expect(useNavigation().activeId.value).toBe('');
  });

  it('shows settings only for a capability that may configure it', () => {
    const { items } = useNavigation();
    expect(items.value.some(item => item.id === 'settings')).toBe(false);

    authenticateAsAdmin();
    expect(items.value.some(item => item.id === 'settings')).toBe(true);
  });

});
