import { computed } from 'vue';
import { useRoute } from 'vue-router';
import { useAuthStore } from '@/stores/auth';
import { useDeviceRegistryStore } from '@/stores/deviceRegistry';

export function useNavigation() {
  const route = useRoute();
  const auth = useAuthStore();
  const registry = useDeviceRegistryStore();

  const items = computed(() => {
    const deviceId = registry.selectedDeviceId;
    const links = [{ id: 'workspaces', label: '工作区', icon: 'layers', route: '/workspaces' }];
    if (deviceId) {
      const base = `/managed-devices/${encodeURIComponent(deviceId)}`;
      links.push(
        { id: 'device-dashboard', label: '概览', icon: 'grid', route: `${base}/dashboard` },
        { id: 'device-terminals', label: '终端', icon: 'monitor', route: `${base}/terminals` },
        { id: 'device-traffic', label: '流量', icon: 'bar-chart-2', route: `${base}/traffic` },
      );
      if (auth.can('configure')) {
        links.push({ id: 'settings', label: '设备设置', icon: 'settings', route: `${base}/settings` });
      }
    } else {
      links.push({ id: 'managed-devices', label: '设备', icon: 'server', route: '/managed-devices' });
      if (auth.can('configure')) {
        links.push({ id: 'settings', label: '服务设置', icon: 'settings', route: '/settings' });
      }
    }
    return links;
  });

  const activeId = computed(() => {
    if (route.meta.workspaceScoped) return 'workspaces';
    if (route.name === 'managed-device-add') return 'managed-devices';
    if (route.name === 'device-settings') return 'settings';
    return route.name;
  });

  return { items, activeId };
}
