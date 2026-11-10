import { beforeEach, describe, expect, it, vi } from 'vitest';
import { flushPromises, mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { ApiError, type ManagedDeviceSummary } from '@/api';
import ManagedDevicesView from './ManagedDevicesView.vue';
import { useAuthStore } from '@/stores/auth';
import { useDeviceRegistryStore } from '@/stores/deviceRegistry';
import { deferred } from '@/test/deferred';

const apiMocks = vi.hoisted(() => ({
  listManagedDevices: vi.fn(),
  fetchManagedDevice: vi.fn(),
  testManagedDeviceSaved: vi.fn(),
  deleteManagedDevice: vi.fn(),
}));

vi.mock('@/api', async (importOriginal) => {
  const actual = await importOriginal<Record<string, unknown>>();
  return { ...actual, ...apiMocks };
});

vi.mock('vue-router', () => ({
  useRoute: () => ({ name: 'managed-devices', meta: {}, params: {} }),
  useRouter: () => ({ push: vi.fn(), replace: vi.fn() }),
  RouterLink: {
    props: ['to'],
    template: '<a class="router-link" :data-name="to && to.name"><slot /></a>',
  },
}));

function managedDevice(
  deviceId: string,
  overrides: Partial<ManagedDeviceSummary> = {},
): ManagedDeviceSummary {
  return {
    device_id: deviceId,
    display_name: null,
    lifecycle: 'managed',
    hardware_identity: null,
    configured: true,
    onboarding_complete: true,
    config_revision: 0,
    poll_interval_secs: 3,
    deleted_at_ms: null,
    workspace_id: 'workspace-a',
    asset_id: null,
    readiness: {
      state: 'ready',
      reason: 'ready',
      fresh: true,
      router_connected: true,
      consecutive_failures: 0,
      last_successful_poll: null,
      stale_after_secs: 15,
      last_error: null,
    },
    ...overrides,
  };
}

function authenticate(capabilities: string[] = [
  'read',
  'configure',
  'manage_devices',
  'manage_sessions',
]): void {
  const auth = useAuthStore();
  auth.state = 'authenticated';
  auth.user = {
    username: 'admin',
    display_name: 'Local administrator',
    role: 'admin',
    session_kind: 'standard',
    auth_method: 'password',
    provider_name: null,
    capabilities: capabilities as never,
  };
}

async function mountView(
  options: { capabilities?: string[]; attachToBody?: boolean } = {},
) {
  const pinia = createPinia();
  setActivePinia(pinia);
  authenticate(options.capabilities);
  const wrapper = mount(ManagedDevicesView, {
    attachTo: options.attachToBody ? document.body : undefined,
    global: { plugins: [pinia], stubs: { FeatherIcon: true } },
  });
  await flushPromises();
  return { wrapper, registry: useDeviceRegistryStore() };
}

function rowButton(
  wrapper: ReturnType<typeof mount>,
  rowIndex: number,
  label: string,
) {
  const row = wrapper.findAll('.device-row')[rowIndex];
  const button = row.findAll('button').find(candidate => candidate.text() === label);
  if (!button) throw new Error(`missing ${label} button in row ${rowIndex}`);
  return button;
}

describe('ManagedDevicesView', () => {
  beforeEach(() => {
    apiMocks.listManagedDevices.mockReset();
    apiMocks.fetchManagedDevice.mockReset();
    apiMocks.testManagedDeviceSaved.mockReset();
    apiMocks.deleteManagedDevice.mockReset();
    apiMocks.listManagedDevices.mockResolvedValue([]);
  });

  it('offers the add-device path in an empty installation', async () => {
    const { wrapper } = await mountView();

    expect(wrapper.text()).toContain('尚未添加受管设备');
    expect(wrapper.find('.router-link[data-name="managed-device-add"]').exists()).toBe(true);
  });

  it('asks a viewer to contact an administrator instead of adding devices', async () => {
    const { wrapper } = await mountView({ capabilities: ['read'] });

    expect(wrapper.text()).toContain('尚未添加受管设备');
    expect(wrapper.text()).toContain('请联系管理员添加受管设备');
    expect(wrapper.find('.router-link[data-name="managed-device-add"]').exists()).toBe(false);
  });

  it('lists every device with its readiness and onboarding state', async () => {
    apiMocks.listManagedDevices.mockResolvedValue([
      managedDevice('device-aaaaaaaa', { display_name: ' Branch A ' }),
      managedDevice('device-bbbbbbbb', {
        onboarding_complete: false,
        readiness: {
          state: 'starting',
          reason: 'starting',
          fresh: false,
          router_connected: false,
          consecutive_failures: 0,
          last_successful_poll: null,
          stale_after_secs: 15,
          last_error: null,
        },
      }),
    ]);
    const { wrapper } = await mountView();

    const rows = wrapper.findAll('.device-row');
    expect(rows).toHaveLength(2);
    expect(rows[0].text()).toContain('Branch A');
    expect(rows[0].text()).toContain('在线');
    expect(rows[1].text()).toContain('未命名设备');
    expect(rows[1].text()).toContain('待完成初始配置');
    expect(rows[1].text()).toContain('启动中');
    expect(rows[0].get('.device-id').attributes('title')).toBe('device-aaaaaaaa');
    expect(wrapper.text()).toContain('请选择一台受管设备以查看实时数据。');
  });

  it('shows test success and failure in their own rows', async () => {
    apiMocks.listManagedDevices.mockResolvedValue([
      managedDevice('device-aaaaaaaa'),
      managedDevice('device-bbbbbbbb'),
    ]);
    apiMocks.testManagedDeviceSaved
      .mockResolvedValueOnce({ success: true, model: 'RB5009', version: '7.15' })
      .mockResolvedValueOnce({ success: false, error: 'timeout' });
    const { wrapper } = await mountView();

    await rowButton(wrapper, 0, '测试连接').trigger('click');
    await flushPromises();

    expect(apiMocks.testManagedDeviceSaved).toHaveBeenCalledWith(
      'device-aaaaaaaa',
      expect.any(AbortSignal),
    );
    expect(wrapper.findAll('.device-row')[0].text()).toContain('连接成功 — RB5009 7.15');

    await rowButton(wrapper, 1, '测试连接').trigger('click');
    await flushPromises();

    expect(wrapper.findAll('.device-row')[1].text()).toContain('连接失败：timeout');
    expect(wrapper.findAll('.device-row')[0].text()).not.toContain('timeout');
  });

  it('deletes only after inline confirmation and never promotes the survivor', async () => {
    apiMocks.listManagedDevices.mockResolvedValue([
      managedDevice('device-aaaaaaaa'),
      managedDevice('device-bbbbbbbb'),
    ]);
    apiMocks.deleteManagedDevice.mockResolvedValue(undefined);
    const { wrapper, registry } = await mountView();
    expect(registry.selectDevice('device-aaaaaaaa')).toBe(true);
    await flushPromises();

    await wrapper.get('[data-delete-device="device-aaaaaaaa"]').trigger('click');
    await flushPromises();
    expect(wrapper.get('[role="alertdialog"]').text()).toContain('历史流量会保留');
    expect(apiMocks.deleteManagedDevice).not.toHaveBeenCalled();

    await wrapper.get('[role="alertdialog"] button').trigger('click');
    await flushPromises();
    expect(wrapper.find('[role="alertdialog"]').exists()).toBe(false);
    expect(apiMocks.deleteManagedDevice).not.toHaveBeenCalled();

    await wrapper.get('[data-delete-device="device-aaaaaaaa"]').trigger('click');
    await flushPromises();
    await wrapper.get('[data-confirm-delete]').trigger('click');
    await flushPromises();

    expect(apiMocks.deleteManagedDevice).toHaveBeenCalledWith('device-aaaaaaaa');
    expect(registry.devices.map(device => device.device_id)).toEqual(['device-bbbbbbbb']);
    expect(registry.selectedDeviceId).toBeNull();
    expect(registry.removalNotice).toBe('已删除受管设备。历史流量仍可查询。');
    expect(wrapper.text()).toContain('已删除一台设备；剩余设备不会自动选中，请手动选择。');
    expect(wrapper.text()).toContain('已删除受管设备。历史流量仍可查询。');
  });

  it('reports a drain failure and keeps the device listed', async () => {
    apiMocks.listManagedDevices.mockResolvedValue([managedDevice('device-aaaaaaaa')]);
    apiMocks.deleteManagedDevice.mockRejectedValueOnce(new ApiError(503, {
      code: 'device_drain_failed',
      message: '设备运行时尚未停止，请重试删除。',
      fields: {},
      request_id: 'request-1',
    }));
    const { wrapper, registry } = await mountView();
    expect(apiMocks.listManagedDevices).toHaveBeenCalledTimes(1);

    await wrapper.get('[data-delete-device="device-aaaaaaaa"]').trigger('click');
    await flushPromises();
    await wrapper.get('[data-confirm-delete]').trigger('click');
    await flushPromises();

    expect(wrapper.text()).toContain('设备运行时尚未停止，请重试删除。');
    expect(registry.devices.map(device => device.device_id)).toEqual(['device-aaaaaaaa']);
    expect(apiMocks.listManagedDevices).toHaveBeenCalledTimes(2);
  });

  it('retries a failed directory load', async () => {
    apiMocks.listManagedDevices
      .mockRejectedValueOnce(new Error('network down'))
      .mockResolvedValue([managedDevice('device-aaaaaaaa')]);
    const { wrapper } = await mountView();

    expect(wrapper.get('[role="alert"]').text()).toContain('设备列表加载失败');

    await wrapper.get('[role="alert"] button').trigger('click');
    await flushPromises();

    expect(wrapper.findAll('.device-row')).toHaveLength(1);
  });

  it('runs unrelated per-device actions independently', async () => {
    apiMocks.listManagedDevices.mockResolvedValue([
      managedDevice('device-aaaaaaaa'),
      managedDevice('device-bbbbbbbb'),
    ]);
    const pendingTest = deferred<{ success: boolean; error?: string }>();
    apiMocks.testManagedDeviceSaved.mockReturnValueOnce(pendingTest.promise);
    apiMocks.deleteManagedDevice.mockResolvedValue(undefined);
    const { wrapper, registry } = await mountView();

    await rowButton(wrapper, 0, '测试连接').trigger('click');
    await flushPromises();

    await wrapper.get('[data-delete-device="device-bbbbbbbb"]').trigger('click');
    await flushPromises();
    await wrapper.get('[data-confirm-delete]').trigger('click');
    await flushPromises();

    expect(apiMocks.deleteManagedDevice).toHaveBeenCalledWith('device-bbbbbbbb');
    expect(registry.devices.map(device => device.device_id)).toEqual(['device-aaaaaaaa']);

    pendingTest.resolve({ success: false, error: 'unreachable' });
    await flushPromises();

    expect(wrapper.findAll('.device-row')[0].text()).toContain('连接失败：unreachable');
  });

  it('moves focus to the confirmation and returns it to the trigger on cancel', async () => {
    apiMocks.listManagedDevices.mockResolvedValue([managedDevice('device-aaaaaaaa')]);
    const { wrapper } = await mountView({ attachToBody: true });

    await wrapper.get('[data-delete-device="device-aaaaaaaa"]').trigger('click');
    await flushPromises();
    expect(document.activeElement?.hasAttribute('data-confirm-delete')).toBe(true);

    await wrapper.get('[role="alertdialog"]').trigger('keydown', { key: 'Escape' });
    await flushPromises();

    expect(wrapper.find('[role="alertdialog"]').exists()).toBe(false);
    expect(document.activeElement?.getAttribute('data-delete-device')).toBe('device-aaaaaaaa');
  });
});
