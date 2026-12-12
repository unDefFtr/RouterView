<script setup lang="ts">
import { computed, onUnmounted, ref, watch } from 'vue';
import { RouterLink, useRoute, useRouter } from 'vue-router';
import TopologyCanvas from '@/components/topology/TopologyCanvas.vue';
import { useAuthStore } from '@/stores/auth';
import { useTopologyStore } from '@/stores/topology';
import { ASSET_KIND_LABELS, TOPOLOGY_LAYOUT_LIMIT } from '@/utils/topologyLayout';

const route = useRoute();
const router = useRouter();
const auth = useAuthStore();
const topology = useTopologyStore();

const workspaceId = computed(() => (
  typeof route.params.workspaceId === 'string' ? route.params.workspaceId : ''
));
const record = computed(() => topology.recordFor(workspaceId.value) ?? null);
const editing = ref(false);
const deepLinkNotice = ref<string | null>(null);
let pendingAsset: string | null | undefined;
let activeWorkspaceId: string | null = null;

const assets = computed(() => record.value?.assets ?? []);
const totalAssets = computed(() => record.value?.totals.asset_count ?? 0);
const totalLinks = computed(() => record.value?.totals.link_count ?? 0);
const isLoading = computed(() => record.value?.loadState === 'loading');
const layoutEditable = computed(() => topology.isLayoutEditable(workspaceId.value));
const canSave = computed(() => topology.canSaveLayout(workspaceId.value));
const layoutNotice = computed(() => {
  const current = record.value;
  if (current === null || current.assets.length === 0) return null;
  if (current.totals.asset_count > TOPOLOGY_LAYOUT_LIMIT) {
    return `只读布局：${current.totals.asset_count} 个资产超过 ${TOPOLOGY_LAYOUT_LIMIT} 的编辑上限，已存储位置不会被修改。`;
  }
  return null;
});
const selectedAsset = computed(() => (
  assets.value.find(asset => asset.asset_id === record.value?.selectedAssetId) ?? null
));
const canPage = computed(() => {
  const current = record.value;
  return current !== null
    && !isLoading.value
    && !current.dirty
    && !current.saving;
});
const canFirst = computed(() => canPage.value && (record.value?.page?.cursor ?? null) !== null);
const canNext = computed(() => canPage.value && record.value?.page?.has_more === true);
const completenessText = computed(() => {
  const current = record.value;
  if (current === null) return '';
  if (current.graphComplete) {
    return `完整拓扑：${totalAssets.value} 个资产，${totalLinks.value} 条连接。`;
  }
  const parts = [`已显示 ${current.assets.length} / ${totalAssets.value} 个资产`];
  if (current.page?.has_more === true) {
    parts.push('未载入的资产不代表已删除');
  }
  if (!current.linksComplete) {
    parts.push(`本页 ${current.links.length} / ${totalLinks.value} 条连接，连接未完全载入（最多 2000 条）`);
  }
  return `${parts.join('；')}。`;
});

function setAssetQuery(assetId: string | null): void {
  const raw = route.query.asset;
  const current = typeof raw === 'string' ? raw : null;
  if (current === assetId && (raw === undefined || typeof raw === 'string')) return;
  pendingAsset = assetId;
  const query = { ...route.query };
  if (assetId === null) delete query.asset;
  else query.asset = assetId;
  void router.replace({ query }).catch(() => undefined).finally(() => {
    if (pendingAsset !== assetId) return;
    pendingAsset = undefined;
    applyQueryFromRoute();
  });
}

function applyQueryFromRoute(): void {
  const current = record.value;
  if (current === null || current.loadState !== 'ready') return;
  if (activeWorkspaceId !== workspaceId.value || pendingAsset !== undefined) return;
  const raw = route.query.asset;
  const assetId = typeof raw === 'string' && raw.length > 0 ? raw : null;
  if (raw !== undefined && assetId === null) {
    topology.clearSelection(workspaceId.value);
    deepLinkNotice.value = '资产参数无效。';
    return;
  }
  if (assetId === null) {
    if (current.selectedAssetId !== null) topology.clearSelection(workspaceId.value);
    deepLinkNotice.value = null;
    return;
  }
  if (current.assets.some(asset => asset.asset_id === assetId)) {
    topology.selectAsset(workspaceId.value, assetId);
    deepLinkNotice.value = null;
    return;
  }
  topology.clearSelection(workspaceId.value);
  deepLinkNotice.value = current.graphComplete
    ? 'URL 中的资产不在当前工作区。'
    : '该资产不在当前页面；未载入的资产不能从分页视图确认。';
}

function selectAsset(assetId: string | null): void {
  if (assetId === null) {
    clearSelection();
    return;
  }
  topology.selectAsset(workspaceId.value, assetId);
  deepLinkNotice.value = null;
  setAssetQuery(assetId);
}

function selectLink(linkId: string | null): void {
  if (linkId === null) {
    clearSelection();
    return;
  }
  topology.selectLink(workspaceId.value, linkId);
  deepLinkNotice.value = null;
  setAssetQuery(null);
}

