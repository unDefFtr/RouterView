<script setup lang="ts">
import { computed, nextTick, onMounted, onUnmounted, ref, watch } from 'vue';
import { RouterLink, onBeforeRouteLeave, useRoute, useRouter } from 'vue-router';
import FeatherIcon from '@/components/shared/FeatherIcon.vue';
import { useAuthStore } from '@/stores/auth';
import { useWorkspaceRegistryStore } from '@/stores/workspaceRegistry';
import { ApiError } from '@/api';
import {
  WORKSPACE_DESCRIPTION_MAX_CODE_POINTS,
  WORKSPACE_NAME_MAX_CODE_POINTS,
  codePointLength,
  normalizeWorkspaceName,
} from '@/utils/workspaceText';

const auth = useAuthStore();
const registry = useWorkspaceRegistryStore();
const route = useRoute();
const router = useRouter();

const creating = ref(false);
const createName = ref('');
const createDescription = ref('');
const createError = ref<string | null>(null);
const saving = ref(false);
const nameInput = ref<HTMLInputElement | null>(null);

const pendingDeleteId = ref<string | null>(null);
const deletingId = ref<string | null>(null);
const deleteErrors = ref<Record<string, string | undefined>>({});
let viewEpoch = 0;
let departureGeneration = 0;
let loadController = new AbortController();

const workspaces = computed(() => registry.workspaces);
const loading = computed(() => registry.state === 'loading' && workspaces.value.length === 0);
const failed = computed(() => registry.state === 'error');
const empty = computed(() => registry.state === 'ready' && workspaces.value.length === 0);
const canManage = computed(() => auth.can('manage_devices'));

function workspaceError(error: unknown, fallback: string): string {
  if (!(error instanceof ApiError)) {
    return error instanceof Error ? error.message : fallback;
  }
  switch (error.detail.code) {
    case 'workspace_name_conflict':
      return '工作区名称已存在，请使用其他名称。';
    case 'workspace_not_empty':
      return '工作区仍有受管设备，无法删除。请先移动或删除其中的设备。';
    case 'revision_conflict':
      return '工作区已被其他会话修改，请刷新后重试。';
    case 'workspace_limit_reached':
      return '已达到工作区数量上限，无法创建更多工作区。';
    case 'forbidden':
      return '该操作需要管理员权限。';
    default:
      return error.detail.message || fallback;
  }
}

function renewLoad(): AbortController {
  loadController.abort();
  loadController = new AbortController();
  return loadController;
}

async function refresh(): Promise<void> {
  const controller = renewLoad();
  await registry.load(controller.signal);
}

/** A response may only touch this mounted directory view and session. */
function isViewCurrent(epoch: number): boolean {
  return epoch === viewEpoch && auth.authenticated && route.name === 'workspaces';
}

async function openCreate(): Promise<void> {
  creating.value = true;
  createError.value = null;
  await nextTick();
  nameInput.value?.focus();
}

function cancelCreate(): void {
  creating.value = false;
  createName.value = '';
  createDescription.value = '';
  createError.value = null;
}

