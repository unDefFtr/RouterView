<script setup lang="ts">
import { computed } from 'vue';
import { RouterLink, useRoute, useRouter } from 'vue-router';
import FeatherIcon from '@/components/shared/FeatherIcon.vue';
import { useDeviceRegistryStore } from '@/stores/deviceRegistry';
import { deviceDisplayName, deviceReadiness } from '@/utils/deviceLabels';

const route = useRoute();
const router = useRouter();
const registry = useDeviceRegistryStore();

type Section = 'dashboard' | 'traffic' | 'terminals' | 'settings';

const SECTION_BY_ROUTE_NAME: Record<string, Section> = {
  'device-dashboard': 'dashboard',
  'device-traffic': 'traffic',
  'device-terminals': 'terminals',
  'device-settings': 'settings',
};

const section = computed<Section>(() =>
  SECTION_BY_ROUTE_NAME[typeof route.name === 'string' ? route.name : ''] ?? 'dashboard',
);

const loading = computed(() => registry.state === 'loading' && registry.devices.length === 0);
const empty = computed(() => registry.state === 'ready' && registry.devices.length === 0);
const disabled = computed(() => loading.value || empty.value);
const selectedValue = computed(() => registry.selectedDeviceId ?? '');
const selectedDevice = computed(() => registry.selectedDevice);
const readiness = computed(() =>
  selectedDevice.value ? deviceReadiness(selectedDevice.value.readiness) : null,
);
const showNotice = computed(() =>
  registry.removalNotice !== null && registry.selectedDeviceId === null,
);

async function onChange(event: Event): Promise<void> {
  const deviceId = (event.target as HTMLSelectElement).value;
  if (!registry.managedIds.has(deviceId)) return;
  await router.push({ name: `device-${section.value}`, params: { deviceId } });
}

async function openDirectory(): Promise<void> {
  await router.push({ name: 'managed-devices' });
}
</script>

<template>
  <div class="device-selector">
    <label class="selector-field">
      <select
        class="selector-input"
        aria-label="选择受管设备"
        :value="selectedValue"
        :disabled="disabled"
        @change="onChange"
      >
        <option v-if="loading" value="">加载设备…</option>
        <option v-else-if="empty" value="">暂无受管设备</option>
        <option v-else-if="registry.selectedDeviceId === null" value="" disabled>选择受管设备</option>
        <option
          v-for="device in registry.devices"
          :key="device.device_id"
          :value="device.device_id"
          :title="device.device_id"
        >{{ deviceDisplayName(device) }}</option>
      </select>
      <span
        v-if="readiness"
        class="selector-readiness"
        :class="readiness.tone"
      >{{ readiness.label }}</span>
    </label>

    <button
      v-if="showNotice"
      type="button"
      class="notice-button"
      :aria-label="`${registry.removalNotice} 打开受管设备列表`"
      :title="registry.removalNotice ?? undefined"
      @click="openDirectory"
    >
      <FeatherIcon name="alert-triangle" :size="14" />
    </button>

    <RouterLink
      class="manage-link"
      :to="{ name: 'managed-devices' }"
      aria-label="管理受管设备"
      title="管理受管设备"
    >
      <FeatherIcon name="list" :size="16" />
    </RouterLink>
  </div>
</template>

<style scoped>
.device-selector {
  display: flex;
  align-items: center;
  gap: 6px;
  min-width: 0;
}

.selector-field {
  display: flex;
  align-items: center;
  gap: 6px;
  min-width: 0;
}

.selector-input {
  height: 32px;
  max-width: 180px;
  min-width: 0;
  padding: 0 8px;
  border: 1px solid var(--color-border-light);
  border-radius: var(--border-radius-sm);
  background: var(--color-bg-input);
  color: var(--color-text-primary);
  font: inherit;
  font-size: 0.78rem;
  cursor: pointer;
}

.selector-input:disabled {
  opacity: 0.65;
  cursor: not-allowed;
}

.selector-readiness {
  display: inline-flex;
  align-items: center;
  padding: 2px 7px;
  border-radius: 100px;
  font-size: 0.66rem;
  white-space: nowrap;
  background: var(--color-bg-hover);
  color: var(--color-text-muted);
}

.selector-readiness.online {
  background: var(--color-success-subtle);
  color: var(--color-success);
}

.selector-readiness.stale {
  background: var(--color-warning-subtle, var(--color-bg-hover));
  color: var(--color-warning, #f59e0b);
}

.selector-readiness.offline {
  background: var(--color-danger-subtle);
  color: var(--color-danger);
}

.notice-button,
.manage-link {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 32px;
  height: 32px;
  flex-shrink: 0;
  border: 1px solid transparent;
  border-radius: var(--border-radius-sm);
  background: transparent;
  color: var(--color-text-secondary);
  cursor: pointer;
}

.notice-button {
  color: var(--color-warning, #f59e0b);
}

.notice-button:hover,
.manage-link:hover {
  background: var(--color-bg-hover);
  color: var(--color-text-primary);
}

@media (max-width: 640px) {
  .selector-input {
    max-width: 120px;
  }

  .selector-readiness {
    display: none;
  }
}
</style>
