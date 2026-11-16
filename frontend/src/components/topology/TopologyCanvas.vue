<script setup lang="ts">
import { computed, onUnmounted, ref, watch } from 'vue';
import type { WorkspaceAsset, WorkspaceLink } from '@/api';
import { useTopologyStore, type TopologyWorkspaceState } from '@/stores/topology';
import {
  ASSET_KIND_LABELS,
  displayName,
  pageReferencePositions,
  panBy,
  roundCoordinate,
  TOPOLOGY_NODE_HEIGHT,
  TOPOLOGY_NODE_WIDTH,
  TOPOLOGY_REF_HEIGHT,
  TOPOLOGY_REF_WIDTH,
  zoomAt,
  type Point,
} from '@/utils/topologyLayout';

const props = defineProps<{
  workspaceId: string;
  record: TopologyWorkspaceState;
  editing: boolean;
  layoutEditable: boolean;
}>();

const emit = defineEmits<{
  (event: 'select-asset', assetId: string | null): void;
  (event: 'select-link', linkId: string | null): void;
  (event: 'clear-selection'): void;
}>();

const store = useTopologyStore();
const svgRef = ref<SVGSVGElement | null>(null);
const dragAssetId = ref<string | null>(null);
const dragPoint = ref<Point | null>(null);

const LINK_PARALLEL_GAP = 18;

const transform = computed(
  () => `translate(${props.record.viewport.x} ${props.record.viewport.y})`
    + ` scale(${props.record.viewport.zoom})`,
);
const assets = computed(() => [...props.record.assets].sort(
  (left, right) => left.asset_id.localeCompare(right.asset_id),
));
const basePositions = computed(() => {
  // The store materializes unplaced assets once per snapshot; never recompute
  // fallback placement from a partially edited layout.
  const positions = new Map<string, Point>();
  for (const asset of assets.value) {
    positions.set(
      asset.asset_id,
      props.record.positions[asset.asset_id] ?? { x: 0, y: 0 },
    );
  }
  return positions;
});
const displayedPositions = computed(() => {
  const positions = new Map(basePositions.value);
  if (dragAssetId.value !== null && dragPoint.value !== null) {
    positions.set(dragAssetId.value, dragPoint.value);
  }
  return positions;
});
const nodeBoxes = computed(() => assets.value.map(asset => ({
  asset,
  point: displayedPositions.value.get(asset.asset_id) ?? { x: 0, y: 0 },
})));
const referenceBoxes = computed(() => {
  const points = pageReferencePositions(props.record.assetRefs, basePositions.value);
  return [...props.record.assetRefs]
    .sort((left, right) => left.asset_id.localeCompare(right.asset_id))
    .map(reference => ({
      reference,
      point: points.get(reference.asset_id) ?? { x: 0, y: 0 },
    }));
});
const boxes = computed(() => {
  const map = new Map<string, {
    x: number;
    y: number;
    width: number;
    height: number;
    name: string;
  }>();
  for (const box of nodeBoxes.value) {
    map.set(box.asset.asset_id, {
      ...box.point,
      width: TOPOLOGY_NODE_WIDTH,
      height: TOPOLOGY_NODE_HEIGHT,
      name: box.asset.name,
    });
  }
  for (const box of referenceBoxes.value) {
    map.set(box.reference.asset_id, {
      ...box.point,
      width: TOPOLOGY_REF_WIDTH,
      height: TOPOLOGY_REF_HEIGHT,
      name: box.reference.name,
    });
  }
  return map;
});
interface LinkSegment {
  link: WorkspaceLink;
  d: string;
  label: string;
}

function endpointLabel(name: string, portId: string | null): string {
  return portId ? `${name}[${portId.slice(0, 8)}]` : name;
}

/**
 * Coincident endpoints have no direction for a line. Each link gets a
 * deterministic concentric loop, sized by its stable parallel offset and
 * larger than the overlapping node hit targets.
 */
function loopPath(
  x1: number,
  y1: number,
  x2: number,
  y2: number,
  index: number,
): string {
  const midX = (x1 + x2) / 2;
  const midY = (y1 + y2) / 2;
  const radius = TOPOLOGY_NODE_WIDTH / 2 + 48 + index * 16;
  return `M${midX - radius} ${midY}`
    + `a${radius} ${radius} 0 1 0 ${2 * radius} 0`
    + `a${radius} ${radius} 0 1 0 ${-2 * radius} 0`;
}

