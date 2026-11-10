import { beforeEach, describe, expect, it, vi } from 'vitest';
import { defineComponent } from 'vue';
import { flushPromises, mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { RouterView, createMemoryHistory, createRouter } from 'vue-router';
import ManagedDeviceAddView from './ManagedDeviceAddView.vue';
import type { WorkspaceSummary } from '@/api';

const apiMocks = vi.hoisted(() => ({
  fetchServiceConfig: vi.fn(),
  listManagedDevices: vi.fn(),
  listWorkspaces: vi.fn(),
  fetchManagedDevice: vi.fn(),
  registerManagedDevice: vi.fn(),
  testManagedDeviceDraft: vi.fn(),
}));

vi.mock('@/api', async (importOriginal) => {
  const actual = await importOriginal<Record<string, unknown>>();
  return { ...actual, ...apiMocks };
});

function workspace(workspaceId: string): WorkspaceSummary {
  return {
    workspace_id: workspaceId,
    name: workspaceId === 'workspace-a' ? 'North' : 'South',
    description: null,
    revision: 1,
    device_count: 0,
    asset_count: 0,
    created_at_ms: 0,
    updated_at_ms: 0,
  };
}

function device() {
  return {
    device_id: 'device-created',
    display_name: null,
    lifecycle: 'managed',
    hardware_identity: null,
    configured: true,
    onboarding_complete: false,
    config_revision: 0,
    poll_interval_secs: 3,
    deleted_at_ms: null,
    workspace_id: 'workspace-a',
    asset_id: null,
    readiness: null,
  };
}

function createTestRouter() {
  return createRouter({
    history: createMemoryHistory(),
    routes: [
      {
        path: '/managed-devices/new',
        name: 'managed-device-add',
        component: ManagedDeviceAddView,
      },
      {
        path: '/workspaces/:workspaceId',
        name: 'workspace-devices',
        component: { template: '<div />' },
      },
      {
        path: '/managed-devices/:deviceId/dashboard',
        name: 'device-dashboard',
        component: { template: '<div />' },
      },
      {
        path: '/managed-devices',
        name: 'managed-devices',
        component: { template: '<div />' },
      },
    ],
  });
}

const Host = defineComponent({
  components: { RouterView },
  template: '<RouterView />',
});

async function mountAt(path: string) {
  const pinia = createPinia();
  setActivePinia(pinia);
  const router = createTestRouter();
  await router.push(path);
  await router.isReady();
  const wrapper = mount(Host, {
    global: { plugins: [pinia, router], stubs: { FeatherIcon: true } },
  });
  await flushPromises();
  return { wrapper, router };
}

async function settleNavigation(): Promise<void> {
  await flushPromises();
  await flushPromises();
}

async function fillAndSubmit(wrapper: Awaited<ReturnType<typeof mountAt>>['wrapper']) {
  await wrapper.get('#add-device-host').setValue('192.168.88.1');
  await wrapper.get('#add-device-username').setValue('admin');
  await wrapper.get('#add-device-password').setValue('router-secret');
  await wrapper.get('.add-actions button[type="button"]').trigger('click');
  await flushPromises();
  await wrapper.get('form').trigger('submit');
  await flushPromises();
}

describe('ManagedDeviceAddView registration destination history', () => {
  beforeEach(() => {
    for (const mock of Object.values(apiMocks)) mock.mockReset();
    apiMocks.fetchServiceConfig.mockResolvedValue({
      revision: 0,
      probe_interval_secs: 60,
      db_raw_retention_days: 7,
      db_total_retention_days: 90,
      latency_good_ms: 30,
      latency_poor_ms: 100,
      theme: 'system',
      allow_insecure_router_http: false,
    });
    apiMocks.listWorkspaces.mockResolvedValue([workspace('workspace-a'), workspace('workspace-b')]);
    apiMocks.listManagedDevices.mockResolvedValue([]);
    apiMocks.testManagedDeviceDraft.mockResolvedValue({ success: true, model: 'RB5009' });
    apiMocks.registerManagedDevice.mockResolvedValue(device());
  });

  it('reapplies an earlier query destination after back navigation and submits it', async () => {
    const { wrapper, router } = await mountAt('/managed-devices/new?workspace=workspace-a');
    expect((wrapper.get('#add-device-workspace').element as HTMLSelectElement).value)
      .toBe('workspace-a');

    await router.push('/managed-devices/new?workspace=workspace-b');
    await settleNavigation();
    expect((wrapper.get('#add-device-workspace').element as HTMLSelectElement).value)
      .toBe('workspace-b');

    router.go(-1);
    await settleNavigation();
    expect(router.currentRoute.value.query.workspace).toBe('workspace-a');
    expect((wrapper.get('#add-device-workspace').element as HTMLSelectElement).value)
      .toBe('workspace-a');

    await fillAndSubmit(wrapper);
    const payload = apiMocks.registerManagedDevice.mock.calls[0]?.[0] as Record<string, unknown>;
    expect(payload.workspace_id).toBe('workspace-a');
    expect(router.currentRoute.value.name).toBe('device-dashboard');
  });

  it('keeps a manual selection when the route query has not changed', async () => {
    const { wrapper } = await mountAt('/managed-devices/new?workspace=workspace-a');
    await wrapper.get('#add-device-workspace').setValue('workspace-b');
    await settleNavigation();
    expect((wrapper.get('#add-device-workspace').element as HTMLSelectElement).value)
      .toBe('workspace-b');
  });

  it('normalizes a repeated query as invalid without falling back to implicit resolution', async () => {
    const { wrapper, router } = await mountAt('/managed-devices/new?workspace=workspace-a');
    await router.push('/managed-devices/new?workspace=workspace-a&workspace=workspace-b');
    await settleNavigation();
    expect((wrapper.get('#add-device-workspace').element as HTMLSelectElement).value).toBe('');
    expect(wrapper.get('button[type="submit"]').attributes('disabled')).toBeDefined();
  });
});
