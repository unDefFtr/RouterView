<script setup lang="ts">
import { computed, nextTick, onMounted, onUnmounted, ref } from 'vue';
import { RouterLink } from 'vue-router';
import FeatherIcon from '@/components/shared/FeatherIcon.vue';
import { useAuthStore } from '@/stores/auth';
import { useDeviceRegistryStore } from '@/stores/deviceRegistry';
import { ApiError, deleteManagedDevice, testManagedDeviceSaved } from '@/api';
import { deviceReadiness } from '@/utils/deviceLabels';

const auth = useAuthStore();
const registry = useDeviceRegistryStore();

const devices = computed(() => registry.devices);
const loading = computed(() => registry.state === 'loading' && devices.value.length === 0);
const failed = computed(() => registry.state === 'error');
const empty = computed(() => registry.state === 'ready' && devices.value.length === 0);
const selectionRequired = computed(() =>
  devices.value.length > 1 && registry.selectedDeviceId === null,
);
const suppressedNotice = computed(() => devices.value.length === 1
  && registry.selectedDeviceId === null
  && registry.autoSelectionSuppressed);

type PendingAction = 'testing' | 'deleting';
const actionState = ref<Record<string, PendingAction | undefined>>({});
const testResults = ref<Record<string, { success: boolean; text: string }>>({});
const actionErrors = ref<Record<string, string>>({});

const testControllers = new Map<string, AbortController>();
let mounted = false;

const pendingDeleteId = ref<string | null>(null);
const deleteTrigger = ref<HTMLElement | null>(null);
let confirmButton: HTMLButtonElement | null = null;

function setConfirmButton(element: unknown): void {
  confirmButton = (element as HTMLButtonElement | null) ?? null;
}

function rowName(displayName: string | null): string {
  const trimmed = displayName?.trim() ?? '';
  return trimmed.length > 0 ? trimmed : '未命名设备';
}

function isBusy(deviceId: string): boolean {
  return actionState.value[deviceId] !== undefined
    || pendingDeleteId.value === deviceId;
}

/** One message slot per row: a failed action outranks a test result. */
function rowMessage(deviceId: string): { text: string; tone: 'success' | 'fail' } | null {
  const actionError = actionErrors.value[deviceId];
  if (actionError) return { text: actionError, tone: 'fail' };
  const result = testResults.value[deviceId];
  if (result === undefined) return null;
  return { text: result.text, tone: result.success ? 'success' : 'fail' };
}

async function refresh(): Promise<void> {
  await registry.load();
}

async function testConnection(deviceId: string): Promise<void> {
  if (actionState.value[deviceId] === 'testing') return;
  testControllers.get(deviceId)?.abort();
  const controller = new AbortController();
  testControllers.set(deviceId, controller);
  actionState.value = { ...actionState.value, [deviceId]: 'testing' };
  delete testResults.value[deviceId];
  delete actionErrors.value[deviceId];
  try {
    const result = await testManagedDeviceSaved(deviceId, controller.signal);
    if (!mounted || controller.signal.aborted) return;
    testResults.value[deviceId] = result.success
      ? {
        success: true,
        text: `连接成功 — ${result.model ?? 'RouterOS'} ${result.version ?? ''}`.trim(),
      }
      : { success: false, text: `连接失败：${result.error ?? '未知错误'}` };
  } catch (error: unknown) {
    if (!mounted || controller.signal.aborted) return;
    testResults.value[deviceId] = {
      success: false,
      text: `连接失败：${error instanceof Error ? error.message : '未知错误'}`,
    };
  } finally {
    if (testControllers.get(deviceId) === controller) testControllers.delete(deviceId);
    if (mounted && actionState.value[deviceId] === 'testing') {
      const next = { ...actionState.value };
      delete next[deviceId];
      actionState.value = next;
    }
  }
}

async function requestDelete(deviceId: string, event: MouseEvent): Promise<void> {
  if (actionState.value[deviceId] !== undefined) return;
  deleteTrigger.value = (event.currentTarget as HTMLElement | null) ?? null;
  pendingDeleteId.value = deviceId;
  await nextTick();
  confirmButton?.focus();
}

async function cancelDelete(): Promise<void> {
  if (pendingDeleteId.value === null) return;
  pendingDeleteId.value = null;
  await nextTick();
  deleteTrigger.value?.focus();
  deleteTrigger.value = null;
}

