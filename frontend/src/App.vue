<script setup lang="ts">
import { computed, onMounted, onUnmounted, watch } from 'vue';
import { useRoute, useRouter } from 'vue-router';
import MainLayout from '@/components/layout/MainLayout.vue';
import { useWebSocketStore } from '@/stores/websocket';
import { useAuthStore } from '@/stores/auth';
import { useDashboardStore } from '@/stores/dashboard';
import { useDeviceRegistryStore } from '@/stores/deviceRegistry';
import { resetConfigState, retainManagedDeviceConfig } from '@/api';
import {
  cancelOverrideLoads,
  resetDeviceOverrides,
  retainDeviceOverrides,
  useDeviceOverrides,
} from '@/composables/useDeviceOverrides';

const route = useRoute();
const router = useRouter();
const auth = useAuthStore();
const wsStore = useWebSocketStore();
const dashboard = useDashboardStore();
const registry = useDeviceRegistryStore();
const overrides = useDeviceOverrides();

const isFullScreen = computed(() => !!route.meta.fullScreen);
let applicationStarted = false;
let applicationStarting = false;
let applicationGeneration = 0;
let applicationMounted = false;

async function startApplication(): Promise<void> {
  if (!applicationMounted || applicationStarted || applicationStarting || !auth.authenticated) {
    return;
  }
  const generation = applicationGeneration;
  applicationStarting = true;
  try {
    const protocol = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
    wsStore.connect(`${protocol}//${window.location.host}/ws/v2`);
    applicationStarted = true;
    await registry.load();
  } finally {
    applicationStarting = false;
    if (
      generation !== applicationGeneration
      && applicationMounted
      && auth.authenticated
      && !applicationStarted
    ) {
      void startApplication();
    }
  }
}

function stopApplication(): void {
  applicationGeneration++;
  // Configuration revisions belong to the ended session even when startup
  // never completed, so the reset precedes the started guard.
  resetConfigState();
  if (!applicationStarted) return;
  applicationStarted = false;
  wsStore.disconnect();
  dashboard.clearAll();
  resetDeviceOverrides();
  registry.clear();
}

watch(
  () => auth.authenticated,
  async (authenticated, wasAuthenticated) => {
    if (authenticated) {
      await startApplication();
      return;
    }
    stopApplication();
    if (wasAuthenticated && route.meta.requiresAuth) {
      await router.replace({ name: 'login', query: { redirect: route.fullPath } });
    }
  },
);

watch(
  () => wsStore.sessionExpired,
  (expired) => {
    if (expired) auth.expireFromWebSocket();
  },
);

watch(
  () => route.name,
  () => {
    if (!auth.authenticated) return;
    // A wizard run or an external change may have added or removed devices.
    if (applicationStarted) {
      void registry.load();
      return;
    }
    void startApplication();
  },
);

// Explicit selection drives the live subscription and the override list. The
// previous device keeps only its UI preferences, never live buffers.
watch(
  () => registry.selectedDeviceId,
  (deviceId, previousDeviceId) => {
    if (!applicationStarted) return;
    if (previousDeviceId && previousDeviceId !== deviceId) {
      dashboard.evictDeviceLive(previousDeviceId);
    }
    wsStore.setSelectedDevice(deviceId);
    if (deviceId) void overrides.loadOverrides(deviceId);
    else cancelOverrideLoads();
  },
);

// Bound device state by the managed registry, so a device removed by an
// external refresh cannot keep live buffers or pending overrides.
watch(
  () => registry.devices.map(device => device.device_id),
  (deviceIds) => {
    if (!applicationStarted) return;
    dashboard.retainDevices(deviceIds);
    retainDeviceOverrides(deviceIds);
    retainManagedDeviceConfig(deviceIds);
  },
);

onMounted(async () => {
  applicationMounted = true;
  auth.startUnauthorizedListener();
  if (route.name !== 'oidc-complete' || route.meta.oidcCompletion !== true) {
    await auth.initialize().catch(() => undefined);
  }
  await startApplication();
});

onUnmounted(() => {
  applicationMounted = false;
  stopApplication();
  auth.stopUnauthorizedListener();
});
</script>

<template>
  <MainLayout v-if="!isFullScreen">
    <router-view />
  </MainLayout>
  <router-view v-else />
</template>
