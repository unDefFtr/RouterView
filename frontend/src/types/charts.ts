// ═══════════════════════════════════════════════════════════════════
// ECharts Option Type Helpers
// ═══════════════════════════════════════════════════════════════════

import type { EChartsCoreOption } from 'echarts/core';

export interface TrafficChartData {
  timestamp: string;
  download_bps: number | null;
  upload_bps: number | null;
  wan_name?: string;
}

export type TimeRange = '5M' | '1H' | '6H' | '24H' | '7D' | '30D';

export const TIME_RANGE_OPTIONS: { key: TimeRange; label: string }[] = [
  { key: '5M', label: '5分' },
  { key: '1H', label: '1时' },
  { key: '6H', label: '6时' },
];

export const HISTORY_TIME_RANGE_OPTIONS: { key: TimeRange; label: string }[] = [
  { key: '1H', label: '1小时' },
  { key: '6H', label: '6小时' },
  { key: '24H', label: '24小时' },
  { key: '7D', label: '7天' },
  { key: '30D', label: '30天' },
];

/** Map a TimeRange to its duration in milliseconds. */
export function timeRangeToMs(range: TimeRange): number {
  switch (range) {
    case '5M': return 5 * 60 * 1000;
    case '1H': return 3600 * 1000;
    case '6H': return 6 * 3600 * 1000;
    case '24H': return 24 * 3600 * 1000;
    case '7D': return 7 * 86400 * 1000;
    case '30D': return 30 * 86400 * 1000;
  }
}

/**
 * Expected poll interval in ms for each time range (used for gap detection).
 */
function expectedIntervalMs(range: TimeRange): number {
  switch (range) {
    case '5M': return 3_000;
    case '1H': return 3_000;
    case '6H': return 3_000;
    case '24H': return 60_000;
    case '7D': return 60_000;
    case '30D': return 60_000;
  }
}

/**
 * Insert gap markers into sorted traffic data.
 *
 * When two consecutive points are more than `gapThreshold` apart, a marker
 * with `null` values is inserted to break the line, and the x-axis label
 * shows a "···" gap indicator so users can see the recording was interrupted.
 */
function insertGapMarkers(
  points: TrafficChartData[],
  timeRange: TimeRange,
): TrafficChartData[] {
  if (points.length < 2) return points;

  // Derive expected interval from the data itself (median gap between first few points).
  // Falls back to the time-range default if insufficient data.
  let medianGapMs = 3_000;
  if (points.length >= 4) {
    const gaps: number[] = [];
    for (let i = 1; i < Math.min(points.length, 12); i++) {
      gaps.push(
        new Date(points[i].timestamp).getTime() -
        new Date(points[i - 1].timestamp).getTime(),
      );
    }
    gaps.sort((a, b) => a - b);
    medianGapMs = gaps[Math.floor(gaps.length / 2)];
  }
  if (medianGapMs < 1) medianGapMs = expectedIntervalMs(timeRange);

  // Break the line when gap exceeds 3× expected interval (or at least 15 s)
  const gapThresholdMs = Math.max(medianGapMs * 3, 15_000);

  const result: TrafficChartData[] = [];
  for (let i = 0; i < points.length; i++) {
    result.push(points[i]);

    if (i < points.length - 1) {
      const t0 = new Date(points[i].timestamp).getTime();
      const t1 = new Date(points[i + 1].timestamp).getTime();
      if (t1 - t0 > gapThresholdMs) {
        // Insert a gap marker — null series values break the line
        const midTime = new Date((t0 + t1) / 2).toISOString();
        result.push({
          timestamp: midTime,
          download_bps: null,
          upload_bps: null,
          wan_name: points[i].wan_name,
        });
      }
    }
  }
  return result;
}

/** Format a single data point's x-axis label. */
function formatXLabel(ts: string, isLongRange: boolean): string {
  const d = new Date(ts);
  if (isLongRange) {
    const datePart = d.toLocaleDateString('zh-CN', { month: '2-digit', day: '2-digit' });
    const timePart = d.toLocaleTimeString('zh-CN', { hour: '2-digit', minute: '2-digit' });
    return `${datePart} ${timePart}`;
  }
  return d.toLocaleTimeString('zh-CN', { hour: '2-digit', minute: '2-digit' });
}