function clearSelection(): void {
  topology.clearSelection(workspaceId.value);
  deepLinkNotice.value = null;
  setAssetQuery(null);
}

function refresh(): void {
  if (canPage.value) void topology.refresh(workspaceId.value);
}

function retryLoad(): void {
  if (record.value?.page === null || record.value?.page === undefined) {
    void topology.load(workspaceId.value);
  } else {
    void topology.refresh(workspaceId.value);
  }
}

function firstPage(): void {
  clearSelection();
  void topology.load(workspaceId.value);
}

function nextPage(): void {
  if (!canNext.value) return;
  clearSelection();
  void topology.nextPage(workspaceId.value);
}

function toggleEditing(): void {
  if (!layoutEditable.value) return;
  editing.value = !editing.value;
  if (!editing.value) void topology.saveLayout(workspaceId.value);
}

function saveLayout(): void {
  void topology.saveLayout(workspaceId.value);
}

function reloadPage(): void {
  window.location.reload();
}

function reloadLayout(): void {
  editing.value = false;
  void topology.reloadLayout(workspaceId.value);
}

watch(
  [workspaceId, () => auth.authenticated, () => auth.sessionGeneration],
  ([current]) => {
    const previous = activeWorkspaceId;
    if (previous !== null && previous !== current) topology.releaseWorkspace(previous);
    activeWorkspaceId = current;
    editing.value = false;
    deepLinkNotice.value = null;
    pendingAsset = undefined;
    if (current === '' || !auth.authenticated) return;
    const existing = topology.recordFor(current);
    if (existing === undefined || existing.loadState === 'idle') {
      void topology.load(current);
    }
  },
  { immediate: true, flush: 'sync' },
);

watch(
  [
    () => route.query.asset,
    () => record.value?.loadState,
    () => record.value?.assets.length,
    () => record.value?.selectedLinkId,
  ],
  () => applyQueryFromRoute(),
  { immediate: true, flush: 'post' },
);

watch(layoutEditable, editable => {
  if (!editable) editing.value = false;
});

onUnmounted(() => {
  if (activeWorkspaceId !== null) topology.releaseWorkspace(activeWorkspaceId);
  activeWorkspaceId = null;
});
</script>

<template>
  <div class="topology-view">
    <template v-if="record">
      <header class="toolbar">
        <div class="row">
          <button
            type="button"
            class="btn"
            :disabled="!canPage"
            @click="refresh"
          >刷新</button>
          <button
            v-if="layoutEditable && assets.length > 0"
            type="button"
            class="btn"
            :disabled="record.saving"
            @click="toggleEditing"
          >{{ editing ? '完成编辑' : '编辑布局' }}</button>
          <button
            v-if="layoutEditable && assets.length > 0 && !record.saveError && (record.dirty || record.saving)"
            type="button"
            class="btn primary"
            :disabled="!canSave"
            @click="saveLayout"
          >保存布局</button>
        </div>
        <div class="row">
          <button
            v-if="(record.page?.cursor ?? null) !== null"
            type="button"
            class="btn"
            :disabled="!canFirst"
            @click="firstPage"
          >第一页</button>
          <span>已显示 {{ assets.length }} / {{ totalAssets }} 个资产</span>
          <button type="button" class="btn" :disabled="!canNext" @click="nextPage">下一页</button>
        </div>
      </header>

      <p class="notice info" data-topology-summary>{{ completenessText }}</p>

      <p v-if="!record.graphComplete && assets.length > 0" class="notice warning" data-topology-partial>
        当前为分页视图，未载入的资产和连接不会显示为已删除。
      </p>

      <p v-if="layoutNotice" class="notice warning" data-layout-notice>{{ layoutNotice }}</p>

      <p
        v-if="record.saveError"
        class="notice danger"
        role="alert"
        :data-layout-conflict="record.saveError.kind === 'conflict' ? '' : undefined"
      >
        <span>{{ record.saveError.message }}</span>
        <RouterLink v-if="record.saveError.kind === 'missing'" :to="{ name: 'workspaces' }" class="link">
          返回工作区目录
        </RouterLink>
        <button v-else-if="record.saveError.kind === 'forbidden'" type="button" class="btn" @click="reloadPage">
          重新加载页面以更新权限
        </button>
        <button v-else-if="record.saveError.kind === 'retry' && canSave" type="button" class="btn" @click="saveLayout">
          重试保存
        </button>
        <button v-else type="button" class="btn" :disabled="isLoading" @click="reloadLayout">重新加载布局</button>
      </p>
      <p v-else-if="record.dirty && !record.saving && !auth.can('configure')" class="notice danger" role="alert">
        <span>当前权限无法保存本地调整，重新加载将恢复服务器布局。</span>
        <button type="button" class="btn" :disabled="isLoading" @click="reloadLayout">重新加载布局</button>
      </p>

      <p v-if="deepLinkNotice" class="notice info" data-asset-notice>
        <span>{{ deepLinkNotice }}</span>
        <button type="button" class="btn" @click="clearSelection">清除选择</button>
      </p>

      <p v-if="isLoading && record.page" class="notice info" role="status">正在加载页面…</p>

      <div v-if="isLoading && assets.length === 0" class="card panel" role="status">
        <p class="panel-title">正在加载拓扑…</p>
        <p class="panel-copy">正在读取资产、连接和布局位置。</p>
      </div>

      <div v-else-if="record.loadState === 'error'" class="card panel" role="alert">
        <p class="panel-title">无法加载拓扑</p>
        <p class="panel-copy">{{ record.error }}</p>
        <button v-if="!record.dirty" type="button" class="btn" @click="retryLoad">重试</button>
      </div>

      <div v-else-if="assets.length === 0" class="card panel" data-topology-empty>
        <p class="panel-title">{{ totalAssets === 0 ? '该工作区还没有资产' : '当前页没有资产' }}</p>
        <p class="panel-copy">
          {{ totalAssets === 0
            ? '添加受管设备会创建对应资产。未受管资产目前没有界面创建入口。'
            : '分页游标可能已越过末尾，或资产在读取后被删除。未载入的资产不代表已删除。' }}
        </p>
        <div class="row">
          <button v-if="totalAssets > 0" type="button" class="btn" @click="firstPage">回到第一页</button>
          <template v-else>
            <RouterLink :to="{ name: 'workspace-devices', params: { workspaceId } }" class="link">查看工作区设备</RouterLink>
          </template>
        </div>
      </div>

      <div v-else class="canvas-wrap">
        <div class="canvas-box">
          <TopologyCanvas
            :workspace-id="workspaceId"
            :record="record"
            :editing="editing"
            :layout-editable="layoutEditable"
            @select-asset="selectAsset"
            @select-link="selectLink"
            @clear-selection="clearSelection"
          />
        </div>
        <div class="status" data-topology-status aria-live="polite">
          <template v-if="selectedAsset">
            <strong>{{ selectedAsset.name }}</strong>
            <span>{{ ASSET_KIND_LABELS[selectedAsset.kind] }} · {{ selectedAsset.managed ? '受管设备' : '未受管资产' }}</span>
            <button type="button" class="btn" @click="clearSelection">取消选择</button>
          </template>
          <template v-else-if="record.selectedLinkId">
            <strong>连接已选择</strong>
            <span>声明或观察数据，非已验证状态</span>
            <button type="button" class="btn" @click="clearSelection">取消选择</button>
          </template>
          <span v-else>
            拖动画布平移，Ctrl/Command 滚轮缩放。手动连接不代表已验证状态。
          </span>
        </div>
      </div>
    </template>

    <div v-else class="card panel" role="status">
      <p class="panel-title">正在加载拓扑…</p>
    </div>
  </div>
