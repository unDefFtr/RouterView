<script setup lang="ts">
import { computed, nextTick, onMounted, onUnmounted, ref, watch } from 'vue';
import { storeToRefs } from 'pinia';
import FeatherIcon from '@/components/shared/FeatherIcon.vue';
import { useECharts } from '@/composables/useECharts';
import { useEChartsDataZoom } from '@/composables/useEChartsDataZoom';
import { useDashboardStore } from '@/stores/dashboard';
import { useThemeStore } from '@/stores/theme';
import {
  buildTrafficChartOption,
  HISTORY_TIME_RANGE_OPTIONS,
  timeRangeToMs,
  type TimeRange,
  type TrafficChartData,
} from '@/types/charts';
import {
  fetchTrafficHistory,
  fetchTrafficRouters,
  type TrafficHistoryResponse,
  type TrafficHistorySelector,
  type TrafficInterfaceMetadata,
  type TrafficRouterSource,
} from '@/api/index';
import { useDeviceRegistryStore } from '@/stores/deviceRegistry';
import { trafficSelectorKey } from '@/utils/trafficScope';
import {
  buildTrafficCsv,
  formatByteCount,
  isAbortError,
  resolveTrafficTotals,
  trafficCsvFilename,
  trafficHistoryErrorMessage,
} from '@/utils/trafficHistory';

const themeStore = useThemeStore();
const dashboardStore = useDashboardStore();
const registry = useDeviceRegistryStore();
const { selectedWan } = storeToRefs(dashboardStore);
const isDark = computed(() => themeStore.mode === 'dark');
useEChartsDataZoom();
const { chartRef, initChart, updateOption, hasInstance } = useECharts(isDark);

const selectedRange = ref<TimeRange | 'custom'>('6H');
const customStart = ref('');
const customEnd = ref('');
const loading = ref(false);
const error = ref<string | null>(null);
const directoryLoading = ref(true);
const directoryError = ref<string | null>(null);
const routerSources = ref<TrafficRouterSource[]>([]);
const selectedRouterId = ref<string | null>(null);
const trafficInterfaces = ref<TrafficInterfaceMetadata[]>([]);
const selectedInterfaceId = ref<string | null>(null);
const exporting = ref(false);
const exportError = ref<string | null>(null);
const chartData = ref<TrafficChartData[]>([]);
const intervalSecs = ref<number | null>(null);
const totalDownload = ref(0n);
const totalUpload = ref(0n);
const exactDownload = ref<bigint | null>(null);
const exactUpload = ref<bigint | null>(null);
const estimatedDownload = ref<bigint | null>(null);
const estimatedUpload = ref<bigint | null>(null);
const totalsEstimated = ref(false);
const totalsComplete = ref(true);
const coverageRatio = ref<number | null>(null);
const gapCount = ref<number | null>(null);
let directoryController: AbortController | null = null;
let requestController: AbortController | null = null;
let exportController: AbortController | null = null;
let requestGeneration = 0;

interface SelectOption {
  value: string;
  label: string;
}

interface TimeRangeBounds {
  startMs: number;
  endMs: number;
}

