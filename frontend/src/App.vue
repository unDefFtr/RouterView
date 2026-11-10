<script setup lang="ts">
import { computed, onMounted, onUnmounted, watch } from 'vue';
import { useRoute, useRouter } from 'vue-router';
import MainLayout from '@/components/layout/MainLayout.vue';
import { useWebSocketStore } from '@/stores/websocket';
import { useAuthStore } from '@/stores/auth';
import { useDashboardStore } from '@/stores/dashboard';
import { useDeviceRegistryStore } from '@/stores/deviceRegistry';
import { useWorkspaceRegistryStore } from '@/stores/workspaceRegistry';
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
const workspaceRegistry = useWorkspaceRegistryStore();
const overrides = useDeviceOverrides();

const isFullScreen = computed(() => !!route.meta.fullScreen);
let applicationStarted = false;
let applicationStarting = false;
let applicationGeneration = 0;
let applicationMounted = false;
// The selection whose subscription and overrides are already applied. A
// deep-link selection made before mount must still be applied once.
let appliedSelection: string | null | undefined;

/**
 * Moves the live subscription and override list to one explicit selection.
 * Idempotent, so a watcher and the startup path can both call it. The previous
 * device keeps only its UI preferences, never live buffers.
 */
function applySelection(deviceId: string | null): void {
  if (appliedSelection === deviceId) return;
  const previous = appliedSelection;
  appliedSelection = deviceId;
  if (previous && previous !== deviceId) dashboard.evictDeviceLive(previous);
  wsStore.setSelectedDevice(deviceId);
  if (deviceId) void overrides.loadOverrides(deviceId);
  else cancelOverrideLoads();
}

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
    // Join a startup or route-guard load instead of aborting it, so a deep link
    // resolved before mount keeps its selection.
    await registry.ensureLoaded();
    if (applicationStarted) applySelection(registry.selectedDeviceId);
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
  appliedSelection = undefined;
  // Configuration revisions and workspace context belong to the ended session
  // even when startup never completed, so both resets precede the guard.
  resetConfigState();
  workspaceRegistry.clear();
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

// Explicit selection drives the live subscription and the override list. The
// route guard and the directory own registry refreshes; a route change alone
// never reloads the registry, which could abort an in-flight resolution.
watch(
  () => registry.selectedDeviceId,
  (deviceId) => {
    if (!applicationStarted) return;
    applySelection(deviceId);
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