/**
 * Stable offsets for links sharing an asset pair. Sorting by link id makes the
 * result independent of response order, and the canonical direction gives a
 * reversed endpoint pair the same perpendicular axis.
 */
const linkSegments = computed<LinkSegment[]>(() => {
  const counts = new Map<string, number>();
  const offsets = new Map<string, number>();
  for (const link of [...props.record.links].sort((left, right) => left.link_id.localeCompare(right.link_id))) {
    const key = link.source.asset_id < link.target.asset_id
      ? `${link.source.asset_id}|${link.target.asset_id}`
      : `${link.target.asset_id}|${link.source.asset_id}`;
    const count = counts.get(key) ?? 0;
    counts.set(key, count + 1);
    offsets.set(link.link_id, count);
  }
  const segments: LinkSegment[] = [];
  for (const link of props.record.links) {
    const source = boxes.value.get(link.source.asset_id);
    const target = boxes.value.get(link.target.asset_id);
    if (source === undefined || target === undefined) continue;
    const x1 = roundCoordinate(source.x + source.width / 2);
    const y1 = roundCoordinate(source.y + source.height / 2);
    const x2 = roundCoordinate(target.x + target.width / 2);
    const y2 = roundCoordinate(target.y + target.height / 2);
    const offset = offsets.get(link.link_id) ?? 0;
    const dx = x2 - x1;
    const dy = y2 - y1;
    const distance = Math.hypot(dx, dy);
    let d: string;
    if (distance < TOPOLOGY_NODE_HEIGHT) {
      d = loopPath(x1, y1, x2, y2, offset);
    } else {
      d = `M${x1} ${y1}L${x2} ${y2}`;
      if (offset !== 0) {
        const direction = link.source.asset_id <= link.target.asset_id ? 1 : -1;
        const shift = offset * LINK_PARALLEL_GAP * direction / distance;
        const sx = -dy * shift;
        const sy = dx * shift;
        d = `M${roundCoordinate(x1 + sx)} ${roundCoordinate(y1 + sy)}`
          + `L${roundCoordinate(x2 + sx)} ${roundCoordinate(y2 + sy)}`;
      }
    }
    const label = `${endpointLabel(source.name, link.source.port_id)} 到 `
      + `${endpointLabel(target.name, link.target.port_id)}，${link.label ?? link.relation}，${link.link_id}`;
    segments.push({ link, d, label });
  }
  return segments;
});

const canvasLabel = computed(() => (
  `拓扑画布，${props.record.assets.length} 个资产，${props.record.links.length} 条连接。`
  + (props.record.graphComplete
    ? '完整视图。'
    : '分页视图，未载入的资产未显示。Tab 选择资产，滚轮平移，Ctrl 滚轮缩放。')
));


interface PanState {
  pointerId: number;
  startX: number;
  startY: number;
  originX: number;
  originY: number;
}
interface DragState {
  pointerId: number;
  assetId: string;
  startX: number;
  startY: number;
  originX: number;
  originY: number;
  moved: boolean;
}

let pan: PanState | null = null;
let drag: DragState | null = null;
let captureTarget: Element | null = null;

function capture(element: Element, pointerId: number): void {
  captureTarget = element;
  try {
    element.setPointerCapture?.(pointerId);
  } catch {
    // jsdom and some embedded browsers do not implement pointer capture.
  }
}

function release(pointerId: number): void {
  try {
    captureTarget?.releasePointerCapture?.(pointerId);
  } catch {
    // Releasing an uncaptured pointer is a no-op.
  }
  captureTarget = null;
}

function abortGesture(): void {
  release(drag?.pointerId ?? pan?.pointerId ?? 0);
  drag = null;
  dragAssetId.value = null;
  dragPoint.value = null;
  pan = null;
}

onUnmounted(abortGesture);

function zoomBy(factor: number): void {
  const rect = svgRef.value?.getBoundingClientRect();
  store.setViewport(
    props.workspaceId,
    zoomAt(
      props.record.viewport,
      (rect?.width ?? 0) / 2,
      (rect?.height ?? 0) / 2,
      factor,
    ),
    props.layoutEditable,
  );
}


watch(() => props.workspaceId, abortGesture);

watch(
  () => props.editing && props.layoutEditable,
  editable => {
    if (!editable) abortGesture();
  },
);

function nodeAria(asset: WorkspaceAsset): string {
  const selected = props.record.selectedAssetId === asset.asset_id ? '，已选择' : '';
  return `${asset.name}，${ASSET_KIND_LABELS[asset.kind]}，${asset.managed ? '受管设备' : '未受管资产'}${selected}`;
}

