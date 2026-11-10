<script setup lang="ts">
import { computed, onMounted, onUnmounted, reactive, ref, watch } from 'vue';
import { RouterLink, useRoute, useRouter } from 'vue-router';
import FeatherIcon from '@/components/shared/FeatherIcon.vue';
import { useDeviceRegistryStore } from '@/stores/deviceRegistry';
import { useWorkspaceRegistryStore } from '@/stores/workspaceRegistry';
import {
  ApiError,
  fetchServiceConfig,
  registerManagedDevice,
  testManagedDeviceDraft,
  type ConnectionTestResult,
} from '@/api';
import { isAbortError } from '@/utils/trafficHistory';

const router = useRouter();
const route = useRoute();
const registry = useDeviceRegistryStore();
const workspaceRegistry = useWorkspaceRegistryStore();

const form = reactive({
  display_name: '',
  router_host: '',
  router_port: 443,
  router_scheme: 'https' as 'http' | 'https',
  router_username: 'admin',
  router_password: '',
  accept_invalid_certs: false,
  poll_interval_secs: 3,
});

const allowInsecureRouterHttp = ref(false);
const loadingPolicy = ref(true);
const policyNotice = ref<string | null>(null);
// Only an absent query or a deliberate automatic selection enables implicit
// resolution. Null/repeated query values are invalid explicit destinations.
function workspaceDestination(value: unknown): string | null {
  if (value === undefined) return null;
  return typeof value === 'string' ? value : '';
}

const workspaceId = ref<string | null>(workspaceDestination(route.query.workspace));
const workspaceNotice = ref<string | null>(null);
const workspaceListLoading = ref(false);
const testing = ref(false);
const submitting = ref(false);
const testResult = ref<ConnectionTestResult | null>(null);
const verifiedFingerprint = ref<string | null>(null);
const formError = ref<string | null>(null);

type TextKey = 'display_name' | 'router_host' | 'router_username';
type NumberKey = 'router_port' | 'poll_interval_secs';

const TEXT_FIELDS: {
  id: string;
  label: string;
  key: TextKey;
  placeholder: string;
  mono?: boolean;
  maxlength?: number;
}[] = [
  { id: 'add-device-name', label: '设备名称', key: 'display_name', placeholder: '可选，用于区分设备', maxlength: 80 },
  { id: 'add-device-host', label: '主机地址', key: 'router_host', placeholder: '192.168.88.1', mono: true },
  { id: 'add-device-username', label: '用户名', key: 'router_username', placeholder: 'admin' },
];

const NUMBER_FIELDS: {
  id: string;
  label: string;
  key: NumberKey;
  min: number;
  max: number;
  hint?: string;
}[] = [
  { id: 'add-device-port', label: '端口', key: 'router_port', min: 1, max: 65535 },
  {
    id: 'add-device-poll',
    label: '轮询间隔 (秒)',
    key: 'poll_interval_secs',
    min: 1,
    max: 30,
    hint: '数据采集频率，1–30 秒。',
  },
];

let testGeneration = 0;
let testController: AbortController | null = null;
let policyGeneration = 0;
let submitGeneration = 0;
let workspaceGeneration = 0;

function connectionDraft() {
  return {
    router_type: 'routeros' as const,
    router_host: form.router_host.trim(),
    router_port: form.router_port,
    router_scheme: form.router_scheme,
    router_username: form.router_username.trim(),
    router_password: form.router_password,
    accept_invalid_certs: form.accept_invalid_certs,
  };
}

const byteLength = (value: string): number => new TextEncoder().encode(value).byteLength;
const connectionFingerprint = computed(() => JSON.stringify(connectionDraft()));
const hostBytes = computed(() => byteLength(form.router_host.trim()));
const usernameBytes = computed(() => byteLength(form.router_username.trim()));
const passwordBytes = computed(() => byteLength(form.router_password));

