<script setup lang="ts">
import { computed, onMounted, ref } from 'vue';
import { RouterLink, useRoute } from 'vue-router';
import { useDeviceRegistryStore, type DeviceResolutionState } from '@/stores/deviceRegistry';
import FeatherIcon from '@/components/shared/FeatherIcon.vue';

const route = useRoute();
const registry = useDeviceRegistryStore();

const deviceId = computed(() => (
  typeof route.params.deviceId === 'string' ? route.params.deviceId : ''
));

// The guard resolves before this shell renders. A direct mount or a defensive
// remount still resolves the id it was handed.
const resolution = computed<DeviceResolutionState>(() => (
  deviceId.value !== '' && registry.routeDeviceId === deviceId.value
    ? registry.routeDeviceState
    : 'idle'
));

interface StatusView {
  icon: string;
  title: string;
  copy: string;
  error?: boolean;
}

const RESOLVING: StatusView = {
  icon: '',
  title: '正在解析受管设备…',
  copy: '正在读取设备目录以确认该地址。',
};

const STATUS_VIEWS: Partial<Record<DeviceResolutionState, StatusView>> = {
  unknown: {
    icon: 'help-circle',
    title: '受管设备不存在',
    copy: '该地址不属于任何受管设备，请从受管设备列表重新选择。',
  },
  deleted: {
    icon: 'trash-2',
    title: '受管设备已删除',
    copy: '该设备已移除，历史流量仍会保留；实时数据与连接设置不再可用。',
  },
  history_only: {
    icon: 'archive',
    title: '该设备仅保留历史记录',
    copy: '该设备已不再受管，实时数据、终端列表与连接设置不可用。',
  },
};

const statusView = computed<StatusView>(() => {
  if (resolution.value === 'error') {
    return {
      icon: 'alert-triangle',
      title: '无法打开受管设备',
      copy: registry.routeError ?? '设备状态读取失败',
      error: true,
    };
  }
  return STATUS_VIEWS[resolution.value] ?? RESOLVING;
});

const retrying = ref(false);

async function retry(): Promise<void> {
  if (retrying.value || deviceId.value === '') return;
  retrying.value = true;
  try {
    await registry.resolveDeviceRoute(deviceId.value, { force: true });
  } finally {
    retrying.value = false;
  }
}

onMounted(() => {
  if (deviceId.value === '') return;
  if (registry.routeDeviceState === 'idle' || registry.routeDeviceId !== deviceId.value) {
    void registry.resolveDeviceRoute(deviceId.value);
  }
});
</script>

<template>
  <router-view v-if="resolution === 'selected'" />

  <div
    v-else
    class="device-route-status"
    :class="{ 'route-error': statusView.error }"
    :role="statusView.error ? 'alert' : 'status'"
  >
    <span v-if="statusView.icon === ''" class="route-spinner" aria-hidden="true" />
    <FeatherIcon v-else :name="statusView.icon" :size="20" />
    <p class="route-title">{{ statusView.title }}</p>
    <p class="route-copy">{{ statusView.copy }}</p>
    <div class="route-actions">
      <button
        v-if="statusView.error"
        type="button"
        class="route-button"
        :disabled="retrying"
        @click="retry"
      >{{ retrying ? '重试中…' : '重试' }}</button>
      <RouterLink class="route-link" :to="{ name: 'managed-devices' }">受管设备列表</RouterLink>
    </div>
  </div>
</template>

<style scoped>
.device-route-status {
  display: flex;
  flex-direction: column;
  align-items: flex-start;
  gap: 8px;
  max-width: 460px;
  margin: var(--content-gap);
  padding: var(--card-padding);
  background: var(--color-bg-card);
  border: 1px solid var(--color-border-light);
  border-radius: var(--card-radius);
  color: var(--color-text-secondary);
}

.device-route-status.route-error {
  border-color: var(--color-border);
  color: var(--color-text-primary);
}

.route-title {
  margin: 0;
  font-size: 0.92rem;
  font-weight: 600;
  color: var(--color-text-primary);
}

.route-copy {
  margin: 0;
  font-size: 0.76rem;
  line-height: 1.45;
  color: var(--color-text-muted);
  overflow-wrap: anywhere;
}

.route-actions {
  display: flex;
  align-items: center;
  gap: 10px;
  flex-wrap: wrap;
}

.route-button {
  min-height: 36px;
  padding: 0 14px;
  border: 1px solid var(--color-accent);
  border-radius: var(--border-radius-sm);
  background: var(--color-accent);
  color: var(--color-text-inverse);
  font: inherit;
  font-size: 0.8rem;
  font-weight: 600;
  cursor: pointer;
}

.route-button:disabled {
  opacity: 0.6;
  cursor: not-allowed;
}

.route-link {
  display: inline-flex;
  align-items: center;
  min-height: 36px;
  padding: 0 10px;
  border-radius: var(--border-radius-sm);
  color: var(--color-accent);
  font-size: 0.8rem;
  font-weight: 500;
  text-decoration: none;
}

.route-link:hover {
  background: var(--color-bg-hover);
}

.route-spinner {
  width: 16px;
  height: 16px;
  border: 2px solid var(--color-border-light);
  border-top-color: var(--color-accent);
  border-radius: 50%;
  animation: route-spin 0.7s linear infinite;
}

@keyframes route-spin {
  to { transform: rotate(360deg); }
}
</style>