export interface TrafficChartPalette {
  text: string;
  grid: string;
  tooltipBackground: string;
  tooltipBorder: string;
  tooltipText: string;
}

/** Shared chart colors so the canvas option and the DOM tooltip agree. */
export function trafficChartPalette(darkMode: boolean): TrafficChartPalette {
  return {
    text: darkMode ? '#8b90a5' : '#5a6080',
    grid: darkMode ? '#1e2235' : '#f1f5f9',
    tooltipBackground: darkMode ? '#1a1e2b' : '#ffffff',
    tooltipBorder: darkMode ? '#2a2e3f' : '#e2e8f0',
    tooltipText: darkMode ? '#e4e7f0' : '#1a1f36',
  };
}

export interface TrafficTooltipContent {
  time: string;
  download: string;
  upload: string;
  gap: boolean;
}

function xAxisLabels(option: EChartsCoreOption): unknown[] | null {
  if (!('xAxis' in option)) return null;
  const xAxis = option.xAxis;
  if (typeof xAxis !== 'object' || xAxis === null || Array.isArray(xAxis)) return null;
  if (!('data' in xAxis)) return null;
  return Array.isArray(xAxis.data) ? xAxis.data : null;
}

function seriesValue(option: EChartsCoreOption, seriesIndex: number, index: number): unknown {
  if (!('series' in option) || !Array.isArray(option.series)) return undefined;
  const series = option.series[seriesIndex];
  if (typeof series !== 'object' || series === null || !('data' in series)) return undefined;
  return Array.isArray(series.data) ? series.data[index] : undefined;
}

/** Top inset of the chart grid, used to bound the DOM axis-pointer line. */
export function trafficChartGridTop(option: EChartsCoreOption): number {
  if (!('grid' in option)) return 0;
  const grid = option.grid;
  if (typeof grid !== 'object' || grid === null || Array.isArray(grid)) return 0;
  return 'top' in grid && typeof grid.top === 'number' && Number.isFinite(grid.top)
    ? grid.top
    : 0;
}

/**
 * Resolve the tooltip row at an x-axis index. The chart avoids ECharts'
 * tooltip and axis-pointer stack, so this reads the same option the canvas
 * renders instead of relying on the removed component.
 */
export function trafficTooltipContent(
  option: EChartsCoreOption,
  index: number,
): TrafficTooltipContent | null {
  const labels = xAxisLabels(option);
  if (labels === null || !Number.isInteger(index) || index < 0 || index >= labels.length) {
    return null;
  }
  // The traffic option always renders download first and upload second.
  const rate = (seriesIndex: number): string => {
    const value = seriesValue(option, seriesIndex, index);
    return typeof value === 'number' && Number.isFinite(value) ? formatBitrate(value) : '—';
  };
  const time = String(labels[index] ?? '');
  return {
    time,
    download: rate(0),
    upload: rate(1),
    gap: time === '···',
  };
}

/**
 * Build an ECharts option for a smooth area traffic chart.
 */
