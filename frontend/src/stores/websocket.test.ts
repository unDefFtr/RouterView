import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { flushPromises } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import type { DashboardSnapshot, LatencyProbe, Device } from '@/types/dashboard';
import {
  resetDeviceOverrides,
  useDeviceOverrides,
} from '@/composables/useDeviceOverrides';
import { useDashboardStore } from './dashboard';
import { useWebSocketStore } from './websocket';

const apiMocks = vi.hoisted(() => ({
  fetchAuthStatus: vi.fn(),
  listManagedDevices: vi.fn(),
  fetchDeviceOverrides: vi.fn(),
  updateDeviceOverride: vi.fn(),
  invalidateManagedDeviceConfig: vi.fn(),
}));

vi.mock('@/api', () => apiMocks);

class MockWebSocket {
  static readonly CONNECTING = 0;
  static readonly OPEN = 1;
  static readonly CLOSING = 2;
  static readonly CLOSED = 3;
  static readonly instances: MockWebSocket[] = [];

  readonly url: string;
  readyState = MockWebSocket.CONNECTING;
  onopen: ((event: Event) => void) | null = null;
  onmessage: ((event: MessageEvent) => void) | null = null;
  onclose: ((event: CloseEvent) => void) | null = null;
  onerror: ((event: Event) => void) | null = null;
  readonly send = vi.fn();
  readonly close = vi.fn((code?: number, reason?: string) => {
    void code;
    void reason;
    this.readyState = MockWebSocket.CLOSED;
  });

  constructor(url: string) {
    this.url = url;
    MockWebSocket.instances.push(this);
  }

  open() {
    this.readyState = MockWebSocket.OPEN;
    this.onopen?.(new Event('open'));
  }

  serverClose(code = 1006, reason = 'network') {
    this.readyState = MockWebSocket.CLOSED;
    this.onclose?.({ code, reason, wasClean: code === 1000 } as CloseEvent);
  }

  serverMessage(data: unknown) {
    this.onmessage?.({ data: JSON.stringify(data) } as MessageEvent);
  }
}

const WS_URL = 'wss://routerview.test/ws/v2';

function snapshotData(model: string): DashboardSnapshot {
  return {
    system: {
      model,
      version: '7.15',
      uptime: '1d',
      uptime_seconds: 86_400,
      cpu_load: 1,
      free_memory: 1,
      total_memory: 2,
      total_hdd: 3,
      free_hdd: 1,
      architecture: 'arm64',
      board_name: 'rb5009',
    },
    gateway: {
      wan_interface: 'ether1',
      wan_ip: '192.0.2.2',
      gateway_ip: '192.0.2.1',
      wan_online: true,
      ip_allocations: 1,
      wans: [],
    },
    interfaces: { ethernet_count: 2, wifi_count: 1, connected_devices: 3, wifi_online: true },
    isp: {
      name: 'ISP',
      online: true,
      monthly_usage_gb: 1,
      download_bps: 1_000,
      upload_bps: 100,
      connection_count: 5,
      wans: [],
    },
    traffic: { points: [] },
    wifi: {
      interface_count: 1,
      client_count: 0,
      packet_loss_pct: 0,
      retransmit_pct: 0,
      devices: [],
    },
    interface_statuses: [],
    timestamp: new Date().toISOString(),
    wans: [],
    wans_isp: [],
    wan_traffic_points: [],
  };
}

function sentCommands(socket: MockWebSocket): Array<Record<string, unknown>> {
  return socket.send.mock.calls.map(call => JSON.parse(String(call[0])) as Record<string, unknown>);
}

function selectAndSnapshot(
  store: ReturnType<typeof useWebSocketStore>,
  socket: MockWebSocket,
  deviceId: string,
  model: string,
): { token: string; generation: number } {
  store.setSelectedDevice(deviceId);
  const subscription = store.deviceSubscription;
  if (!subscription) throw new Error('device subscription was not created');
  socket.serverMessage({
    type: 'snapshot',
    device_id: deviceId,
    subscription_id: subscription.token,
    runtime_generation: 1,
    sequence: 1,
    data: snapshotData(model),
  });
  return { token: subscription.token, generation: 1 };
}

