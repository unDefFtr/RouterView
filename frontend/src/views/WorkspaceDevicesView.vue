<script setup lang="ts">
import { computed, onUnmounted, ref, watch } from 'vue';
import { RouterLink, useRoute } from 'vue-router';
import FeatherIcon from '@/components/shared/FeatherIcon.vue';
import { ApiError, listWorkspaceDevices, moveWorkspaceDevice } from '@/api';
import type { PageInfo, WorkspaceMember } from '@/api';
import { useAuthStore } from '@/stores/auth';
import { useDeviceRegistryStore } from '@/stores/deviceRegistry';
import { useWorkspaceRegistryStore } from '@/stores/workspaceRegistry';
import { deviceDisplayName, deviceReadiness } from '@/utils/deviceLabels';

const route = useRoute();
const auth = useAuthStore();
const deviceRegistry = useDeviceRegistryStore();
const workspaceRegistry = useWorkspaceRegistryStore();

const workspaceId = computed(() => (
  typeof route.params.workspaceId === 'string' ? route.params.workspaceId : ''
));

const devices = ref<WorkspaceMember[]>([]);
const total = ref(0);
const page = ref<PageInfo | null>(null);
const loaded = ref(false);
const loading = ref(false);
const loadingMore = ref(false);
const error = ref<string | null>(null);
const moveTargets = ref<Record<string, string | undefined>>({});
const movingId = ref<string | null>(null);
const rowErrors = ref<Record<string, string | undefined>>({});
const destinationWorkspaces = computed(() => workspaceRegistry.workspaces.filter(
  workspace => workspace.workspace_id !== workspaceId.value,
));

let contextEpoch = 0;
let requestGeneration = 0;
let controller: AbortController | null = null;

const canManage = computed(() => auth.can('manage_devices'));
const hasMore = computed(() => page.value?.has_more === true && page.value.next_cursor !== null);
const failed = computed(() => error.value !== null && devices.value.length === 0);

function workspaceError(caught: unknown, fallback: string): string {
  if (!(caught instanceof ApiError)) {
    return caught instanceof Error ? caught.message : fallback;
  }
  switch (caught.detail.code) {
    case 'not_found':
      return '工作区不存在或已被删除。';
    case 'forbidden':
      return '该操作需要管理员权限。';
    case 'not_managed':
      return '该设备已不再受管，无法移动。';
    case 'invalid_data':
      return caught.detail.message || '请求数据无效。';
    default:
      return caught.detail.message || fallback;
  }
}

async function loadPage(cursor: string | null, mode: 'replace' | 'append'): Promise<void> {
  const workspace = workspaceId.value;
  if (workspace === '' || !auth.authenticated) return;
  controller?.abort();
  const nextController = new AbortController();
  controller = nextController;
  const generation = ++requestGeneration;
  if (mode === 'replace') {
    loading.value = devices.value.length === 0;
    page.value = null;
  } else {
    loadingMore.value = true;
  }
  error.value = null;
  const isCurrent = () => generation === requestGeneration
    && workspaceId.value === workspace
    && auth.authenticated
    && !nextController.signal.aborted;

  try {
    const result = await listWorkspaceDevices(
      workspace,
      { cursor },
      nextController.signal,
    );
    if (!isCurrent()) return;
    if (mode === 'append') {
      const seen = new Set(devices.value.map(device => device.device_id));
      devices.value = [
        ...devices.value,
        ...result.devices.filter(device => !seen.has(device.device_id)),
      ];
    } else {
      devices.value = result.devices;
    }
    total.value = result.total;
    page.value = result.page;
    loaded.value = true;
  } catch (caught: unknown) {
    if (!isCurrent()) return;
    error.value = workspaceError(caught, '工作区设备加载失败');
    if (caught instanceof ApiError && caught.status === 404) {
      // The directory is the authoritative existence check; a successful
      // refresh removes the workspace and the shell resolves it as deleted.
      void workspaceRegistry.load();
    }
  } finally {
    if (generation === requestGeneration) {
      loading.value = false;
      loadingMore.value = false;
      if (controller === nextController) controller = null;
    }
  }
}

async function refresh(): Promise<void> {
  await loadPage(null, 'replace');
}

async function loadMore(): Promise<void> {
  if (loading.value || loadingMore.value) return;
  const cursor = page.value?.next_cursor;
  if (cursor === null || cursor === undefined) return;
  await loadPage(cursor, 'append');
}