export function buildTrafficChartOption(
  points: TrafficChartData[],
  darkMode: boolean,
  timeRange: TimeRange,
  opts?: { dataZoom?: boolean },
): EChartsCoreOption {
  const palette = trafficChartPalette(darkMode);
  const textColor = palette.text;
  const gridColor = palette.grid;

  const isLongRange = timeRange === '24H' || timeRange === '7D' || timeRange === '30D';

  // Insert gap markers so the line breaks when the backend was stopped
  const gapAware = insertGapMarkers(points, timeRange);

  const xData = gapAware.map(p => {
    // Gap marker: show ellipsis to indicate a break
    if (p.download_bps === null) return '···';
    return formatXLabel(p.timestamp, isLongRange);
  });

  let xInterval: number;
  if (timeRange === '5M') xInterval = Math.floor(xData.length / 6);
  else if (timeRange === '1H') xInterval = Math.floor(xData.length / 8);
  else if (timeRange === '6H') xInterval = Math.floor(xData.length / 10);
  else if (timeRange === '24H') xInterval = Math.floor(xData.length / 12);
  else if (timeRange === '7D') xInterval = Math.floor(xData.length / 14);
  else xInterval = Math.floor(xData.length / 15); // 30D

  const dataZoom = opts?.dataZoom
    ? [
        {
          type: 'inside',
          xAxisIndex: 0,
          filterMode: 'none',
          zoomOnMouseWheel: true,
          moveOnMouseMove: true,
          minSpan: 10,
        },
        {
          type: 'slider',
          xAxisIndex: 0,
          filterMode: 'none',
          minSpan: 10,
          height: 20,
          bottom: 4,
          borderColor: gridColor,
          backgroundColor: palette.tooltipBackground,
          fillerColor: darkMode ? 'rgba(79,140,255,0.15)' : 'rgba(37,99,235,0.1)',
          handleStyle: {
            color: darkMode ? '#4f8cff' : '#2563eb',
          },
          dataBackground: {
            lineStyle: { color: gridColor },
            areaStyle: { color: 'transparent' },
          },
        },
      ]
    : null;

  return {
    backgroundColor: 'transparent',
    grid: {
      left: 0,
      right: 8,
      top: 12,
      bottom: opts?.dataZoom ? 36 : 0,
      containLabel: true,
    },
    ...(dataZoom ? { dataZoom } : {}),
    xAxis: {
      type: 'category',
      data: xData,
      axisLine: { show: false },
      axisTick: { show: false },
      splitLine: { show: false },
      axisLabel: {
        color: textColor,
        fontSize: 10,
        rotate: isLongRange ? 30 : 0,
        interval: xInterval,
      },
    },
    yAxis: {
      type: 'value',
      splitLine: {
        lineStyle: { color: gridColor, type: 'dashed' as const },
      },
      axisLabel: {
        color: textColor,
        fontSize: 10,
        formatter: (v: number) => formatBitrateAxis(v),
      },
      splitNumber: 5,
      min: 0,
    },
    series: [
      {
        name: '下载',
        type: 'line',
        smooth: 0.3,
        showSymbol: false,
        areaStyle: {
          opacity: 0.15,
          color: darkMode
            ? 'rgba(79,140,255,0.25)'
            : 'rgba(37,99,235,0.15)',
        },
        lineStyle: {
          color: darkMode ? '#4f8cff' : '#2563eb',
          width: 2,
        },
        itemStyle: {
          color: darkMode ? '#4f8cff' : '#2563eb',
        },
        data: gapAware.map(p => p.download_bps),
        animation: false,
        connectNulls: false,
      },
      {
        name: '上传',
        type: 'line',
        smooth: 0.3,
        showSymbol: false,
        areaStyle: {
          opacity: 0.15,
          color: darkMode
            ? 'rgba(34,197,94,0.25)'
            : 'rgba(22,163,74,0.15)',
        },
        lineStyle: {
          color: darkMode ? '#22c55e' : '#16a34a',
          width: 2,
        },
        itemStyle: {
          color: darkMode ? '#22c55e' : '#16a34a',
        },
        data: gapAware.map(p => p.upload_bps),
        animation: false,
      },
    ],
  };
}

/**
 * Format bits-per-second to human-readable string for axis labels.
 */
export function formatBitrateAxis(bps: number): string {
  if (bps === 0) return '0';
  const mbps = bps / 1_000_000;
  if (mbps >= 1) return mbps.toFixed(mbps >= 100 ? 0 : 1) + 'M';
  const kbps = bps / 1_000;
  if (kbps >= 1) return kbps.toFixed(0) + 'K';
  return bps.toFixed(0);
}

/**
 * Format bits-per-second to human-readable string for display.
 */
export function formatBitrate(bps: number): string {
  if (bps === 0) return '0 bps';
  const mbps = bps / 1_000_000;
  if (mbps >= 1) return mbps.toFixed(1) + ' Mbps';
  const kbps = bps / 1_000;
  if (kbps >= 1) return kbps.toFixed(1) + ' Kbps';
  return bps.toFixed(0) + ' bps';
}

/**
 * Format bytes to human-readable string.
 */
export function formatBytes(bytes: number): string {
  if (bytes === 0) return '0 B';
  const gb = bytes / 1_000_000_000;
  if (gb >= 1) return gb.toFixed(1) + ' GB';
  const mb = bytes / 1_000_000;
  if (mb >= 1) return mb.toFixed(0) + ' MB';
  const kb = bytes / 1_000;
  if (kb >= 1) return kb.toFixed(0) + ' KB';
  return bytes.toFixed(0) + ' B';
}