async function submitCreate(): Promise<void> {
  if (saving.value || !canManage.value) return;
  const name = normalizeWorkspaceName(createName.value);
  if (name.length === 0) {
    createError.value = '请输入工作区名称。';
    return;
  }
  if (codePointLength(name) > WORKSPACE_NAME_MAX_CODE_POINTS) {
    createError.value = '工作区名称不能超过 64 个字符。';
    return;
  }
  // The backend does not trim descriptions, so their limit counts the stored
  // value exactly as typed.
  const description = createDescription.value;
  if (codePointLength(description) > WORKSPACE_DESCRIPTION_MAX_CODE_POINTS) {
    createError.value = '工作区描述不能超过 500 个字符。';
    return;
  }
  const epoch = viewEpoch;
  const departureAtStart = departureGeneration;
  saving.value = true;
  createError.value = null;
  try {
    const created = await registry.createWorkspace({
      name,
      description: description.length > 0 ? description : null,
    });

    if (!isViewCurrent(epoch)) return;
    if (!created.applied) {
      // The backend committed the create, but a later deletion already owns
      // this id. Do not navigate to the deleted workspace or clear its state.
      createError.value = '工作区在创建完成前已被删除。';
      void refresh();
      return;
    }
    cancelCreate();
    // A departure attempted while this create was pending owns navigation.
    // The registry committed and already lists the result, so a cancelled
    // departure still leaves the new workspace discoverable without a stale
    // push overriding the newer navigation.
    if (departureGeneration !== departureAtStart) return;
    // Creation is an explicit selection: enter the new workspace rather than
    // guessing whether the user wants the directory or a different workspace.
    await router.push({
      name: 'workspace-topology',
      params: { workspaceId: created.workspace.workspace_id },
    });
  } catch (error: unknown) {
    if (!isViewCurrent(epoch)) return;
    createError.value = workspaceError(error, '创建工作区失败');
  } finally {
    if (isViewCurrent(epoch)) saving.value = false;
  }
}

function requestDelete(workspaceId: string): void {
  if (!canManage.value) return;
  pendingDeleteId.value = workspaceId;
  delete deleteErrors.value[workspaceId];
}

function cancelDelete(): void {
  pendingDeleteId.value = null;
}

async function confirmDelete(workspaceId: string): Promise<void> {
  if (!canManage.value || deletingId.value !== null) return;
  const epoch = viewEpoch;
  deletingId.value = workspaceId;
  delete deleteErrors.value[workspaceId];
  try {
    await registry.removeWorkspace(workspaceId);
    if (!isViewCurrent(epoch)) return;
    if (pendingDeleteId.value === workspaceId) pendingDeleteId.value = null;
  } catch (error: unknown) {
    if (!isViewCurrent(epoch)) return;
    deleteErrors.value = {
      ...deleteErrors.value,
      [workspaceId]: workspaceError(error, '删除工作区失败'),
    };
  } finally {
    if (isViewCurrent(epoch)) deletingId.value = null;
  }
}

onMounted(() => {
  void refresh();
});

// The directory component is reused when only its query changes. A committed
// query update starts a new read, which supersedes the old request without
// cancelling it from an uncommitted navigation guard.
watch(
  () => route.fullPath,
  () => {
    if (route.name !== 'workspaces') return;
    void refresh();
  },
);

// A leave attempt only marks the create callback as stale. The active
// directory read stays alive until the component actually unmounts, so a
// cancelled departure finds loading, data, error or empty state intact.
onBeforeRouteLeave(() => {
  departureGeneration++;
});

watch([() => auth.authenticated, () => auth.sessionGeneration], ([authenticated]) => {
  viewEpoch++;
  loadController.abort();
  cancelCreate();
  pendingDeleteId.value = null;
  saving.value = false;
  deletingId.value = null;
  deleteErrors.value = {};
  if (authenticated) void refresh();
}, { flush: 'sync' });

onUnmounted(() => {
  viewEpoch++;
  loadController.abort();
});
</script>

