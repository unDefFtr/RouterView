import { computed, ref } from 'vue';
import { defineStore } from 'pinia';
import {
  API_UNAUTHORIZED_EVENT,
  advanceAuthenticationGeneration,
  fetchAuthStatus,
  fetchMe,
  getAuthenticationGeneration,
  login as apiLogin,
  logout as apiLogout,
  pair as apiPair,
  setupAdmin as apiSetupAdmin,
} from '@/api';
import type { AuthStatus, AuthUser, Capability, OidcStatus } from '@/api';
import { normalizeSetupUsername } from '@/utils/setupUsername';

export type AuthState =
  | 'unknown'
  | 'checking'
  | 'setup_required'
  | 'anonymous'
  | 'authenticated';

export const useAuthStore = defineStore('auth', () => {
  const state = ref<AuthState>('unknown');
  const user = ref<AuthUser | null>(null);
  const oidc = ref<OidcStatus | null>(null);
  const sessionGeneration = ref(getAuthenticationGeneration());
  const lastInvalidation = ref<'http' | 'websocket' | null>(null);
  let initializePromise: Promise<void> | null = null;
  let listening = false;

  const initialized = computed(() => !['unknown', 'checking'].includes(state.value));
  const setupRequired = computed(() => state.value === 'setup_required');
  const authenticated = computed(() => state.value === 'authenticated' && user.value !== null);
  const isAdmin = computed(() => user.value?.role === 'admin');

  function can(capability: Capability): boolean {
    return user.value?.capabilities.includes(capability) ?? false;
  }

  // The auth store owns lifecycle transitions. Transport only captures and
  // compares this opaque generation; username equality is not session identity.
  function advanceSessionGeneration(): number {
    initializePromise = null;
    const generation = advanceAuthenticationGeneration();
    sessionGeneration.value = generation;
    return generation;
  }

  function setAuthenticated(nextUser: AuthUser): void {
    advanceSessionGeneration();
    user.value = nextUser;
    state.value = 'authenticated';
    lastInvalidation.value = null;
  }

  function setAnonymous(source: 'http' | 'websocket' | null = null): void {
    user.value = null;
    state.value = 'anonymous';
    lastInvalidation.value = source;
    advanceSessionGeneration();
  }

  function onUnauthorized(event: Event): void {
    const generation = (event as CustomEvent<{ generation?: number }>).detail?.generation;
    if (state.value === 'authenticated' && generation === getAuthenticationGeneration()) setAnonymous('http');
  }

  function applyPublicStatus(status: AuthStatus): void {
    oidc.value = status.oidc;
  }

  function startUnauthorizedListener(): void {
    if (listening || typeof window === 'undefined') return;
    window.addEventListener(API_UNAUTHORIZED_EVENT, onUnauthorized);
    listening = true;
  }

  function stopUnauthorizedListener(): void {
    if (!listening || typeof window === 'undefined') return;
    window.removeEventListener(API_UNAUTHORIZED_EVENT, onUnauthorized);
    listening = false;
  }

  async function readIdentity(generation: number): Promise<void> {
    const status = await fetchAuthStatus();
    if (generation !== getAuthenticationGeneration()) return;
    applyPublicStatus(status);
    if (status.setup_required) {
      state.value = 'setup_required';
      return;
    }
    if (!status.authenticated) {
      state.value = 'anonymous';
      return;
    }
    try {
      const me = await fetchMe();
      if (generation === getAuthenticationGeneration()) setAuthenticated(me);
    } catch {
      if (generation === getAuthenticationGeneration()) setAnonymous('http');
    }
  }

  function refresh(): Promise<void> {
    startUnauthorizedListener();
    state.value = 'checking';
    user.value = null;
    const generation = advanceSessionGeneration();
    const pending = readIdentity(generation);
    initializePromise = pending;
    const settle = () => {
      if (initializePromise === pending) initializePromise = null;
    };
    void pending.then(settle, settle);
    return pending;
  }

  async function refreshOidcStatus(): Promise<OidcStatus | null> {
    const generation = getAuthenticationGeneration();
    const status = await fetchAuthStatus();
    if (generation === getAuthenticationGeneration()) applyPublicStatus(status);
    return oidc.value;
  }

  async function initialize(): Promise<void> {
    if (initialized.value) return;
    await (initializePromise ?? refresh());
  }

  async function authenticate(request: () => Promise<AuthUser>): Promise<void> {
    const generation = advanceSessionGeneration();
    const nextUser = await request();
    if (generation !== getAuthenticationGeneration()) {
      throw new DOMException('Authentication request superseded', 'AbortError');
    }
    setAuthenticated(nextUser);
  }

  async function login(username: string, password: string): Promise<void> {
    await authenticate(() => apiLogin(username.trim(), password));
  }

  async function setup(token: string, username: string, password: string): Promise<void> {
    await authenticate(() => apiSetupAdmin(token.trim(), normalizeSetupUsername(username), password));
  }

  async function pair(code: string): Promise<void> {
    await authenticate(() => apiPair(code.trim()));
  }

  async function logout(): Promise<void> {
    user.value = null;
    state.value = 'anonymous';
    lastInvalidation.value = null;
    const generation = advanceSessionGeneration();
    try {
      await apiLogout();
    } catch (error) {
      if (generation === getAuthenticationGeneration()) throw error;
    }
  }
  function expireFromWebSocket(): void {
    if (authenticated.value) setAnonymous('websocket');
  }

  return {
    state,
    user,
    oidc,
    initialized,
    setupRequired,
    authenticated,
    isAdmin,
    sessionGeneration,
    lastInvalidation,
    can,
    refresh,
    refreshOidcStatus,
    initialize,
    setup,
    login,
    pair,
    logout,
    expireFromWebSocket,
    startUnauthorizedListener,
    stopUnauthorizedListener,
  };
});
