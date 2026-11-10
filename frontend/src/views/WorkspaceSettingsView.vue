<script setup lang="ts">
import { computed, onUnmounted, ref, watch } from 'vue';
import { RouterLink, useRoute } from 'vue-router';
import { ApiError } from '@/api';
import { useAuthStore } from '@/stores/auth';
import { useWorkspaceRegistryStore } from '@/stores/workspaceRegistry';
import {
  WORKSPACE_DESCRIPTION_MAX_CODE_POINTS,
  WORKSPACE_NAME_MAX_CODE_POINTS,
  codePointLength,
  normalizeWorkspaceName,
} from '@/utils/workspaceText';

const route = useRoute();
const auth = useAuthStore();
const registry = useWorkspaceRegistryStore();

const workspaceId = computed(() => (
  typeof route.params.workspaceId === 'string' ? route.params.workspaceId : ''
));
const workspace = computed(() => registry.currentWorkspace);

const name = ref('');
const description = ref('');
const saving = ref(false);
const deleting = ref(false);
const confirmDelete = ref(false);
const error = ref<string | null>(null);
const notice = ref<string | null>(null);
const baselineName = ref('');
const baselineDescription = ref('');
const editingRevision = ref(0);
const revisionBlocked = ref(false);
let viewEpoch = 0;
let metadataController: AbortController | null = null;

const canManage = computed(() => auth.can('manage_devices'));
const deleteBlocked = computed(() => (workspace.value?.device_count ?? 0) > 0);
const revision = computed(() => editingRevision.value);

const dateFormatter = new Intl.DateTimeFormat('zh-CN', {
  dateStyle: 'medium',
  timeStyle: 'short',
});
const createdAt = computed(() => (
  workspace.value === null ? '' : dateFormatter.format(new Date(workspace.value.created_at_ms))
));
const updatedAt = computed(() => (
  workspace.value === null ? '' : dateFormatter.format(new Date(workspace.value.updated_at_ms))
));

const dirty = computed(() => {
  const current = workspace.value;
  if (current === null) return false;
  return normalizeWorkspaceName(name.value) !== baselineName.value
    || description.value !== baselineDescription.value;
});

function workspaceError(caught: unknown, fallback: string): string {
  if (!(caught instanceof ApiError)) {
    return caught instanceof Error ? caught.message : fallback;
  }
  switch (caught.detail.code) {
    case 'revision_conflict':
      return '工作区已由其他会话更新，当前修改尚未保存。请检查最新内容后再次保存。';
    case 'workspace_name_conflict':
      return '工作区名称已存在，请使用其他名称。';
    case 'workspace_not_empty':
      return '工作区仍有受管设备，无法删除。请先移动或删除其中的设备。';
    case 'forbidden':
      return '该操作需要管理员权限。';
    case 'invalid_data':
      return caught.detail.message || '工作区数据无效。';
    case 'not_found':
      return '工作区不存在或已被删除。';
    default:
      return caught.detail.message || fallback;
  }
}

function applyForm(): void {
  name.value = workspace.value?.name ?? '';
  description.value = workspace.value?.description ?? '';
  baselineName.value = name.value;
  baselineDescription.value = description.value;
  editingRevision.value = workspace.value?.revision ?? 0;
  revisionBlocked.value = false;
}

function refreshMetadata(id: string) {
  metadataController?.abort();
  metadataController = new AbortController();
  return registry.refreshWorkspace(id, metadataController.signal);
}

watch(
  [workspaceId, () => workspace.value?.workspace_id, () => auth.authenticated, () => auth.sessionGeneration],
  () => {
    viewEpoch++;
    metadataController?.abort();
    metadataController = null;
    applyForm();
    error.value = null;
    notice.value = null;
    confirmDelete.value = false;
    saving.value = false;
    deleting.value = false;
  },
  { immediate: true, flush: 'sync' },
);

