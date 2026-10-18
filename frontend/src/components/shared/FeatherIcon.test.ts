import { describe, expect, it } from 'vitest';
import { mount } from '@vue/test-utils';
import FeatherIcon from './FeatherIcon.vue';

describe('FeatherIcon', () => {
  it('renders a bundled icon with size and stroke overrides', () => {
    const wrapper = mount(FeatherIcon, {
      props: { name: 'alert-triangle', size: 20, strokeWidth: 1.5 },
    });
    const svg = wrapper.get('svg');
    expect(svg.attributes('width')).toBe('20');
    expect(svg.attributes('height')).toBe('20');
    expect(svg.attributes('stroke-width')).toBe('1.5');
    expect(svg.attributes('class')).toContain('feather-alert-triangle');
  });

  it('renders nothing for an unknown icon name', () => {
    const wrapper = mount(FeatherIcon, { props: { name: 'not-an-icon' } });
    expect(wrapper.find('svg').exists()).toBe(false);
  });
});