const selectedRouterSource = computed(() => routerSources.value.find(
  source => source.router.id === selectedRouterId.value,
) ?? null);
const routerOptions = computed<SelectOption[]>(() => routerSources.value.map((source) => {
  const router = source.router;
  if (router.identity_source === 'legacy') {
    return { value: router.id, label: '旧版迁移数据' };
  }
  const hardware = router.hardware_identity ? `（${router.hardware_identity}）` : '';
  return { value: router.id, label: `${router.fallback_target}${hardware}` };
}));
const interfaceOptions = computed<SelectOption[]>(() => {
  const nameCounts = new Map<string, number>();
  for (const candidate of trafficInterfaces.value) {
    nameCounts.set(candidate.name, (nameCounts.get(candidate.name) ?? 0) + 1);
  }
  return trafficInterfaces.value.map((candidate) => ({
    value: candidate.id,
    label: (nameCounts.get(candidate.name) ?? 0) > 1
      ? `${candidate.name} (${candidate.id})`
      : candidate.name,
  }));
});
const selectedInterfaceValue = computed(() => selectedInterfaceId.value ?? '');
const intervalLabel = computed(() =>
  intervalSecs.value === null ? '逐点' : `${intervalSecs.value}s`,
);
const staleError = computed(() => error.value !== null && chartData.value.length > 0);
const hasTotalsBreakdown = computed(() =>
  exactDownload.value !== null
  || exactUpload.value !== null
  || estimatedDownload.value !== null
  || estimatedUpload.value !== null,
);
const customTimeValid = computed(() => {
  if (selectedRange.value !== 'custom') return true;
  if (!customStart.value || !customEnd.value) return false;
  const startMs = new Date(customStart.value).getTime();
  const endMs = new Date(customEnd.value).getTime();
  return Number.isFinite(startMs) && Number.isFinite(endMs) && endMs > startMs;
});
const exportDisabled = computed(() =>
  directoryLoading.value
  || directoryError.value !== null
  || selectedRouterId.value === null
  || routerSources.value.length === 0
  || registry.selectionState !== 'selected'
  || !customTimeValid.value
  || loading.value
  || exporting.value,
);

function formatOptionalByteCount(value: bigint | null): string {
  return value === null ? '—' : formatByteCount(value);
}

function trafficSelector(): TrafficHistorySelector | undefined {
  if (!selectedRouterId.value) return undefined;
  if (selectedInterfaceId.value) {
    return { routerId: selectedRouterId.value, interfaceId: selectedInterfaceId.value };
  }
  return { routerId: selectedRouterId.value };
}

function resolveTimeRange(range: TimeRange | 'custom'): TimeRangeBounds | null {
  if (range === 'custom') {
    if (!customStart.value || !customEnd.value) return null;
    const startMs = new Date(customStart.value).getTime();
    const endMs = new Date(customEnd.value).getTime();
    if (!Number.isFinite(startMs) || !Number.isFinite(endMs) || endMs <= startMs) return null;
    return { startMs, endMs };
  }
  const endMs = Date.now();
  return { startMs: endMs - timeRangeToMs(range), endMs };
}

function cancelHistoryRequest(): void {
  requestGeneration++;
  requestController?.abort();
  requestController = null;
  loading.value = false;
}

function cancelExportRequest(): void {
  exportController?.abort();
  exportController = null;
  exporting.value = false;
}

function resetHistoryData(): void {
  chartData.value = [];
  intervalSecs.value = null;
  totalDownload.value = 0n;
  totalUpload.value = 0n;
  exactDownload.value = null;
  exactUpload.value = null;
  estimatedDownload.value = null;
  estimatedUpload.value = null;
  totalsEstimated.value = false;
  totalsComplete.value = true;
  coverageRatio.value = null;
  gapCount.value = null;
}

function applyRouterSource(source: TrafficRouterSource): void {
  selectedRouterId.value = source.router.id;
  trafficInterfaces.value = source.wan_interfaces;
  const matchingInterfaces = selectedWan.value
    ? source.wan_interfaces.filter(candidate => candidate.name === selectedWan.value)
    : [];
  selectedInterfaceId.value = matchingInterfaces.length === 1 ? matchingInterfaces[0].id : null;
}

function clearSelectedDevice(): void {
  selectedRouterId.value = null;
  trafficInterfaces.value = [];
  selectedInterfaceId.value = null;
  resetHistoryData();
}

/**
 * The traffic view is a single-device compatibility surface: it only ever
 * queries the registry's selected managed device. Zero devices and an
 * unresolved selection are explicit states with no implicit fallback.
 */
function applySelection(): void {
  const deviceId = registry.selectedDeviceId;
  if (!deviceId) {
    clearSelectedDevice();
    return;
  }
  const source = routerSources.value.find(candidate => candidate.router.id === deviceId);
  if (!source) {
    clearSelectedDevice();
    return;
  }
  applyRouterSource(source);
  void loadHistory(selectedRange.value);
}

function currentSelectorKey(): string | null {
  const selector = trafficSelector();
  return selector ? trafficSelectorKey(selector) : null;
}

