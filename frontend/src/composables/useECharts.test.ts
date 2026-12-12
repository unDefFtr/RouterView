import {
  afterEach,
  beforeEach,
  describe,
  expect,
  it,
  vi,
} from 'vitest';
import { flushPromises, mount } from '@vue/test-utils';
import { defineComponent, h, nextTick, ref } from 'vue';
import type { EChartsCoreOption } from 'echarts/core';
import {
  buildTrafficChartOption,
  trafficTooltipContent,
  type TrafficChartData,
} from '@/types/charts';
import { useECharts } from './useECharts';

const echartsMocks = vi.hoisted(() => ({
  init: vi.fn(),
  use: vi.fn(),
}));

vi.mock('echarts/core', () => ({
  init: echartsMocks.init,
  use: echartsMocks.use,
}));
vi.mock('echarts/charts', () => ({ LineChart: {} }));
vi.mock('echarts/components', () => ({
  GridSimpleComponent: {},
}));
vi.mock('echarts/renderers', () => ({ CanvasRenderer: {} }));

type EventHandler = (event: unknown) => void;

function chartInstance() {
  const zrHandlers = new Map<string, EventHandler>();
  const chartHandlers = new Map<string, Set<EventHandler>>();
  const zr = {
    on: vi.fn((name: string, handler: EventHandler) => {
      zrHandlers.set(name, handler);
    }),
    off: vi.fn((name: string, handler: EventHandler) => {
      if (zrHandlers.get(name) === handler) zrHandlers.delete(name);
    }),
  };
  const instance = {
    setOption: vi.fn(),
    resize: vi.fn(),
    dispose: vi.fn(),
    getZr: () => zr,
    on: vi.fn((name: string, handler: EventHandler) => {
      const handlers = chartHandlers.get(name) ?? new Set<EventHandler>();
      handlers.add(handler);
      chartHandlers.set(name, handlers);
    }),
    off: vi.fn((name: string, handler: EventHandler) => {
      chartHandlers.get(name)?.delete(handler);
    }),
    containPixel: vi.fn(() => true),
    convertFromPixel: vi.fn(() => [0, 0]),
    convertToPixel: vi.fn((_finder: unknown) => 100),
    emitZr: (name: string, event: unknown): void => {
      zrHandlers.get(name)?.(event);
    },
    emit: (name: string, event: unknown): void => {
      for (const handler of chartHandlers.get(name) ?? []) handler(event);
    },
    zrHandlerCount: (name: string): number => (zrHandlers.has(name) ? 1 : 0),
    chartHandlerCount: (name: string): number => chartHandlers.get(name)?.size ?? 0,
    zr,
  };
  return instance;
}

type ChartMock = ReturnType<typeof chartInstance>;

let frames: Map<number, FrameRequestCallback>;
let nextFrameId: number;

function flushAnimationFrames(): number {
  let executed = 0;
  while (frames.size > 0) {
    const pending = [...frames.values()];
    frames.clear();
    for (const callback of pending) {
      callback(0);
      executed += 1;
    }
  }
  return executed;
}

/** Map a stationary pointer to a category through the current transform. */
function mapPointerTo(instance: ChartMock, index: number): void {
  instance.convertFromPixel.mockImplementation(() => [index, 0]);
  instance.convertToPixel.mockImplementation((finder: unknown) => {
    const target = finder as { yAxisIndex?: number };
    return target.yAxisIndex === undefined ? 100 : 200;
  });
}

function mountChart() {
  let chart!: ReturnType<typeof useECharts>;
  const dark = ref(false);
  const Host = defineComponent({
    setup() {
      chart = useECharts(dark);
      return () => h('div', { ref: chart.chartRef });
    },
  });
  const wrapper = mount(Host);
  return { chart, dark, wrapper };
}

function tooltipBox(chart: ReturnType<typeof useECharts>): HTMLElement {
  const host = chart.chartRef.value;
  expect(host).not.toBeNull();
  const box = host!.querySelector('.traffic-chart-tooltip');
  expect(box).not.toBeNull();
  return box as HTMLElement;
}

/**
 * 80 one-minute samples with a five-minute recording gap before sample 40.
 * Samples 35 and 37 carry the values from the confirmed reviewer repro.
 */
