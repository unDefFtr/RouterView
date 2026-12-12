import { beforeEach, describe, expect, it, vi } from 'vitest';
import { flushPromises, mount } from '@vue/test-utils';
import type { VueWrapper } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { ApiError } from '@/api';
import ManagedDeviceAddView from './ManagedDeviceAddView.vue';
import { useDeviceRegistryStore } from '@/stores/deviceRegistry';
import { deferred } from '@/test/deferred';

const apiMocks = vi.hoisted(() => ({
  fetchServiceConfig: vi.fn(),
  listManagedDevices: vi.fn(),
  listWorkspaces: vi.fn(),
  fetchManagedDevice: vi.fn(),
  registerManagedDevice: vi.fn(),
  testManagedDeviceDraft: vi.fn(),
}));

const routerMocks = vi.hoisted(() => ({
  query: {} as Record<string, string | null | string[]>,
  replace: vi.fn(),
}));

vi.mock('@/api', async (importOriginal) => {
  const actual = await importOriginal<Record<string, unknown>>();
  return { ...actual, ...apiMocks };
});

vi.mock('vue-router', () => ({
  useRoute: () => ({ query: routerMocks.query }),
  useRouter: () => ({ replace: routerMocks.replace }),
  RouterLink: {
    props: ['to'],
    template: '<a class="router-link" :data-name="to && to.name"><slot /></a>',
  },
}));

function serviceFixture(overrides: Record<string, unknown> = {}) {
  return {
    revision: 4,
    probe_interval_secs: 60,
    db_raw_retention_days: 7,
    db_total_retention_days: 90,
    latency_good_ms: 30,
    latency_poor_ms: 100,
    theme: 'system',
    allow_insecure_router_http: false,
    ...overrides,
  };
}