const connectionValid = computed(() => {
  const draft = connectionDraft();
  return draft.router_host.length > 0
    && hostBytes.value <= 253
    && draft.router_username.length > 0
    && usernameBytes.value <= 128
    && draft.router_password.length > 0
    && passwordBytes.value <= 1024
    && Number.isInteger(draft.router_port)
    && draft.router_port >= 1
    && draft.router_port <= 65_535;
});
const pollIntervalValid = computed(() =>
  Number.isInteger(form.poll_interval_secs)
  && form.poll_interval_secs >= 1
  && form.poll_interval_secs <= 30,
);
const connectionVerified = computed(() =>
  verifiedFingerprint.value !== null
  && verifiedFingerprint.value === connectionFingerprint.value,
);
const canSubmit = computed(() =>
  connectionValid.value
  && pollIntervalValid.value
  && connectionVerified.value
  && !workspaceListLoading.value
  && (workspaceId.value === null || workspaceRegistry.knownIds.has(workspaceId.value))
  && !submitting.value,
);

// The route query is authoritative for an explicit destination. A reused
// component must follow browser back/forward even when no mount occurs. The
// watcher does not fire for a manual <select> change because the query is
// unchanged. No directory callback writes workspaceId, so a late read cannot
// restore a superseded destination.
watch(() => route.query.workspace, (value) => {
  const next = workspaceDestination(value);
  workspaceId.value = next;
  workspaceNotice.value = null;
  workspaceGeneration++;
  workspaceListLoading.value = false;
  if (next !== null) void loadWorkspaces();
}, { flush: 'sync' });

// Any change to the draft invalidates the tested connection.
watch(connectionFingerprint, () => {
  testGeneration++;
  testController?.abort();
  testController = null;
  testing.value = false;
  testResult.value = null;
  verifiedFingerprint.value = null;
  formError.value = null;
}, { flush: 'sync' });

async function loadPolicy(): Promise<void> {
  const generation = ++policyGeneration;
  loadingPolicy.value = true;
  policyNotice.value = null;
  try {
    const service = await fetchServiceConfig();
    if (generation !== policyGeneration) return;
    allowInsecureRouterHttp.value = service.allow_insecure_router_http;
    if (!service.allow_insecure_router_http) form.router_scheme = 'https';
  } catch {
    if (generation !== policyGeneration) return;
    allowInsecureRouterHttp.value = false;
    form.router_scheme = 'https';
    policyNotice.value = '无法读取部署策略，仅允许 HTTPS';
  } finally {
    if (generation === policyGeneration) loadingPolicy.value = false;
  }
}

const workspaceOptions = computed(() => workspaceRegistry.workspaces);

async function loadWorkspaces(): Promise<void> {
  const generation = ++workspaceGeneration;
  workspaceListLoading.value = true;
  workspaceNotice.value = null;
  try {
    const loaded = await workspaceRegistry.load();
    if (generation !== workspaceGeneration) return;
    if (!loaded) {
      workspaceNotice.value = '无法读取工作区目录。显式目标不会回退，请重试或手动选择自动解析。';
      return;
    }
    if (workspaceId.value !== null && !workspaceRegistry.knownIds.has(workspaceId.value)) {
      workspaceNotice.value = '指定的工作区不存在。请选择其他工作区，或手动选择自动解析。';
    }
  } finally {
    if (generation === workspaceGeneration) workspaceListLoading.value = false;
  }
}

async function runConnectionTest(): Promise<void> {
  if (testing.value || submitting.value) return;
  if (!connectionValid.value) {
    testResult.value = { success: false, error: '请填写有效的主机、端口、用户名和密码' };
    return;
  }
  testController?.abort();
  const controller = new AbortController();
  testController = controller;
  const generation = ++testGeneration;
  const draft = connectionDraft();
  const fingerprint = JSON.stringify(draft);
  testing.value = true;
  testResult.value = null;
  verifiedFingerprint.value = null;
  try {
    const result = await testManagedDeviceDraft(draft, controller.signal);
    if (generation !== testGeneration) return;
    testResult.value = result;
    verifiedFingerprint.value = result.success ? fingerprint : null;
  } catch (error: unknown) {
    if (generation !== testGeneration || isAbortError(error)) return;
    testResult.value = {
      success: false,
      error: error instanceof Error ? error.message : '连接测试失败',
    };
  } finally {
    if (generation === testGeneration) {
      testing.value = false;
      if (testController === controller) testController = null;
    }
  }
}