function setMoveTarget(deviceId: string, event: Event): void {
  moveTargets.value = {
    ...moveTargets.value,
    [deviceId]: (event.target as HTMLSelectElement).value || undefined,
  };
}

async function moveDevice(device: WorkspaceMember): Promise<void> {
  const target = moveTargets.value[device.device_id];
  if (!canManage.value || target === undefined || target === workspaceId.value) return;
  if (movingId.value !== null) return;
  const source = workspaceId.value;
  const epoch = contextEpoch;
  const isCurrent = () => epoch === contextEpoch
    && workspaceId.value === source
    && auth.authenticated;
  movingId.value = device.device_id;
  rowErrors.value = { ...rowErrors.value, [device.device_id]: undefined };
  try {
    await moveWorkspaceDevice(target, device.device_id);
    if (!isCurrent()) return;
    // Membership has changed. A page dispatched before the move may still
    // contain this device even when its HTTP cancellation arrives too late.
    requestGeneration++;
    controller?.abort();
    controller = null;
    loading.value = false;
    loadingMore.value = false;
    if (devices.value.some(member => member.device_id === device.device_id)) {
      devices.value = devices.value.filter(member => member.device_id !== device.device_id);
      total.value = Math.max(0, total.value - 1);
    }
    const nextTargets = { ...moveTargets.value };
    delete nextTargets[device.device_id];
    moveTargets.value = nextTargets;
    // A refresh may already have discarded the old cursor. Restart from the
    // server after invalidating its in-flight page, preserving pagination.
    void refresh();
    // Counts in the directory and the additive membership field on the global
    // device registry both changed; neither is authoritative for this page.
    void workspaceRegistry.load();
    void deviceRegistry.load();
  } catch (caught: unknown) {
    if (!isCurrent()) return;
    rowErrors.value = {
      ...rowErrors.value,
      [device.device_id]: workspaceError(caught, '移动设备失败'),
    };
    if (caught instanceof ApiError && (caught.status === 404 || caught.status === 410)) {
      await refresh();
    }
  } finally {
    if (isCurrent() && movingId.value === device.device_id) movingId.value = null;
  }
}

watch(
  [workspaceId, () => auth.authenticated, () => auth.sessionGeneration],
  () => {
    contextEpoch++;
    requestGeneration++;
    controller?.abort();
    controller = null;
    devices.value = [];
    total.value = 0;
    page.value = null;
    loaded.value = false;
    loading.value = false;
    loadingMore.value = false;
    error.value = null;
    moveTargets.value = {};
    rowErrors.value = {};
    movingId.value = null;
    if (auth.authenticated) void refresh();
  },
  { immediate: true, flush: 'sync' },
);

onUnmounted(() => {
  contextEpoch++;
  requestGeneration++;
  controller?.abort();
  controller = null;
});
</script>

