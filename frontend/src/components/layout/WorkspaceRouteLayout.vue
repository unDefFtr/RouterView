<script setup lang="ts">
import { computed, onMounted, ref } from 'vue';
import { RouterLink, useRoute } from 'vue-router';
import { useWorkspaceRegistryStore, type WorkspaceResolutionState } from '@/stores/workspaceRegistry';
import FeatherIcon from '@/components/shared/FeatherIcon.vue';

const route = useRoute();
const registry = useWorkspaceRegistryStore();

const workspaceId = computed(() => (
  typeof route.params.workspaceId === 'string' ? route.params.workspaceId : ''
));

// The guard resolves before this shell renders. A direct mount or a defensive
// remount still resolves the id it was handed.
const resolution = computed<WorkspaceResolutionState>(() => (
  workspaceId.value !== '' && registry.routeWorkspaceId === workspaceId.value
    ? registry.routeWorkspaceState
    : 'idle'
));

const workspace = computed(() => (
  resolution.value === 'selected' ? registry.currentWorkspace : null
));

interface StatusView {
  icon: string;
  title: string;
  copy: string;
  error?: boolean;
}

const STATUS_VIEWS: Partial<Record<WorkspaceResolutionState, StatusView>> = {
  unknown: {
    icon: 'help-circle',
    title: '工作区不存在',
    copy: '该地址不属于任何工作区。请从工作区目录重新选择。',
  },
  deleted: {
    icon: 'trash-2',
    title: '工作区已删除',
    copy: '该工作区及其成员关系已移除。受管设备本身与历史流量不受影响。',
  },
};

const RESOLVING: StatusView = {
  icon: '',
  title: '正在解析工作区…',
  copy: '正在读取工作区目录以确认该地址。',
};

const statusView = computed<StatusView>(() => {
  if (resolution.value === 'error') {
    return {
      icon: 'alert-triangle',
      title: '无法打开工作区',
      copy: registry.routeError ?? '工作区状态读取失败',
      error: true,
    };
  }
  return STATUS_VIEWS[resolution.value] ?? RESOLVING;
});

const retrying = ref(false);

async function retry(): Promise<void> {
  if (retrying.value || workspaceId.value === '') return;
  retrying.value = true;
  try {
    await registry.resolveWorkspaceRoute(workspaceId.value, { force: true });
  } finally {
    retrying.value = false;
  }
}

onMounted(() => {
  if (workspaceId.value === '') return;
  if (registry.routeWorkspaceState === 'idle' || registry.routeWorkspaceId !== workspaceId.value) {
    void registry.resolveWorkspaceRoute(workspaceId.value);
  }
});
</script>

<template>
  <div v-if="resolution === 'selected' && workspace" class="workspace-shell">
    <header class="workspace-header">
      <div class="workspace-heading">
        <RouterLink class="directory-link" :to="{ name: 'workspaces', query: { directory: '1' } }">
          <FeatherIcon name="arrow-left" :size="14" />
          <span>工作区目录</span>
        </RouterLink>
        <h2 class="workspace-title">{{ workspace.name }}</h2>
        <p class="workspace-description">
          {{ workspace.description || '未填写负责范围或描述。' }}
        </p>
      </div>
      <span class="workspace-count">{{ workspace.device_count }} 台受管设备</span>
    </header>

    <nav class="workspace-tabs" aria-label="工作区导航">
      <RouterLink
        class="workspace-tab"
        :class="{ active: route.name === 'workspace-topology' }"
        :to="{ name: 'workspace-topology', params: { workspaceId: workspace.workspace_id } }"
      >
        <FeatherIcon name="layers" :size="15" />
        <span>拓扑</span>
      </RouterLink>
      <RouterLink
        class="workspace-tab"
        :class="{ active: route.name === 'workspace-devices' }"
        :to="{ name: 'workspace-devices', params: { workspaceId: workspace.workspace_id } }"
      >
        <FeatherIcon name="server" :size="15" />
        <span>设备</span>
      </RouterLink>
      <RouterLink
        class="workspace-tab"
        :class="{ active: route.name === 'workspace-settings' }"
        :to="{ name: 'workspace-settings', params: { workspaceId: workspace.workspace_id } }"
      >
        <FeatherIcon name="settings" :size="15" />
        <span>设置</span>
      </RouterLink>
    </nav>

    <section class="workspace-content">
      <router-view />
    </section>
  </div>

  <div
    v-else
    class="workspace-route-status"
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
      <RouterLink class="route-link" :to="{ name: 'workspaces', query: { directory: '1' } }">工作区目录</RouterLink>
    </div>
  </div>
</template>

<style scoped>
.workspace-shell {
  display: flex;
  flex-direction: column;
  height: 100%;
  min-height: 0;
}

.workspace-header {
  display: flex;
  align-items: flex-start;
  gap: 12px;
  flex-wrap: wrap;
  padding: var(--content-gap) var(--content-gap) 0;
}

.workspace-heading {
  display: flex;
  flex-direction: column;
  gap: 4px;
  min-width: 0;
  flex: 1 1 320px;
}

.directory-link {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  align-self: flex-start;
  min-height: 28px;
  color: var(--color-text-muted);
  font-size: 0.74rem;
  text-decoration: none;
}

.directory-link:hover {
  color: var(--color-accent);
}

.workspace-title {
  margin: 0;
  font-size: 1.05rem;
  font-weight: 650;
  color: var(--color-text-primary);
  overflow-wrap: anywhere;
}

.workspace-description {
  margin: 0;
  color: var(--color-text-muted);
  font-size: 0.76rem;
  line-height: 1.45;
  overflow-wrap: anywhere;
}

.workspace-count {
  padding: 3px 9px;
  border-radius: 100px;
  background: var(--color-accent-subtle);
  color: var(--color-text-secondary);
  font-size: 0.7rem;
  white-space: nowrap;
}

.workspace-tabs {
  display: flex;
  align-items: center;
  gap: 4px;
  padding: 0 var(--content-gap);
  border-bottom: 1px solid var(--color-border-light);
  margin-top: 8px;
}

.workspace-tab {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  min-height: 38px;
  padding: 0 12px;
  border-bottom: 2px solid transparent;
  color: var(--color-text-secondary);
  font-size: 0.8rem;
  text-decoration: none;
}

.workspace-tab:hover {
  color: var(--color-text-primary);
  background: var(--color-bg-hover);
}

.workspace-tab.active {
  color: var(--color-accent);
  border-bottom-color: var(--color-accent);
}

.workspace-content {
  flex: 1;
  min-height: 0;
  overflow: hidden;
}

.workspace-route-status {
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

.workspace-route-status.route-error {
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
