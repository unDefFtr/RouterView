import { describe, expect, it } from 'vitest';
import {
  initialZoom,
  clampZoom,
  displayName,
  pageAssetPositions,
  pageReferencePositions,
  panBy,
  TOPOLOGY_NODE_HEIGHT,
  TOPOLOGY_NODE_WIDTH,
  TOPOLOGY_REF_HEIGHT,
  TOPOLOGY_REF_WIDTH,
  zoomAt,
} from './topologyLayout';

function ids(...values: string[]): Array<{ asset_id: string }> {
  return values.map(asset_id => ({ asset_id }));
}

describe('topology layout placement', () => {
  it('assigns the same grid positions regardless of input order, sorted by asset id', () => {
    const forward = pageAssetPositions(ids('a', 'b', 'c', 'd'), {});
    const reverse = pageAssetPositions(ids('d', 'c', 'b', 'a'), {});
    expect([...forward.entries()]).toEqual([...reverse.entries()]);
    expect(forward.get('a')!.x).toBeLessThan(forward.get('b')!.x);
    expect(forward.get('a')!.y).toBe(forward.get('b')!.y);
  });

  it('keeps stored positions and places unplaced assets below them without overlap', () => {
    const stored = {
      a: { asset_id: 'a', x: 400, y: 300 },
      b: { asset_id: 'b', x: 600, y: 300 },
    };
    const positions = pageAssetPositions(ids('a', 'b', 'c', 'd'), stored);
    expect(positions.get('a')).toEqual({ x: 400, y: 300 });
    expect(positions.get('b')).toEqual({ x: 600, y: 300 });
    const unplaced = [positions.get('c')!, positions.get('d')!];
    for (const point of unplaced) {
      expect(point.y).toBeGreaterThanOrEqual(300 + TOPOLOGY_NODE_HEIGHT + 96);
    }
    expect(new Set(unplaced.map(point => `${point.x},${point.y}`)).size).toBe(2);
  });

  it('places off-page references deterministically below the page', () => {
    const nodes = pageAssetPositions(ids('a'), {});
    const first = pageReferencePositions([{ asset_id: 'z' }, { asset_id: 'y' }], nodes);
    const second = pageReferencePositions([{ asset_id: 'y' }, { asset_id: 'z' }], nodes);
    expect([...first.entries()]).toEqual([...second.entries()]);
    expect(first.get('y')!.y).toBeGreaterThan(nodes.get('a')!.y + TOPOLOGY_NODE_HEIGHT);
  });

  it('picks a smaller first zoom for dense unplaced pages', () => {
    expect(initialZoom(10)).toBe(1);
    expect(initialZoom(51)).toBe(0.3);
    expect(initialZoom(201)).toBe(0.15);
  });

  it('keeps the graph point under the cursor fixed while zooming', () => {
    const before = { x: 20, y: 40, zoom: 1.5 };
    const screenX = 300;
    const screenY = 200;
    const graphX = (screenX - before.x) / before.zoom;
    const graphY = (screenY - before.y) / before.zoom;
    const after = zoomAt(before, screenX, screenY, 2);
    expect((screenX - after.x) / after.zoom).toBeCloseTo(graphX);
    expect((screenY - after.y) / after.zoom).toBeCloseTo(graphY);
  });

  it('clamps pan and zoom to the backend layout bounds', () => {
    expect(clampZoom(100)).toBe(8);
    expect(clampZoom(0)).toBe(0.1);
    expect(panBy({ x: 9_999_999, y: 0, zoom: 1 }, 50, 0).x).toBe(10_000_000);
    expect(panBy({ x: -9_999_999, y: 0, zoom: 1 }, -50, 0).x).toBe(-10_000_000);
  });

  it('counts code points when truncating node labels', () => {
    expect(displayName('😀'.repeat(4), 4)).toBe('😀😀😀😀');
    expect(displayName('😀'.repeat(5), 4)).toBe('😀😀😀…');
  });
});