async function confirmDelete(): Promise<void> {
  const deviceId = pendingDeleteId.value;
  if (deviceId === null || actionState.value[deviceId] !== undefined) return;
  pendingDeleteId.value = null;
  actionState.value = { ...actionState.value, [deviceId]: 'deleting' };
  delete actionErrors.value[deviceId];
  try {
    await deleteManagedDevice(deviceId);
    if (!mounted) return;
    testControllers.get(deviceId)?.abort();
    testControllers.delete(deviceId);
    registry.removeDevice(deviceId);
    registry.removalNotice = '已删除受管设备。历史流量仍可查询。';
    delete testResults.value[deviceId];
  } catch (error: unknown) {
    if (!mounted) return;
    if (error instanceof ApiError && error.status === 503) {
      actionErrors.value[deviceId] = error.detail.message
        || '设备运行时尚未停止，请稍后重试删除。';
      await refresh();
    } else {
      actionErrors.value[deviceId] = error instanceof Error ? error.message : '删除失败';
    }
  } finally {
    if (mounted) {
      const next = { ...actionState.value };
      delete next[deviceId];
      actionState.value = next;
    }
  }
}

onMounted(() => {
  mounted = true;
  void refresh();
});

onUnmounted(() => {
  mounted = false;
  for (const controller of testControllers.values()) controller.abort();
  testControllers.clear();
});
</script>

<template>
  <div class="managed-devices-view">
    <div class="directory">
      <header class="directory-header">
        <div class="directory-actions">
          <button
            type="button"
            class="btn-secondary"
            :disabled="loading"
            @click="refresh"
          >
            <FeatherIcon name="refresh-cw" :size="14" />
            <span>刷新</span>
          </button>
          <RouterLink
            v-if="auth.can('manage_devices')"
            class="btn-primary"
            :to="{ name: 'managed-device-add' }"
          >
            <FeatherIcon name="plus" :size="14" />
            <span>添加设备</span>
          </RouterLink>
        </div>
      </header>

      <p v-if="registry.removalNotice" class="directory-notice" role="status">
        <FeatherIcon name="info" :size="14" />
        <span>{{ registry.removalNotice }}</span>
      </p>

      <div v-if="loading" class="directory-panel" role="status">
        <span class="directory-spinner" aria-hidden="true" />
        <p>正在加载受管设备…</p>
      </div>

      <div v-else-if="failed" class="directory-panel directory-error" role="alert">
        <FeatherIcon name="alert-triangle" :size="16" />
        <p>{{ registry.error ?? '设备列表加载失败' }}</p>
        <button type="button" class="btn-secondary" @click="refresh">重试</button>
      </div>

      <div v-else-if="empty" class="directory-panel">
        <FeatherIcon name="server" :size="18" />
        <p class="panel-title">尚未添加受管设备</p>
        <p class="panel-copy">添加 RouterOS 设备后即可查看实时数据与流量。</p>
        <RouterLink
          v-if="auth.can('manage_devices')"
          class="btn-primary"
          :to="{ name: 'managed-device-add' }"
        >添加设备</RouterLink>
        <p v-else class="panel-copy">请联系管理员添加受管设备。</p>
      </div>

      <template v-else>
        <p v-if="selectionRequired" class="directory-hint" role="status">
          请选择一台受管设备以查看实时数据。
        </p>
        <p v-else-if="suppressedNotice" class="directory-hint" role="status">
          已删除一台设备；剩余设备不会自动选中，请手动选择。
        </p>

        <ul class="device-list">
          <li
            v-for="device in devices"
            :key="device.device_id"
            class="device-row"
            :aria-current="registry.selectedDeviceId === device.device_id ? 'true' : undefined"
          >
            <div class="device-main">
              <span class="device-name" :title="device.display_name?.trim() || device.device_id">{{ rowName(device.display_name) }}</span>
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
                v-if="auth.can('configure')"
                class="btn-secondary"
                :to="{ name: 'device-settings', params: { deviceId: device.device_id } }"
              >配置</RouterLink>
              <button
                v-if="auth.can('manage_devices')"
                type="button"
                class="btn-secondary"
                :disabled="isBusy(device.device_id)"
                @click="testConnection(device.device_id)"
              >
                {{ actionState[device.device_id] === 'testing' ? '测试中…' : '测试连接' }}
              </button>
              <button
                v-if="auth.can('manage_devices')"
                type="button"
                class="btn-danger"
                :disabled="isBusy(device.device_id)"
                :data-delete-device="device.device_id"
                @click="requestDelete(device.device_id, $event)"
              >删除</button>
            </div>

            <p
              v-if="rowMessage(device.device_id)"
              class="row-result"
              :class="rowMessage(device.device_id)!.tone"
              :role="rowMessage(device.device_id)!.tone === 'fail' ? 'alert' : 'status'"
            >{{ rowMessage(device.device_id)!.text }}</p>

            <div
              v-if="pendingDeleteId === device.device_id"
              class="delete-dialog"
              role="alertdialog"
              aria-modal="true"
              :aria-label="`删除受管设备 ${rowName(device.display_name)}`"
              @keydown.esc.prevent="cancelDelete"
            >
              <p class="delete-copy">
                删除受管设备？历史流量会保留；连接凭据、终端覆盖与实时订阅将被移除。该操作无法撤销。
              </p>
              <div class="delete-actions">
                <button type="button" class="btn-secondary" @click="cancelDelete">取消</button>
                <button
                  type="button"
                  class="btn-danger"
                  :ref="setConfirmButton"
                  data-confirm-delete
                  @click="confirmDelete"
                >确认删除</button>
              </div>
            </div>
          </li>
        </ul>
      </template>
    </div>
  </div>
