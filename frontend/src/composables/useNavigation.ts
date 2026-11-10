/**
 * Shared navigation items and active-route detection.
 * Used by both LeftSidebar (desktop) and BottomNavBar (mobile portrait).
 * Item routes follow the registry selection; without one they point at the
 * managed-device directory so no section implies a device.
 */
import { computed } from 'vue';
import { useRoute } from 'vue-router';
import { useAuthStore } from '@/stores/auth';
import { useDeviceRegistryStore } from '@/stores/deviceRegistry';

export interface NavItem {
  id: string;
  label: string;
  icon: string;
  route: string;
}

const SECTION_BY_ID: Record<string, string> = {
  overview: 'dashboard',
  devices: 'terminals',
  traffic: 'traffic',
};

const ITEMS: NavItem[] = [
  { id: 'workspaces', label: '工作区', icon: 'layers', route: '/workspaces' },
  { id: 'overview', label: '概览', icon: 'grid', route: '' },
  { id: 'devices', label: '设备', icon: 'monitor', route: '' },
  { id: 'traffic', label: '流量', icon: 'chart', route: '' },
  { id: 'settings', label: '设置', icon: 'settings', route: '/settings' },
];

const ID_BY_ROUTE_NAME: Record<string, string> = {
  'device-dashboard': 'overview',
  'device-terminals': 'devices',
  'device-traffic': 'traffic',
  'device-settings': 'settings',
  workspaces: 'workspaces',
  'workspace-devices': 'workspaces',
  'workspace-settings': 'workspaces',
  settings: 'settings',
};

export function useNavigation() {
  const route = useRoute();
  const auth = useAuthStore();
  const registry = useDeviceRegistryStore();

  const items = computed(() => {
    const deviceId = registry.selectedDeviceId;
    const base = deviceId === null
      ? '/managed-devices'
      : `/managed-devices/${encodeURIComponent(deviceId)}`;
    return ITEMS
      .map((item) => {
        const section = SECTION_BY_ID[item.id];
        if (section === undefined) return item;
        // Without a selection every section opens the directory; a device URL
        // is never invented.
        return { ...item, route: deviceId === null ? base : `${base}/${section}` };
      })
      .filter(item => item.id !== 'settings' || auth.can('configure'));
  });

  const activeId = computed(() => {
    const name = typeof route.name === 'string' ? route.name : '';
    return ID_BY_ROUTE_NAME[name] ?? '';
  });

  return { items, activeId };
}
