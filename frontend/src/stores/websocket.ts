import { defineStore } from 'pinia';
import { ref } from 'vue';
import type {
  ConnectionState,
  WsClientMessage,
  WsDeviceFrameBase,
} from '@/types/ws';
import type {
  DashboardSnapshot,
  DashboardUpdate,
  ServiceProbesPayload,
} from '@/types/dashboard';
import { fetchAuthStatus, invalidateManagedDeviceConfig } from '@/api';
import { clearDeviceOverrides } from '@/composables/useDeviceOverrides';
import { asJsonRecord } from '@/utils/jsonRecord';
import { useDashboardStore } from './dashboard';
import { useDeviceRegistryStore } from './deviceRegistry';

const RECONNECT_BASE_MS = 1_000;
const RECONNECT_MAX_MS = 30_000;
const WATCHDOG_INTERVAL_MS = 15_000;
const MESSAGE_TIMEOUT_MS = 45_000;
const STABLE_CONNECTION_MS = 30_000;

const FATAL_DEVICE_ERRORS: Record<string, true> = {
  device_deleted: true,
  unknown_device: true,
  not_managed: true,
};

const TRANSIENT_DEVICE_ERRORS: Record<string, true> = {
  subscription_unavailable: true,
  device_stream_closed: true,
};

type HandledMessage = 'snapshot' | 'message' | null;

/** Client-side cursor for the one active device subscription. */
interface DeviceSubscriptionCursor {
  deviceId: string;
  token: string;
  generation: number | null;
  cursor: number;
  haveSnapshot: boolean;
  resetPending: boolean;
}

/** Dashboard writes a device frame may perform; the store satisfies this. */
interface DashboardStateSink {
  applySnapshot(deviceId: string, snapshot: DashboardSnapshot): void;
  applyUpdate(deviceId: string, update: DashboardUpdate): void;
  applyConnectionStatus(deviceId: string, connected: boolean, lastPoll: string | null): void;
  applyServiceSnapshot(data: ServiceProbesPayload): void;
  applyServiceUpdate(data: ServiceProbesPayload): void;
  markDeviceReset(deviceId: string): void;
  setDeviceError(deviceId: string, code: string | null): void;
  clearDevice(deviceId: string): void;
}

function isNonNegativeInteger(value: unknown): value is number {
  return typeof value === 'number' && Number.isSafeInteger(value) && value >= 0;
}

function hasSnapshotShape(value: unknown): value is DashboardSnapshot {
  const snapshot = asJsonRecord(value);
  if (!snapshot || typeof snapshot.timestamp !== 'string') return false;
  const traffic = asJsonRecord(snapshot.traffic);
  const wifi = asJsonRecord(snapshot.wifi);
  return asJsonRecord(snapshot.system) !== null
    && asJsonRecord(snapshot.gateway) !== null
    && asJsonRecord(snapshot.interfaces) !== null
    && asJsonRecord(snapshot.isp) !== null
    && traffic !== null
    && Array.isArray(traffic.points)
    && wifi !== null
    && Array.isArray(wifi.devices)
    && Array.isArray(snapshot.interface_statuses);
}

function hasUpdateShape(value: unknown): value is DashboardUpdate {
  const update = asJsonRecord(value);
  return update !== null && typeof update.timestamp === 'string';
}

function hasServiceShape(value: unknown): value is ServiceProbesPayload {
  const payload = asJsonRecord(value);
  return payload !== null
    && Array.isArray(payload.latency_probes)
    && asJsonRecord(payload.stability) !== null
    && typeof payload.timestamp === 'string';
}

let tokenCounter = 0;

function newSubscriptionToken(): string {
  if (typeof crypto !== 'undefined' && typeof crypto.randomUUID === 'function') {
    return crypto.randomUUID();
  }
  tokenCounter += 1;
  return `tok-${tokenCounter}-${Date.now().toString(36)}`;
}