const deviceScopeNotice = computed(() => {
  switch (registry.selectionState) {
    case 'empty':
      return '暂无受管设备，无法加载流量历史';
    case 'selection_required':
      return '检测到多台受管设备，请明确选择设备后再查看流量历史';
    case 'error':
      return '受管设备列表加载失败';
    default:
      break;
  }
  if (
    registry.selectionState === 'selected'
    && !directoryLoading.value
    && selectedRouterId.value === null
  ) {
    return '所选设备尚无流量历史';
  }
  return null;
});

async function loadRouterDirectory(): Promise<void> {
  directoryController?.abort();
  const controller = new AbortController();
  directoryController = controller;
  directoryLoading.value = true;
  directoryError.value = null;
  cancelHistoryRequest();
  cancelExportRequest();
  try {
    const response = await fetchTrafficRouters(controller.signal);
    if (controller.signal.aborted || directoryController !== controller) return;
    routerSources.value = response.routers;
    applySelection();
  } catch (caught: unknown) {
    if (controller.signal.aborted || isAbortError(caught)) return;
    directoryError.value = '设备列表加载失败，请稍后重试';
  } finally {
    if (directoryController === controller) {
      directoryLoading.value = false;
      directoryController = null;
    }
  }
}

function selectInterface(event: Event): void {
  selectedInterfaceId.value = (event.target as HTMLSelectElement).value || null;
  exportError.value = null;
  void loadHistory(selectedRange.value);
}

async function loadHistory(range: TimeRange | 'custom'): Promise<void> {
  cancelHistoryRequest();
  const bounds = resolveTimeRange(range);
  const selector = trafficSelector();
  const deviceId = registry.selectedDeviceId;
  if (!bounds || !selector || !deviceId) {
    if (deviceId && selectedRouterId.value && !bounds) error.value = '结束时间必须大于开始时间';
    return;
  }
  const selectorKey = trafficSelectorKey(selector);
  const routerId = selectedRouterId.value;
  const controller = new AbortController();
  requestController = controller;
  const generation = requestGeneration;
  loading.value = true;
  error.value = null;
  try {
    const response: TrafficHistoryResponse = await fetchTrafficHistory(bounds.startMs, bounds.endMs, selector, controller.signal);
    if (generation !== requestGeneration) return;
    if (
      registry.selectedDeviceId !== deviceId
      || selectedRouterId.value !== routerId
      || currentSelectorKey() !== selectorKey
    ) return;
    chartData.value = response.points.map(point => ({ timestamp: new Date(point.timestamp_ms).toISOString(), download_bps: point.download_bps, upload_bps: point.upload_bps }));
    intervalSecs.value = response.bucket_size_ms === undefined ? response.interval_secs ?? null : response.bucket_size_ms / 1_000;
    const totals = resolveTrafficTotals(response);
    totalDownload.value = totals.downloadBytes;
    totalUpload.value = totals.uploadBytes;
    exactDownload.value = totals.exactDownloadBytes;
    exactUpload.value = totals.exactUploadBytes;
    estimatedDownload.value = totals.estimatedDownloadBytes;
    estimatedUpload.value = totals.estimatedUploadBytes;
    totalsEstimated.value = totals.estimated;
    totalsComplete.value = totals.complete;
    coverageRatio.value = totals.coverageRatio;
    gapCount.value = totals.gapCount;
    await nextTick();
    renderChart();
  } catch (caught: unknown) {
    if (controller.signal.aborted || generation !== requestGeneration || isAbortError(caught)) return;
    if (registry.selectedDeviceId !== deviceId || currentSelectorKey() !== selectorKey) return;
    error.value = trafficHistoryErrorMessage(caught);
  } finally {
    if (generation === requestGeneration) {
      loading.value = false;
      requestController = null;
    }
  }
}