function onNodeKeydown(event: KeyboardEvent, asset: WorkspaceAsset): void {
  if (event.key === 'Enter' || event.key === ' ') {
    event.preventDefault();
    emit('select-asset', asset.asset_id);
    return;
  }
  if (!props.editing || !props.layoutEditable) return;
  const direction = event.key === 'ArrowLeft'
    ? [-1, 0]
    : event.key === 'ArrowRight'
      ? [1, 0]
      : event.key === 'ArrowUp'
        ? [0, -1]
        : event.key === 'ArrowDown'
          ? [0, 1]
          : null;
  if (direction === null) return;
  event.preventDefault();
  const point = displayedPositions.value.get(asset.asset_id);
  if (point === undefined) return;
  const step = 20;
  store.setAssetPosition(
    props.workspaceId,
    asset.asset_id,
    point.x + direction[0] * step,
    point.y + direction[1] * step,
  );
}

function onNodePointerDown(event: PointerEvent, asset: WorkspaceAsset): void {
  if (event.button !== 0 || drag !== null || pan !== null) return;
  event.stopPropagation();
  emit('select-asset', asset.asset_id);
  if (!props.editing || !props.layoutEditable) return;
  const point = displayedPositions.value.get(asset.asset_id);
  if (point === undefined) return;
  const pointerId = event.pointerId;
  drag = {
    pointerId,
    assetId: asset.asset_id,
    startX: event.clientX,
    startY: event.clientY,
    originX: point.x,
    originY: point.y,
    moved: false,
  };
  dragAssetId.value = asset.asset_id;
  dragPoint.value = { ...point };
  capture(event.currentTarget as Element, pointerId);
  event.preventDefault();
}

function moveDrag(event: PointerEvent): void {
  if (drag === null || event.pointerId !== drag.pointerId) return;
  const dx = (event.clientX - drag.startX) / props.record.viewport.zoom;
  const dy = (event.clientY - drag.startY) / props.record.viewport.zoom;
  if (!drag.moved && Math.abs(dx) + Math.abs(dy) < 2) return;
  drag.moved = true;
  dragPoint.value = {
    x: roundCoordinate(drag.originX + dx),
    y: roundCoordinate(drag.originY + dy),
  };
  event.preventDefault();
}

function finishDrag(commit: boolean): void {
  if (drag === null) return;
  const current = drag;
  const point = dragPoint.value;
  drag = null;
  dragAssetId.value = null;
  dragPoint.value = null;
  if (commit && current.moved && point !== null) {
    store.setAssetPosition(props.workspaceId, current.assetId, point.x, point.y);
  }
  release(current.pointerId);
}

function onCanvasPointerDown(event: PointerEvent): void {
  if (event.button !== 0 || drag !== null || pan !== null) return;
  const pointerId = event.pointerId;
  pan = {
    pointerId,
    startX: event.clientX,
    startY: event.clientY,
    originX: props.record.viewport.x,
    originY: props.record.viewport.y,
  };
  capture(event.currentTarget as Element, pointerId);
  event.preventDefault();
}

function onCanvasPointerMove(event: PointerEvent): void {
  if (drag !== null) {
    moveDrag(event);
    return;
  }
  if (pan === null || event.pointerId !== pan.pointerId) return;
  store.setViewport(
    props.workspaceId,
    panBy(
      { x: pan.originX, y: pan.originY, zoom: props.record.viewport.zoom },
      event.clientX - pan.startX,
      event.clientY - pan.startY,
    ),
    props.layoutEditable,
  );
  event.preventDefault();
}

function endCanvasPointer(event: PointerEvent): void {
  const pointerId = event.pointerId;
  if (drag !== null) {
    if (pointerId === drag.pointerId) finishDrag(event.type === 'pointerup');
    return;
  }
  if (pan === null || pan.pointerId !== pointerId) return;
  pan = null;
  release(pointerId);
}

function onLostPointerCapture(event: PointerEvent): void {
  const pointerId = event.pointerId;
  if (drag !== null) {
    if (pointerId === drag.pointerId) finishDrag(true);
    return;
  }
  if (pan === null || pan.pointerId !== pointerId) return;
  pan = null;
  captureTarget = null;
}

