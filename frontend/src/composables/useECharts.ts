import {
  init,
  use,
  type EChartsCoreOption,
  type EChartsType,
} from 'echarts/core';
import { LineChart } from 'echarts/charts';
import { GridSimpleComponent } from 'echarts/components';
import { CanvasRenderer } from 'echarts/renderers';
import {
  nextTick,
  onMounted,
  onUnmounted,
  ref,
  watch,
  type Ref,
} from 'vue';
import {
  trafficChartGridTop,
  trafficChartPalette,
  trafficTooltipContent,
} from '@/types/charts';

// The traffic charts do not register ECharts' tooltip or axis-pointer stack.
// Their tooltip is a small DOM overlay fed from the same option the canvas
// renders, which keeps the chart bundle free of those components.
use([
  LineChart,
  GridSimpleComponent,
  CanvasRenderer,
]);

interface TooltipOverlay {
  layer: HTMLDivElement;
  cursor: HTMLDivElement;
  axisLabel: HTMLDivElement;
  box: HTMLDivElement;
}

interface PointerEventLike {
  offsetX?: number;
  offsetY?: number;
  zrX?: number;
  zrY?: number;
}

function overlayElement(className: string, style: string): HTMLDivElement {
  const node = document.createElement('div');
  node.className = className;
  node.style.cssText = style;
  return node;
}

function pointerPosition(event: unknown): [number, number] | null {
  if (typeof event !== 'object' || event === null) return null;
  const candidate = event as PointerEventLike;
  const x = candidate.offsetX ?? candidate.zrX;
  const y = candidate.offsetY ?? candidate.zrY;
  return typeof x === 'number' && typeof y === 'number' ? [x, y] : null;
}

function appendTooltipRow(
  box: HTMLDivElement,
  color: string,
  label: string,
  value: string,
  marginTop: boolean,
): void {
  const row = document.createElement('div');
  row.style.cssText = `display:flex;align-items:center;gap:6px${
    marginTop ? ';margin-top:2px' : ''
  }`;
  const dot = document.createElement('span');
  dot.style.cssText = `display:inline-block;width:8px;height:8px;border-radius:50%;background:${color}`;
  const labelNode = document.createElement('span');
  labelNode.textContent = `${label} `;
  const valueNode = document.createElement('b');
  valueNode.textContent = value;
  row.append(dot, labelNode, valueNode);
  box.append(row);
}

