import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { flushPromises, mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { nextTick } from 'vue';
import type { TopologySnapshot } from '@/api';
import { useAuthStore } from '@/stores/auth';
import { useTopologyStore } from '@/stores/topology';
import { deferred } from '@/test/deferred';
import {
  asset,
  layout,
  link,
  reference,
  snapshot,
} from '@/test/topologyFixtures';
import TopologyCanvas from './TopologyCanvas.vue';

const mocks = vi.hoisted(() => ({
  fetchWorkspaceTopology: vi.fn(),
  fetchWorkspaceLayout: vi.fn(),
  saveWorkspaceLayout: vi.fn(),
}));
vi.mock('@/api', async (original) => ({
  ...await original<Record<string, unknown>>(),
  ...mocks,
}));

function pointer(
  target: Element,
  type: string,
  x = 0,
  y = 0,
  pointerId = 1,
): void {
  target.dispatchEvent(new PointerEvent(type, {
    bubbles: true,
    cancelable: true,
    button: 0,
    pointerId,
    isPrimary: pointerId === 1,
    clientX: x,
    clientY: y,
  }));
}

function keydown(target: Element, key: string, shiftKey = false): void {
  target.dispatchEvent(new KeyboardEvent('keydown', {
    bubbles: true,
    cancelable: true,
    key,
    shiftKey,
  }));
}

function wheel(target: Element, deltaY: number, ctrlKey = false): void {
  target.dispatchEvent(new WheelEvent('wheel', {
    bubbles: true,
    cancelable: true,
    clientX: 10,
    clientY: 10,
    deltaX: 0,
    deltaY,
    ctrlKey,
  }));
}

/** Approximate a rendered path length without an SVG geometry implementation. */
function pathLength(d: string): number {
  if (d.includes('a')) {
    const radius = Number((d.match(/a([\d.]+)/) ?? [])[1]);
    return 2 * Math.PI * radius;
  }
  const [x1, y1, x2, y2] = (d.match(/-?\d+(?:\.\d+)?/g) ?? []).map(Number);
  return Math.hypot(x2 - x1, y2 - y1);
}

/**
 * Unfilled painted paths resolve to a transparent fill. A missing `fill`
 * resolves to opaque black, which would paint over coincident link strokes.
 */
const UNFILLED = new Set(['none', 'rgba(0, 0, 0, 0)', 'rgb(0 0 0 / 0)']);

function expectUnfilledHits(wrapper: ReturnType<typeof mount>): void {
  const hits = wrapper.findAll('[data-link-id]');
  expect(hits.length).toBeGreaterThan(0);
  for (const hit of hits) {
    expect(UNFILLED.has(getComputedStyle(hit.element).fill)).toBe(true);
  }
}

function nodeBox(wrapper: ReturnType<typeof mount>, assetId: string): { x: number; y: number } {
  const rect = wrapper.get(`[data-asset-id="${assetId}"] rect.node-box`);
  return {
    x: Number(rect.attributes('x')),
    y: Number(rect.attributes('y')),
  };
}

async function mountCanvas(options: {
  snap?: TopologySnapshot;
  editing?: boolean;
  layoutEditable?: boolean;
} = {}) {
  const pinia = createPinia();
  setActivePinia(pinia);
  const auth = useAuthStore();
  auth.state = 'authenticated';
  auth.user = {
    username: 'admin',
    display_name: 'Admin',
    role: 'admin',
    session_kind: 'standard',
    auth_method: 'password',
    provider_name: null,
    capabilities: ['read', 'configure', 'manage_devices'],
  };
  const store = useTopologyStore();
  const snap = options.snap ?? snapshot(
    [asset('a'), asset('b')],
    [link('l1', 'a', 'b')],
  );
  mocks.fetchWorkspaceTopology.mockResolvedValue(snap);
  mocks.fetchWorkspaceLayout.mockResolvedValue(layout(snap.layout.positions, {
    revision: 1,
    asset_count: snap.totals.asset_count,
    stored_count: snap.layout.positions.length,
    viewport: snap.layout.viewport,
  }));
  await store.load('ws-a');
  const record = store.recordFor('ws-a')!;
  const wrapper = mount(TopologyCanvas, {
    props: {
      workspaceId: 'ws-a',
      record,
      editing: options.editing ?? false,
      layoutEditable: options.layoutEditable ?? true,
    },
    global: { plugins: [pinia] },
    attachTo: document.body,
  });
  await nextTick();
  return { wrapper, store, record };
}

beforeEach(() => {
  for (const mock of Object.values(mocks)) mock.mockReset();
});

afterEach(() => {
  useTopologyStore().clear();
});

describe('TopologyCanvas rendering', () => {
  it('renders assets, incident links and off-page endpoint labels', async () => {
    const { wrapper } = await mountCanvas({
      snap: snapshot(
        [asset('a'), asset('b')],
        [link('l1', 'a', 'b'), link('l2', 'a', 'z')],
        {
          asset_refs: [reference('z', { name: 'Core switch', kind: 'switch' })],
          totals: { asset_count: 3, link_count: 2 },
        },
      ),
    });

    expect(wrapper.findAll('[data-asset-id]')).toHaveLength(2);
    expect(wrapper.get('[data-reference-id="z"]').text()).toContain('Core switch');
    expect(wrapper.findAll('[data-link-id]')).toHaveLength(2);
    expect(wrapper.text()).toContain('Asset a');
    expect(wrapper.text()).toContain('页外端点');
    expect(wrapper.get('svg').attributes('aria-label')).toContain('分页视图');
  });

  it('emits asset and link selection without mutating selection itself', async () => {
    const { wrapper } = await mountCanvas();

    pointer(wrapper.get('[data-asset-id="a"]').element, 'pointerdown');
    pointer(wrapper.get('[data-link-id="l1"]').element, 'pointerdown');
    await nextTick();

    expect(wrapper.emitted('select-asset')).toEqual([['a']]);
    expect(wrapper.emitted('select-link')).toEqual([['l1']]);
  });

  it('supports keyboard selection, nudging and Escape', async () => {
    const { wrapper, store, record } = await mountCanvas({ editing: true });
    const node = wrapper.get('[data-asset-id="a"]');

    keydown(node.element, 'Enter');
    expect(wrapper.emitted('select-asset')).toEqual([['a']]);

    const before = record.positions.a;
    keydown(node.element, 'ArrowRight');
    expect(record.positions.a.x).toBe(before.x + 20);
    expect(record.dirty).toBe(true);

    pointer(wrapper.get('svg').element, 'pointerdown');
    keydown(wrapper.get('svg').element, 'Escape');
    expect(wrapper.emitted('clear-selection')).toHaveLength(1);
    expect(store.recordFor('ws-a')!.selectedAssetId).toBeNull();
  });

  it('drags a node only while layout editing is enabled', async () => {
    const { wrapper, record } = await mountCanvas({ editing: true });
    const node = wrapper.get('[data-asset-id="a"]');

    pointer(node.element, 'pointerdown', 10, 10);
    pointer(wrapper.get('svg').element, 'pointermove', 50, 40);
    pointer(wrapper.get('svg').element, 'pointerup', 50, 40);
    await nextTick();

    expect(record.positions.a).toEqual({ asset_id: 'a', x: 50, y: 40 });
    expect(record.dirty).toBe(true);
  });

  it('does not drag when the canvas is read-only but still selects', async () => {
    const { wrapper, record } = await mountCanvas({ editing: false });
    const node = wrapper.get('[data-asset-id="a"]');
    const before = { ...record.positions.a };

    pointer(node.element, 'pointerdown', 10, 10);
    pointer(wrapper.get('svg').element, 'pointermove', 80, 80);
    pointer(wrapper.get('svg').element, 'pointerup', 80, 80);
    await nextTick();

    expect(record.positions.a).toEqual(before);
    expect(record.dirty).toBe(false);
    expect(wrapper.emitted('select-asset')).toEqual([['a']]);
  });

  it('keeps unplaced neighbours stable when the pointer moves one asset', async () => {
    const { wrapper, record } = await mountCanvas({
      editing: true,
      snap: snapshot([asset('a'), asset('b')], [], { layout: layout([]) }),
    });
    const second = nodeBox(wrapper, 'b');
    expect(record.positions.b).toBeDefined();

    pointer(wrapper.get('[data-asset-id="a"]').element, 'pointerdown', 10, 10);
    pointer(wrapper.get('svg').element, 'pointermove', 50, 40);
    pointer(wrapper.get('svg').element, 'pointerup', 50, 40);
    await nextTick();

    expect(record.positions.a).toEqual({ asset_id: 'a', x: 120, y: 110 });
    expect(nodeBox(wrapper, 'b')).toEqual(second);
    expect(record.positions.b).toEqual({
      asset_id: 'b',
      x: second.x,
      y: second.y,
    });
  });

  it('keeps mixed placed and unplaced neighbours stable during keyboard movement', async () => {
    const { wrapper, record } = await mountCanvas({
      editing: true,
      snap: snapshot([asset('a'), asset('b')], [], {
        layout: layout([{ asset_id: 'a', x: 10, y: 10 }], { asset_count: 2 }),
      }),
    });
    const second = nodeBox(wrapper, 'b');

    keydown(wrapper.get('[data-asset-id="a"]').element, 'ArrowRight');
    await nextTick();

    expect(record.positions.a).toEqual({ asset_id: 'a', x: 30, y: 10 });
    expect(nodeBox(wrapper, 'b')).toEqual(second);
  });

  it('ignores secondary pointer movement, release and capture loss during a drag', async () => {
    const { wrapper, record } = await mountCanvas({ editing: true });
    const nodeA = wrapper.get('[data-asset-id="a"]');
    const svg = wrapper.get('svg');

    pointer(nodeA.element, 'pointerdown', 10, 10, 1);
    pointer(wrapper.get('[data-asset-id="b"]').element, 'pointerdown', 10, 10, 2);
    pointer(svg.element, 'pointermove', 90, 90, 2);
    pointer(svg.element, 'pointerup', 90, 90, 2);
    pointer(nodeA.element, 'lostpointercapture', 90, 90, 2);
    pointer(svg.element, 'pointermove', 30, 20, 1);
    pointer(svg.element, 'pointerup', 30, 20, 1);
    await nextTick();

    expect(record.positions.a).toEqual({ asset_id: 'a', x: 30, y: 20 });
    expect(wrapper.emitted('select-asset')).toEqual([['a']]);
    expect(record.dirty).toBe(true);
  });

  it('cancels a drag only for the owning pointer', async () => {
    const { wrapper, record } = await mountCanvas({ editing: true });
    const nodeA = wrapper.get('[data-asset-id="a"]');
    const svg = wrapper.get('svg');
    const before = { ...record.positions.a };

    pointer(nodeA.element, 'pointerdown', 10, 10, 1);
    pointer(svg.element, 'pointermove', 60, 60, 1);
    pointer(svg.element, 'pointercancel', 60, 60, 2);
    pointer(svg.element, 'pointerup', 60, 60, 1);
    expect(record.positions.a).toEqual({ asset_id: 'a', x: 60, y: 60 });

    pointer(nodeA.element, 'pointerdown', 10, 10, 1);
    pointer(svg.element, 'pointermove', 80, 70, 1);
    pointer(svg.element, 'pointercancel', 80, 70, 1);
    await nextTick();

    expect(record.positions.a).toEqual({ asset_id: 'a', x: 60, y: 60 });
    expect(record.positions.a).not.toEqual(before);
  });
});

describe('TopologyCanvas links', () => {
  it('exposes every link through one accessible native link list', async () => {
    const { wrapper, store } = await mountCanvas({
      snap: snapshot(
        [asset('a'), asset('b')],
        [link('l1', 'a', 'b'), link('l2', 'a', 'b')],
      ),
    });
    const select = wrapper.get('select[aria-label="选择连接"]');
    const options = select.findAll('option');

    expect(options).toHaveLength(3);
    expect(options[1].attributes('value')).toBe('l1');
    expect(options[1].text()).toContain('Asset a');
    expect(options[1].text()).toContain('Asset b');
    expect(options[2].attributes('value')).toBe('l2');

    const selectElement = select.element as HTMLSelectElement;
    selectElement.focus();
    expect(document.activeElement).toBe(selectElement);
    await select.setValue('l2');
    expect(wrapper.emitted('select-link')).toEqual([['l2']]);

    store.selectLink('ws-a', 'l2');
    await nextTick();
    expect((select.element as HTMLSelectElement).value).toBe('l2');
  });

  it('gives every option a distinct accessible name and stable link value', async () => {
    const { wrapper, store } = await mountCanvas({
      snap: snapshot(
        [asset('a'), asset('b')],
        [
          link('l1', 'a', 'b', {
            source: { asset_id: 'a', port_id: 'port-1' },
            target: { asset_id: 'b', port_id: 'port-2' },
          }),
          link('l2', 'a', 'b', {
            source: { asset_id: 'a', port_id: 'port-1' },
            target: { asset_id: 'b', port_id: 'port-2' },
          }),
          link('l3', 'b', 'a', {
            source: { asset_id: 'b', port_id: 'port-2' },
            target: { asset_id: 'a', port_id: 'port-1' },
            label: 'Uplink',
          }),
          link('l4', 'a', 'b', {
            source: { asset_id: 'a', port_id: 'port-3' },
            target: { asset_id: 'b', port_id: 'port-4' },
          }),
        ],
      ),
    });
    const select = wrapper.get('select[aria-label="选择连接"]');
    const options = select.findAll('option').slice(1);
    const names = options.map(option => option.text().trim());
    const values = options.map(option => option.attributes('value'));

    expect(values).toEqual(['l1', 'l2', 'l3', 'l4']);
    expect(names.every(name => name.length > 0)).toBe(true);
    expect(new Set(names).size).toBe(names.length);
    for (const [index, name] of names.entries()) {
      expect(name).toContain(values[index]);
    }
    expect(names[0]).toContain('Asset a[port-1]');
    expect(names[0]).toContain('Asset b[port-2]');
    expect(names[2]).toContain('Asset b[port-2] 到 Asset a[port-1]');
    expect(names[2]).toContain('Uplink');
    expect(names[3]).toContain('Asset a[port-3]');
    expect(names[3]).toContain('Asset b[port-4]');

    store.selectLink('ws-a', 'l3');
    await nextTick();
    const selectedLine = wrapper.get('.link-line[data-selected="true"]');
    const selectedHit = wrapper.get('[data-link-id="l3"]');
    expect((select.element as HTMLSelectElement).value).toBe('l3');
    expect(selectedLine.attributes('d')).toBe(selectedHit.attributes('d'));
  });

  it('gives parallel links distinct geometry and individually selectable hits', async () => {
    const { wrapper } = await mountCanvas({
      snap: snapshot(
        [asset('a'), asset('b')],
        [
          link('l1', 'a', 'b', {
            source: { asset_id: 'a', port_id: 'p1' },
            target: { asset_id: 'b', port_id: 'p2' },
          }),
          link('l2', 'a', 'b', {
            source: { asset_id: 'a', port_id: 'p3' },
            target: { asset_id: 'b', port_id: 'p4' },
          }),
        ],
        {
          layout: layout(
            [{ asset_id: 'a', x: 10, y: 10 }, { asset_id: 'b', x: 220, y: 10 }],
            { asset_count: 2 },
          ),
        },
      ),
    });
    const first = wrapper.get('[data-link-id="l1"]');
    const second = wrapper.get('[data-link-id="l2"]');

    expect(first.attributes('d')).not.toBe(second.attributes('d'));
    expect(first.attributes('d')).not.toContain('a');
    expect(second.attributes('d')).not.toContain('a');
    pointer(first.element, 'pointerdown');
    pointer(second.element, 'pointerdown');
    await nextTick();

    expect(wrapper.emitted('select-link')).toEqual([['l1'], ['l2']]);
  });

  it('keeps parallel geometry stable when link order changes', async () => {
    const positions = layout(
      [{ asset_id: 'a', x: 10, y: 10 }, { asset_id: 'b', x: 220, y: 10 }],
      { asset_count: 2 },
    );
    const one = link('l1', 'a', 'b');
    const two = link('l2', 'a', 'b');
    const first = await mountCanvas({
      snap: snapshot([asset('a'), asset('b')], [one, two], { layout: positions }),
    });
    const firstPaths = first.wrapper.findAll('[data-link-id]')
      .map(path => [path.attributes('data-link-id'), path.attributes('d')])
      .sort();
    first.wrapper.unmount();

    const second = await mountCanvas({
      snap: snapshot([asset('a'), asset('b')], [two, one], { layout: positions }),
    });
    const secondPaths = second.wrapper.findAll('[data-link-id]')
      .map(path => [path.attributes('data-link-id'), path.attributes('d')])
      .sort();

    expect(secondPaths).toEqual(firstPaths);
  });

  it('separates links whose endpoints are reversed', async () => {
    const { wrapper } = await mountCanvas({
      snap: snapshot(
        [asset('a'), asset('b')],
        [link('l1', 'a', 'b'), link('l2', 'b', 'a')],
        {
          layout: layout(
            [{ asset_id: 'a', x: 10, y: 10 }, { asset_id: 'b', x: 220, y: 10 }],
            { asset_count: 2 },
          ),
        },
      ),
    });

    expect(wrapper.get('[data-link-id="l1"]').attributes('d'))
      .not.toBe(wrapper.get('[data-link-id="l2"]').attributes('d'));
  });

  it('gives coincident endpoints distinct non-degenerate selectable loops', async () => {
    const { wrapper } = await mountCanvas({
      snap: snapshot(
        [asset('a'), asset('b')],
        [link('l1', 'a', 'b'), link('l2', 'a', 'b'), link('l3', 'b', 'a')],
        {
          layout: layout(
            [{ asset_id: 'a', x: 120, y: 90 }, { asset_id: 'b', x: 120, y: 90 }],
            { asset_count: 2 },
          ),
        },
      ),
    });
    const hits = wrapper.findAll('[data-link-id]');
    const paths = hits.map(hit => hit.attributes('d')!);

    expect(hits).toHaveLength(3);
    expect(new Set(paths).size).toBe(3);
    for (const [index, path] of paths.entries()) {
      expect(path).toContain('a');
      expect(pathLength(path)).toBeGreaterThan(1);
      expect(hits[index].element.previousElementSibling?.getAttribute('d')).toBe(path);
      pointer(hits[index].element, 'pointerdown');
    }
    await nextTick();
    expect(wrapper.emitted('select-link')).toEqual([['l1'], ['l2'], ['l3']]);
  });

  it('handles several links between coincident assets and near-coincident endpoints', async () => {
    const links = Array.from({ length: 5 }, (_, index) => (
      link(`l${index + 1}`, 'a', 'b')
    ));
    const exact = await mountCanvas({
      snap: snapshot([asset('a'), asset('b')], links, {
        layout: layout(
          [{ asset_id: 'a', x: 120, y: 90 }, { asset_id: 'b', x: 120, y: 90 }],
          { asset_count: 2 },
        ),
      }),
    });
    const exactPaths = exact.wrapper.findAll('[data-link-id]')
      .map(hit => hit.attributes('d')!);
    expect(new Set(exactPaths).size).toBe(5);
    for (const path of exactPaths) expect(pathLength(path)).toBeGreaterThan(1);
    exact.wrapper.unmount();

    const near = await mountCanvas({
      snap: snapshot([asset('a'), asset('b')], links.slice(0, 2), {
        layout: layout(
          [{ asset_id: 'a', x: 120, y: 90 }, { asset_id: 'b', x: 132, y: 96 }],
          { asset_count: 2 },
        ),
      }),
    });
    const nearPaths = near.wrapper.findAll('[data-link-id]')
      .map(hit => hit.attributes('d')!);
    expect(nearPaths.every(path => path.includes('a'))).toBe(true);
    expect(new Set(nearPaths).size).toBe(2);
    for (const path of nearPaths) expect(pathLength(path)).toBeGreaterThan(1);
  });

  it('paints no fill on coincident, near-coincident or separated link hit paths', async () => {
    const fiveLinks = Array.from({ length: 5 }, (_, index) => (
      index === 2
        ? link('l3', 'b', 'a')
        : link(`l${index + 1}`, 'a', 'b')
    ));
    const coincident = await mountCanvas({
      snap: snapshot([asset('a'), asset('b')], fiveLinks, {
        layout: layout(
          [{ asset_id: 'a', x: 120, y: 90 }, { asset_id: 'b', x: 120, y: 90 }],
          { asset_count: 2 },
        ),
      }),
    });
    const coincidentHits = coincident.wrapper.findAll('[data-link-id]');
    expect(coincidentHits).toHaveLength(5);
    expect(new Set(coincidentHits.map(hit => hit.attributes('d'))).size).toBe(5);
    expectUnfilledHits(coincident.wrapper);

    for (const hit of coincidentHits) pointer(hit.element, 'pointerdown');
    await nextTick();
    expect(coincident.wrapper.emitted('select-link'))
      .toEqual([['l1'], ['l2'], ['l3'], ['l4'], ['l5']]);

    coincident.store.selectLink('ws-a', 'l3');
    await nextTick();
    const selected = coincident.wrapper.get('.link-line[data-selected="true"]');
    const selectedGeometry = selected.attributes('d');
    expect(selectedGeometry).toBe(
      coincident.wrapper.get('[data-link-id="l3"]').attributes('d'),
    );

    coincident.store.setViewport('ws-a', { x: -30, y: 25, zoom: 1.75 }, false);
    await nextTick();
    expectUnfilledHits(coincident.wrapper);
    expect(
      coincident.wrapper.get('.link-line[data-selected="true"]').attributes('d'),
    ).toBe(selectedGeometry);
    coincident.wrapper.unmount();

    const near = await mountCanvas({
      snap: snapshot([asset('a'), asset('b')], fiveLinks, {
        layout: layout(
          [{ asset_id: 'a', x: 120, y: 90 }, { asset_id: 'b', x: 132, y: 96 }],
          { asset_count: 2 },
        ),
      }),
    });
    const nearHits = near.wrapper.findAll('[data-link-id]');
    expect(nearHits.every(hit => hit.attributes('d')?.includes('a'))).toBe(true);
    expect(new Set(nearHits.map(hit => hit.attributes('d'))).size).toBe(5);
    expectUnfilledHits(near.wrapper);
    for (const hit of nearHits) pointer(hit.element, 'pointerdown');
    await nextTick();
    expect(near.wrapper.emitted('select-link')).toHaveLength(5);
    near.wrapper.unmount();

    const separated = await mountCanvas({
      snap: snapshot(
        [asset('a'), asset('b')],
        [link('l1', 'a', 'b'), link('l2', 'b', 'a')],
        {
          layout: layout(
            [{ asset_id: 'a', x: 10, y: 10 }, { asset_id: 'b', x: 320, y: 10 }],
            { asset_count: 2 },
          ),
        },
      ),
    });
    const separatedHits = separated.wrapper.findAll('[data-link-id]');
    expect(separatedHits.every(hit => !hit.attributes('d')?.includes('a'))).toBe(true);
    expectUnfilledHits(separated.wrapper);
    for (const hit of separatedHits) pointer(hit.element, 'pointerdown');
    await nextTick();
    expect(separated.wrapper.emitted('select-link')).toEqual([['l1'], ['l2']]);
  });

  it('keeps coincident loop geometry stable when link order changes', async () => {
    const positions = layout(
      [{ asset_id: 'a', x: 120, y: 90 }, { asset_id: 'b', x: 120, y: 90 }],
      { asset_count: 2 },
    );
    const one = link('l1', 'a', 'b');
    const two = link('l2', 'a', 'b');
    const three = link('l3', 'b', 'a');
    const collect = async (links: ReturnType<typeof link>[]) => {
      const { wrapper } = await mountCanvas({
        snap: snapshot([asset('a'), asset('b')], links, { layout: positions }),
      });
      const paths = wrapper.findAll('[data-link-id]')
        .map(hit => [hit.attributes('data-link-id'), hit.attributes('d')])
        .sort();
      wrapper.unmount();
      return paths;
    };

    expect(await collect([three, one, two])).toEqual(await collect([two, three, one]));
  });

  it('keeps coincident loop selection across pan and zoom', async () => {
    const { wrapper, store } = await mountCanvas({
      snap: snapshot(
        [asset('a'), asset('b')],
        [link('l1', 'a', 'b'), link('l2', 'a', 'b'), link('l3', 'b', 'a')],
        {
          layout: layout(
            [{ asset_id: 'a', x: 120, y: 90 }, { asset_id: 'b', x: 120, y: 90 }],
            { asset_count: 2 },
          ),
        },
      ),
    });
    const hit = wrapper.get('[data-link-id="l2"]');
    const geometry = hit.attributes('d');

    store.selectLink('ws-a', 'l2');
    store.setViewport('ws-a', { x: 40, y: 50, zoom: 2 }, false);
    await nextTick();

    expect(wrapper.get('svg > g').attributes('transform'))
      .toBe('translate(40 50) scale(2)');
    expect(hit.attributes('d')).toBe(geometry);
    expect(wrapper.get('.link-line[data-selected="true"]').attributes('d'))
      .toBe(geometry);
  });
});

describe('TopologyCanvas viewport', () => {
  it('pans the viewport and persists the viewport change', async () => {
    const { wrapper, record } = await mountCanvas();
    const svg = wrapper.get('svg');

    pointer(svg.element, 'pointerdown', 0, 0);
    pointer(svg.element, 'pointermove', 30, 40);
    pointer(svg.element, 'pointerup', 30, 40);
    await nextTick();

    expect(record.viewport).toMatchObject({ x: 30, y: 40, zoom: 1 });
    expect(record.dirty).toBe(true);
  });

  it('blocks wheel, pan, zoom and keyboard viewport changes while loading', async () => {
    const { wrapper, store, record } = await mountCanvas({ editing: true });
    const svg = wrapper.get('svg');
    const viewportBefore = { ...record.viewport };
    const revisionBefore = record.localRevision;
    const pending = deferred<TopologySnapshot>();
    mocks.fetchWorkspaceTopology.mockReturnValueOnce(pending.promise);

    const refreshing = store.refresh('ws-a');
    expect(record.loadState).toBe('loading');
    expect(record.localRevision).toBe(revisionBefore);

    wheel(svg.element, 120);
    wheel(svg.element, 80, true);
    await wrapper.get('button[aria-label="放大"]').trigger('click');
    pointer(svg.element, 'pointerdown', 5, 5);
    pointer(svg.element, 'pointermove', 45, 55);
    pointer(svg.element, 'pointerup', 45, 55);
    keydown(svg.element, '+');
    keydown(svg.element, '-');
    await nextTick();

    expect(record.viewport).toEqual(viewportBefore);
    expect(record.dirty).toBe(false);
    expect(record.saving).toBe(false);
    expect(record.localRevision).toBe(revisionBefore);
    expect(mocks.saveWorkspaceLayout).not.toHaveBeenCalled();

    pending.resolve(snapshot([asset('a'), asset('b')], [link('l1', 'a', 'b')]));
    await refreshing;
    await flushPromises();
    expect(record.loadState).toBe('ready');
    expect(record.viewport).toEqual(viewportBefore);

    pointer(svg.element, 'pointerdown', 5, 5);
    pointer(svg.element, 'pointermove', 35, 45);
    pointer(svg.element, 'pointerup', 35, 45);
    await nextTick();

    expect(record.viewport).toMatchObject({ x: 30, y: 40, zoom: 1 });
    expect(record.dirty).toBe(true);
  });

  it('zooms with controls and keyboard shortcuts', async () => {
    const { wrapper, record } = await mountCanvas();

    await wrapper.get('button[aria-label="放大"]').trigger('click');
    expect(record.viewport.zoom).toBeCloseTo(1.2);

    keydown(wrapper.get('svg').element, '-');
    expect(record.viewport.zoom).toBeCloseTo(1);
  });
});

describe('TopologyCanvas presentation limits', () => {
  it('renders a full 500-node page with 2000 incident links', async () => {
    const assets = Array.from({ length: 500 }, (_, index) => asset(`a${String(index).padStart(3, '0')}`));
    const links = Array.from({ length: 2000 }, (_, index) => {
      const source = assets[index % assets.length];
      const target = assets[(index * 7 + 1) % assets.length];
      return link(`l${String(index).padStart(4, '0')}`, source.asset_id, target.asset_id);
    });
    const { wrapper } = await mountCanvas({
      snap: snapshot(assets, links, {
        totals: { asset_count: 500, link_count: 2000 },
        graph_complete: false,
        layout: layout([]),
      }),
    });

    expect(wrapper.findAll('[data-asset-id]')).toHaveLength(500);
    expect(wrapper.findAll('[data-link-id]')).toHaveLength(2000);
    expect(wrapper.get('svg').attributes('aria-label')).toContain('500 个资产');
  }, 20_000);
});
