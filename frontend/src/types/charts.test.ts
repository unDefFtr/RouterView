import { describe, expect, it } from 'vitest';
import type { EChartsCoreOption } from 'echarts/core';
import { buildTrafficChartOption, trafficTooltipContent } from './charts';

describe('buildTrafficChartOption', () => {
  it('omits dataZoom when the dashboard does not register the component', () => {
    const option = buildTrafficChartOption([], false, '5M');

    expect(option).not.toHaveProperty('dataZoom');
  });

  it('includes dataZoom when the history view explicitly enables it', () => {
    const option = buildTrafficChartOption([], false, '24H', { dataZoom: true });

    expect(option).toHaveProperty('dataZoom');
  });

  it('leaves tooltip rendering to the DOM overlay', () => {
    const option = buildTrafficChartOption([], false, '5M');

    expect(option).not.toHaveProperty('tooltip');
  });
});

describe('trafficTooltipContent', () => {
  it('formats the rates at a category index', () => {
    const option: EChartsCoreOption = {
      xAxis: { data: ['12:00'] },
      series: [{ data: [1_000_000] }, { data: [2_000] }],
    };

    expect(trafficTooltipContent(option, 0)).toEqual({
      time: '12:00',
      download: '1.0 Mbps',
      upload: '2.0 Kbps',
      gap: false,
    });
  });

  it('reports gap markers and missing values', () => {
    const option: EChartsCoreOption = {
      xAxis: { data: ['···', '12:00'] },
      series: [{ data: [null, null] }, { data: [null, null] }],
    };

    expect(trafficTooltipContent(option, 0)).toEqual({
      time: '···',
      download: '—',
      upload: '—',
      gap: true,
    });
    expect(trafficTooltipContent(option, 1)).toEqual({
      time: '12:00',
      download: '—',
      upload: '—',
      gap: false,
    });
  });

  it('rejects indexes outside the category axis', () => {
    const option: EChartsCoreOption = { xAxis: { data: ['12:00'] }, series: [] };

    expect(trafficTooltipContent(option, -1)).toBeNull();
    expect(trafficTooltipContent(option, 1)).toBeNull();
    expect(trafficTooltipContent(option, 0.5)).toBeNull();
  });
});