<template>
  <div class="workspace-devices">
    <div class="device-directory">
      <header class="device-header">
        <div class="device-actions">
          <button
            type="button"
            class="btn-secondary"
            :disabled="loading || loadingMore"
            @click="refresh"
          >
            <FeatherIcon name="refresh-cw" :size="14" />
            <span>刷新</span>
          </button>
          <RouterLink
            v-if="canManage && workspaceId !== ''"
            class="btn-primary"
            :to="{ name: 'managed-device-add', query: { workspace: workspaceId } }"
          >
            <FeatherIcon name="plus" :size="14" />
            <span>添加设备</span>
          </RouterLink>
        </div>
      </header>

      <p v-if="error && devices.length > 0" class="device-notice device-error" role="alert">
        <FeatherIcon name="alert-triangle" :size="14" />
        <span>{{ error }}</span>
        <button type="button" class="inline-retry" @click="refresh">重试</button>
      </p>

      <div v-if="loading" class="device-panel" role="status">
        <span class="device-spinner" aria-hidden="true" />
        <p>正在加载工作区设备…</p>
      </div>

      <div v-else-if="failed" class="device-panel device-panel-error" role="alert">
        <FeatherIcon name="alert-triangle" :size="16" />
        <p>{{ error ?? '工作区设备加载失败' }}</p>
        <button type="button" class="btn-secondary" @click="refresh">重试</button>
      </div>

      <div v-else-if="loaded && devices.length === 0" class="device-panel">
        <FeatherIcon name="server" :size="18" />
        <p class="panel-title">该工作区还没有受管设备</p>
        <p class="panel-copy">
          在添加设备时显式选择此工作区，或从其他工作区移动设备。
        </p>
        <RouterLink
          v-if="canManage && workspaceId !== ''"
          class="btn-primary"
          :to="{ name: 'managed-device-add', query: { workspace: workspaceId } }"
        >添加设备</RouterLink>
        <p v-else class="panel-copy">请联系管理员添加或移动设备。</p>
      </div>

      <template v-else-if="devices.length > 0">
        <ul class="device-list">
          <li
            v-for="device in devices"
            :key="device.device_id"
            class="device-row"
          >
            <div class="device-main">
              <span class="device-name" :title="device.display_name?.trim() || device.device_id">
                {{ deviceDisplayName(device) }}
              </span>
              <span class="device-id" :title="device.device_id">{{ device.device_id.slice(0, 8) }}</span>
              <span class="device-state">
                <span class="state-dot" :class="deviceReadiness(device.readiness).tone" />
                {{ deviceReadiness(device.readiness).label }}
              </span>
              <span v-if="!device.onboarding_complete" class="device-onboarding">
                待完成初始配置
              </span>
            </div>

            <div class="device-actions">
              <RouterLink
                class="btn-secondary"
                :to="{ name: 'device-dashboard', params: { deviceId: device.device_id } }"
              >打开</RouterLink>
              <RouterLink
                class="btn-secondary"
                :to="{ name: 'device-traffic', params: { deviceId: device.device_id } }"
              >流量</RouterLink>
              <RouterLink
                class="btn-secondary"
                :to="{ name: 'device-terminals', params: { deviceId: device.device_id } }"
              >终端</RouterLink>
              <RouterLink
                v-if="auth.can('configure')"
                class="btn-secondary"
                :to="{ name: 'device-settings', params: { deviceId: device.device_id } }"
              >设置</RouterLink>
            </div>

            <div
              v-if="canManage && destinationWorkspaces.length > 0"
              class="move-control"
            >
              <label class="move-label" :for="`move-${device.device_id}`">移动到</label>
              <select
                :id="`move-${device.device_id}`"
                class="move-select"
                :value="moveTargets[device.device_id] ?? ''"
                :disabled="movingId !== null"
                @change="setMoveTarget(device.device_id, $event)"
              >
                <option value="">选择目标工作区</option>
                <option
                  v-for="target in destinationWorkspaces"
                  :key="target.workspace_id"
                  :value="target.workspace_id"
                >{{ target.name }}</option>
              </select>
              <button
                type="button"
                class="btn-secondary"
                :disabled="movingId !== null || !moveTargets[device.device_id]"
                @click="moveDevice(device)"
              >{{ movingId === device.device_id ? '移动中…' : '移动' }}</button>
            </div>

            <p v-if="rowErrors[device.device_id]" class="row-error" role="alert">
              {{ rowErrors[device.device_id] }}
            </p>
          </li>
        </ul>

        <footer class="device-footer">
          <span class="page-summary">已显示 {{ devices.length }} / {{ total }} 台设备</span>
          <button
            v-if="hasMore"
            type="button"
            class="btn-secondary"
            :disabled="loadingMore"
            @click="loadMore"
          >{{ loadingMore ? '加载中…' : '加载更多' }}</button>
          <span v-else class="page-summary">已到达末尾</span>
        </footer>
      </template>
    </div>
  </div>
</template>

<style scoped>
.workspace-devices {
  height: 100%;
  min-height: 0;
  overflow-y: auto;
  padding: var(--content-gap);
  padding-bottom: calc(var(--content-gap) + var(--bottom-bar-height, 0px));
}

.device-directory {
  display: flex;
  flex-direction: column;
  gap: 10px;
  max-width: 960px;
}

.device-header {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}

.device-actions {
  display: flex;
  align-items: center;
  gap: 8px;
  margin-left: auto;
  flex-wrap: wrap;
}

.device-notice {
  display: flex;
  align-items: center;
  gap: 8px;
  margin: 0;
  padding: 9px 12px;
  border-radius: var(--border-radius-sm);
  background: var(--color-accent-subtle);
  color: var(--color-text-secondary);
  font-size: 0.76rem;
  flex-wrap: wrap;
}

.device-error {
  background: var(--color-danger-subtle);
  color: var(--color-danger);
}

.inline-retry {
  min-height: 26px;
  margin-left: auto;
  padding: 0 8px;
  border: 1px solid currentColor;
  border-radius: var(--border-radius-sm);
  background: transparent;
  color: inherit;
  font: inherit;
  font-size: 0.72rem;
  cursor: pointer;
}

