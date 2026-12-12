import { createRouter, createWebHistory } from 'vue-router';
import type { RouteLocationNormalized, RouteRecordRaw, Router } from 'vue-router';
import type { Capability } from '@/api';
import { useAuthStore } from '@/stores/auth';
import { useDeviceRegistryStore } from '@/stores/deviceRegistry';
import { useWorkspaceRegistryStore } from '@/stores/workspaceRegistry';

const routes: RouteRecordRaw[] = [
  { path: '/', redirect: { name: 'workspaces' } },
  { path: '/:pathMatch(.*)*', redirect: { name: 'workspaces' } },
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
    meta: { requiresAuth: true, deviceScoped: true },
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
      capability: 'configure',
    },
  },
  {
    path: '/sessions',
    name: 'sessions',
    component: () => import('@/views/SessionsView.vue'),
    meta: {
      title: '会话与配对',
      requiresAuth: true,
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
    return auth.authenticated ? { name: 'workspaces' } : { name: 'login' };
  }
  if (to.meta.guestOnly && auth.authenticated) return { name: 'workspaces' };
  if (to.meta.requiresAuth && !auth.authenticated) {
    return { name: 'login', query: { redirect: to.fullPath } };
  }

  const capability = to.meta.capability as Capability | undefined;
  if (capability && !auth.can(capability)) return { name: 'workspaces' };

  return true;
}

export async function deviceNavigationGuard(to: RouteLocationNormalized) {
  const registry = useDeviceRegistryStore();

  if (to.meta.deviceScoped === true) {
    const deviceId = to.params.deviceId;
    if (typeof deviceId === 'string') await registry.resolveDeviceRoute(deviceId);
    return true;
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