async function submit(): Promise<void> {
  if (submitting.value || !canSubmit.value) return;
  const generation = ++submitGeneration;
  // Route changes and manual selection are both possible while this request is
  // pending; the submitted destination belongs to the click that started it.
  const selectedWorkspaceId = workspaceId.value;
  submitting.value = true;
  formError.value = null;
  const draft = connectionDraft();
  const displayName = form.display_name.trim();
  try {
    const created = await registerManagedDevice({
      ...draft,
      poll_interval_secs: form.poll_interval_secs,
      display_name: displayName.length > 0 ? displayName : null,
      // Omitted, not null, keeps the backend's implicit resolution. The
      // selected id is sent unchanged.
      ...(selectedWorkspaceId === null ? {} : { workspace_id: selectedWorkspaceId }),
    });
    if (generation !== submitGeneration) return;
    form.router_password = '';
    if (selectedWorkspaceId !== null) void workspaceRegistry.load();
    // A refresh failure still navigates: the route guard retries and
    // classifies the device from the backend.
    await registry.load();
    if (generation !== submitGeneration) return;
    registry.selectDevice(created.device_id);
    await router.replace({
      name: 'device-dashboard',
      params: { deviceId: created.device_id },
    });
  } catch (error: unknown) {
    if (generation !== submitGeneration || isAbortError(error)) return;
    const message = error instanceof ApiError
      ? error.detail.message || '添加设备失败'
      : error instanceof Error ? error.message : '添加设备失败';
    // Clearing the password changes the draft, whose watcher clears the error
    // slot; the failure message is assigned afterwards so it stays visible.
    form.router_password = '';
    verifiedFingerprint.value = null;
    testResult.value = null;
    formError.value = message;
  } finally {
    if (generation === submitGeneration) submitting.value = false;
  }
}

onMounted(() => {
  void loadPolicy();
  void loadWorkspaces();
});

onUnmounted(() => {
  policyGeneration++;
  testGeneration++;
  submitGeneration++;
  workspaceGeneration++;
  testController?.abort();
  testController = null;
  form.router_password = '';
});
</script>