function trafficFixture(): {
  options: EChartsCoreOption;
  labels: string[];
  gapIndex: number;
} {
  const start = Date.parse('2026-07-01T00:00:00.000Z');
  const points: TrafficChartData[] = [];
  for (let index = 0; index < 80; index += 1) {
    const gapOffset = index >= 40 ? 300_000 : 0;
    points.push({
      timestamp: new Date(start + index * 60_000 + gapOffset).toISOString(),
      download_bps: index === 35
        ? 4_400_000
        : index === 37
          ? 4_700_000
          : 1_000_000 + index * 10_000,
      upload_bps: index === 35
        ? 84_400
        : index === 37
          ? 89_100
          : 2_000 + index * 100,
    });
  }
  const options = buildTrafficChartOption(points, false, '6H', { dataZoom: true });
  const xAxis = options.xAxis as { data: string[] };
  return { options, labels: xAxis.data, gapIndex: 40 };
}

describe('useECharts', () => {
  beforeEach(() => {
    frames = new Map();
    nextFrameId = 1;
    vi.stubGlobal('requestAnimationFrame', vi.fn((callback: FrameRequestCallback) => {
      const id = nextFrameId;
      nextFrameId += 1;
      frames.set(id, callback);
      return id;
    }));
    vi.stubGlobal('cancelAnimationFrame', vi.fn((id: number) => {
      frames.delete(id);
    }));
    echartsMocks.init.mockReset();
    echartsMocks.init.mockImplementation(() => chartInstance());
  });

  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it('recreates the chart for theme changes and disposes it on unmount', async () => {
    const { chart, dark, wrapper } = mountChart();
    const options: EChartsCoreOption = { xAxis: {}, yAxis: {}, series: [] };

    chart.initChart(options);
    const first = echartsMocks.init.mock.results[0].value;
    expect(echartsMocks.init).toHaveBeenCalledWith(chart.chartRef.value, undefined);
    expect(first.setOption).toHaveBeenCalledWith(options, {
      notMerge: true,
      lazyUpdate: false,
    });

    dark.value = true;
    await nextTick();
    await flushPromises();

    const second = echartsMocks.init.mock.results[1].value;
    expect(first.dispose).toHaveBeenCalledOnce();
    expect(echartsMocks.init).toHaveBeenLastCalledWith(chart.chartRef.value, 'dark');
    expect(second.setOption).toHaveBeenCalledWith(options, {
      notMerge: true,
      lazyUpdate: false,
    });
    expect(chart.chartRef.value!.querySelectorAll('.traffic-chart-tooltip')).toHaveLength(1);

    wrapper.unmount();
    expect(second.dispose).toHaveBeenCalledOnce();
  });

  it('renders and dismisses the DOM tooltip from the current option', () => {
    const { chart, wrapper } = mountChart();
    const options: EChartsCoreOption = {
      xAxis: { data: ['12:00'] },
      series: [{ data: [1_000_000] }, { data: [2_000] }],
    };

    chart.initChart(options);
    const instance = echartsMocks.init.mock.results[0].value;
    instance.emitZr('mousemove', { offsetX: 100, offsetY: 40 });

    const host = chart.chartRef.value;
    expect(host).not.toBeNull();
    const box = host!.querySelector('.traffic-chart-tooltip') as HTMLElement | null;
    const cursor = host!.querySelector('.traffic-chart-tooltip-cursor') as HTMLElement | null;
    const axis = host!.querySelector('.traffic-chart-tooltip-axis') as HTMLElement | null;
    expect(box?.style.display).toBe('block');
    expect(box?.textContent).toContain('12:00');
    expect(box?.textContent).toContain('1.0 Mbps');
    expect(box?.textContent).toContain('2.0 Kbps');
    expect(cursor?.style.left).toBe('100px');
    expect(axis?.textContent).toBe('12:00');

    instance.emitZr('globalout', {});
    expect(box?.style.display).toBe('none');
    expect(cursor?.style.display).toBe('none');

    wrapper.unmount();
    expect(host!.querySelector('.traffic-chart-tooltip')).toBeNull();
  });

  it('fits the time label to the overlay without shifting the category or main tooltip', () => {
    const { chart, wrapper } = mountChart();
    const labels = ['00:00', '00:01', '07/01 00:02'];
    chart.initChart({
      xAxis: { data: labels },
      series: [{ data: [1, 2, 3] }, { data: [4, 5, 6] }],
    });
    const instance: ChartMock = echartsMocks.init.mock.results[0].value;
    const host = chart.chartRef.value!;
    const layer = host.querySelector<HTMLElement>('.traffic-chart-tooltip-layer')!;
    const cursor = host.querySelector<HTMLElement>('.traffic-chart-tooltip-cursor')!;
    const axis = host.querySelector<HTMLElement>('.traffic-chart-tooltip-axis')!;
    const box = tooltipBox(chart);
    let width = 262;
    Object.defineProperty(host, 'clientWidth', { get: () => width });
    Object.defineProperty(box, 'offsetWidth', { value: 124 });
    vi.spyOn(layer, 'getBoundingClientRect').mockImplementation(() => new DOMRect(0, 0, width, 220));
    vi.spyOn(axis, 'getBoundingClientRect').mockImplementation(() => {
      const natural = axis.textContent === labels[2] ? 74.5 : 38;
      return new DOMRect(0, 0, Math.min(width, natural), width < natural ? 28 : 16);
    });
    function move(index: number, x: number, left: number) {
      instance.convertFromPixel.mockReturnValue([index, 0]);
      instance.convertToPixel.mockImplementation(finder => 'yAxisIndex' in (finder as object) ? 200 : x);
      instance.emitZr('mousemove', { offsetX: Math.round(x), offsetY: 80 });
      expect(axis.textContent).toBe(labels[index]);
      expect(axis.style.left).toBe(`${left}px`);
      expect(cursor.style.left).toBe(`${x}px`);
      expect(box.textContent).toContain(labels[index]);
    }
    move(0, 8, 0);
    expect(box.style.left).toBe('20px');
    move(1, 100, 81);
    move(2, 252.5, 187.5);
    expect(box.style.left).toBe('116.5px');
    width = 64;
    move(2, 55, 0);
    expect(axis.style.top).toBe('192px');
    width = 332;
    move(2, 252.5, 215.25);
    expect(axis.style.top).toBe('203px');
    wrapper.unmount();
  });

  it('recomputes the stationary pointer against the post-pan transform', () => {
    const { chart, wrapper } = mountChart();
    const { options } = trafficFixture();
    chart.initChart(options);
    const instance = echartsMocks.init.mock.results[0].value;

    mapPointerTo(instance, 35);
    instance.emitZr('mousemove', { offsetX: 120, offsetY: 40 });
    const box = tooltipBox(chart);
    const before = trafficTooltipContent(options, 35);
    expect(box.style.display).toBe('block');
    expect(box.textContent).toContain(before!.download);
    expect(box.textContent).toContain(before!.upload);
    expect(box.textContent).toContain('4.4 Mbps');
    expect(box.textContent).toContain('84.4 Kbps');

    // Native pan finished; the same pointer now sits over category 37.
    mapPointerTo(instance, 37);
    instance.emit('datazoom', {
      type: 'datazoom',
      batch: [{ dataZoomId: 'traffic-datazoom-inside', start: 20, end: 65 }],
    });
    expect(flushAnimationFrames()).toBe(1);

    const expected = trafficTooltipContent(options, 37);
    expect(expected).not.toEqual(before);
    expect(box.style.display).toBe('block');
    expect(box.textContent).toContain(expected!.download);
    expect(box.textContent).toContain(expected!.upload);
    expect(box.textContent).toContain('4.7 Mbps');
    expect(box.textContent).toContain('89.1 Kbps');
    expect(box.textContent).not.toContain('4.4 Mbps');

    wrapper.unmount();
  });

  it.each([
    ['DataZoom slider', { type: 'datazoom', batch: [{ dataZoomId: 'slider', start: 10, end: 50 }] }],
    ['wheel zoom', { type: 'datazoom', batch: [{ dataZoomId: 'inside', start: 30, end: 40 }] }],
    ['finished animation', { type: 'finished' }],
  ])('refreshes the tooltip after %s', (_label, event) => {
    const { chart, wrapper } = mountChart();
    const { options } = trafficFixture();
    chart.initChart(options);
    const instance = echartsMocks.init.mock.results[0].value;

    mapPointerTo(instance, 35);
    instance.emitZr('mousemove', { offsetX: 120, offsetY: 40 });
    mapPointerTo(instance, 37);
    instance.emit(event.type === 'finished' ? 'finished' : 'datazoom', event);
    flushAnimationFrames();

    const box = tooltipBox(chart);
    const expected = trafficTooltipContent(options, 37);
    expect(box.textContent).toContain(expected!.download);
    expect(box.textContent).toContain(expected!.upload);

    wrapper.unmount();
  });

  it('tracks zoomed and shifted windows including first and last categories', () => {
    const { chart, wrapper } = mountChart();
    const { options, labels } = trafficFixture();
    chart.initChart(options);
    const instance = echartsMocks.init.mock.results[0].value;

    mapPointerTo(instance, 35);
    instance.emitZr('mousemove', { offsetX: 120, offsetY: 40 });
    const box = tooltipBox(chart);

    for (const index of [0, 20, labels.length - 1, 65]) {
      mapPointerTo(instance, index);
      instance.emit('datazoom', {
        type: 'datazoom',
        batch: [{ dataZoomId: 'inside', start: index, end: labels.length - 1 }],
      });
      flushAnimationFrames();
      const expected = trafficTooltipContent(options, index);
      expect(expected).not.toBeNull();
      expect(box.style.display).toBe('block');
      expect(box.textContent).toContain(expected!.download);
      expect(box.textContent).toContain(expected!.upload);
    }

    wrapper.unmount();
  });

  it('keeps gap and missing-value tooltips accurate after zooming', () => {
    const { chart, wrapper } = mountChart();
    const { options, gapIndex } = trafficFixture();
    chart.initChart(options);
    const instance = echartsMocks.init.mock.results[0].value;

    mapPointerTo(instance, 35);
    instance.emitZr('mousemove', { offsetX: 120, offsetY: 40 });
    const box = tooltipBox(chart);

    mapPointerTo(instance, gapIndex);
    instance.emit('datazoom', { type: 'datazoom', batch: [{ start: 20, end: 65 }] });
    flushAnimationFrames();
    expect(box.style.display).toBe('block');
    expect(box.textContent).toContain('记录中断');

    const missingOptions: EChartsCoreOption = {
      xAxis: { data: ['12:00', '12:01'] },
      series: [{ data: [null, 1_000_000] }, { data: [null, 2_000] }],
    };
    chart.updateOption(missingOptions);
    mapPointerTo(instance, 0);
    instance.emitZr('mousemove', { offsetX: 120, offsetY: 40 });
    mapPointerTo(instance, 1);
    instance.emit('datazoom', { type: 'datazoom', batch: [{ start: 0, end: 100 }] });
    flushAnimationFrames();
    expect(box.style.display).toBe('block');
    expect(box.textContent).toContain('12:01');
    expect(box.textContent).toContain('1.0 Mbps');
    expect(box.textContent).not.toContain('记录中断');

    wrapper.unmount();
  });

  it('never resurrects the tooltip after pointer exit cancels a pending refresh', () => {
    const { chart, wrapper } = mountChart();
    const { options } = trafficFixture();
    chart.initChart(options);
    const instance = echartsMocks.init.mock.results[0].value;

    mapPointerTo(instance, 35);
    instance.emitZr('mousemove', { offsetX: 120, offsetY: 40 });
    const box = tooltipBox(chart);
    expect(box.style.display).toBe('block');

    mapPointerTo(instance, 37);
    instance.emit('datazoom', { type: 'datazoom', batch: [{ start: 20, end: 65 }] });
    expect(frames.size).toBe(1);
    instance.emitZr('globalout', {});

    expect(box.style.display).toBe('none');
    expect(flushAnimationFrames()).toBe(0);
    expect(box.style.display).toBe('none');
    expect(box.textContent).not.toContain('89.1 Kbps');

    wrapper.unmount();
  });

  it('cancels pending refreshes and listeners on disposal', () => {
    const { chart, wrapper } = mountChart();
    const { options } = trafficFixture();
    chart.initChart(options);
    const instance = echartsMocks.init.mock.results[0].value;

    mapPointerTo(instance, 35);
    instance.emitZr('mousemove', { offsetX: 120, offsetY: 40 });
    mapPointerTo(instance, 37);
    instance.emit('datazoom', { type: 'datazoom', batch: [{ start: 20, end: 65 }] });
    expect(frames.size).toBe(1);

    const host = chart.chartRef.value!;
    wrapper.unmount();

    expect(instance.dispose).toHaveBeenCalledOnce();
    expect(instance.zr.off).toHaveBeenCalledWith('mousemove', expect.any(Function));
    expect(instance.zr.off).toHaveBeenCalledWith('globalout', expect.any(Function));
    expect(instance.off).toHaveBeenCalledWith('datazoom', expect.any(Function));
    expect(instance.off).toHaveBeenCalledWith('finished', expect.any(Function));
    expect(flushAnimationFrames()).toBe(0);
    expect(host.querySelector('.traffic-chart-tooltip')).toBeNull();
  });

  it('cancels a pending refresh when DataZoom is followed by resize', () => {
    const resizeCallbacks: ResizeObserverCallback[] = [];
    class ResizeObserverStub {
      constructor(callback: ResizeObserverCallback) {
        resizeCallbacks.push(callback);
      }

      observe = vi.fn();
      unobserve = vi.fn();
      disconnect = vi.fn();
    }
    vi.stubGlobal('ResizeObserver', ResizeObserverStub);

    const { chart, wrapper } = mountChart();
    const { options } = trafficFixture();
    chart.initChart(options);
    const instance = echartsMocks.init.mock.results[0].value;

    mapPointerTo(instance, 35);
    instance.emitZr('mousemove', { offsetX: 120, offsetY: 40 });
    mapPointerTo(instance, 37);
    instance.emit('datazoom', { type: 'datazoom', batch: [{ start: 20, end: 65 }] });
    expect(frames.size).toBe(1);

    resizeCallbacks[0]([], {} as ResizeObserver);
    expect(instance.resize).toHaveBeenCalledOnce();
    expect(flushAnimationFrames()).toBe(0);

    const box = tooltipBox(chart);
    expect(box.style.display).toBe('none');
    expect(box.textContent).not.toContain('89.1 Kbps');

    wrapper.unmount();
  });

  it('cancels a pending refresh when the theme replaces the chart', async () => {
    const { chart, dark, wrapper } = mountChart();
    const { options } = trafficFixture();
    chart.initChart(options);
    const first = echartsMocks.init.mock.results[0].value;

    mapPointerTo(first, 35);
    first.emitZr('mousemove', { offsetX: 120, offsetY: 40 });
    mapPointerTo(first, 37);
    first.emit('datazoom', { type: 'datazoom', batch: [{ start: 20, end: 65 }] });
    expect(frames.size).toBe(1);

    dark.value = true;
    await nextTick();
    await flushPromises();

    expect(flushAnimationFrames()).toBe(0);
    expect(first.dispose).toHaveBeenCalledOnce();
    const second = echartsMocks.init.mock.results[1].value;
    expect(second.chartHandlerCount('datazoom')).toBe(1);
    expect(second.chartHandlerCount('finished')).toBe(1);
    expect(chart.chartRef.value!.querySelectorAll('.traffic-chart-tooltip-layer')).toHaveLength(1);
    const box = tooltipBox(chart);
    expect(box.style.display).toBe('none');
    expect(box.textContent).not.toContain('89.1 Kbps');

    wrapper.unmount();
  });

  it('keeps one listener set and one overlay across repeated renders', () => {
    const { chart, wrapper } = mountChart();
    const { options } = trafficFixture();
    chart.initChart(options);
    const instance = echartsMocks.init.mock.results[0].value;

    mapPointerTo(instance, 35);
    instance.emitZr('mousemove', { offsetX: 120, offsetY: 40 });
    mapPointerTo(instance, 37);
    instance.emit('datazoom', { type: 'datazoom', batch: [{ start: 20, end: 65 }] });
    instance.emit('datazoom', { type: 'datazoom', batch: [{ start: 25, end: 60 }] });
    instance.emit('finished', {});
    expect(frames.size).toBe(1);

    chart.initChart(options);
    chart.updateOption(options);
    expect(instance.chartHandlerCount('datazoom')).toBe(1);
    expect(instance.chartHandlerCount('finished')).toBe(1);
    expect(instance.zrHandlerCount('mousemove')).toBe(1);
    expect(instance.zrHandlerCount('globalout')).toBe(1);
    expect(chart.chartRef.value!.querySelectorAll('.traffic-chart-tooltip-layer')).toHaveLength(1);
    expect(chart.chartRef.value!.querySelectorAll('.traffic-chart-tooltip')).toHaveLength(1);

    flushAnimationFrames();
    wrapper.unmount();
    expect(instance.chartHandlerCount('datazoom')).toBe(0);
    expect(instance.chartHandlerCount('finished')).toBe(0);
    expect(instance.zrHandlerCount('mousemove')).toBe(0);
    expect(instance.zrHandlerCount('globalout')).toBe(0);
  });
});
