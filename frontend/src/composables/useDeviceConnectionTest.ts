import { computed, onUnmounted, ref, watch } from 'vue';
import { testManagedDeviceDraft, type ConnectionTestResult, type DeviceConnectionDraft } from '@/api';

const encoder = new TextEncoder();

/** Test the exact connection that the wizard or registration form will submit. */
export function useDeviceConnectionTest(form: DeviceConnectionDraft) {
  const host = computed(() => form.router_host.trim());
  const username = computed(() => form.router_username.trim());
  const routerHostBytes = computed(() => encoder.encode(host.value).byteLength);
  const routerUsernameBytes = computed(() => encoder.encode(username.value).byteLength);
  const routerPasswordBytes = computed(() => encoder.encode(form.router_password).byteLength);
  const connectionValid = computed(() =>
    host.value.length > 0 && routerHostBytes.value <= 253
    && username.value.length > 0 && routerUsernameBytes.value <= 128
    && form.router_password.length > 0 && routerPasswordBytes.value <= 1024
    && Number.isInteger(form.router_port) && form.router_port >= 1 && form.router_port <= 65_535,
  );
  const draft = computed<DeviceConnectionDraft>(() => ({
    router_type: 'routeros',
    router_host: host.value,
    router_port: form.router_port,
    router_scheme: form.router_scheme,
    router_username: username.value,
    router_password: form.router_password,
    accept_invalid_certs: form.accept_invalid_certs,
  }));

  const testing = ref(false);
  const testResult = ref<ConnectionTestResult | null>(null);
  const connectionVerified = computed(() => testResult.value?.success === true);
  let controller: AbortController | null = null;

  function resetTest() {
    controller?.abort();
    controller = null;
    testing.value = false;
    testResult.value = null;
  }

  // Clear success synchronously, even when a user edits a field and reverts it.
  watch(draft, resetTest, { flush: 'sync' });
  onUnmounted(resetTest);

  async function testConnection() {
    if (testing.value || !connectionValid.value) return;
    controller = new AbortController();
    const { signal } = controller;
    testing.value = true;
    testResult.value = null;
    try {
      const result = await testManagedDeviceDraft(draft.value, signal);
      if (!signal.aborted) testResult.value = result;
    } catch (error) {
      if (signal.aborted) return;
      testResult.value = {
        success: false,
        error: error instanceof Error ? error.message : '连接测试失败',
      };
    } finally {
      if (!signal.aborted) {
        testing.value = false;
        controller = null;
      }
    }
  }

  return {
    draft, routerHostBytes, routerUsernameBytes, routerPasswordBytes, connectionValid,
    testing, testResult, connectionVerified, testConnection, resetTest,
  };
}