/** WebSocket transport for the device-scoped v2 protocol. */
export const useWebSocketStore = defineStore('websocket', () => {
  const connectionState = ref<ConnectionState>('disconnected');
  const reconnectAttempt = ref(0);
  const lastMessageAt = ref<number | null>(null);
  const offline = ref(typeof navigator !== 'undefined' && !navigator.onLine);
  const sessionExpired = ref(false);

  const deviceSubscription = ref<DeviceSubscriptionCursor | null>(null);
  const serviceToken = ref<string | null>(null);
  const serviceCursor = ref(-1);
  /** The device the UI wants; survives transport reconnects but never a logout. */
  const desiredDeviceId = ref<string | null>(null);

  let ws: WebSocket | null = null;
  let activeUrl: string | null = null;
  let reconnectTimer: ReturnType<typeof setTimeout> | undefined;
  let watchdogTimer: ReturnType<typeof setInterval> | undefined;
  let stableTimer: ReturnType<typeof setTimeout> | undefined;
  let intentionalDisconnect = false;
  let generation = 0;
  let networkListenersAttached = false;

  function sendCommand(command: WsClientMessage): void {
    const socket = ws;
    if (!socket || socket.readyState !== WebSocket.OPEN) return;
    socket.send(JSON.stringify(command));
  }

  function sendServiceSubscription(): void {
    const token = newSubscriptionToken();
    serviceToken.value = token;
    serviceCursor.value = -1;
    sendCommand({ type: 'subscribe_service', subscription_id: token });
  }

  function sendDeviceSubscription(deviceId: string): void {
    const token = newSubscriptionToken();
    deviceSubscription.value = {
      deviceId,
      token,
      generation: null,
      cursor: 0,
      haveSnapshot: false,
      resetPending: false,
    };
    sendCommand({ type: 'subscribe', device_id: deviceId, subscription_id: token });
  }

  function clearSubscriptions(): void {
    deviceSubscription.value = null;
    serviceToken.value = null;
    serviceCursor.value = -1;
  }

  function connect(url: string) {
    const urlChanged = activeUrl !== null && activeUrl !== url;
    activeUrl = url;
    intentionalDisconnect = false;
    sessionExpired.value = false;
    attachNetworkListeners();

    if (offline.value) {
      markDisconnected();
      return;
    }
    if (!urlChanged && ws && (
      ws.readyState === WebSocket.OPEN || ws.readyState === WebSocket.CONNECTING
    )) {
      return;
    }
    if (urlChanged) invalidateSocket();

    clearReconnectTimer();
    connectionState.value = 'connecting';
    const socketGeneration = ++generation;
    let opened = false;

    let socket: WebSocket;
    try {
      socket = new WebSocket(url);
      ws = socket;
    } catch (error) {
      console.error('[WS] Failed to create WebSocket:', error);
      markDisconnected();
      scheduleReconnect(url);
      return;
    }

    socket.onopen = () => {
      if (!isCurrent(socket, socketGeneration)) return;
      opened = true;
      connectionState.value = 'connected';
      lastMessageAt.value = Date.now();
      const dashboardStore = useDashboardStore();
      dashboardStore.wsConnected = true;
      dashboardStore.refreshFreshness();

      // A new server session has no subscriptions: every command is fresh.
      clearSubscriptions();
      sendServiceSubscription();
      const deviceId = desiredDeviceId.value;
      if (deviceId) {
        dashboardStore.markDeviceReset(deviceId);
        sendDeviceSubscription(deviceId);
      }

      startWatchdog(socket, socketGeneration);
      startStabilityTimer(socket, socketGeneration);
    };

    socket.onmessage = (event) => {
      if (!isCurrent(socket, socketGeneration)) return;
      try {
        const handled = handleMessage(JSON.parse(event.data) as unknown);
        if (handled === null) return;
        lastMessageAt.value = Date.now();
        useDashboardStore().refreshFreshness();
        if (handled === 'snapshot') resetReconnectBackoff();
      } catch (error) {
        console.error('[WS] Failed to parse message:', error);
      }
    };

    socket.onclose = (event) => {
      if (!isCurrent(socket, socketGeneration)) return;
      ws = null;
      stopWatchdog();
      clearStableTimer();
      markDisconnected();
      if (event.code === 1008) {
        markSessionExpired();
        return;
      }
      if (event.code === 1006 && !opened && !intentionalDisconnect) {
        void verifySessionBeforeReconnect(url, socketGeneration);
        return;
      }
      if (!intentionalDisconnect) scheduleReconnect(url);
    };

    socket.onerror = (event) => {
      if (isCurrent(socket, socketGeneration)) console.error('[WS] Error:', event);
    };
  }

  /**
   * Move the device subscription to an explicit selection. Selection changes
   * never reuse a token, so a stale frame from the previous subscription can
   * never be applied to the new device.
   */
  function setSelectedDevice(deviceId: string | null): void {
    desiredDeviceId.value = deviceId;

    const socket = ws;
    if (!socket || socket.readyState !== WebSocket.OPEN) return;

    if (deviceId === null) {
      if (deviceSubscription.value) sendCommand({ type: 'unsubscribe' });
      deviceSubscription.value = null;
      return;
    }

    const active = deviceSubscription.value;
    if (active && active.deviceId === deviceId) return;

    useDashboardStore().markDeviceReset(deviceId);
    sendDeviceSubscription(deviceId);
  }

  function disconnect() {
    intentionalDisconnect = true;
    activeUrl = null;
    clearReconnectTimer();
    stopWatchdog();
    clearStableTimer();
    detachNetworkListeners();
    invalidateSocket(1000, 'Client disconnect');
    reconnectAttempt.value = 0;
    lastMessageAt.value = null;
    desiredDeviceId.value = null;
    clearSubscriptions();
    markDisconnected();
  }

  function scheduleReconnect(url: string) {
    if (intentionalDisconnect || sessionExpired.value || offline.value || reconnectTimer) return;
    const exponent = Math.min(reconnectAttempt.value, 10);
    const ceiling = Math.min(RECONNECT_BASE_MS * 2 ** exponent, RECONNECT_MAX_MS);
    const delay = Math.max(250, Math.floor(Math.random() * ceiling));
    reconnectAttempt.value++;

    reconnectTimer = setTimeout(() => {
      reconnectTimer = undefined;
      if (!intentionalDisconnect && !offline.value && activeUrl === url) connect(url);
    }, delay);
  }

  async function verifySessionBeforeReconnect(url: string, socketGeneration: number) {
    try {
      const status = await fetchAuthStatus();
      if (!isPendingReconnect(url, socketGeneration)) return;
      if (!status.authenticated) {
        markSessionExpired();
        return;
      }
    } catch {
      if (!isPendingReconnect(url, socketGeneration)) return;
    }
    scheduleReconnect(url);
  }

  function isPendingReconnect(url: string, socketGeneration: number): boolean {
    return generation === socketGeneration
      && activeUrl === url
      && !intentionalDisconnect
      && !sessionExpired.value;
  }

  function markSessionExpired() {
    sessionExpired.value = true;
    activeUrl = null;
    clearReconnectTimer();
  }

  function startWatchdog(socket: WebSocket, socketGeneration: number) {
    stopWatchdog();
    watchdogTimer = setInterval(() => {
      if (!isCurrent(socket, socketGeneration)) return;
      const dashboardStore = useDashboardStore();
      dashboardStore.refreshFreshness();

      if (lastMessageAt.value !== null
        && Date.now() - lastMessageAt.value > MESSAGE_TIMEOUT_MS) {
        restartCurrentSocket('Server message timeout');
      }
    }, WATCHDOG_INTERVAL_MS);
  }

  function startStabilityTimer(socket: WebSocket, socketGeneration: number) {
    clearStableTimer();
    stableTimer = setTimeout(() => {
      stableTimer = undefined;
      if (isCurrent(socket, socketGeneration) && socket.readyState === WebSocket.OPEN) {
        resetReconnectBackoff();
      }
    }, STABLE_CONNECTION_MS);
  }

  function resetReconnectBackoff() {
    reconnectAttempt.value = 0;
    clearStableTimer();
  }

  function restartCurrentSocket(reason: string) {
    const url = activeUrl;
    if (!url || intentionalDisconnect) return;
    stopWatchdog();
    invalidateSocket(4000, reason);
    markDisconnected();
    scheduleReconnect(url);
  }

  function invalidateSocket(code?: number, reason?: string) {
    generation++;
    clearStableTimer();
    const stale = ws;
    ws = null;
    if (stale && stale.readyState < WebSocket.CLOSING) stale.close(code, reason);
  }

  function markDisconnected() {
    connectionState.value = 'disconnected';
    // The server loses every subscription with the socket; a reconnect must
    // subscribe again with fresh tokens.
    clearSubscriptions();
    useDashboardStore().wsConnected = false;
  }

  function isCurrent(socket: WebSocket, socketGeneration: number) {
    return ws === socket && generation === socketGeneration;
  }

  function clearReconnectTimer() {
    clearTimeout(reconnectTimer);
    reconnectTimer = undefined;
  }

  function stopWatchdog() {
    clearInterval(watchdogTimer);
    watchdogTimer = undefined;
  }

  function clearStableTimer() {
    clearTimeout(stableTimer);
    stableTimer = undefined;
  }

  function onOffline() {
    offline.value = true;
    clearReconnectTimer();
    stopWatchdog();
    clearStableTimer();
    invalidateSocket();
    markDisconnected();
  }

  function onOnline() {
    offline.value = false;
    if (activeUrl && !intentionalDisconnect && !sessionExpired.value) connect(activeUrl);
  }

  function attachNetworkListeners() {
    if (networkListenersAttached || typeof window === 'undefined') return;
    window.addEventListener('offline', onOffline);
    window.addEventListener('online', onOnline);
    networkListenersAttached = true;
  }

  function detachNetworkListeners() {
    if (!networkListenersAttached || typeof window === 'undefined') return;
    window.removeEventListener('offline', onOffline);
    window.removeEventListener('online', onOnline);
    networkListenersAttached = false;
  }

  // ── v2 dispatch ─────────────────────────────────────

  function readDeviceFrameBase(message: Record<string, unknown>): WsDeviceFrameBase | null {
    if (typeof message.device_id !== 'string' || message.device_id.length === 0) return null;
    if (typeof message.subscription_id !== 'string' || message.subscription_id.length === 0) {
      return null;
    }
    if (!isNonNegativeInteger(message.runtime_generation)) return null;
    if (!isNonNegativeInteger(message.sequence)) return null;
    return {
      device_id: message.device_id,
      subscription_id: message.subscription_id,
      runtime_generation: message.runtime_generation,
      sequence: message.sequence,
    };
  }

  function frameMatchesActive(base: WsDeviceFrameBase): boolean {
    const active = deviceSubscription.value;
    return active !== null
      && active.token === base.subscription_id
      && active.deviceId === base.device_id;
  }

  function handleDeviceSnapshot(
    message: Record<string, unknown>,
    dashboardStore: DashboardStateSink,
  ): HandledMessage {
    const base = readDeviceFrameBase(message);
    if (!base || !frameMatchesActive(base) || !hasSnapshotShape(message.data)) {
      console.warn('[WS] Invalid or stale snapshot frame');
      return null;
    }
    const active = deviceSubscription.value;
    if (!active) return null;
    if (active.generation !== null) {
      if (base.runtime_generation < active.generation) return null;
      if (
        base.runtime_generation === active.generation
        && active.haveSnapshot
        && base.sequence < active.cursor
      ) {
        return null;
      }
    }
    active.generation = base.runtime_generation;
    active.cursor = base.sequence;
    active.haveSnapshot = true;
    active.resetPending = false;
    dashboardStore.applySnapshot(base.device_id, message.data);
    return 'snapshot';
  }

  function handleDeviceUpdate(
    message: Record<string, unknown>,
    dashboardStore: DashboardStateSink,
  ): HandledMessage {
    const base = readDeviceFrameBase(message);
    if (!base || !frameMatchesActive(base) || !hasUpdateShape(message.data)) return null;
    const active = deviceSubscription.value;
    if (!active || active.generation === null) return null;
    if (base.runtime_generation !== active.generation) return null;
    if (!active.haveSnapshot || base.sequence <= active.cursor) return null;
    active.cursor = base.sequence;
    dashboardStore.applyUpdate(base.device_id, message.data);
    return 'message';
  }

  function handleDeviceConnectionStatus(
    message: Record<string, unknown>,
    dashboardStore: DashboardStateSink,
  ): HandledMessage {
    const base = readDeviceFrameBase(message);
    if (!base || !frameMatchesActive(base)) return null;
    if (typeof message.connected !== 'boolean') return null;
    const lastPoll = message.last_poll;
    if (lastPoll !== null && typeof lastPoll !== 'string') return null;
    const active = deviceSubscription.value;
    if (!active) return null;

    if (active.generation === null) {
      active.generation = base.runtime_generation;
      active.cursor = base.sequence;
    } else if (base.runtime_generation === active.generation) {
      if (base.sequence <= active.cursor) return null;
      active.cursor = base.sequence;
    } else if (base.runtime_generation > active.generation) {
      // A newer generation is only valid after a reset ended the old one.
      if (!active.resetPending) return null;
      active.generation = base.runtime_generation;
      active.cursor = base.sequence;
      active.haveSnapshot = false;
      active.resetPending = false;
    } else {
      return null;
    }

    dashboardStore.applyConnectionStatus(base.device_id, message.connected, lastPoll);
    return 'message';
  }

  function handleDeviceReset(
    message: Record<string, unknown>,
    dashboardStore: DashboardStateSink,
  ): HandledMessage {
    const base = readDeviceFrameBase(message);
    if (!base || !frameMatchesActive(base)) return null;
    if (message.reason !== 'runtime_replaced' && message.reason !== 'lag') return null;
    const active = deviceSubscription.value;
    if (!active) return null;
    if (active.generation !== null && base.runtime_generation < active.generation) return null;

    active.generation = Math.max(active.generation ?? base.runtime_generation, base.runtime_generation);
    active.cursor = Math.max(active.cursor, base.sequence);
    active.haveSnapshot = false;
    active.resetPending = true;
    dashboardStore.markDeviceReset(base.device_id);
    return 'message';
  }

  function handleDeviceDeleted(
    message: Record<string, unknown>,
    dashboardStore: DashboardStateSink,
  ): HandledMessage {
    const base = readDeviceFrameBase(message);
    if (!base || !frameMatchesActive(base)) return null;

    deviceSubscription.value = null;
    if (desiredDeviceId.value === base.device_id) desiredDeviceId.value = null;
    dashboardStore.clearDevice(base.device_id);
    clearDeviceOverrides(base.device_id);
    invalidateManagedDeviceConfig(base.device_id);
    useDeviceRegistryStore().removeDevice(base.device_id);
    return 'message';
  }

  function handleServiceFrame(
    message: Record<string, unknown>,
    dashboardStore: DashboardStateSink,
    isSnapshot: boolean,
  ): HandledMessage {
    if (message.service !== 'probes') return null;
    if (typeof message.subscription_id !== 'string') return null;
    if (message.subscription_id !== serviceToken.value) return null;
    if (!isNonNegativeInteger(message.sequence)) return null;
    if (!isSnapshot && message.sequence <= serviceCursor.value) return null;
    if (!hasServiceShape(message.data)) return null;

    serviceCursor.value = message.sequence;
    if (isSnapshot) dashboardStore.applyServiceSnapshot(message.data);
    else dashboardStore.applyServiceUpdate(message.data);
    return 'message';
  }

  function handleUnsubscribed(message: Record<string, unknown>): HandledMessage {
    const subscriptionId = typeof message.subscription_id === 'string'
      ? message.subscription_id
      : undefined;
    if (message.scope === 'device') {
      const active = deviceSubscription.value;
      if (active && (subscriptionId === undefined || active.token === subscriptionId)) {
        deviceSubscription.value = null;
      }
      return 'message';
    }
    if (message.scope === 'service') {
      if (
        serviceToken.value
        && (subscriptionId === undefined || serviceToken.value === subscriptionId)
      ) {
        serviceToken.value = null;
        serviceCursor.value = -1;
      }
      return 'message';
    }
    return null;
  }

  function handleError(
    message: Record<string, unknown>,
    dashboardStore: DashboardStateSink,
  ): HandledMessage {
    if (message.scope === 'protocol') {
      console.warn('[WS] Protocol error:', message.code, message.message);
      return null;
    }
    if (typeof message.code !== 'string' || typeof message.message !== 'string') return null;

    const subscriptionId = typeof message.subscription_id === 'string'
      ? message.subscription_id
      : undefined;

    if (message.scope === 'service') {
      if (
        serviceToken.value
        && (subscriptionId === undefined || serviceToken.value === subscriptionId)
      ) {
        serviceToken.value = null;
        serviceCursor.value = -1;
      }
      return 'message';
    }
    if (message.scope !== 'device') return null;

    // Stale device errors from a replaced subscription are never applied.
    const deviceId = typeof message.device_id === 'string' ? message.device_id : undefined;
    const active = deviceSubscription.value;
    if (!active || !deviceId || deviceId !== active.deviceId) return null;
    if (subscriptionId !== undefined && subscriptionId !== active.token) return null;

    dashboardStore.setDeviceError(deviceId, message.code);
    dashboardStore.markDeviceReset(deviceId);

    if (FATAL_DEVICE_ERRORS[message.code]) {
      deviceSubscription.value = null;
      dashboardStore.clearDevice(deviceId);
      clearDeviceOverrides(deviceId);
      invalidateManagedDeviceConfig(deviceId);
      useDeviceRegistryStore().removeDevice(deviceId);
      if (desiredDeviceId.value === deviceId) desiredDeviceId.value = null;
      sendCommand({ type: 'unsubscribe' });
      return 'message';
    }
    if (TRANSIENT_DEVICE_ERRORS[message.code]) {
      // Keep the selection and the stale payload; nothing is live any more.
      deviceSubscription.value = null;
      return 'message';
    }
    console.warn('[WS] Device subscription error:', message.code);
    return 'message';
  }

  function handleMessage(message: unknown): HandledMessage {
    const frame = asJsonRecord(message);
    if (!frame || typeof frame.type !== 'string') {
      console.warn('[WS] Invalid message envelope');
      return null;
    }
    const dashboardStore = useDashboardStore();
    switch (frame.type) {
      case 'snapshot':
        return handleDeviceSnapshot(frame, dashboardStore);
      case 'update':
        return handleDeviceUpdate(frame, dashboardStore);
      case 'connection_status':
        return handleDeviceConnectionStatus(frame, dashboardStore);
      case 'reset':
        return handleDeviceReset(frame, dashboardStore);
      case 'device_deleted':
        return handleDeviceDeleted(frame, dashboardStore);
      case 'service_snapshot':
        return handleServiceFrame(frame, dashboardStore, true);
      case 'service_update':
        return handleServiceFrame(frame, dashboardStore, false);
      case 'unsubscribed':
        return handleUnsubscribed(frame);
      case 'error':
        return handleError(frame, dashboardStore);
      default:
        console.warn('[WS] Unknown message type:', frame.type);
        return null;
    }
  }

  return {
    connectionState,
    reconnectAttempt,
    lastMessageAt,
    offline,
    sessionExpired,
    deviceSubscription,
    serviceToken,
    serviceCursor,
    desiredDeviceId,
    connect,
    disconnect,
    setSelectedDevice,
  };
});