.device-panel {
  display: flex;
  flex-direction: column;
  align-items: flex-start;
  gap: 8px;
  padding: var(--card-padding);
  background: var(--color-bg-card);
  border: 1px solid var(--color-border-light);
  border-radius: var(--card-radius);
  color: var(--color-text-secondary);
  font-size: 0.8rem;
}

.device-panel p {
  margin: 0;
}

.device-panel-error {
  background: var(--color-danger-subtle);
  color: var(--color-danger);
}

.panel-title {
  font-size: 0.9rem;
  font-weight: 600;
  color: var(--color-text-primary);
}

.panel-copy {
  color: var(--color-text-muted);
  font-size: 0.76rem;
  line-height: 1.45;
}

.device-spinner {
  width: 16px;
  height: 16px;
  border: 2px solid var(--color-border-light);
  border-top-color: var(--color-accent);
  border-radius: 50%;
  animation: device-spin 0.7s linear infinite;
}

@keyframes device-spin {
  to { transform: rotate(360deg); }
}

.device-list {
  list-style: none;
  margin: 0;
  padding: 0;
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.device-row {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 10px;
  padding: var(--card-padding);
  background: var(--color-bg-card);
  border: 1px solid var(--color-border-light);
  border-radius: var(--card-radius);
}

.device-main {
  display: flex;
  align-items: center;
  gap: 10px;
  flex-wrap: wrap;
  min-width: 0;
  flex: 1 1 320px;
}

.device-name {
  font-size: 0.86rem;
  font-weight: 600;
  color: var(--color-text-primary);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  max-width: 240px;
}

.device-id {
  font-family: var(--font-mono);
  font-size: 0.7rem;
  color: var(--color-text-muted);
}

.device-state {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  font-size: 0.72rem;
  color: var(--color-text-secondary);
}

.state-dot {
  width: 7px;
  height: 7px;
  border-radius: 50%;
  background: var(--color-text-muted);
}

.state-dot.online { background: var(--color-success); }
.state-dot.stale { background: var(--color-warning, #f59e0b); }
.state-dot.offline { background: var(--color-danger); }

.device-onboarding {
  padding: 2px 8px;
  border-radius: 100px;
  background: var(--color-warning-subtle, var(--color-bg-hover));
  color: var(--color-warning, #f59e0b);
  font-size: 0.68rem;
  white-space: nowrap;
}

.move-control {
  display: flex;
  align-items: center;
  gap: 6px;
  flex-wrap: wrap;
  flex-basis: 100%;
  padding-top: 8px;
  border-top: 1px solid var(--color-border-light);
}

.move-label {
  font-size: 0.7rem;
  color: var(--color-text-muted);
  white-space: nowrap;
}

.move-select {
  min-height: 32px;
  max-width: 220px;
  min-width: 0;
  padding: 0 8px;
  border: 1px solid var(--color-border-light);
  border-radius: var(--border-radius-sm);
  background: var(--color-bg-input);
  color: var(--color-text-primary);
  font: inherit;
  font-size: 0.76rem;
}

.row-error {
  flex-basis: 100%;
  margin: 0;
  color: var(--color-danger);
  font-size: 0.74rem;
  overflow-wrap: anywhere;
}

.device-footer {
  display: flex;
  align-items: center;
  gap: 10px;
  flex-wrap: wrap;
  padding: 4px 2px;
}

.page-summary {
  color: var(--color-text-muted);
  font-size: 0.72rem;
}

.btn-secondary,
.btn-primary {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  gap: 6px;
  min-height: 36px;
  padding: 0 14px;
  border-radius: var(--border-radius-sm);
  font: inherit;
  font-size: 0.8rem;
  font-weight: 500;
  cursor: pointer;
  text-decoration: none;
}

.btn-secondary {
  border: 1px solid var(--color-border);
  background: var(--color-bg-input);
  color: var(--color-text-primary);
}

.btn-secondary:hover:not(:disabled) {
  background: var(--color-bg-hover);
}

.btn-primary {
  border: 1px solid var(--color-accent);
  background: var(--color-accent);
  color: var(--color-text-inverse);
  font-weight: 600;
}

.btn-secondary:disabled,
.btn-primary:disabled {
  opacity: 0.55;
  cursor: not-allowed;
}

@media (max-width: 640px) {
  .device-actions {
    margin-left: 0;
    flex: 1 1 100%;
  }

  .device-main {
    flex: 1 1 100%;
  }

  .device-name {
    max-width: 100%;
  }
}
</style>
