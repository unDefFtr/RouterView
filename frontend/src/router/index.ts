import { createRouter, createWebHistory } from 'vue-router';
import type { RouteLocationNormalized, RouteRecordRaw } from 'vue-router';
import { fetchServiceConfig, listManagedDevices } from '@/api';
import type { Capability } from '@/api';
import { useAuthStore } from '@/stores/auth';

const routes: RouteRecordRaw[] = [
  {
    path: '/',
    name: 'dashboard',
    component: () => import('@/views/DashboardView.vue'),
    meta: { title: '网络概况', requiresAuth: true, requiresWizard: true },
  },
  {
    path: '/devices',
    name: 'devices',
    component: () => import('@/views/DevicesView.vue'),
    meta: { title: '终端设备', requiresAuth: true, requiresWizard: true },
  },
  {
    path: '/traffic',
    name: 'traffic',
    component: () => import('@/views/TrafficView.vue'),
    meta: { title: '流量历史', requiresAuth: true, requiresWizard: true },
  },
  {
    path: '/settings',
    name: 'settings',
    component: () => import('@/views/SettingsView.vue'),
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

router.beforeEach(authNavigationGuard);
