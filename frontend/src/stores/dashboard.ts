import { defineStore } from 'pinia';
import { ref, computed } from 'vue';
import type {
  SystemInfo,
  GatewayInfo,
  InterfaceSummary,
  IspInfo,
  LatencyProbe,
  TrafficPoint,
  WifiInfo,
  IspStability,
  InterfaceStatus,
  DashboardSnapshot,
  DashboardUpdate,
  ServiceProbesPayload,
  WanEntry,
  WanIspInfo,
} from '@/types/dashboard';
import type { TimeRange } from '@/types/charts';
import { timeRangeToMs } from '@/types/charts';
import { reconcileDeviceOverrides } from '@/composables/useDeviceOverrides';
import {
  DEFAULT_SYSTEM_INFO,
  DEFAULT_GATEWAY_INFO,
  DEFAULT_INTERFACE_SUMMARY,
  DEFAULT_ISP_INFO,
  DEFAULT_WIFI_INFO,
  DEFAULT_STABILITY,
} from '@/types/dashboard';
import { useDeviceRegistryStore } from './deviceRegistry';

/** All live data for one managed device. Never shared across devices. */
export interface DeviceDashboardState {
  system: SystemInfo;
  gateway: GatewayInfo;
  interfaces: InterfaceSummary;
  isp: IspInfo;
  wifi: WifiInfo;
  interfaceStatuses: InterfaceStatus[];
  wans: WanEntry[];
  wansIsp: WanIspInfo[];
  trafficBuffer: TrafficPoint[];
  wanTrafficBuffers: Record<string, TrafficPoint[]>;
  /** Device-scoped live WAN buffer key. */
  selectedWan: string | null;
  /** Device-scoped canonical traffic interface key when known. */
  selectedInterfaceKey: string | null;
  routerosConnected: boolean;
  lastPollTimestamp: string | null;
  lastEventAtMs: number | null;
  lastError: string | null;
}

function createDeviceState(): DeviceDashboardState {
  return {
    system: { ...DEFAULT_SYSTEM_INFO },
    gateway: { ...DEFAULT_GATEWAY_INFO, wans: [] },
    interfaces: { ...DEFAULT_INTERFACE_SUMMARY },
    isp: { ...DEFAULT_ISP_INFO, wans: [] },
    wifi: { ...DEFAULT_WIFI_INFO, devices: [] },
    interfaceStatuses: [],
    wans: [],
    wansIsp: [],
    trafficBuffer: [],
    wanTrafficBuffers: {},
    selectedWan: null,
    selectedInterfaceKey: null,
    routerosConnected: false,
    lastPollTimestamp: null,
    lastEventAtMs: null,
    lastError: null,
  };
}

function createStability(): IspStability {
  return {
    ...DEFAULT_STABILITY,
    segments: DEFAULT_STABILITY.segments.map(segment => ({ ...segment })),
  };
}

/**
 * Device-keyed dashboard state. Every write names its device explicitly; the
 * read-only selectors derive the active view from the registry selection.
 * Host-level probe results and the transport flag stay global.
 */