function createdDevice(deviceId = 'device-created') {
  return {
    device_id: deviceId,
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

async function mountAdd() {
  const pinia = createPinia();
  setActivePinia(pinia);
  const wrapper = mount(ManagedDeviceAddView, {
    global: { plugins: [pinia], stubs: { FeatherIcon: true } },
  });
  await flushPromises();
  return { wrapper, registry: useDeviceRegistryStore() };
}

async function fillValidDraft(wrapper: VueWrapper) {
  await wrapper.get('#add-device-host').setValue('192.168.88.1');
  await wrapper.get('#add-device-username').setValue('admin');
  await wrapper.get('#add-device-password').setValue('router-secret');
}

const testButton = (wrapper: VueWrapper) =>
  wrapper.get('.add-actions button[type="button"]');
const submitButton = (wrapper: VueWrapper) =>
  wrapper.get('button[type="submit"]');

describe('ManagedDeviceAddView', () => {
  beforeEach(() => {
    routerMocks.query = {};
    apiMocks.fetchServiceConfig.mockReset();
    apiMocks.listManagedDevices.mockReset();
    apiMocks.listWorkspaces.mockReset();
    apiMocks.listWorkspaces.mockResolvedValue([]);
    apiMocks.fetchManagedDevice.mockReset();
    apiMocks.registerManagedDevice.mockReset();
    apiMocks.testManagedDeviceDraft.mockReset();
    routerMocks.replace.mockReset();
    apiMocks.fetchServiceConfig.mockResolvedValue(serviceFixture());
    apiMocks.listManagedDevices.mockResolvedValue([]);
    apiMocks.testManagedDeviceDraft.mockResolvedValue({ success: true, model: 'RB5009' });
  });

  it('keeps the draft unusable until every required field is valid', async () => {
    const { wrapper } = await mountAdd();

    expect(testButton(wrapper).attributes('disabled')).toBeDefined();
    expect(submitButton(wrapper).attributes('disabled')).toBeDefined();

    await fillValidDraft(wrapper);
    expect(testButton(wrapper).attributes('disabled')).toBeUndefined();
    expect(submitButton(wrapper).attributes('disabled')).toBeDefined();

    await wrapper.get('#add-device-port').setValue('70000');
    expect(testButton(wrapper).attributes('disabled')).toBeDefined();
    expect(apiMocks.registerManagedDevice).not.toHaveBeenCalled();
  });

  it('requires a successful test of the exact current draft', async () => {
    const { wrapper } = await mountAdd();
    await fillValidDraft(wrapper);

    await testButton(wrapper).trigger('click');
    await flushPromises();

    expect(apiMocks.testManagedDeviceDraft).toHaveBeenCalledWith(
      expect.objectContaining({
        router_host: '192.168.88.1',
        router_username: 'admin',
        router_password: 'router-secret',
        router_scheme: 'https',
        accept_invalid_certs: false,
      }),
      expect.any(AbortSignal),
    );
    expect(wrapper.text()).toContain('连接成功');
    expect(submitButton(wrapper).attributes('disabled')).toBeUndefined();

    await wrapper.get('#add-device-host').setValue(' 192.168.88.1 ');
    expect(submitButton(wrapper).attributes('disabled')).toBeUndefined();
    await wrapper.get('#add-device-host').setValue('192.168.88.2');
    expect(submitButton(wrapper).attributes('disabled')).toBeDefined();
    expect(wrapper.find('.test-result').exists()).toBe(false);
  });

  it('registers the canonical draft and opens the created device', async () => {
    apiMocks.registerManagedDevice.mockResolvedValue(createdDevice());
    apiMocks.listManagedDevices.mockResolvedValue([createdDevice()]);
    const { wrapper, registry } = await mountAdd();
    await wrapper.get('#add-device-name').setValue('  Branch A  ');
    await fillValidDraft(wrapper);
    await wrapper.get('#add-device-poll').setValue('7');
    await testButton(wrapper).trigger('click');
    await flushPromises();

    await submitButton(wrapper).trigger('click');
    await wrapper.get('form').trigger('submit');
    await flushPromises();

    expect(apiMocks.registerManagedDevice).toHaveBeenCalledTimes(1);
    const payload = apiMocks.registerManagedDevice.mock.calls[0][0] as Record<string, unknown>;
    expect(payload).toEqual({
      router_type: 'routeros',
      router_host: '192.168.88.1',
      router_port: 443,
      router_scheme: 'https',
      router_username: 'admin',
      router_password: 'router-secret',
      accept_invalid_certs: false,
      poll_interval_secs: 7,
      display_name: 'Branch A',
    });
    for (const forbidden of ['hardware_identity', 'endpoint', 'router_id', 'device_id']) {
      expect(payload).not.toHaveProperty(forbidden);
    }
    expect(apiMocks.listManagedDevices).toHaveBeenCalledTimes(1);
    expect(registry.selectedDeviceId).toBe('device-created');
    expect(routerMocks.replace).toHaveBeenCalledWith({
      name: 'device-dashboard',
      params: { deviceId: 'device-created' },
    });
    expect((wrapper.get('#add-device-password').element as HTMLInputElement).value).toBe('');
  });

  it('preserves an explicit workspace selection during registration', async () => {
    routerMocks.query = { workspace: 'workspace-a' };
    apiMocks.listWorkspaces.mockResolvedValue([{ workspace_id: 'workspace-a', name: 'North',
      description: null, revision: 1, device_count: 0, asset_count: 0, created_at_ms: 0, updated_at_ms: 0 }]);
    apiMocks.registerManagedDevice.mockResolvedValue(createdDevice());
    apiMocks.listManagedDevices.mockResolvedValue([createdDevice()]);
    const { wrapper } = await mountAdd();
    await fillValidDraft(wrapper);
    await testButton(wrapper).trigger('click');
    await flushPromises();
    await wrapper.get('form').trigger('submit');
    await flushPromises();
    expect(apiMocks.registerManagedDevice.mock.calls[0]?.[0].workspace_id).toBe('workspace-a');
    expect(routerMocks.replace).toHaveBeenCalledWith({
      name: 'device-dashboard', params: { deviceId: 'device-created' },
    });
  });

  it.each([null, ['workspace-a', 'workspace-b'], 'missing-workspace', ''].map(workspace => ({ workspace })))(
    'does not fall back to implicit registration for an invalid explicit query $workspace',
    async ({ workspace }) => {
      routerMocks.query = { workspace };
      const { wrapper } = await mountAdd();
      await fillValidDraft(wrapper);
      await testButton(wrapper).trigger('click');
      await flushPromises();
      await wrapper.get('form').trigger('submit');
      await flushPromises();
      expect(submitButton(wrapper).attributes('disabled')).toBeDefined();
      expect(apiMocks.registerManagedDevice).not.toHaveBeenCalled();
    },
  );

  it('navigates even when the directory refresh fails', async () => {
    apiMocks.registerManagedDevice.mockResolvedValue(createdDevice());
    apiMocks.listManagedDevices.mockRejectedValue(new Error('list unavailable'));
    const { wrapper } = await mountAdd();
    await fillValidDraft(wrapper);
    await testButton(wrapper).trigger('click');
    await flushPromises();

    await submitButton(wrapper).trigger('click');
    await wrapper.get('form').trigger('submit');
    await flushPromises();

    expect(routerMocks.replace).toHaveBeenCalledWith({
      name: 'device-dashboard',
      params: { deviceId: 'device-created' },
    });
  });

  it('shows the API error, keeps the form usable and clears the password', async () => {
    apiMocks.registerManagedDevice.mockRejectedValue(new ApiError(409, {
      code: 'device_conflict',
      message: '该设备已存在',
      fields: {},
      request_id: 'request-1',
    }));
    const { wrapper } = await mountAdd();
    await fillValidDraft(wrapper);
    await testButton(wrapper).trigger('click');
    await flushPromises();

    await submitButton(wrapper).trigger('click');
    await wrapper.get('form').trigger('submit');
    await flushPromises();

    expect(wrapper.get('[role="alert"]').text()).toContain('该设备已存在');
    expect((wrapper.get('#add-device-password').element as HTMLInputElement).value).toBe('');
    expect(submitButton(wrapper).attributes('disabled')).toBeDefined();
    expect(wrapper.get('#add-device-host').attributes('disabled')).toBeUndefined();
    expect(routerMocks.replace).not.toHaveBeenCalled();
  });

  it('suppresses duplicate submits while the first one is pending', async () => {
    const pending = deferred<ReturnType<typeof createdDevice>>();
    apiMocks.registerManagedDevice.mockReturnValue(pending.promise);
    const { wrapper } = await mountAdd();
    await fillValidDraft(wrapper);
    await testButton(wrapper).trigger('click');
    await flushPromises();

    await submitButton(wrapper).trigger('click');
    await wrapper.get('form').trigger('submit');
    await wrapper.get('form').trigger('submit');
    await flushPromises();

    expect(apiMocks.registerManagedDevice).toHaveBeenCalledTimes(1);

    pending.resolve(createdDevice());
    await flushPromises();
  });

  it('keeps plain HTTP disabled when the deployment policy forbids it', async () => {
    const { wrapper } = await mountAdd();

    expect(wrapper.get('#add-device-scheme option[value="http"]').attributes('disabled'))
      .toBeDefined();
    expect(wrapper.text()).toContain('部署策略已禁用明文 RouterOS HTTP');
  });

  it('enables plain HTTP when the deployment policy allows it', async () => {
    apiMocks.fetchServiceConfig.mockResolvedValue(
      serviceFixture({ allow_insecure_router_http: true }),
    );
    const { wrapper } = await mountAdd();

    expect(wrapper.get('#add-device-scheme option[value="http"]').attributes('disabled'))
      .toBeUndefined();
  });

  it('falls back to HTTPS-only when the deployment policy cannot be read', async () => {
    apiMocks.fetchServiceConfig.mockRejectedValue(new Error('unavailable'));
    const { wrapper } = await mountAdd();

    expect(wrapper.text()).toContain('无法读取部署策略，仅允许 HTTPS');
    expect(wrapper.get('#add-device-scheme option[value="http"]').attributes('disabled'))
      .toBeDefined();
  });
});