</template>

<style scoped>
.managed-devices-view {
  height: 100%;
  min-height: 0;
  overflow-y: auto;
  padding: var(--content-gap);
  padding-bottom: calc(var(--content-gap) + var(--bottom-bar-height, 0px));
}

.directory {
  display: flex;
  flex-direction: column;
  gap: 10px;
  max-width: 960px;
}

.directory-header {
  display: flex;
  align-items: center;
  gap: 12px;
  flex-wrap: wrap;
}

.directory-actions {
  display: flex;
  align-items: center;
  gap: 8px;
  margin-left: auto;
  flex-wrap: wrap;
}

.directory-notice,
.directory-hint {
  display: flex;
  align-items: center;
  gap: 8px;
  margin: 0;
  padding: 9px 12px;
  border-radius: var(--border-radius-sm);
  background: var(--color-accent-subtle);
  color: var(--color-text-secondary);
  font-size: 0.76rem;
}

.directory-panel {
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

.directory-panel p {
  margin: 0;
}

.directory-error {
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

.directory-spinner {
  width: 16px;
  height: 16px;
  border: 2px solid var(--color-border-light);
  border-top-color: var(--color-accent);
  border-radius: 50%;
  animation: directory-spin 0.7s linear infinite;
}

@keyframes directory-spin {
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

.device-row[aria-current] {
  border-color: var(--color-accent-border);
}

.device-actions {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}

.btn-secondary,
.btn-primary,
.btn-danger {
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

.btn-danger {
  border: 1px solid var(--color-danger);
  background: transparent;
  color: var(--color-danger);
}

.btn-danger:hover:not(:disabled) {
  background: var(--color-danger-subtle);
}

.btn-secondary:disabled,
.btn-danger:disabled {
  opacity: 0.55;
  cursor: not-allowed;
}

.row-result {
  flex-basis: 100%;
  margin: 0;
  font-size: 0.74rem;
  overflow-wrap: anywhere;
}

.row-result.success { color: var(--color-success); }
.row-result.fail { color: var(--color-danger); }

.delete-dialog {
  flex-basis: 100%;
  display: flex;
  flex-direction: column;
  gap: 8px;
  padding: 10px 12px;
  border: 1px solid var(--color-danger);
  border-radius: var(--border-radius-sm);
  background: var(--color-danger-subtle);
}

.delete-copy {
  margin: 0;
  font-size: 0.76rem;
  line-height: 1.5;
  color: var(--color-text-primary);
}

.delete-actions {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}

@media (max-width: 640px) {
  .device-main,
  .device-actions {
    flex: 1 1 100%;
  }

  .device-actions {
    justify-content: flex-start;
  }

  .device-name {
    max-width: 100%;
  }
}
</style>
