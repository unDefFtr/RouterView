<script setup lang="ts">
import { computed } from 'vue';
import { RouterLink, useRoute, useRouter } from 'vue-router';
import FeatherIcon from '@/components/shared/FeatherIcon.vue';
import { useDeviceRegistryStore } from '@/stores/deviceRegistry';
import { deviceDisplayName, deviceReadiness } from '@/utils/deviceLabels';

const route = useRoute();
const router = useRouter();
const registry = useDeviceRegistryStore();

const readiness = computed(() =>
  registry.selectedDevice ? deviceReadiness(registry.selectedDevice.readiness) : null,
);

async function onChange(event: Event): Promise<void> {
  const deviceId = (event.target as HTMLSelectElement).value;
  await router.push({ name: route.name, params: { deviceId } });
}
</script>

<template>
  <div class="device-selector">
    <label class="selector-field">
      <select
        class="selector-input"
        aria-label="选择受管设备"
        :value="registry.selectedDeviceId"
        @change="onChange"
      >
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
