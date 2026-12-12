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

// The router initializes authentication and resolves device URLs. The session
// owns the service socket, and only a resolved device starts a live stream.
watch(
  () => auth.authenticated,
  (authenticated, wasAuthenticated, onCleanup) => {
    if (!authenticated) {
      if (wasAuthenticated && route.meta.requiresAuth) {
        void router.replace({ name: 'login', query: { redirect: route.fullPath } });
      }
      return;
    }
    const protocol = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
    wsStore.connect(`${protocol}//${window.location.host}/ws/v2`);
    const stopSelection = watch(
      () => registry.selectedDeviceId,
      (deviceId, previous) => {
        if (previous) dashboard.evictDeviceLive(previous);
        wsStore.setSelectedDevice(deviceId);
        if (deviceId) void overrides.loadOverrides(deviceId);
        else if (previous) cancelOverrideLoads();
      },
      { immediate: true },
    );
    onCleanup(() => {
      stopSelection();
      wsStore.disconnect();
      resetConfigState();
      resetDeviceOverrides();
      dashboard.clearAll();
      workspaceRegistry.clear();
      registry.clear();
    });
  },
  { immediate: true },
);

watch(
  () => wsStore.sessionExpired,
  (expired) => {
    if (expired) auth.expireFromWebSocket();
  },
);

watch(
  () => registry.devices,
  (devices) => {
    if (!auth.authenticated) return;
    const ids = devices.map(device => device.device_id);
    dashboard.retainDevices(ids);
    retainDeviceOverrides(ids);
    retainManagedDeviceConfig(ids);
  },
);

onMounted(auth.startUnauthorizedListener);
onUnmounted(auth.stopUnauthorizedListener);
</script>

<template>
  <MainLayout v-if="!isFullScreen">
    <router-view />
  </MainLayout>
  <router-view v-else />
</template>