function onWheel(event: WheelEvent): void {
  event.preventDefault();
  const rect = svgRef.value?.getBoundingClientRect();
  const screenX = event.clientX - (rect?.left ?? 0);
  const screenY = event.clientY - (rect?.top ?? 0);
  store.setViewport(
    props.workspaceId,
    event.ctrlKey || event.metaKey
      ? zoomAt(props.record.viewport, screenX, screenY, Math.exp(-event.deltaY * 0.0015))
      : panBy(props.record.viewport, -event.deltaX, -event.deltaY),
    props.layoutEditable,
  );
}

function onCanvasKeydown(event: KeyboardEvent): void {
  if (event.key === 'Escape') {
    event.preventDefault();
    emit('clear-selection');
  } else if (event.key === '+' || event.key === '=') {
    event.preventDefault();
    zoomBy(1.2);
  } else if (event.key === '-' || event.key === '_') {
    event.preventDefault();
    zoomBy(1 / 1.2);
  }
}
</script>

<template>
  <div class="topology-canvas">
    <svg
      ref="svgRef"
      role="group"
      :aria-label="canvasLabel"
      tabindex="0"
      @pointerdown="onCanvasPointerDown"
      @pointermove="onCanvasPointerMove"
      @pointerup="endCanvasPointer"
      @pointercancel="endCanvasPointer"
      @lostpointercapture="onLostPointerCapture"
      @wheel="onWheel"
      @keydown="onCanvasKeydown"
    >
      <rect width="100%" height="100%" fill="var(--color-bg-secondary)" pointer-events="all" />

      <g :transform="transform">
        <template v-for="segment in linkSegments" :key="segment.link.link_id">
          <path
            class="link-line"
            :class="`link-${segment.link.provenance}`"
            :d="segment.d"
            :data-selected="record.selectedLinkId === segment.link.link_id"
            vector-effect="non-scaling-stroke"
            pointer-events="none"
          />
          <path
            class="link-hit"
            :data-link-id="segment.link.link_id"
            :d="segment.d"
            style="fill: none"
            vector-effect="non-scaling-stroke"
            @pointerdown.stop="emit('select-link', segment.link.link_id)"
          />
        </template>

        <g
          v-for="box in referenceBoxes"
          :key="`ref-${box.reference.asset_id}`"
          class="topology-reference"
          :data-reference-id="box.reference.asset_id"
          aria-hidden="true"
        >
          <rect
            class="reference-box"
            :x="box.point.x"
            :y="box.point.y"
            :width="TOPOLOGY_REF_WIDTH"
            :height="TOPOLOGY_REF_HEIGHT"
            rx="7"
          />
          <text
            class="reference-label"
            :x="box.point.x + 12"
            :y="box.point.y + 18"
          >页外端点 · 未载入</text>
          <text
            class="reference-name"
            :x="box.point.x + 12"
            :y="box.point.y + 34"
          >{{ displayName(box.reference.name, 15) }}</text>
        </g>

        <g
          v-for="box in nodeBoxes"
          :key="box.asset.asset_id"
          class="topology-node"
          :class="{ editable: editing && layoutEditable }"
          :data-asset-id="box.asset.asset_id"
          :data-selected="record.selectedAssetId === box.asset.asset_id"
          role="button"
          tabindex="0"
          :aria-pressed="record.selectedAssetId === box.asset.asset_id"
          :aria-label="nodeAria(box.asset)"
          @pointerdown="onNodePointerDown($event, box.asset)"
          @keydown="onNodeKeydown($event, box.asset)"
        >
          <rect
            class="node-box"
            :x="box.point.x"
            :y="box.point.y"
            :width="TOPOLOGY_NODE_WIDTH"
            :height="TOPOLOGY_NODE_HEIGHT"
            rx="8"
          />
          <rect
            class="node-kind"
            :class="`kind-${box.asset.kind}`"
            :x="box.point.x"
            :y="box.point.y"
            width="5"
            :height="TOPOLOGY_NODE_HEIGHT"
            rx="2.5"
          />
          <text
            class="node-name"
            :x="box.point.x + 14"
            :y="box.point.y + 25"
          >{{ displayName(box.asset.name, 15) }}</text>
          <text
            class="node-meta"
            :x="box.point.x + 14"
            :y="box.point.y + 43"
          >{{ ASSET_KIND_LABELS[box.asset.kind] }} · {{ box.asset.managed ? '受管' : '未受管' }}</text>
        </g>
      </g>
    </svg>

    <select
      v-if="linkSegments.length > 0"
      class="link-picker"
      aria-label="选择连接"
      :value="record.selectedLinkId ?? ''"
      @change="emit('select-link', ($event.target as HTMLSelectElement).value || null)"
      @pointerdown.stop
    >
      <option value="">选择连接</option>
      <option
        v-for="segment in linkSegments"
        :key="segment.link.link_id"
        :value="segment.link.link_id"
      >{{ segment.label }}</option>
    </select>

    <div class="zoom-controls" @pointerdown.stop @wheel.stop>
      <button type="button" aria-label="缩小" @click="zoomBy(1 / 1.2)">−</button>
      <span class="zoom-label">{{ Math.round(record.viewport.zoom * 100) }}%</span>
      <button type="button" aria-label="放大" @click="zoomBy(1.2)">+</button>
    </div>
  </div>