/** Owns one chart instance and its resize/theme/tooltip lifecycle. */
export function useECharts(darkMode: Ref<boolean>) {
  const chartRef = ref<HTMLDivElement | null>(null);
  let instance: EChartsType | null = null;
  let resizeObserver: ResizeObserver | null = null;
  let latestOptions: EChartsCoreOption | null = null;
  let overlay: TooltipOverlay | null = null;
  // DataZoom can change the pixel-to-category mapping while the pointer is
  // stationary. Keep the last in-plot position so the overlay can be rebuilt
  // against the new transform without waiting for another mousemove.
  let lastPointer: [number, number] | null = null;
  let refreshFrame: number | null = null;

  function ensureOverlay(): void {
    if (overlay !== null || !chartRef.value) return;
    const host = chartRef.value;
    host.style.position = 'relative';

    const layer = overlayElement(
      'traffic-chart-tooltip-layer',
      'position:absolute;inset:0;pointer-events:none;overflow:hidden;z-index:2',
    );
    layer.setAttribute('aria-hidden', 'true');
    const cursor = overlayElement(
      'traffic-chart-tooltip-cursor',
      'position:absolute;top:0;bottom:0;width:0;border-left:1px dashed #B9BEC9;display:none',
    );
    const axisLabel = overlayElement(
      'traffic-chart-tooltip-axis',
      'position:absolute;display:none;width:max-content;max-width:100%;overflow-wrap:anywhere;padding:2px 4px;'
      + "border-radius:2px;font:10px/1.2 'JetBrains Mono',monospace;"
      + 'background:#333;color:#fff',
    );
    const box = overlayElement(
      'traffic-chart-tooltip',
      'position:absolute;display:none;pointer-events:none;padding:8px 10px;border:1px solid;'
      + 'border-radius:6px;font:12px/1.4 \'JetBrains Mono\',monospace;white-space:nowrap;'
      + 'box-shadow:0 4px 12px rgba(0,0,0,0.12)',
    );

    layer.append(cursor, axisLabel, box);
    host.append(layer);
    overlay = { layer, cursor, axisLabel, box };
  }

  function cancelRefresh(): void {
    if (refreshFrame === null) return;
    cancelAnimationFrame(refreshFrame);
    refreshFrame = null;
  }

  function hideTooltip(): void {
    cancelRefresh();
    lastPointer = null;
    if (overlay === null) return;
    overlay.cursor.style.display = 'none';
    overlay.axisLabel.style.display = 'none';
    overlay.box.style.display = 'none';
  }

  function destroyOverlay(): void {
    overlay?.layer.remove();
    overlay = null;
  }

  function updateTooltip(offsetX: number, offsetY: number): void {
    const chart = instance;
    const view = overlay;
    const options = latestOptions;
    if (chart === null || view === null || options === null) {
      hideTooltip();
      return;
    }
    const point: [number, number] = [offsetX, offsetY];
    if (!chart.containPixel({ gridIndex: 0 }, point)) {
      hideTooltip();
      return;
    }
    const converted = chart.convertFromPixel({ seriesIndex: 0 }, point);
    const rawIndex = Array.isArray(converted) ? converted[0] : converted;
    const index = Math.round(Number(rawIndex));
    if (!Number.isFinite(index)) {
      hideTooltip();
      return;
    }
    const content = trafficTooltipContent(options, index);
    if (content === null) {
      hideTooltip();
      return;
    }
    const convertedX = chart.convertToPixel({ xAxisIndex: 0 }, index);
    const x = Array.isArray(convertedX) ? convertedX[0] : convertedX;
    if (typeof x !== 'number' || !Number.isFinite(x)) {
      hideTooltip();
      return;
    }

    // The traffic option fixes yAxis.min at 0, so the zero pixel is the plot
    // bottom; the grid top inset bounds the dashed pointer.
    const convertedBottom = chart.convertToPixel({ yAxisIndex: 0 }, 0);
    const plotBottom = Array.isArray(convertedBottom) ? convertedBottom[1] : convertedBottom;
    if (typeof plotBottom !== 'number' || !Number.isFinite(plotBottom)) {
      hideTooltip();
      return;
    }
    const plotTop = trafficChartGridTop(options);

    const palette = trafficChartPalette(darkMode.value);
    view.cursor.style.display = 'block';
    view.cursor.style.left = `${x}px`;
    view.cursor.style.top = `${plotTop}px`;
    view.cursor.style.bottom = 'auto';
    view.cursor.style.height = `${Math.max(0, plotBottom - plotTop)}px`;
    view.axisLabel.style.display = 'block';
    view.axisLabel.textContent = content.time;
    view.box.style.display = 'block';
    view.box.style.background = palette.tooltipBackground;
    view.box.style.borderColor = palette.tooltipBorder;
    view.box.style.color = palette.tooltipText;
    view.box.replaceChildren();
    if (content.gap) {
      const gap = document.createElement('div');
      gap.style.cssText = "color:#8b90a5;font-size:12px;font-family:'JetBrains Mono',monospace";
      gap.textContent = '⏸ 记录中断';
      view.box.append(gap);
    } else {
      const time = document.createElement('div');
      time.style.cssText = 'font-weight:600;margin-bottom:4px';
      time.textContent = content.time || '—';
      view.box.append(time);
      appendTooltipRow(view.box, '#4f8cff', '下载', content.download, false);
      appendTooltipRow(view.box, '#22c55e', '上传', content.upload, true);
    }

    const boxWidth = view.box.offsetWidth;
    const boxHeight = view.box.offsetHeight;
    const hostWidth = chartRef.value?.clientWidth ?? 0;
    const hostHeight = chartRef.value?.clientHeight ?? 0;
    // Only the label moves at the edges. Measure after setting the text so
    // date prefixes, fractional widths and wrapping fit the clipping layer.
    const layer = view.layer.getBoundingClientRect();
    const label = view.axisLabel.getBoundingClientRect();
    const labelLeft = Math.max(0, Math.min(x - label.width / 2, layer.width - label.width));
    const labelTop = Math.max(0, Math.min(plotBottom + 3, layer.height - label.height));
    view.axisLabel.style.left = `${labelLeft}px`;
    view.axisLabel.style.top = `${labelTop}px`;

    let left = x + 12;
    if (left + boxWidth > hostWidth - 4) left = x - boxWidth - 12;
    left = Math.max(4, Math.min(left, Math.max(4, hostWidth - boxWidth - 4)));
    const top = Math.max(4, Math.min(
      offsetY - boxHeight / 2,
      Math.max(4, hostHeight - boxHeight - 4),
    ));
    view.box.style.left = `${left}px`;
    view.box.style.top = `${top}px`;
  }

  function handlePointerMove(event: unknown): void {
    const point = pointerPosition(event);
    if (point === null) return;
    // A live move already resolves the current transform, so a queued zoom
    // refresh would only duplicate the DOM rebuild.
    cancelRefresh();
    lastPointer = point;
    updateTooltip(point[0], point[1]);
  }

  /**
   * Coalesce DataZoom-driven refreshes into one animation frame. The frame
   * runs after ECharts has synchronously rebuilt the coordinate system (the
   * `datazoom` event fires after `updateMethods.update`), so the stored
   * pointer position is resolved against the settled transform. Continuous
   * panning therefore performs at most one DOM rebuild per frame.
   */
  function refreshTooltipAfterZoom(): void {
    if (lastPointer === null || refreshFrame !== null) return;
    const chart = instance;
    if (chart === null) return;
    refreshFrame = requestAnimationFrame(() => {
      refreshFrame = null;
      if (instance !== chart) return;
      const point = lastPointer;
      if (point === null) return;
      updateTooltip(point[0], point[1]);
    });
  }

  function ensureInstance(): EChartsType | null {
    if (!chartRef.value) return null;
    if (!instance) {
      instance = init(chartRef.value, darkMode.value ? 'dark' : undefined);
      const zr = instance.getZr();
      zr.on('mousemove', handlePointerMove);
      zr.on('globalout', hideTooltip);
      // `datazoom` is dispatched after the coordinate system update, and
      // `finished` covers the final animation frame of a native pan.
      instance.on('datazoom', refreshTooltipAfterZoom);
      instance.on('finished', refreshTooltipAfterZoom);
      ensureOverlay();
    }
    return instance;
  }

  function initChart(options: EChartsCoreOption) {
    latestOptions = options;
    hideTooltip();
    ensureInstance()?.setOption(options, { notMerge: true, lazyUpdate: false });
  }

  function updateOption(options: EChartsCoreOption, notMerge = false) {
    latestOptions = options;
    hideTooltip();
    ensureInstance()?.setOption(options, { notMerge, lazyUpdate: true });
  }

  function resize() {
    hideTooltip();
    instance?.resize();
  }

  function disposeInstance() {
    cancelRefresh();
    lastPointer = null;
    if (instance !== null) {
      const chart = instance;
      const zr = chart.getZr();
      zr.off('mousemove', handlePointerMove);
      zr.off('globalout', hideTooltip);
      chart.off('datazoom', refreshTooltipAfterZoom);
      chart.off('finished', refreshTooltipAfterZoom);
      chart.dispose();
      instance = null;
    }
    destroyOverlay();
  }

  function dispose() {
    resizeObserver?.disconnect();
    resizeObserver = null;
    disposeInstance();
    latestOptions = null;
  }

  watch(darkMode, async () => {
    await nextTick();
    disposeInstance();
    if (latestOptions) initChart(latestOptions);
  });

  onMounted(() => {
    if (!chartRef.value) return;
    resizeObserver = new ResizeObserver(resize);
    resizeObserver.observe(chartRef.value);
    if (latestOptions) initChart(latestOptions);
  });

  onUnmounted(() => {
    dispose();
  });

  return {
    chartRef,
    initChart,
    updateOption,
    hasInstance: () => instance !== null,
    dispose,
  };
}