</template>

<style scoped>
.topology-view {
  display: flex;
  flex-direction: column;
  gap: 8px;
  height: 100%;
  min-height: 0;
  overflow-y: auto;
  padding: var(--content-gap);
  padding-bottom: calc(var(--content-gap) + var(--bottom-bar-height, 0px));
}
.row {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}
.toolbar {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
  justify-content: space-between;
}
.btn {
  min-height: 32px;
  padding: 0 10px;
  border: 1px solid var(--color-border);
  border-radius: var(--border-radius-sm);
  background: var(--color-bg-input);
  color: var(--color-text-primary);
  font: inherit;
  font-size: 0.76rem;
  cursor: pointer;
}
.btn:disabled {
  opacity: 0.55;
  cursor: not-allowed;
}
.btn.primary {
  border-color: var(--color-accent);
  background: var(--color-accent);
  color: var(--color-text-inverse);
  font-weight: 600;
}
.notice {
  margin: 0;
  padding: 8px 10px;
  border-radius: var(--border-radius-sm);
  font-size: 0.74rem;
  line-height: 1.45;
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}
.notice.info { background: var(--color-accent-subtle); color: var(--color-text-secondary); }
.notice.warning { background: var(--color-warning-subtle); color: var(--color-warning); }
.notice.danger { background: var(--color-danger-subtle); color: var(--color-danger); }
.panel {
  display: flex;
  flex-direction: column;
  align-items: flex-start;
  gap: 8px;
  max-width: 560px;
  font-size: 0.8rem;
  color: var(--color-text-secondary);
}
.panel-title {
  margin: 0;
  font-size: 0.9rem;
  font-weight: 600;
  color: var(--color-text-primary);
}
.panel-copy {
  margin: 0;
  font-size: 0.76rem;
  line-height: 1.45;
  color: var(--color-text-muted);
}
.link {
  color: var(--color-accent);
  font-size: 0.78rem;
  font-weight: 500;
}
.canvas-wrap {
  display: flex;
  flex-direction: column;
  gap: 6px;
  flex: 1 1 320px;
  min-height: 320px;
  min-width: 0;
}
.canvas-box {
  position: relative;
  flex: 1 1 0;
  min-height: 0;
}
.status {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
  padding: 6px 8px;
  border: 1px solid var(--color-border-light);
  border-radius: var(--border-radius-sm);
  background: var(--color-bg-card);
  font-size: 0.72rem;
  color: var(--color-text-secondary);
}
</style>