<template>
  <div class="workspace-directory">
    <div class="directory">
      <header class="directory-header">
        <div class="directory-intro">
          <h2 class="directory-title">工作区</h2>
          <p class="directory-copy">
            工作区是设备与网络拓扑的组织范围。选择工作区后可查看其受管设备并进入现有设备页面。
          </p>
        </div>
        <div class="directory-actions">
          <button
            type="button"
            class="btn-secondary"
            :disabled="registry.state === 'loading'"
            @click="refresh"
          >
            <FeatherIcon name="refresh-cw" :size="14" />
            <span>刷新</span>
          </button>
          <button
            v-if="canManage && !creating"
            type="button"
            class="btn-primary"
            @click="openCreate"
          >
            <FeatherIcon name="plus" :size="14" />
            <span>新建工作区</span>
          </button>
        </div>
      </header>

      <form v-if="creating" class="create-panel" novalidate @submit.prevent="submitCreate">
        <div class="field">
          <label class="field-label" for="workspace-create-name">名称</label>
          <input
            id="workspace-create-name"
            ref="nameInput"
            v-model="createName"
            class="field-input"
            type="text"
            autocomplete="off"
            :disabled="saving"
            placeholder="例如：总部网络"
          />
        </div>
        <div class="field">
          <label class="field-label" for="workspace-create-description">描述（可选）</label>
          <textarea
            id="workspace-create-description"
            v-model="createDescription"
            class="field-input field-textarea"
            rows="2"
            :disabled="saving"
            placeholder="负责范围、站点或用途"
          />
        </div>
        <p v-if="createError" class="panel-error" role="alert">{{ createError }}</p>
        <div class="create-actions">
          <button type="submit" class="btn-primary" :disabled="saving">
            {{ saving ? '创建中…' : '创建并进入' }}
          </button>
          <button type="button" class="btn-secondary" :disabled="saving" @click="cancelCreate">
            取消
          </button>
        </div>
      </form>

      <div v-if="loading" class="directory-panel" role="status">
        <span class="directory-spinner" aria-hidden="true" />
        <p>正在加载工作区目录…</p>
      </div>

      <div v-else-if="failed" class="directory-panel directory-error" role="alert">
        <FeatherIcon name="alert-triangle" :size="16" />
        <p>{{ registry.error ?? '工作区目录加载失败' }}</p>
        <button type="button" class="btn-secondary" @click="refresh">重试</button>
      </div>

      <div v-else-if="empty" class="directory-panel">
        <FeatherIcon name="layers" :size="18" />
        <p class="panel-title">尚未创建工作区</p>
        <p class="panel-copy">创建工作区后即可在其中组织受管设备。</p>
        <button v-if="canManage" type="button" class="btn-primary" @click="openCreate">
          新建工作区
        </button>
        <p v-else class="panel-copy">请联系管理员创建工作区。</p>
      </div>

      <ul v-else class="workspace-list">
        <li
          v-for="workspace in workspaces"
          :key="workspace.workspace_id"
          class="workspace-row"
        >
          <div class="workspace-main">
            <RouterLink
              class="workspace-name"
              :to="{ name: 'workspace-topology', params: { workspaceId: workspace.workspace_id } }"
            >{{ workspace.name }}</RouterLink>
            <p class="workspace-description">
              {{ workspace.description || '未填写描述' }}
            </p>
            <p class="workspace-meta">
              {{ workspace.device_count }} 台受管设备 · 修订 {{ workspace.revision }}
            </p>
          </div>

          <div class="workspace-actions">
            <RouterLink
              class="btn-primary"
              :to="{ name: 'workspace-topology', params: { workspaceId: workspace.workspace_id } }"
            >进入</RouterLink>
            <RouterLink
              class="btn-secondary"
              :to="{ name: 'workspace-settings', params: { workspaceId: workspace.workspace_id } }"
            >设置</RouterLink>
            <button
              v-if="canManage && workspace.device_count === 0"
              type="button"
              class="btn-danger"
              :disabled="deletingId !== null"
              :aria-label="`删除工作区 ${workspace.name}`"
              @click="requestDelete(workspace.workspace_id)"
            >删除</button>
          </div>

          <div v-if="pendingDeleteId === workspace.workspace_id" class="delete-dialog">
            <p class="delete-copy">
              删除工作区“{{ workspace.name }}”？该操作不可撤销，空工作区会被永久移除。
            </p>
            <div class="delete-actions">
              <button
                type="button"
                class="btn-secondary"
                :disabled="deletingId === workspace.workspace_id"
                @click="cancelDelete"
              >取消</button>
              <button
                type="button"
                class="btn-danger"
                :disabled="deletingId === workspace.workspace_id"
                @click="confirmDelete(workspace.workspace_id)"
              >{{ deletingId === workspace.workspace_id ? '删除中…' : '确认删除' }}</button>
            </div>
          </div>

          <p
            v-if="deleteErrors[workspace.workspace_id]"
            class="panel-error row-error"
            role="alert"
          >{{ deleteErrors[workspace.workspace_id] }}</p>
        </li>
      </ul>

      <p v-if="!canManage && workspaces.length > 0" class="directory-hint" role="status">
        只读用户可浏览工作区；创建、修改和删除操作需要管理员权限。
      </p>
    </div>
  </div>