async function exportCsv(): Promise<void> {
  const bounds = resolveTimeRange(selectedRange.value);
  const selector = trafficSelector();
  const deviceId = registry.selectedDeviceId;
  if (!bounds || !selector || !deviceId) {
    exportError.value = 'CSV 导出失败，请稍后重试';
    return;
  }
  const selectorKey = trafficSelectorKey(selector);
  const routerId = selectedRouterId.value;
  cancelExportRequest();
  const controller = new AbortController();
  exportController = controller;
  exporting.value = true;
  exportError.value = null;
  try {
    const response = await fetchTrafficHistory(bounds.startMs, bounds.endMs, selector, controller.signal, 5_000);
    if (controller.signal.aborted || exportController !== controller) return;
    if (
      registry.selectedDeviceId !== deviceId
      || selectedRouterId.value !== routerId
      || currentSelectorKey() !== selectorKey
    ) return;
    const csv = buildTrafficCsv(response, bounds.startMs, bounds.endMs);
    const filename = trafficCsvFilename(response, bounds.startMs, bounds.endMs);
    const url = URL.createObjectURL(new Blob([csv], { type: 'text/csv;charset=utf-8' }));
    const anchor = document.createElement('a');
    anchor.href = url;
    anchor.download = filename;
    anchor.hidden = true;
    document.body.append(anchor);
    anchor.click();
    anchor.remove();
    setTimeout(() => URL.revokeObjectURL(url), 0);
  } catch (caught: unknown) {
    if (controller.signal.aborted || isAbortError(caught)) return;
    if (registry.selectedDeviceId !== deviceId) return;
    exportError.value = 'CSV 导出失败，请稍后重试';
  } finally {
    if (exportController === controller) {
      exporting.value = false;
      exportController = null;
    }
  }
}

function renderChart(): void {
  if (!chartRef.value || chartData.value.length === 0) return;
  const option = buildTrafficChartOption(chartData.value, isDark.value, selectedRange.value === 'custom' ? '7D' : selectedRange.value, { dataZoom: true });
  if (hasInstance()) updateOption(option, false);
  else initChart(option);
}

function selectRange(range: TimeRange): void {
  selectedRange.value = range;
  exportError.value = null;
  void loadHistory(range);
}

function selectCustom(): void {
  selectedRange.value = 'custom';
  const now = new Date();
  customEnd.value = toLocalDatetime(now);
  customStart.value = toLocalDatetime(new Date(now.getTime() - 24 * 3_600 * 1_000));
}