async function save(): Promise<void> {
  const current = workspace.value;
  if (current === null || !canManage.value || saving.value || revisionBlocked.value) return;
  const nextName = normalizeWorkspaceName(name.value);
  if (nextName.length === 0) {
    error.value = '工作区名称不能为空。';
    return;
  }
  if (codePointLength(nextName) > WORKSPACE_NAME_MAX_CODE_POINTS) {
    error.value = '工作区名称不能超过 64 个字符。';
    return;
  }
  // The backend stores descriptions without trimming, so validate the value
  // that will actually be sent.
  if (codePointLength(description.value) > WORKSPACE_DESCRIPTION_MAX_CODE_POINTS) {
    error.value = '工作区描述不能超过 500 个字符。';
    return;
  }

  // Omitted fields preserve the stored value; an emptied description is sent
  // as explicit null so the backend clears it instead of retaining the old one.
  const patch: { name?: string; description?: string | null } = {};
  if (nextName !== baselineName.value) patch.name = nextName;
  const nextDescription = description.value;
  if (nextDescription !== baselineDescription.value) {
    patch.description = nextDescription.length > 0 ? nextDescription : null;
  }
  if (patch.name === undefined && patch.description === undefined) {
    notice.value = '没有需要保存的变更。';
    error.value = null;
    return;
  }

  const commandId = current.workspace_id;
  const epoch = viewEpoch;
  saving.value = true;
  error.value = null;
  notice.value = null;
  try {
    const updated = await registry.updateWorkspaceMetadata(commandId, patch, editingRevision.value);
    if (updated === null || epoch !== viewEpoch || !auth.authenticated) return;
    name.value = updated.name;
    description.value = updated.description ?? '';
    baselineName.value = updated.name;
    baselineDescription.value = updated.description ?? '';
    editingRevision.value = updated.revision;
    notice.value = '工作区设置已保存。';
  } catch (caught: unknown) {
    if (epoch !== viewEpoch || !auth.authenticated) return;
    error.value = workspaceError(caught, '保存工作区设置失败');
    if (caught instanceof ApiError && caught.status === 409 && caught.detail.code === 'revision_conflict') {
      // Reload the authoritative revision without replacing the operator's
      // unsaved fields; the next save must be an explicit decision.
      revisionBlocked.value = true;
      try {
        const latest = await refreshMetadata(commandId);
        if (latest === null || epoch !== viewEpoch || !auth.authenticated) return;
        revisionBlocked.value = false;
        notice.value = `最新修订 ${latest.revision}：名称“${latest.name}”；描述“${latest.description ?? '无'}”。请比较后决定是否再次保存。`;
        if (patch.name === undefined) name.value = latest.name;
        if (patch.description === undefined) description.value = latest.description ?? '';
        baselineName.value = latest.name;
        baselineDescription.value = latest.description ?? '';
        editingRevision.value = latest.revision;
      } catch {
        if (epoch !== viewEpoch) return;
        revisionBlocked.value = true;
        error.value += ' 无法读取最新修订，请重新加载后再编辑。';
      }
    }
  } finally {
    if (epoch === viewEpoch) saving.value = false;
  }
}

async function remove(): Promise<void> {
  const current = workspace.value;
  if (current === null || !canManage.value || deleting.value || deleteBlocked.value) return;
  const commandId = current.workspace_id;
  const epoch = viewEpoch;
  deleting.value = true;
  error.value = null;
  notice.value = null;
  try {
    await registry.removeWorkspace(commandId, editingRevision.value);
    if (epoch !== viewEpoch || !auth.authenticated) return;
    // The route shell observes the deleted resolution and replaces this view.
    confirmDelete.value = false;
  } catch (caught: unknown) {
    if (epoch !== viewEpoch || !auth.authenticated) return;
    error.value = workspaceError(caught, '删除工作区失败');
    if (
      caught instanceof ApiError
      && caught.status === 409
      && caught.detail.code === 'revision_conflict'
    ) {
      try {
        await refreshMetadata(commandId);
      } catch {
        // Keep the conflict message and the current form state.
      }
    }
  } finally {
    if (epoch === viewEpoch) deleting.value = false;
  }
}

async function reload(): Promise<void> {
  const id = workspace.value?.workspace_id;
  if (!id || saving.value || deleting.value) return;
  const epoch = viewEpoch;
  try {
    const latest = await refreshMetadata(id);
    if (latest === null || epoch !== viewEpoch || !auth.authenticated) return;
    applyForm();
    error.value = null;
    notice.value = '已重新加载工作区设置。';
  } catch (caught: unknown) {
    if (epoch !== viewEpoch || !auth.authenticated) return;
    error.value = workspaceError(caught, '读取工作区设置失败');
    if (caught instanceof ApiError && caught.status === 404) void registry.load();
  }
}

onUnmounted(() => {
  viewEpoch++;
  metadataController?.abort();
});
</script>

