import { createRouter, createWebHistory } from 'vue-router';
import type { RouteLocationNormalized, RouteRecordRaw, Router } from 'vue-router';
import { fetchServiceConfig, listManagedDevices } from '@/api';
import type { Capability } from '@/api';
import { useAuthStore } from '@/stores/auth';
import { useDeviceRegistryStore } from '@/stores/deviceRegistry';
import { useWorkspaceRegistryStore } from '@/stores/workspaceRegistry';

type LegacyDeviceTarget = 'dashboard' | 'traffic' | 'terminals';

const routes: RouteRecordRaw[] = [
  {
    path: '/',
    name: 'dashboard',
    component: () => import('@/views/DashboardView.vue'),
    meta: {
      title: '网络概况',
      requiresAuth: true,
      requiresWizard: true,
      legacyDeviceTarget: 'dashboard',
    },
  },
  {
    path: '/devices',
    name: 'devices',
    component: () => import('@/views/DevicesView.vue'),
    meta: {
      title: '终端设备',
      requiresAuth: true,
      requiresWizard: true,
      legacyDeviceTarget: 'terminals',
    },
  },
  {
    path: '/traffic',
    name: 'traffic',
    component: () => import('@/views/TrafficView.vue'),
    meta: {
      title: '流量历史',
      requiresAuth: true,
      requiresWizard: true,
      legacyDeviceTarget: 'traffic',
    },
  },
  {
    path: '/managed-devices',
    name: 'managed-devices',
    component: () => import('@/views/ManagedDevicesView.vue'),
    // Reachable with zero devices so the directory can host Add Device.
    meta: { title: '受管设备', requiresAuth: true },
  },
  {
    path: '/managed-devices/new',
    name: 'managed-device-add',
    component: () => import('@/views/ManagedDeviceAddView.vue'),
    meta: {
      title: '添加受管设备',
      requiresAuth: true,
      capability: 'manage_devices',
    },
  },
  {
    path: '/managed-devices/:deviceId',
    component: () => import('@/components/layout/DeviceRouteLayout.vue'),
    meta: { requiresAuth: true, requiresWizard: true, deviceScoped: true },
    children: [
      {
        path: '',
        redirect: to => ({
          name: 'device-dashboard',
          params: { deviceId: to.params.deviceId },
        }),
      },
      {
        path: 'dashboard',
        name: 'device-dashboard',
        component: () => import('@/views/DashboardView.vue'),
        meta: { title: '网络概况' },
      },
      {
        path: 'traffic',
        name: 'device-traffic',
        component: () => import('@/views/TrafficView.vue'),
        meta: { title: '流量历史' },
      },
      {
        path: 'terminals',
        name: 'device-terminals',
        component: () => import('@/views/DevicesView.vue'),
        meta: { title: '终端设备' },
      },
      {
        path: 'settings',
        name: 'device-settings',
        component: () => import('@/views/SettingsView.vue'),
        props: { scope: 'device' },
        meta: { title: '设备设置', capability: 'configure' },
      },
    ],
  },
  {
    path: '/workspaces',
    name: 'workspaces',
    component: () => import('@/views/WorkspaceDirectoryView.vue'),
    meta: { title: '工作区', requiresAuth: true },
  },
  {
    path: '/workspaces/:workspaceId',
    component: () => import('@/components/layout/WorkspaceRouteLayout.vue'),
    meta: { requiresAuth: true, workspaceScoped: true },
    children: [
      {
        path: '',
        redirect: to => ({
          name: 'workspace-topology',
          params: { workspaceId: to.params.workspaceId },
        }),
      },
      {
        path: 'topology',
        name: 'workspace-topology',
        component: () => import('@/views/WorkspaceTopologyView.vue'),
        meta: { title: '工作区拓扑' },
      },
      {
        path: 'devices',
        name: 'workspace-devices',
        component: () => import('@/views/WorkspaceDevicesView.vue'),
        meta: { title: '工作区设备' },
      },
      {
        path: 'settings',
        name: 'workspace-settings',
        component: () => import('@/views/WorkspaceSettingsView.vue'),
        meta: { title: '工作区设置' },
      },
    ],
  },
  {
    path: '/settings',
    name: 'settings',
    component: () => import('@/views/SettingsView.vue'),
    props: { scope: 'global' },
    meta: {
      title: '设置',
      requiresAuth: true,
      requiresWizard: true,
      capability: 'configure',
    },
  },
  {
    path: '/wizard',
    name: 'wizard',
    component: () => import('@/views/WizardView.vue'),
    meta: { title: '初始配置', fullScreen: true, requiresAuth: true, capability: 'configure' },
  },
  {
    path: '/sessions',
    name: 'sessions',
    component: () => import('@/views/SessionsView.vue'),
    meta: {
      title: '会话与配对',
      requiresAuth: true,
      requiresWizard: true,
      capability: 'manage_sessions',
    },
  },
  {
    path: '/login',
    name: 'login',
    component: () => import('@/views/LoginView.vue'),
    meta: { title: '登录', fullScreen: true, guestOnly: true },
  },
  {
    path: '/login/oidc/complete',
    name: 'oidc-complete',
    component: () => import('@/views/OidcCompleteView.vue'),
    meta: { title: '完成登录', fullScreen: true, oidcCompletion: true },
  },
  {
    path: '/pair',
    name: 'pair',
    component: () => import('@/views/PairView.vue'),
    meta: { title: '设备配对', fullScreen: true, guestOnly: true },
  },
  {
    path: '/setup-required',
    name: 'setup-required',
    component: () => import('@/views/SetupRequiredView.vue'),
    meta: { title: '需要初始设置', fullScreen: true },
  },
];