export const useDashboardStore = defineStore('dashboard', () => {
  const byDevice = ref<Record<string, DeviceDashboardState>>({});

  const latencyProbes = ref<LatencyProbe[]>([]);
  const stability = ref<IspStability>(createStability());
  const wsConnected = ref(false);
  const freshnessNowMs = ref(Date.now());
  const trafficTimeRange = ref<TimeRange>('1H');

  const activeDeviceId = computed(() => useDeviceRegistryStore().selectedDeviceId);
  const activeDevice = computed<DeviceDashboardState | null>(() => {
    const deviceId = activeDeviceId.value;
    return deviceId ? byDevice.value[deviceId] ?? null : null;
  });

  // ── Read-only active selectors ──────────────────────
  const system = computed<SystemInfo>(() => activeDevice.value?.system ?? DEFAULT_SYSTEM_INFO);
  const gateway = computed<GatewayInfo>(
    () => activeDevice.value?.gateway ?? DEFAULT_GATEWAY_INFO,
  );
  const interfaces = computed<InterfaceSummary>(
    () => activeDevice.value?.interfaces ?? DEFAULT_INTERFACE_SUMMARY,
  );
  const isp = computed<IspInfo>(() => activeDevice.value?.isp ?? DEFAULT_ISP_INFO);
  const wifi = computed<WifiInfo>(() => activeDevice.value?.wifi ?? DEFAULT_WIFI_INFO);
  const interfaceStatuses = computed<InterfaceStatus[]>(
    () => activeDevice.value?.interfaceStatuses ?? [],
  );
  const wans = computed<WanEntry[]>(() => activeDevice.value?.wans ?? []);
  const wansIsp = computed<WanIspInfo[]>(() => activeDevice.value?.wansIsp ?? []);
  const selectedWan = computed(() => activeDevice.value?.selectedWan ?? null);
  const selectedInterfaceKey = computed(
    () => activeDevice.value?.selectedInterfaceKey ?? null,
  );
  const routerosConnected = computed(() => activeDevice.value?.routerosConnected ?? false);
  const lastPollTimestamp = computed(() => activeDevice.value?.lastPollTimestamp ?? null);
  const lastError = computed(() => activeDevice.value?.lastError ?? null);

  const totalDownloadBps = computed(() => {
    if (wans.value.length > 0) {
      return wans.value.reduce((sum, wan) => sum + wan.download_bps, 0);
    }
    return isp.value.download_bps;
  });
  const totalUploadBps = computed(() => {
    if (wans.value.length > 0) {
      return wans.value.reduce((sum, wan) => sum + wan.upload_bps, 0);
    }
    return isp.value.upload_bps;
  });

  const selectedWanEntry = computed(() => {
    if (!selectedWan.value) return null;
    return wans.value.find(wan => wan.wan_name === selectedWan.value) ?? null;
  });
  const currentDownloadBps = computed(() =>
    selectedWanEntry.value?.download_bps ?? totalDownloadBps.value,
  );
  const currentUploadBps = computed(() =>
    selectedWanEntry.value?.upload_bps ?? totalUploadBps.value,
  );

  const isLive = computed(() => {
    if (!wsConnected.value || !activeDevice.value?.routerosConnected) return false;
    const timestamp = lastPollTimestamp.value;
    if (!timestamp) return false;
    const lastPollMs = Date.parse(timestamp);
    return Number.isFinite(lastPollMs) && freshnessNowMs.value - lastPollMs <= 45_000;
  });
  const systemUptimeFormatted = computed(() => system.value.uptime || '—');
  const downloadRate = computed(() => formatRate(currentDownloadBps.value));
  const uploadRate = computed(() => formatRate(currentUploadBps.value));
  const onlineRateFormatted = computed(() => `${stability.value.online_rate.toFixed(1)}%`);

  const trafficPoints = computed(() =>
    pruneByTimestamp(activeDevice.value?.trafficBuffer ?? [], trafficTimeRange.value),
  );
  const hasMultipleWans = computed(() => wans.value.length > 1);
  const wanNames = computed(() => wans.value.map(wan => wan.wan_name));
  const wanTrafficPoints = computed(() => {
    if (!selectedWan.value) return [] as TrafficPoint[];
    const buffer = activeDevice.value?.wanTrafficBuffers[selectedWan.value];
    if (!buffer) return [] as TrafficPoint[];
    return pruneByTimestamp(buffer, trafficTimeRange.value);
  });

  // ── Explicit device writes ──────────────────────────

  function ensureDevice(deviceId: string): DeviceDashboardState {
    const existing = byDevice.value[deviceId];
    if (existing) return existing;
    const created = createDeviceState();
    byDevice.value = { ...byDevice.value, [deviceId]: created };
    return created;
  }

  function applySnapshot(deviceId: string, snapshot: DashboardSnapshot): void {
    reconcileDeviceOverrides(deviceId);
    const record = ensureDevice(deviceId);
    record.system = snapshot.system;
    record.gateway = snapshot.gateway;
    record.interfaces = snapshot.interfaces;
    record.isp = snapshot.isp;
    record.trafficBuffer = pruneByTimestamp(snapshot.traffic.points, '6H');
    record.wifi = snapshot.wifi;
    record.interfaceStatuses = snapshot.interface_statuses;
    applyWans(record, snapshot.wans || []);
    record.wansIsp = snapshot.wans_isp || [];

    const buffers: Record<string, TrafficPoint[]> = {};
    for (const point of snapshot.wan_traffic_points ?? []) {
      if (!point.wan_name) continue;
      buffers[point.wan_name] = pruneByTimestamp(
        [...(buffers[point.wan_name] ?? []), point],
        '6H',
      );
    }
    record.wanTrafficBuffers = buffers;

    record.routerosConnected = true;
    record.lastPollTimestamp = snapshot.timestamp;
    record.lastEventAtMs = Date.now();
    record.lastError = null;
    freshnessNowMs.value = Date.now();
  }

  function applyUpdate(deviceId: string, update: DashboardUpdate): void {
    const record = ensureDevice(deviceId);
    if (update.system) Object.assign(record.system, update.system);
    if (update.gateway) Object.assign(record.gateway, update.gateway);
    if (update.interfaces) Object.assign(record.interfaces, update.interfaces);
    if (update.isp) Object.assign(record.isp, update.isp);
    if (update.traffic) {
      record.trafficBuffer = pruneByTimestamp(
        [...record.trafficBuffer, update.traffic],
        '6H',
      );
    }
    if (update.wifi) {
      reconcileDeviceOverrides(deviceId);
      Object.assign(record.wifi, update.wifi);
    }
    if (update.interface_statuses) record.interfaceStatuses = update.interface_statuses;

    if (update.wans) applyWans(record, update.wans);
    if (update.wans_isp) record.wansIsp = update.wans_isp;
    if (update.wan_traffic_points && update.wan_traffic_points.length > 0) {
      const buffers = { ...record.wanTrafficBuffers };
      for (const point of update.wan_traffic_points) {
        if (!point.wan_name) continue;
        buffers[point.wan_name] = pruneByTimestamp(
          [...(buffers[point.wan_name] ?? []), point],
          '6H',
        );
      }
      record.wanTrafficBuffers = buffers;
    }

    record.lastPollTimestamp = update.timestamp;
    record.routerosConnected = true;
    record.lastEventAtMs = Date.now();
    record.lastError = null;
    freshnessNowMs.value = Date.now();
  }

  function applyConnectionStatus(
    deviceId: string,
    connected: boolean,
    lastPoll: string | null,
  ): void {
    const record = ensureDevice(deviceId);
    record.routerosConnected = connected;
    if (lastPoll) record.lastPollTimestamp = lastPoll;
    record.lastEventAtMs = Date.now();
    record.lastError = null;
  }

  function applyServiceSnapshot(data: ServiceProbesPayload): void {
    latencyProbes.value = data.latency_probes;
    stability.value = data.stability;
  }

  function applyServiceUpdate(data: ServiceProbesPayload): void {
    latencyProbes.value = data.latency_probes;
    stability.value = data.stability;
  }

  /** The generation ended: the old payload stays but is no longer live. */
  function markDeviceReset(deviceId: string): void {
    const record = byDevice.value[deviceId];
    if (!record) return;
    record.routerosConnected = false;
    record.lastEventAtMs = Date.now();
  }

  function setDeviceError(deviceId: string, code: string | null): void {
    const record = byDevice.value[deviceId];
    if (!record) return;
    record.lastError = code;
  }

  function clearDevice(deviceId: string): void {
    if (!(deviceId in byDevice.value)) return;
    const next = { ...byDevice.value };
    delete next[deviceId];
    byDevice.value = next;
  }

  /** Evict live buffers but keep the two UI selection preferences. */
  function evictDeviceLive(deviceId: string): void {
    const record = byDevice.value[deviceId];
    if (!record) return;
    const fresh = createDeviceState();
    fresh.selectedWan = record.selectedWan;
    fresh.selectedInterfaceKey = record.selectedInterfaceKey;
    byDevice.value = { ...byDevice.value, [deviceId]: fresh };
  }

  function retainDevices(deviceIds: readonly string[]): void {
    const allowed = new Set(deviceIds);
    const next: Record<string, DeviceDashboardState> = {};
    for (const [deviceId, record] of Object.entries(byDevice.value)) {
      if (allowed.has(deviceId)) next[deviceId] = record;
    }
    byDevice.value = next;
  }

  function clearAll(): void {
    byDevice.value = {};
    latencyProbes.value = [];
    stability.value = createStability();
    wsConnected.value = false;
    trafficTimeRange.value = '1H';
    freshnessNowMs.value = Date.now();
  }

  function setTrafficTimeRange(range: TimeRange): void {
    trafficTimeRange.value = range;
  }

  function refreshFreshness(now = Date.now()): void {
    freshnessNowMs.value = now;
  }

  function validWanName(record: DeviceDashboardState, wanName: string | null): string | null {
    if (!wanName) return null;
    return record.wans.some(wan => wan.wan_name === wanName) ? wanName : null;
  }

  function selectWan(wanName: string | null): void {
    const record = activeDevice.value;
    if (!record) return;
    record.selectedWan = validWanName(record, wanName);
    record.selectedInterfaceKey = null;
  }

  function selectInterface(interfaceKey: string | null, wanName: string | null): void {
    const record = activeDevice.value;
    if (!record) return;
    record.selectedInterfaceKey = interfaceKey;
    record.selectedWan = validWanName(record, wanName);
  }

  function deviceState(deviceId: string): DeviceDashboardState | null {
    return byDevice.value[deviceId] ?? null;
  }

  function applyWans(record: DeviceDashboardState, nextWans: WanEntry[]): void {
    record.wans = nextWans;
    const validNames = new Set(nextWans.map(wan => wan.wan_name));
    if (
      nextWans.length <= 1
      || (record.selectedWan && !validNames.has(record.selectedWan))
    ) {
      record.selectedWan = null;
    }

    const nextBuffers: Record<string, TrafficPoint[]> = {};
    for (const [name, points] of Object.entries(record.wanTrafficBuffers)) {
      if (validNames.has(name)) nextBuffers[name] = points;
    }
    record.wanTrafficBuffers = nextBuffers;
  }

  return {
    // Device-keyed state and explicit writes
    byDevice,
    activeDeviceId,
    activeDevice,
    applySnapshot,
    applyUpdate,
    applyConnectionStatus,
    applyServiceSnapshot,
    applyServiceUpdate,
    markDeviceReset,
    setDeviceError,
    clearDevice,
    evictDeviceLive,
    retainDevices,
    clearAll,
    selectWan,
    selectInterface,
    setTrafficTimeRange,
    refreshFreshness,
    deviceState,

    // Global host-level state
    latencyProbes,
    stability,
    wsConnected,
    trafficTimeRange,

    // Read-only active selectors
    system,
    gateway,
    interfaces,
    isp,
    wifi,
    interfaceStatuses,
    wans,
    wansIsp,
    selectedWan,
    selectedInterfaceKey,
    routerosConnected,
    lastPollTimestamp,
    lastError,
    totalDownloadBps,
    totalUploadBps,
    currentDownloadBps,
    currentUploadBps,
    isLive,
    systemUptimeFormatted,
    downloadRate,
    uploadRate,
    onlineRateFormatted,
    hasMultipleWans,
    wanNames,
    trafficPoints,
    wanTrafficPoints,
  };
});

/** Filter traffic points by actual timestamp, keeping only those within the window. */
function pruneByTimestamp(points: TrafficPoint[], range: TimeRange): TrafficPoint[] {
  const cutoff = Date.now() - timeRangeToMs(range);
  return points.filter(point => new Date(point.timestamp).getTime() >= cutoff);
}

function formatRate(bps: number): string {
  if (bps === 0) return '0 bps';
  const mbps = bps / 1_000_000;
  if (mbps >= 1) return `${mbps.toFixed(1)} Mbps`;
  const kbps = bps / 1_000;
  return `${kbps.toFixed(1)} Kbps`;
}