describe('websocket v2 store', () => {
  const activeStores: Array<ReturnType<typeof useWebSocketStore>> = [];

  function createStore() {
    const store = useWebSocketStore();
    activeStores.push(store);
    return store;
  }

  beforeEach(() => {
    vi.useFakeTimers();
    setActivePinia(createPinia());
    MockWebSocket.instances.length = 0;
    apiMocks.fetchAuthStatus.mockReset();
    apiMocks.fetchAuthStatus.mockResolvedValue({
      setup_required: false, authenticated: true, oidc: null,
    });
    apiMocks.listManagedDevices.mockReset();
    apiMocks.listManagedDevices.mockResolvedValue([]);
    apiMocks.fetchDeviceOverrides.mockReset();
    apiMocks.fetchDeviceOverrides.mockResolvedValue([]);
    apiMocks.updateDeviceOverride.mockReset();
    apiMocks.updateDeviceOverride.mockResolvedValue([]);
    resetDeviceOverrides();
    Object.defineProperty(navigator, 'onLine', { configurable: true, value: true });
    vi.stubGlobal('WebSocket', MockWebSocket);
  });

  afterEach(() => {
    for (const store of activeStores) store.disconnect();
    activeStores.length = 0;
    vi.useRealTimers();
    vi.unstubAllGlobals();
  });

  it('subscribes the service stream only when no device is desired', () => {
    const store = createStore();
    store.connect(WS_URL);
    const socket = MockWebSocket.instances[0];
    socket.open();

    const commands = sentCommands(socket);
    expect(commands.map(command => command.type)).toEqual(['subscribe_service']);
    expect(store.deviceSubscription).toBeNull();
  });

  it('subscribes the desired device with a fresh token after opening', () => {
    const store = createStore();
    store.connect(WS_URL);
    const socket = MockWebSocket.instances[0];
    socket.open();

    store.setSelectedDevice('device-a');

    const commands = sentCommands(socket);
    expect(commands.map(command => command.type))
      .toEqual(['subscribe_service', 'subscribe']);
    const subscribe = commands[1];
    expect(subscribe.device_id).toBe('device-a');
    expect(store.deviceSubscription?.token).toBe(subscribe.subscription_id);
    expect(store.desiredDeviceId).toBe('device-a');
  });

  it('uses a fresh token for every selection, including A -> B -> A', () => {
    const store = createStore();
    store.connect(WS_URL);
    const socket = MockWebSocket.instances[0];
    socket.open();

    store.setSelectedDevice('device-a');
    store.setSelectedDevice('device-b');
    store.setSelectedDevice('device-a');

    const subscriptions = sentCommands(socket).filter(command => command.type === 'subscribe');
    expect(subscriptions.map(command => command.device_id))
      .toEqual(['device-a', 'device-b', 'device-a']);
    expect(new Set(subscriptions.map(command => command.subscription_id)).size).toBe(3);
  });

  it('ignores frames from a replaced subscription', () => {
    const store = createStore();
    const dashboard = useDashboardStore();
    store.connect(WS_URL);
    const socket = MockWebSocket.instances[0];
    socket.open();
    const { token } = selectAndSnapshot(store, socket, 'device-a', 'A');
    expect(dashboard.deviceState('device-a')?.system.model).toBe('A');

    store.setSelectedDevice('device-b');
    socket.serverMessage({
      type: 'snapshot',
      device_id: 'device-a',
      subscription_id: token,
      runtime_generation: 1,
      sequence: 2,
      data: snapshotData('STALE'),
    });

    expect(dashboard.deviceState('device-a')?.system.model).toBe('A');
    expect(dashboard.deviceState('device-b')).toBeNull();
  });

  it('applies cursor, generation and reset rules', () => {
    const store = createStore();
    const dashboard = useDashboardStore();
    store.connect(WS_URL);
    const socket = MockWebSocket.instances[0];
    socket.open();
    const { token } = selectAndSnapshot(store, socket, 'device-a', 'A');

    const base = {
      device_id: 'device-a',
      subscription_id: token,
      runtime_generation: 1,
    };
    const updateFrame = (sequence: number, model: string) => ({
      ...base,
      type: 'update',
      sequence,
      data: { timestamp: new Date().toISOString(), system: snapshotData(model).system },
    });

    // Duplicate and older sequences are dropped.
    socket.serverMessage(updateFrame(1, 'DUPLICATE'));
    expect(dashboard.deviceState('device-a')?.system.model).toBe('A');

    // A lower generation is dropped.
    socket.serverMessage({
      ...base,
      type: 'snapshot',
      runtime_generation: 0,
      sequence: 9,
      data: snapshotData('OLD-GENERATION'),
    });
    expect(dashboard.deviceState('device-a')?.system.model).toBe('A');

    // A newer generation without a reset is never applied.
    socket.serverMessage({
      ...updateFrame(6, 'GEN2'),
      runtime_generation: 2,
    });
    expect(dashboard.deviceState('device-a')?.system.model).toBe('A');

    // An older same-generation snapshot is dropped.
    socket.serverMessage({
      ...base,
      type: 'snapshot',
      sequence: 0,
      data: snapshotData('OLDER-SNAPSHOT'),
    });
    expect(dashboard.deviceState('device-a')?.system.model).toBe('A');

    // A reset ends the generation: updates must wait for a snapshot.
    socket.serverMessage({ ...base, type: 'reset', sequence: 6, reason: 'runtime_replaced' });
    expect(dashboard.deviceState('device-a')?.routerosConnected).toBe(false);
    socket.serverMessage(updateFrame(7, 'AFTER-RESET'));
    expect(dashboard.deviceState('device-a')?.system.model).toBe('A');

    // The new generation recovers with a snapshot.
    socket.serverMessage({
      ...base,
      runtime_generation: 2,
      type: 'snapshot',
      sequence: 1,
      data: snapshotData('RECOVERED'),
    });
    expect(dashboard.deviceState('device-a')?.system.model).toBe('RECOVERED');
    expect(dashboard.deviceState('device-a')?.routerosConnected).toBe(true);
  });

  it('applies an initial connection status baseline without a payload', () => {
    const store = createStore();
    const dashboard = useDashboardStore();
    store.connect(WS_URL);
    const socket = MockWebSocket.instances[0];
    socket.open();
    store.setSelectedDevice('device-a');
    const token = store.deviceSubscription?.token;
    const lastPoll = new Date(Date.now()).toISOString();

    socket.serverMessage({
      type: 'connection_status',
      device_id: 'device-a',
      subscription_id: token,
      runtime_generation: 4,
      sequence: 0,
      connected: true,
      last_poll: lastPoll,
    });

    const record = dashboard.deviceState('device-a');
    expect(record?.routerosConnected).toBe(true);
    expect(record?.lastPollTimestamp).toBe(lastPoll);
    expect(record?.system.model).toBe('—');
    expect(store.deviceSubscription?.generation).toBe(4);
    expect(store.deviceSubscription?.haveSnapshot).toBe(false);
  });

  it('resubscribes a new socket session with fresh tokens and ignores the old session', async () => {
    vi.spyOn(Math, 'random').mockReturnValue(0);
    const store = createStore();
    store.connect(WS_URL);
    const first = MockWebSocket.instances[0];
    first.open();
    const { token: firstToken } = selectAndSnapshot(store, first, 'device-a', 'A');

    first.serverClose();
    await vi.advanceTimersByTimeAsync(250);
    expect(MockWebSocket.instances).toHaveLength(2);
    const second = MockWebSocket.instances[1];
    second.open();

    const commands = sentCommands(second);
    const subscribe = commands.find(command => command.type === 'subscribe');
    expect(commands.some(command => command.type === 'subscribe_service')).toBe(true);
    expect(subscribe?.device_id).toBe('device-a');
    expect(subscribe?.subscription_id).not.toBe(firstToken);
    expect(store.desiredDeviceId).toBe('device-a');

    second.serverMessage({
      type: 'snapshot',
      device_id: 'device-a',
      subscription_id: firstToken,
      runtime_generation: 1,
      sequence: 2,
      data: snapshotData('OLD-SESSION'),
    });
    const record = useDashboardStore().deviceState('device-a');
    expect(record?.system.model).toBe('A');
    expect(record?.routerosConnected).toBe(false);
  });

  it('clears a deleted device without selecting or subscribing another one', async () => {
    const store = createStore();
    const dashboard = useDashboardStore();
    store.connect(WS_URL);
    const socket = MockWebSocket.instances[0];
    socket.open();
    const { token } = selectAndSnapshot(store, socket, 'device-a', 'A');
    const overrides = useDeviceOverrides();
    const device: Device = {
      mac: 'AA:BB:CC:DD:EE:FF',
      hostname: 'workstation',
      ip: '192.168.88.10',
      device_type: 'desktop',
      signal: null,
      connected_duration: 120,
      dhcp_status: 'bound',
      dhcp_expires: null,
      interface: 'bridge',
      arp_status: 'reachable',
    };
    await overrides.saveOverride('device-a', device.mac, 'Office PC', null);
    expect(overrides.displayName('device-a', device)).toBe('Office PC');
    const sentBefore = socket.send.mock.calls.length;

    socket.serverMessage({
      type: 'device_deleted',
      device_id: 'device-a',
      subscription_id: token,
      runtime_generation: 1,
      sequence: 5,
    });

    expect(dashboard.deviceState('device-a')).toBeNull();
    expect(overrides.displayName('device-a', device)).toBe(device.hostname);
    expect(apiMocks.invalidateManagedDeviceConfig).toHaveBeenCalledWith('device-a');
    expect(store.deviceSubscription).toBeNull();
    expect(store.desiredDeviceId).toBeNull();
    const later = sentCommands(socket).slice(sentBefore);
    expect(later.some(command => command.type === 'subscribe')).toBe(false);
  });

  it('applies service frames with no device selected and never touches device state', () => {
    const store = createStore();
    const dashboard = useDashboardStore();
    store.connect(WS_URL);
    const socket = MockWebSocket.instances[0];
    socket.open();
    const serviceToken = store.serviceToken;
    const probe: LatencyProbe = {
      target: 'dns',
      host: '1.1.1.1',
      latency_ms: 12,
      status: 'good',
      category: 'dns',
    };

    socket.serverMessage({
      type: 'service_snapshot',
      service: 'probes',
      subscription_id: serviceToken,
      sequence: 0,
      data: {
        latency_probes: [probe],
        stability: { online_rate: 99, segments: [], window_minutes: 30 },
        timestamp: new Date().toISOString(),
      },
    });

    expect(dashboard.latencyProbes).toHaveLength(1);
    expect(dashboard.byDevice).toEqual({});

    socket.serverMessage({
      type: 'service_update',
      service: 'probes',
      subscription_id: serviceToken,
      sequence: 0,
      data: {
        latency_probes: [],
        stability: { online_rate: 100, segments: [], window_minutes: 30 },
        timestamp: new Date().toISOString(),
      },
    });
    expect(dashboard.latencyProbes).toHaveLength(1);

    socket.serverMessage({
      type: 'service_update',
      service: 'probes',
      subscription_id: serviceToken,
      sequence: 1,
      data: {
        latency_probes: [],
        stability: { online_rate: 100, segments: [], window_minutes: 30 },
        timestamp: new Date().toISOString(),
      },
    });
    expect(dashboard.latencyProbes).toHaveLength(0);
    expect(store.serviceCursor).toBe(1);
  });

  it('keeps one transport socket across subscription changes', () => {
    const store = createStore();
    store.connect(WS_URL);
    const socket = MockWebSocket.instances[0];
    socket.open();
    store.setSelectedDevice('device-a');
    store.setSelectedDevice('device-b');
    store.setSelectedDevice(null);
    store.setSelectedDevice('device-a');

    expect(MockWebSocket.instances).toHaveLength(1);
    expect(store.deviceSubscription?.deviceId).toBe('device-a');
    expect(sentCommands(socket).filter(command => command.type === 'unsubscribe'))
      .toHaveLength(1);
  });

  it('keeps reconnecting beyond the old ten-attempt limit', async () => {
    vi.spyOn(Math, 'random').mockReturnValue(0);
    const store = createStore();
    store.connect(WS_URL);

    for (let attempt = 0; attempt < 12; attempt++) {
      MockWebSocket.instances.at(-1)?.serverClose();
      await vi.advanceTimersByTimeAsync(250);
    }

    expect(MockWebSocket.instances).toHaveLength(13);
    expect(store.reconnectAttempt).toBe(12);
    store.disconnect();
  });

  it('pauses while offline and reconnects immediately when the browser recovers', async () => {
    const store = createStore();
    const dashboard = useDashboardStore();
    store.connect(WS_URL);
    MockWebSocket.instances[0].open();

    expect(store.connectionState).toBe('connected');
    expect(dashboard.wsConnected).toBe(true);

    window.dispatchEvent(new Event('offline'));
    expect(store.offline).toBe(true);
    expect(store.connectionState).toBe('disconnected');
    expect(dashboard.wsConnected).toBe(false);
    await vi.advanceTimersByTimeAsync(60_000);
    expect(MockWebSocket.instances).toHaveLength(1);

    window.dispatchEvent(new Event('online'));
    expect(store.offline).toBe(false);
    expect(MockWebSocket.instances).toHaveLength(2);
    store.disconnect();
  });

  it('resets reconnect backoff only after a valid device snapshot', async () => {
    vi.spyOn(Math, 'random').mockReturnValue(0);
    const store = createStore();
    store.connect(WS_URL);

    MockWebSocket.instances[0].serverClose();
    await vi.advanceTimersByTimeAsync(250);
    const socket = MockWebSocket.instances[1];
    socket.open();
    store.setSelectedDevice('device-a');
    expect(store.reconnectAttempt).toBe(1);

    const token = store.deviceSubscription?.token;
    socket.serverMessage({
      type: 'snapshot',
      device_id: 'device-a',
      subscription_id: token,
      runtime_generation: 1,
      sequence: 1,
      data: {},
    });
    expect(store.reconnectAttempt).toBe(1);

    socket.serverMessage({
      type: 'snapshot',
      device_id: 'device-a',
      subscription_id: token,
      runtime_generation: 1,
      sequence: 1,
      data: snapshotData('A'),
    });
    expect(store.reconnectAttempt).toBe(0);
  });

  it('resets reconnect backoff after a connection remains stable', async () => {
    vi.spyOn(Math, 'random').mockReturnValue(0);
    const store = createStore();
    store.connect(WS_URL);

    MockWebSocket.instances[0].serverClose();
    await vi.advanceTimersByTimeAsync(250);
    MockWebSocket.instances[1].open();
    expect(store.reconnectAttempt).toBe(1);

    await vi.advanceTimersByTimeAsync(30_000);

    expect(store.reconnectAttempt).toBe(0);
    store.disconnect();
  });

  it('stops reconnecting and exposes session expiry after policy close', async () => {
    const store = createStore();
    store.connect(WS_URL);

    MockWebSocket.instances[0].serverClose(1008, 'session expired');

    expect(store.connectionState).toBe('disconnected');
    expect(store.sessionExpired).toBe(true);
    await vi.advanceTimersByTimeAsync(120_000);
    expect(MockWebSocket.instances).toHaveLength(1);
    store.disconnect();
  });

  it('rechecks authentication after an abnormal handshake close and stops when revoked', async () => {
    apiMocks.fetchAuthStatus.mockResolvedValueOnce({
      setup_required: false,
      authenticated: false,
      oidc: null,
    });
    const store = createStore();
    store.connect(WS_URL);

    MockWebSocket.instances[0].serverClose(1006, 'handshake rejected');
    await flushPromises();

    expect(apiMocks.fetchAuthStatus).toHaveBeenCalledOnce();
    expect(store.connectionState).toBe('disconnected');
    expect(store.sessionExpired).toBe(true);
    await vi.advanceTimersByTimeAsync(120_000);
    expect(MockWebSocket.instances).toHaveLength(1);
    store.disconnect();
  });
});