</template>

<style scoped>
.workspace-directory {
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
  align-items: flex-start;
  gap: 12px;
  flex-wrap: wrap;
}

.directory-intro {
  flex: 1 1 320px;
  min-width: 0;
}

.directory-title {
  margin: 0;
  font-size: 1rem;
  font-weight: 650;
  color: var(--color-text-primary);
}

.directory-copy {
  margin: 4px 0 0;
  max-width: 620px;
  color: var(--color-text-muted);
  font-size: 0.76rem;
  line-height: 1.5;
}

.directory-actions {
  display: flex;
  align-items: center;
  gap: 8px;
  margin-left: auto;
  flex-wrap: wrap;
}

.create-panel {
  display: flex;
  flex-direction: column;
  gap: 10px;
  padding: var(--card-padding);
  background: var(--color-bg-card);
  border: 1px solid var(--color-accent-border);
  border-radius: var(--card-radius);
}

.field {
  display: flex;
  flex-direction: column;
  gap: 5px;
}

.field-label {
  font-size: 0.74rem;
  font-weight: 500;
  color: var(--color-text-secondary);
}

.field-input {
  min-height: 36px;
  padding: 7px 10px;
  border: 1px solid var(--color-border);
  border-radius: var(--border-radius-sm);
  background: var(--color-bg-input);
  color: var(--color-text-primary);
  font: inherit;
  font-size: 0.8rem;
}

.field-textarea {
  resize: vertical;
  min-height: 58px;
}

.create-actions {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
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

.panel-error {
  margin: 0;
  padding: 8px 10px;
  border-radius: var(--border-radius-sm);
  background: var(--color-danger-subtle);
  color: var(--color-danger);
  font-size: 0.76rem;
  overflow-wrap: anywhere;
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

.workspace-list {
  list-style: none;
  margin: 0;
  padding: 0;
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.workspace-row {
  display: flex;
  flex-wrap: wrap;
  align-items: flex-start;
  gap: 10px;
  padding: var(--card-padding);
  background: var(--color-bg-card);
  border: 1px solid var(--color-border-light);
  border-radius: var(--card-radius);
}

.workspace-main {
  display: flex;
  flex-direction: column;
  gap: 3px;
  flex: 1 1 320px;
  min-width: 0;
}

.workspace-name {
  align-self: flex-start;
  color: var(--color-text-primary);
  font-size: 0.88rem;
  font-weight: 600;
  text-decoration: none;
  overflow-wrap: anywhere;
}

.workspace-name:hover {
  color: var(--color-accent);
}

.workspace-description {
  margin: 0;
  color: var(--color-text-muted);
  font-size: 0.74rem;
  line-height: 1.45;
  overflow-wrap: anywhere;
}

.workspace-meta {
  margin: 0;
  color: var(--color-text-muted);
  font-size: 0.68rem;
}

.workspace-actions {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}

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
  overflow-wrap: anywhere;
}

.delete-actions {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}

.row-error {
  flex-basis: 100%;
}

.directory-hint {
  margin: 0;
  padding: 9px 12px;
  border-radius: var(--border-radius-sm);
  background: var(--color-accent-subtle);
  color: var(--color-text-secondary);
  font-size: 0.76rem;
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
.btn-primary:disabled,
.btn-danger:disabled {
  opacity: 0.55;
  cursor: not-allowed;
}

@media (max-width: 640px) {
  .directory-actions {
    margin-left: 0;
  }

  .workspace-main,
  .workspace-actions {
    flex: 1 1 100%;
  }
}
</style>