export { routes };

export const router = createRouter({
  history: createWebHistory(),
  routes,
});

export async function authNavigationGuard(to: RouteLocationNormalized) {
  const isOidcCompletion = to.name === 'oidc-complete' && to.meta.oidcCompletion === true;
  if (isOidcCompletion && to.query.error === undefined) return true;

  const auth = useAuthStore();
  try {
    await auth.initialize();
  } catch {
    if (to.name !== 'login') return { name: 'login', query: { redirect: to.fullPath } };
  }

  if (auth.setupRequired) {
    return to.name === 'setup-required' ? true : { name: 'setup-required' };
  }
  if (isOidcCompletion) return true;
  if (to.name === 'setup-required') {
    return auth.authenticated ? { name: 'dashboard' } : { name: 'login' };
  }
  if (to.meta.guestOnly && auth.authenticated) return { name: 'dashboard' };
  if (to.meta.requiresAuth && !auth.authenticated) {
    return { name: 'login', query: { redirect: to.fullPath } };
  }

  const capability = to.meta.capability as Capability | undefined;
  if (capability && !auth.can(capability)) return { name: 'dashboard' };

  if (to.name === 'wizard' && auth.authenticated) {
    try {
      const [, devices] = await Promise.all([fetchServiceConfig(), listManagedDevices()]);
      // Never pick a target: a completed or multi-device installation leaves
      // the wizard.
      if (devices.length > 1 || devices.some(device => device.onboarding_complete)) {
        return { name: 'dashboard' };
      }
    } catch {
      // Keep the wizard reachable so it can render the backend state.
    }
  }

  if (to.meta.requiresWizard && auth.authenticated) {
    try {
      const [, devices] = await Promise.all([fetchServiceConfig(), listManagedDevices()]);
      const needsWizard = devices.length === 0
        || (devices.length === 1 && !devices[0].onboarding_complete);
      if (needsWizard && auth.can('configure')) return { name: 'wizard' };
    } catch {
      // The destination remains useful for showing the backend connection state.
    }
  }
  return true;
}

/**
 * Canonical device routes resolve their URL id into the registry selection and
 * always render, so the route shell can own the invalid states. Legacy paths
 * redirect only when exactly one managed device exists; the guard never picks
 * a device from the current selection, list order, or recency.
 */
export async function deviceNavigationGuard(to: RouteLocationNormalized) {
  const registry = useDeviceRegistryStore();

  if (to.meta.deviceScoped === true) {
    const deviceId = to.params.deviceId;
    if (typeof deviceId === 'string') await registry.resolveDeviceRoute(deviceId);
    return true;
  }

  const target = to.meta.legacyDeviceTarget as LegacyDeviceTarget | undefined;
  if (target !== undefined) {
    const loaded = await registry.load();
    if (!loaded) return { name: 'managed-devices' };
    if (registry.devices.length === 1) {
      return {
        name: `device-${target}`,
        params: { deviceId: registry.devices[0].device_id },
      };
    }
    return { name: 'managed-devices' };
  }

  registry.clearRouteResolution();
  return true;
}

/**
 * Workspace routes resolve their URL id into the workspace registry and always
 * render, so the shell owns unknown, deleted and error states. Leaving the
 * workspace scope releases the resolved URL state without changing the cached
 * directory.
 */
export async function workspaceNavigationGuard(to: RouteLocationNormalized) {
  const registry = useWorkspaceRegistryStore();
  const auth = useAuthStore();
  const session = auth.sessionGeneration;

  if (to.meta.workspaceScoped === true) {
    const workspaceId = to.params.workspaceId;
    if (typeof workspaceId === 'string') {
      await registry.resolveWorkspaceRoute(workspaceId);
    }
    if (!auth.authenticated) return { name: 'login', query: { redirect: to.fullPath } };
    if (session !== auth.sessionGeneration) return false;
    return true;
  }

  registry.clearRouteResolution();
  return true;
}

const guardedRouters = new WeakSet<Router>();

/** Installs the shared guard order on a router; the singleton uses it too. */
export function installNavigationGuards(target: Router): void {
  if (guardedRouters.has(target)) return;
  guardedRouters.add(target);
  target.beforeEach(authNavigationGuard);
  target.beforeEach(workspaceNavigationGuard);
  target.beforeEach(deviceNavigationGuard);
}

installNavigationGuards(router);