<template>
  <div class="managed-device-add">
    <form class="add-card" novalidate @submit.prevent="submit">
      <header class="add-header">
        <p class="add-copy">
          连接参数使用主密钥加密保存，添加后可在设备设置中编辑。
        </p>
      </header>

      <p v-if="policyNotice" class="add-notice" role="status">
        <FeatherIcon name="alert-triangle" :size="14" />
        <span>{{ policyNotice }}</span>
      </p>

      <p v-if="formError" class="add-error" role="alert">{{ formError }}</p>

      <div class="field-group">
        <div v-for="field in TEXT_FIELDS" :key="field.id" class="field">
          <label class="field-label" :for="field.id">{{ field.label }}</label>
          <input
            :id="field.id"
            v-model="form[field.key]"
            class="field-input"
            :class="{ mono: field.mono }"
            type="text"
            autocomplete="off"
            :maxlength="field.maxlength"
            :placeholder="field.placeholder"
            :disabled="submitting"
          />
        </div>

        <div class="field">
          <label class="field-label" for="add-device-workspace">所属工作区</label>
          <select
            id="add-device-workspace"
            v-model="workspaceId"
            class="field-input"
            :disabled="submitting || workspaceListLoading"
          >
            <option :value="null">自动解析（后端按默认或唯一工作区）</option>
            <option
              v-if="workspaceId !== null && !workspaceRegistry.knownIds.has(workspaceId)"
              :value="workspaceId"
              disabled
            >指定的工作区不可用</option>
            <option
              v-for="workspace in workspaceOptions"
              :key="workspace.workspace_id"
              :value="workspace.workspace_id"
            >{{ workspace.name }}</option>
          </select>
          <span class="field-hint">
            只有在此显式选择时才会发送工作区 ID；自动解析失败时后端会拒绝注册。
          </span>
          <span v-if="workspaceNotice" class="field-error" role="status">
            {{ workspaceNotice }}
          </span>
          <button
            v-if="workspaceNotice"
            type="button"
            class="btn-secondary"
            :disabled="workspaceListLoading || submitting"
            @click="loadWorkspaces"
          >重新加载工作区</button>
        </div>

        <div class="field-row">
          <div v-for="field in NUMBER_FIELDS.slice(0, 1)" :key="field.id" class="field">
            <label class="field-label" :for="field.id">{{ field.label }}</label>
            <input
              :id="field.id"
              v-model.number="form[field.key]"
              class="field-input mono short"
              type="number"
              :min="field.min"
              :max="field.max"
              :disabled="submitting"
            />
          </div>
          <div class="field">
            <label class="field-label" for="add-device-scheme">连接方式</label>
            <select
              id="add-device-scheme"
              v-model="form.router_scheme"
              class="field-input"
              :disabled="submitting || loadingPolicy"
            >
              <option value="https">HTTPS (推荐)</option>
              <option value="http" :disabled="!allowInsecureRouterHttp">HTTP</option>
            </select>
          </div>
        </div>
        <span v-if="!allowInsecureRouterHttp" class="field-hint">
          部署策略已禁用明文 RouterOS HTTP。
        </span>

        <div class="field">
          <label class="field-label" for="add-device-password">密码</label>
          <input
            id="add-device-password"
            v-model="form.router_password"
            class="field-input mono"
            type="password"
            autocomplete="new-password"
            placeholder="输入密码以测试连接"
            :disabled="submitting"
          />
        </div>

        <div class="field checkbox-field">
          <label class="field-label" for="add-device-accept-invalid">允许自签证书</label>
          <label class="toggle">
            <input
              id="add-device-accept-invalid"
              v-model="form.accept_invalid_certs"
              type="checkbox"
              :disabled="submitting"
            />
            <span class="toggle-slider" />
          </label>
        </div>

        <div v-for="field in NUMBER_FIELDS.slice(1)" :key="field.id" class="field">
          <label class="field-label" :for="field.id">{{ field.label }}</label>
          <input
            :id="field.id"
            v-model.number="form[field.key]"
            class="field-input mono short"
            type="number"
            :min="field.min"
            :max="field.max"
            :disabled="submitting"
          />
          <span class="field-hint">{{ field.hint }}</span>
        </div>
      </div>

      <div class="add-actions">
        <button
          type="button"
          class="btn-secondary"
          :disabled="testing || submitting || !connectionValid"
          @click="runConnectionTest"
        >
          <span v-if="testing" class="spinner-sm" />
          <span>{{ testing ? '测试中…' : '测试连接' }}</span>
        </button>
        <button type="submit" class="btn-primary" :disabled="!canSubmit">
          {{ submitting ? '添加中…' : '添加设备' }}
        </button>
        <RouterLink class="cancel-link" :to="{ name: 'managed-devices' }">取消</RouterLink>
      </div>

      <p v-if="connectionValid && !connectionVerified" class="field-hint">
        请先使用当前参数测试连接，成功后才能添加。
      </p>

      <div
        v-if="testResult"
        class="test-result"
        :class="{ success: testResult.success, fail: !testResult.success }"
        role="status"
      >
        <template v-if="testResult.success">
          <FeatherIcon name="check-circle" :size="14" />
          <span>连接成功 — {{ testResult.model || 'RouterOS' }} {{ testResult.version || '' }}</span>
        </template>
        <template v-else>
          <FeatherIcon name="x-circle" :size="14" />
          <span>{{ testResult.error || '连接失败' }}</span>
        </template>
      </div>
    </form>
  </div>
</template>

<style scoped>
.managed-device-add {
  height: 100%;
  min-height: 0;
  overflow-y: auto;
  padding: var(--content-gap);
  padding-bottom: calc(var(--content-gap) + var(--bottom-bar-height, 0px));
}

.add-card {
  display: flex;
  flex-direction: column;
  gap: 12px;
  max-width: 560px;
  padding: var(--card-padding);
  background: var(--color-bg-card);
  border: 1px solid var(--color-border-light);
  border-radius: var(--card-radius);
}

.add-copy {
  margin: 0;
  font-size: 0.76rem;
  line-height: 1.45;
  color: var(--color-text-muted);
}

.add-notice {
  display: flex;
  align-items: center;
  gap: 8px;
  margin: 0;
  padding: 8px 10px;
  border-radius: var(--border-radius-sm);
  background: var(--color-accent-subtle);
  color: var(--color-text-secondary);
  font-size: 0.74rem;
}