</template>

<style scoped>
.topology-canvas {
  position: relative;
  height: 100%;
  min-height: 0;
  overflow: hidden;
  background: var(--color-bg-secondary);
  border: 1px solid var(--color-border-light);
  border-radius: var(--card-radius);
}
.topology-canvas > svg {
  display: block;
  width: 100%;
  height: 100%;
  touch-action: none;
  user-select: none;
}
.link-picker {
  position: absolute;
  top: 8px;
  left: 8px;
  max-width: min(220px, calc(100% - 170px));
  padding: 5px 6px;
  border: 1px solid var(--color-border);
  border-radius: var(--border-radius-sm);
  background: var(--color-bg-input);
  color: var(--color-text-primary);
  font: inherit;
  font-size: 0.72rem;
}
.zoom-controls {
  position: absolute;
  top: 8px;
  right: 8px;
  display: flex;
  align-items: center;
  gap: 4px;
  padding: 4px;
  background: var(--color-bg-card);
  border: 1px solid var(--color-border-light);
  border-radius: var(--border-radius-sm);
}
.zoom-controls button {
  min-width: 34px;
  min-height: 30px;
  padding: 0 8px;
  border: 1px solid var(--color-border);
  border-radius: var(--border-radius-sm);
  background: var(--color-bg-input);
  color: var(--color-text-primary);
  font: inherit;
  font-size: 0.72rem;
  cursor: pointer;
}
.zoom-label {
  min-width: 42px;
  text-align: center;
  font-size: 0.7rem;
  color: var(--color-text-muted);
}
.topology-node {
  cursor: pointer;
  outline: none;
}
.topology-node.editable {
  cursor: grab;
}
.topology-node:focus-visible .node-box {
  stroke: var(--color-accent);
  stroke-width: 3;
}
.node-box {
  fill: var(--color-bg-card);
  stroke: var(--color-border-light);
  stroke-width: 1;
}
.topology-node[data-selected='true'] .node-box {
  stroke: var(--color-accent);
  stroke-width: 2.5;
}
.node-name {
  fill: var(--color-text-primary);
  font-size: 12px;
  font-weight: 600;
  pointer-events: none;
}
.node-meta {
  fill: var(--color-text-muted);
  font-size: 10px;
  pointer-events: none;
}
.node-kind {
  pointer-events: none;
}
.node-kind.kind-router { fill: var(--color-accent); }
.node-kind.kind-switch { fill: var(--color-success); }
.node-kind.kind-access_point { fill: var(--color-warning); }
.node-kind.kind-server { fill: var(--color-info); }
.node-kind.kind-host { fill: var(--color-text-secondary); }
.node-kind.kind-unknown { fill: var(--color-border); }
.link-line {
  fill: none;
  stroke-width: 1.5;
}
.link-line.link-manual { stroke: var(--color-text-muted); }
.link-line.link-observed { stroke: var(--color-success); stroke-dasharray: 8 4; }
.link-line.link-inferred { stroke: var(--color-warning); stroke-dasharray: 2 4; }
.link-line[data-selected='true'] {
  stroke: var(--color-accent);
  stroke-width: 2.5;
  stroke-dasharray: none;
}
.link-hit {
  stroke: transparent;
  stroke-width: 10;
  pointer-events: stroke;
}
.topology-reference {
  pointer-events: none;
}
.reference-box {
  fill: var(--color-bg-card);
  stroke: var(--color-border);
  stroke-width: 1.5;
  stroke-dasharray: 5 4;
}
.reference-label {
  fill: var(--color-text-muted);
  font-size: 10px;
}
.reference-name {
  fill: var(--color-text-secondary);
  font-size: 11px;
  font-weight: 600;
}
</style>