<template>
  <div class="workspace-settings">
    <div v-if="workspace" class="settings-column">
      <p v-if="error" class="panel-error" role="alert">{{ error }}</p>
      <p v-if="notice" class="panel-notice" role="status">{{ notice }}</p>

      <form class="settings-card" novalidate @submit.prevent="save">
        <header class="card-header">
          <div>
            <h3 class="card-title">基本信息</h3>
            <p class="card-copy">
              工作区名称用于导航与识别；描述用于记录负责范围。保存使用修订 {{ revision }}。
            </p>
          </div>
          <span v-if="!canManage" class="read-only-badge">只读</span>
        </header>

        <div class="field">
          <label class="field-label" for="workspace-settings-name">名称</label>
          <input
            id="workspace-settings-name"
            v-model="name"
            class="field-input"
            type="text"
            autocomplete="off"
            :disabled="!canManage || saving"
          />
        </div>

        <div class="field">
          <label class="field-label" for="workspace-settings-description">描述</label>
          <textarea
            id="workspace-settings-description"
            v-model="description"
            class="field-input field-textarea"
            rows="4"
            :disabled="!canManage || saving"
          />
          <span class="field-hint">留空并保存会清除描述。</span>
        </div>

        <dl class="metadata-grid">
          <div>
            <dt>工作区 ID</dt>
            <dd class="mono">{{ workspace.workspace_id }}</dd>
          </div>
          <div>
            <dt>受管设备</dt>
            <dd>{{ workspace.device_count }}</dd>
          </div>
          <div>
            <dt>创建时间</dt>
            <dd>{{ createdAt }}</dd>
          </div>
          <div>
            <dt>更新时间</dt>
            <dd>{{ updatedAt }}</dd>
          </div>
        </dl>

        <div class="card-actions">
          <button
            type="submit"
            class="btn-primary"
            :disabled="!canManage || saving || !dirty || revisionBlocked"
          >{{ saving ? '保存中…' : '保存更改' }}</button>
          <RouterLink
            class="btn-secondary"
            :to="{ name: 'workspace-devices', params: { workspaceId: workspace.workspace_id } }"
          >查看设备</RouterLink>
          <button type="button" class="btn-secondary" :disabled="saving || deleting" @click="reload">
            重新加载（放弃草稿）
          </button>
        </div>
      </form>

      <section v-if="canManage" class="settings-card danger-card">
        <header class="card-header">
          <div>
            <h3 class="card-title">删除工作区</h3>
            <p class="card-copy">
              仅可删除没有受管设备的空工作区。删除会移除工作区及其成员关系，设备与历史流量保留。
            </p>
          </div>
        </header>

        <p v-if="deleteBlocked" class="field-hint">
          当前工作区仍有 {{ workspace.device_count }} 台受管设备，无法删除。请先移动或删除这些设备。
        </p>

        <div v-if="!confirmDelete" class="card-actions">
          <button
            type="button"
            class="btn-danger"
            :disabled="deleteBlocked || deleting"
            :title="deleteBlocked ? '工作区仍有受管设备' : undefined"
            @click="confirmDelete = true"
          >删除工作区</button>
        </div>

        <div v-else class="delete-confirm">
          <p class="delete-copy">
            删除工作区“{{ workspace.name }}”？该操作不可撤销。
          </p>
          <div class="card-actions">
            <button
              type="button"
              class="btn-secondary"
              :disabled="deleting"
              @click="confirmDelete = false"
            >取消</button>
            <button
              type="button"
              class="btn-danger"
              :disabled="deleting"
              @click="remove"
            >{{ deleting ? '删除中…' : '确认删除' }}</button>
          </div>
        </div>
      </section>

      <p v-else class="panel-notice" role="status">
        只读用户可以查看工作区元数据，但不能修改或删除工作区。
      </p>
    </div>

    <div v-else class="settings-card" role="status">
      <p class="card-copy">正在读取工作区设置…</p>
    </div>
  </div>
</template>

<style scoped>
.workspace-settings {
  height: 100%;
  min-height: 0;
  overflow-y: auto;
  padding: var(--content-gap);
  padding-bottom: calc(var(--content-gap) + var(--bottom-bar-height, 0px));
}

.settings-column {
  display: flex;
  flex-direction: column;
  gap: 12px;
  max-width: 720px;
}

.settings-card {
  display: flex;
  flex-direction: column;
  gap: 12px;
  padding: var(--card-padding);
  background: var(--color-bg-card);
  border: 1px solid var(--color-border-light);
  border-radius: var(--card-radius);
}

.danger-card {
  border-color: var(--color-border);
}

.card-header {
  display: flex;
  align-items: flex-start;
  gap: 10px;
  flex-wrap: wrap;
}

.card-title {
  margin: 0;
  font-size: 0.9rem;
  font-weight: 650;
  color: var(--color-text-primary);
}

.card-copy {
  margin: 4px 0 0;
  color: var(--color-text-muted);
  font-size: 0.76rem;
  line-height: 1.45;
}

.read-only-badge {
  margin-left: auto;
  padding: 2px 8px;
  border-radius: 100px;
  background: var(--color-bg-hover);
  color: var(--color-text-muted);
  font-size: 0.68rem;
  white-space: nowrap;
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
  min-height: 84px;
}

.field-hint {
  margin: 0;
  color: var(--color-text-muted);
  font-size: 0.72rem;
  line-height: 1.4;
}

.metadata-grid {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(150px, 1fr));
  gap: 10px;
  margin: 0;
  padding: 10px 0 0;
  border-top: 1px solid var(--color-border-light);
}

.metadata-grid div {
  min-width: 0;
}

.metadata-grid dt {
  color: var(--color-text-muted);
  font-size: 0.68rem;
}

.metadata-grid dd {
  margin: 2px 0 0;
  color: var(--color-text-secondary);
  font-size: 0.76rem;
  overflow-wrap: anywhere;
}

.mono {
  font-family: var(--font-mono);
  font-size: 0.7rem;
}

.card-actions {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}

.panel-error,
.panel-notice {
  margin: 0;
  padding: 9px 12px;
  border-radius: var(--border-radius-sm);
  font-size: 0.76rem;
  line-height: 1.45;
}

.panel-error {
  background: var(--color-danger-subtle);
  color: var(--color-danger);
}

.panel-notice {
  background: var(--color-accent-subtle);
  color: var(--color-text-secondary);
}

.delete-confirm {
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
  color: var(--color-text-primary);
  font-size: 0.78rem;
  line-height: 1.5;
  overflow-wrap: anywhere;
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
</style>