function toLocalDatetime(date: Date): string {
  const pad = (value: number) => String(value).padStart(2, '0');
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}T${pad(date.getHours())}:${pad(date.getMinutes())}`;
}

function applyCustom(): void {
  exportError.value = null;
  void loadHistory('custom');
}

watch([chartData, isDark], () => nextTick(renderChart), { deep: true });

watch(
  () => [registry.selectedDeviceId, registry.selectionState],
  () => {
    cancelHistoryRequest();
    cancelExportRequest();
    resetHistoryData();
    error.value = null;
    exportError.value = null;
    if (directoryLoading.value || directoryError.value !== null) return;
    applySelection();
  },
);

onMounted(() => void loadRouterDirectory());
onUnmounted(() => {
  directoryController?.abort();
  cancelHistoryRequest();
  cancelExportRequest();
});
</script>
<template>
  <div class="traffic-view">
    <div class="card traffic-card">
      <div class="traffic-header">
        <div class="traffic-title-row">
          <FeatherIcon name="bar-chart-2" :size="18" />
          <span class="traffic-title">流量历史</span>
        </div>
        <div class="range-controls">
          <div class="range-controls-top">
            <select
              class="wan-select"
              aria-label="选择 WAN 接口"
              :value="selectedInterfaceValue"
              :disabled="directoryLoading || routerSources.length === 0 || selectedRouterId === null || registry.selectionState !== 'selected'"
              @change="selectInterface"
            >
              <option value="">全部 (合计)</option>
              <option v-for="option in interfaceOptions" :key="option.value" :value="option.value">
                {{ option.label }}
              </option>
            </select>
            <button
              class="apply-btn export-btn"
              type="button"
              :disabled="exportDisabled"
              @click="exportCsv"
            >
              <FeatherIcon name="download" :size="14" />
              <span>{{ exporting ? '导出中…' : '导出 CSV' }}</span>
            </button>
            <div class="time-range-switcher">
              <button
                v-for="opt in HISTORY_TIME_RANGE_OPTIONS"
                :key="opt.key"
                class="time-btn"
                type="button"
                :aria-pressed="selectedRange === opt.key"
                :class="{ active: selectedRange === opt.key }"
                :disabled="loading"
                @click="selectRange(opt.key)"
              >
                {{ opt.label }}
              </button>
              <button
                class="time-btn"
                type="button"
                :aria-pressed="selectedRange === 'custom'"
                :class="{ active: selectedRange === 'custom' }"
                :disabled="loading"
                @click="selectCustom"
              >
                自定义
              </button>
            </div>
          </div>
          <div v-if="selectedRange === 'custom'" class="custom-range">
            <input aria-label="开始时间" type="datetime-local" class="date-input" v-model="customStart" :max="customEnd" />
            <span class="date-sep">—</span>
            <input aria-label="结束时间" type="datetime-local" class="date-input" v-model="customEnd" :min="customStart" />
            <button class="apply-btn" type="button" :disabled="loading" @click="applyCustom">
              <FeatherIcon name="search" :size="14" />
              <span>查询</span>
            </button>
          </div>
        </div>
      </div>
      <div v-if="directoryError" class="page-error" role="alert">
        <span>{{ directoryError }}</span>
        <button class="retry-btn" type="button" @click="loadRouterDirectory">重试</button>
      </div>
      <div v-else-if="deviceScopeNotice" class="page-error" role="status">
        {{ deviceScopeNotice }}
      </div>
      <div v-else-if="!directoryLoading && routerSources.length === 0" class="page-error">
        暂无可用的 RouterOS 流量设备
      </div>
      <div v-if="exportError" class="export-error" role="alert">{{ exportError }}</div>
      <div class="traffic-summary">
        <div class="summary-item download">
          <FeatherIcon name="download" :size="14" />
          <div class="summary-text"><span class="summary-label">总下载</span><span class="summary-value mono" :title="`${totalDownload.toString()} bytes`">{{ totalsEstimated ? '≈' : '' }}{{ formatByteCount(totalDownload) }}</span></div>
        </div>
        <div class="summary-item upload">
          <FeatherIcon name="upload" :size="14" />
          <div class="summary-text"><span class="summary-label">总上传</span><span class="summary-value mono" :title="`${totalUpload.toString()} bytes`">{{ totalsEstimated ? '≈' : '' }}{{ formatByteCount(totalUpload) }}</span></div>
        </div>
        <div class="summary-item meta"><span class="summary-label">数据间隔</span><span class="summary-value mono">{{ intervalLabel }}</span></div>
        <div v-if="!totalsComplete" class="summary-item coverage" role="status"><FeatherIcon name="alert-triangle" :size="13" /><span>数据不完整{{ coverageRatio !== null ? ` (${(coverageRatio * 100).toFixed(0)}%)` : '' }}{{ gapCount ? `，${gapCount} 个缺口` : '' }}</span></div>
        <div v-if="hasTotalsBreakdown" class="summary-breakdown" role="status">
          <span v-if="exactDownload !== null || exactUpload !== null">精确：下载 {{ formatOptionalByteCount(exactDownload) }} / 上传 {{ formatOptionalByteCount(exactUpload) }}</span>
          <span v-if="estimatedDownload !== null || estimatedUpload !== null">估算：下载 {{ formatOptionalByteCount(estimatedDownload) }} / 上传 {{ formatOptionalByteCount(estimatedUpload) }}</span>
        </div>
      </div>
      <div class="chart-body" :aria-busy="loading">
        <div v-if="staleError" class="stale-warning" role="alert"><FeatherIcon name="alert-triangle" :size="14" /><span>更新失败，当前显示上次成功加载的数据：{{ error }}</span><button type="button" @click="loadHistory(selectedRange)">重试</button></div>
        <div v-if="loading && chartData.length === 0" class="chart-state"><span class="spinner" /><span>加载中...</span></div>
        <div v-else-if="error && chartData.length === 0" class="chart-state error" role="alert"><FeatherIcon name="alert-triangle" :size="24" /><span>{{ error }}</span><button class="retry-btn" type="button" @click="loadHistory(selectedRange)">重试</button></div>
        <div v-else-if="chartData.length === 0" class="chart-state"><FeatherIcon name="bar-chart-2" :size="48" :stroke-width="1" /><span>所选范围内暂无流量数据</span></div>
        <div v-show="chartData.length > 0" ref="chartRef" class="chart-canvas" />
      </div>
    </div>
  </div>
</template>
<style scoped>
.traffic-view {
  padding: var(--content-gap);
  height: 100%;
  min-height: 620px;
  overflow: hidden;
}

.traffic-card {
  display: flex;
  flex-direction: column;
  gap: 16px;
  height: 100%;
  overflow: hidden;
}

.traffic-header {
  display: flex;
  justify-content: space-between;
  align-items: center;
  flex-wrap: wrap;
  gap: 12px;
  flex-shrink: 0;
}

.export-btn {
  white-space: nowrap;
}

.page-error,
.export-error {
  display: flex;
  align-items: center;
  gap: 12px;
  flex-wrap: wrap;
  color: var(--color-danger);
  font-size: 0.8rem;
}

.export-error {
  padding: 6px 10px;
  border: 1px solid color-mix(in srgb, var(--color-danger) 35%, transparent);
  border-radius: var(--border-radius-sm);
}

.traffic-title-row {
  display: flex;
  align-items: center;
  gap: 8px;
  color: var(--color-text-secondary);
}

.traffic-title {
  font-weight: 600;
  font-size: 1rem;
  color: var(--color-text-primary);
}

.range-controls {
  display: flex;
  flex-direction: column;
  gap: 8px;
  align-items: flex-end;
}

.range-controls-top {
  display: flex;
  align-items: center;
  gap: 8px;
}

.wan-select {
  padding: 5px 8px;
  font-size: 0.75rem;
  font-weight: 500;
  font-family: var(--font-sans);
  border: 1px solid var(--color-border-light);
  border-radius: var(--border-radius-sm);
  background: var(--color-bg-input);
  color: var(--color-text-primary);
  cursor: pointer;
  outline: none;
  transition: border-color var(--transition-fast);
}

.wan-select:focus {
  border-color: var(--color-accent);
}

.time-range-switcher {
  display: flex;
  border: 1px solid var(--color-border-light);
  border-radius: var(--border-radius-sm);
  overflow: hidden;
  background: var(--color-bg-input);
}

.custom-range {
  display: flex;
  align-items: center;
  gap: 8px;
}

.date-input {
  padding: 5px 8px;
  font-size: 0.75rem;
  font-family: var(--font-mono);
  border: 1px solid var(--color-border-light);
  border-radius: var(--border-radius-sm);
  background: var(--color-bg-input);
  color: var(--color-text-primary);
  outline: none;
  transition: border-color var(--transition-fast);
}

.date-input:focus {
  border-color: var(--color-accent);
}

.date-sep {
  color: var(--color-text-muted);
  font-size: 0.8rem;
}

.apply-btn {
  display: flex;
  align-items: center;
  gap: 5px;
  padding: 5px 12px;
  font-size: 0.78rem;
  font-weight: 500;
  border: 1px solid var(--color-accent-border);
  border-radius: var(--border-radius-sm);
  background: var(--color-accent-subtle);
  color: var(--color-accent);
  cursor: pointer;
  font-family: var(--font-sans);
  transition: all var(--transition-fast);
}

.apply-btn:hover:not(:disabled) {
  background: var(--color-accent);
  color: var(--color-text-inverse);
}

.apply-btn:disabled {
  opacity: 0.5;
  cursor: not-allowed;
}

.time-btn {
  padding: 5px 14px;
  font-size: 0.78rem;
  font-weight: 500;
  border: none;
  background: transparent;
  color: var(--color-text-secondary);
  cursor: pointer;
  font-family: var(--font-sans);
  white-space: nowrap;
}

.time-btn:hover:not(:disabled) {
  color: var(--color-text-primary);
  background: var(--color-bg-hover);
}

.time-btn.active {
  background: var(--color-accent);
  color: var(--color-text-inverse);
  font-weight: 600;
}

.time-btn:disabled {
  opacity: 0.5;
  cursor: not-allowed;
}

.traffic-summary {
  display: flex;
  gap: 20px;
  padding: 12px 16px;
  background: var(--color-bg-input);
  border-radius: var(--border-radius-sm);
  border: 1px solid var(--color-border-light);
  flex-shrink: 0;
  flex-wrap: wrap;
}

.summary-item {
  display: flex;
  align-items: center;
  gap: 8px;
}

.summary-item.download { color: var(--color-accent); }
.summary-item.upload { color: var(--color-success); }
.summary-item.meta { color: var(--color-text-muted); margin-left: auto; }
.summary-item.coverage {
  width: 100%;
  color: var(--color-warning);
  font-size: 0.72rem;
}

.summary-breakdown {
  display: flex;
  flex-wrap: wrap;
  gap: 6px 16px;
  width: 100%;
  color: var(--color-text-muted);
  font-size: 0.68rem;
}

.summary-text {
  display: flex;
  flex-direction: column;
}

.summary-label {
  font-size: 0.65rem;
  color: var(--color-text-muted);
  text-transform: uppercase;
  letter-spacing: 0.03em;
}

.summary-value {
  font-size: 0.95rem;
  font-weight: 600;
  color: var(--color-text-primary);
}

.chart-body {
  flex: 1;
  min-height: 0;
  position: relative;
}

.chart-canvas {
  width: 100%;
  height: 100%;
  min-height: 300px;
}

.chart-state {
  position: absolute;
  inset: 0;
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  gap: 12px;
  color: var(--color-text-muted);
  font-size: 0.85rem;
}

.chart-state.error {
  color: var(--color-danger);
}

.stale-warning {
  position: absolute;
  top: 4px;
  left: 50%;
  z-index: 2;
  display: flex;
  align-items: center;
  gap: 7px;
  max-width: calc(100% - 16px);
  padding: 6px 9px;
  transform: translateX(-50%);
  border: 1px solid color-mix(in srgb, var(--color-warning) 35%, transparent);
  border-radius: var(--border-radius-sm);
  background: var(--color-bg-card);
  color: var(--color-warning);
  font-size: 0.72rem;
}

.stale-warning span {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.stale-warning button {
  flex-shrink: 0;
  border: 0;
  background: transparent;
  color: inherit;
  cursor: pointer;
  font: inherit;
  font-weight: 600;
}

.retry-btn {
  padding: 6px 16px;
  border: 1px solid var(--color-border);
  border-radius: var(--border-radius-sm);
  background: var(--color-bg-input);
  color: var(--color-text-primary);
  cursor: pointer;
  font-size: 0.8rem;
  font-family: var(--font-sans);
  transition: all var(--transition-fast);
}

.retry-btn:hover {
  background: var(--color-bg-hover);
}

/* Spinner — simple CSS animation */
.spinner {
  width: 24px;
  height: 24px;
  border: 3px solid var(--color-border-light);
  border-top-color: var(--color-accent);
  border-radius: 50%;
  animation: spin 0.8s linear infinite;
}

@keyframes spin {
  to { transform: rotate(360deg); }
}

/* Portrait adjustments */
@media (max-width: 820px), (max-height: 520px) and (pointer: coarse) {
  .range-controls,
  .range-controls-top {
    width: 100%;
  }

  .range-controls-top {
    flex-wrap: wrap;
  }

  .time-range-switcher {
    width: 100%;
    justify-content: center;
  }

  .time-btn {
    flex: 1;
    padding: 6px 8px;
    font-size: 0.72rem;
  }

  .traffic-summary {
    gap: 12px;
  }
}

@media (max-width: 560px) {
  .custom-range {
    display: grid;
    grid-template-columns: minmax(0, 1fr) auto minmax(0, 1fr);
    width: 100%;
  }

  .date-input {
    width: 100%;
    min-width: 0;
  }

  .apply-btn {
    grid-column: 1 / -1;
    justify-content: center;
  }
}
</style>