.add-error {
  margin: 0;
  padding: 8px 10px;
  border-radius: var(--border-radius-sm);
  background: var(--color-danger-subtle);
  color: var(--color-danger);
  font-size: 0.76rem;
}

.field-error {
  color: var(--color-danger);
  font-size: 0.72rem;
  line-height: 1.4;
  overflow-wrap: anywhere;
}

.field-group {
  display: flex;
  flex-direction: column;
  gap: 12px;
}

.field {
  display: flex;
  flex-direction: column;
  gap: 5px;
  min-width: 0;
}

.field-row {
  display: grid;
  grid-template-columns: minmax(0, 120px) minmax(0, 1fr);
  gap: 10px;
}

.field-label {
  font-size: 0.75rem;
  font-weight: 600;
  color: var(--color-text-secondary);
}

.field-input {
  width: 100%;
  padding: 7px 12px;
  font-size: 0.85rem;
  font-family: var(--font-sans);
  border: 1px solid var(--color-border-light);
  border-radius: var(--border-radius-sm);
  background: var(--color-bg-input);
  color: var(--color-text-primary);
  outline: none;
}

.field-input:focus {
  border-color: var(--color-accent);
}

.field-input.short {
  max-width: 120px;
}

.field-hint {
  font-size: 0.68rem;
  color: var(--color-text-muted);
}

.toggle {
  position: relative;
  display: inline-block;
  width: 40px;
  height: 22px;
  cursor: pointer;
}

.toggle input {
  position: absolute;
  inset: 0;
  z-index: 1;
  width: 100%;
  height: 100%;
  opacity: 0;
  cursor: pointer;
}

.toggle-slider {
  position: absolute;
  inset: 0;
  background: var(--color-bg-hover);
  border-radius: 11px;
}

.toggle-slider::after {
  content: '';
  position: absolute;
  top: 3px;
  left: 3px;
  width: 16px;
  height: 16px;
  background: var(--color-text-muted);
  border-radius: 50%;
  transition: all var(--transition-fast);
}

.toggle input:checked + .toggle-slider {
  background: var(--color-accent);
}

.toggle input:checked + .toggle-slider::after {
  left: 21px;
  background: #fff;
}

.toggle input:focus-visible + .toggle-slider {
  outline: 2px solid var(--color-accent);
  outline-offset: 2px;
}

.add-actions {
  display: flex;
  align-items: center;
  gap: 10px;
  flex-wrap: wrap;
}

.btn-secondary,
.btn-primary {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  gap: 6px;
  min-height: 36px;
  padding: 0 16px;
  border-radius: var(--border-radius-sm);
  font: inherit;
  font-size: 0.82rem;
  cursor: pointer;
}

.btn-secondary {
  border: 1px solid var(--color-border);
  background: var(--color-bg-input);
  color: var(--color-text-primary);
  font-weight: 500;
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

.cancel-link {
  display: inline-flex;
  align-items: center;
  min-height: 36px;
  padding: 0 8px;
  border-radius: var(--border-radius-sm);
  color: var(--color-text-secondary);
  font-size: 0.8rem;
  text-decoration: none;
}

.cancel-link:hover {
  background: var(--color-bg-hover);
}

.test-result {
  display: flex;
  align-items: center;
  gap: 6px;
  font-size: 0.78rem;
  padding: 6px 10px;
  border-radius: var(--border-radius-sm);
}

.test-result.success {
  color: var(--color-success);
  background: var(--color-success-subtle);
}

.test-result.fail {
  color: var(--color-danger);
  background: var(--color-danger-subtle);
}

.spinner-sm {
  width: 14px;
  height: 14px;
  border: 2px solid var(--color-border-light);
  border-top-color: var(--color-accent);
  border-radius: 50%;
  animation: add-spin 0.7s linear infinite;
}

@keyframes add-spin {
  to { transform: rotate(360deg); }
}

@media (max-width: 640px) {
  .field-row {
    grid-template-columns: 1fr;
  }

  .add-actions {
    flex-wrap: wrap;
  }
}
</style>
