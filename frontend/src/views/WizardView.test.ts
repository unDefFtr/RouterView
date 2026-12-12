import { beforeEach, describe, expect, it, vi } from 'vitest';
import { flushPromises, mount } from '@vue/test-utils';
import type { VueWrapper } from '@vue/test-utils';
import { createPinia } from 'pinia';
import { nextTick } from 'vue';
import type { ConnectionTestResult } from '@/api';
import WizardView from './WizardView.vue';
import { deferred } from '@/test/deferred';

const mocks = vi.hoisted(() => {
  class TestApiError extends Error {
    constructor(readonly status: number) {
      super(`HTTP ${status}`);
    }
  }
  return {
    ApiError: TestApiError,
    replace: vi.fn(),
    testManagedDeviceDraft: vi.fn(),
    registerManagedDevice: vi.fn(),
    updateManagedDeviceConfig: vi.fn(),
    updateServiceConfig: vi.fn(),
    fetchServiceConfig: vi.fn(),
    fetchManagedDeviceConfig: vi.fn(),
    listManagedDevices: vi.fn(),
    invalidateQueuedManagedDeviceConfig: vi.fn(),
  };
});

vi.mock('vue-router', () => ({
  useRouter: () => ({ replace: mocks.replace }),
}));

vi.mock('@/api', () => ({
  ApiError: mocks.ApiError,
  testManagedDeviceDraft: mocks.testManagedDeviceDraft,
  registerManagedDevice: mocks.registerManagedDevice,
  updateManagedDeviceConfig: mocks.updateManagedDeviceConfig,
  updateServiceConfig: mocks.updateServiceConfig,
  fetchServiceConfig: mocks.fetchServiceConfig,
  fetchManagedDeviceConfig: mocks.fetchManagedDeviceConfig,
  listManagedDevices: mocks.listManagedDevices,
  invalidateQueuedManagedDeviceConfig: mocks.invalidateQueuedManagedDeviceConfig,
}));

function serviceFixture(overrides: Record<string, unknown> = {}): Record<string, unknown> {
  return {
    revision: 1,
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

function deviceConfigFixture(overrides: Record<string, unknown> = {}): Record<string, unknown> {
  return {
    device_id: 'device-a',
    display_name: null,
    revision: 4,
    router_type: 'routeros',
    router_host: '192.168.88.1',
    router_port: 443,
    router_scheme: 'https',
    router_username: 'admin',
    password_set: true,
    accept_invalid_certs: false,
    poll_interval_secs: 3,
    onboarding_state: 'pending',
    wizard_completed: false,
    allow_insecure_router_http: false,
    ...overrides,
  };
}

function deviceSummaryFixture(overrides: Record<string, unknown> = {}): Record<string, unknown> {
  return {
    device_id: 'device-a',
    display_name: null,
    lifecycle: 'managed',
    hardware_identity: null,
    configured: true,
    onboarding_complete: false,
    config_revision: 4,
    poll_interval_secs: 3,
    deleted_at_ms: null,
    workspace_id: 'workspace-a',
    asset_id: null,
    readiness: null,
    ...overrides,
  };
}

function mountView(attachTo?: HTMLElement) {
  return mount(WizardView, {
    attachTo,
    global: {
      plugins: [createPinia()],
      stubs: { FeatherIcon: true },
    },
  });
}

async function verifyConnection(wrapper: VueWrapper) {
  await wrapper.get('#wizard-router-password').setValue('router-secret');
  await wrapper.get('button.btn-test').trigger('click');
  await flushPromises();
}

async function advanceToSummary(wrapper: VueWrapper) {
  await verifyConnection(wrapper);
  await wrapper.get('button.btn-primary').trigger('click');
  await wrapper.get('button.btn-primary').trigger('click');
}

describe('WizardView', () => {
  beforeEach(() => {
    for (const mock of Object.values(mocks)) {
      if (typeof mock === 'function' && 'mockReset' in mock) mock.mockReset();
    }
    mocks.fetchServiceConfig.mockResolvedValue(serviceFixture());
    mocks.listManagedDevices.mockResolvedValue([]);
    mocks.testManagedDeviceDraft.mockResolvedValue({
      success: true,
      model: 'RB5009',
      version: '7.20',
    });
    mocks.updateServiceConfig.mockResolvedValue({
      saved: [],
      requires_restart: [],
      revision: 2,
    });
    mocks.registerManagedDevice.mockResolvedValue(deviceSummaryFixture({
      device_id: 'device-new',
      config_revision: 0,
    }));
    mocks.updateManagedDeviceConfig.mockResolvedValue({
      saved: [],
      requires_restart: [],
      revision: 5,
    });
  });

  it('does not expose a default form until current configuration loads', async () => {
    let resolveService!: (value: Record<string, unknown>) => void;
    mocks.fetchServiceConfig.mockImplementationOnce(() => new Promise(resolve => {
      resolveService = resolve;
    }));

    const wrapper = mountView();

    expect(wrapper.text()).toContain('正在加载当前配置');
    expect(wrapper.find('#wizard-router-host').exists()).toBe(false);

    resolveService(serviceFixture());
    await flushPromises();

    expect(wrapper.find('#wizard-router-host').exists()).toBe(true);
    expect(wrapper.find('.config-state').exists()).toBe(false);
    expect(mocks.listManagedDevices).toHaveBeenCalledOnce();
  });

  it('shows a retry-only error state when configuration loading fails', async () => {
    mocks.fetchServiceConfig
      .mockRejectedValueOnce(new Error('configuration unavailable'))
      .mockResolvedValueOnce(serviceFixture());
    mocks.listManagedDevices.mockResolvedValue([deviceSummaryFixture()]);
    mocks.fetchManagedDeviceConfig.mockResolvedValue(
      deviceConfigFixture({ router_host: '10.0.0.1' }),
    );
    const wrapper = mountView();
    await flushPromises();

    expect(wrapper.get('.config-state.error').text()).toContain('configuration unavailable');
    expect(wrapper.find('#wizard-router-host').exists()).toBe(false);

    await wrapper.get('.config-state button').trigger('click');
    await flushPromises();

    expect((wrapper.get('#wizard-router-host').element as HTMLInputElement).value).toBe('10.0.0.1');
    expect(mocks.fetchServiceConfig).toHaveBeenCalledTimes(2);
  });

  it('hydrates all preferences and disables HTTP when deployment policy forbids it', async () => {
    mocks.fetchServiceConfig.mockResolvedValue(serviceFixture({
      probe_interval_secs: 120,
      db_raw_retention_days: 14,
      db_total_retention_days: 180,
      theme: 'dark',
    }));
    mocks.listManagedDevices.mockResolvedValue([deviceSummaryFixture()]);
    mocks.fetchManagedDeviceConfig.mockResolvedValue(
      deviceConfigFixture({ poll_interval_secs: 8 }),
    );
    const wrapper = mountView();
    await flushPromises();

    expect(wrapper.get('#wizard-router-scheme option[value="http"]').attributes('disabled'))
      .toBeDefined();
    expect(wrapper.text()).toContain('部署策略已禁用明文 RouterOS HTTP');

    await verifyConnection(wrapper);
    await wrapper.get('button.btn-primary').trigger('click');

    expect((wrapper.get('#wizard-poll-interval').element as HTMLInputElement).value).toBe('8');
    expect((wrapper.get('#wizard-probe-interval').element as HTMLInputElement).value).toBe('120');
    expect((wrapper.get('#wizard-raw-retention').element as HTMLInputElement).value).toBe('14');
    expect((wrapper.get('#wizard-total-retention').element as HTMLInputElement).value).toBe('180');
  });

  it('does not accept a successful result for connection fields changed in flight', async () => {
    const first = deferred<ConnectionTestResult>();
    mocks.testManagedDeviceDraft.mockReturnValueOnce(first.promise);
    const wrapper = mountView();
    await flushPromises();
    await wrapper.get('#wizard-router-password').setValue('router-secret');

    const nextButton = () => wrapper.get('button.btn-primary');
    expect(nextButton().attributes('disabled')).toBeDefined();

    await wrapper.get('button.btn-test').trigger('click');
    const firstSignal = mocks.testManagedDeviceDraft.mock.calls[0][1] as AbortSignal;
    await wrapper.get('#wizard-router-host').setValue('192.168.88.2');
    expect(firstSignal.aborted).toBe(true);
    await wrapper.get('#wizard-router-host').setValue('192.168.88.1');
    first.resolve({ success: true, model: 'RB5009', version: '7.20' });
    await flushPromises();

    expect(wrapper.find('.test-result').exists()).toBe(false);
    expect(nextButton().attributes('disabled')).toBeDefined();

    mocks.testManagedDeviceDraft.mockResolvedValueOnce({ success: true, model: 'RB5009' });
    await wrapper.get('button.btn-test').trigger('click');
    await flushPromises();

    expect(wrapper.get('.test-result').classes()).toContain('success');
    expect(nextButton().attributes('disabled')).toBeUndefined();

    await wrapper.get('#wizard-router-username').setValue('operator');
    expect(wrapper.find('.test-result').exists()).toBe(false);
    expect(nextButton().attributes('disabled')).toBeDefined();
  });

  it('renders an unbroken RouterOS model in the constrained result text element', async () => {
    const longModel = `RB-${'x'.repeat(512)}`;
    mocks.testManagedDeviceDraft.mockResolvedValueOnce({ success: true, model: longModel });
    const wrapper = mountView();
    await flushPromises();

    await wrapper.get('#wizard-router-password').setValue('router-secret');
    await wrapper.get('button.btn-test').trigger('click');
    await flushPromises();

    expect(wrapper.get('.test-result')).toBeTruthy();
    expect(wrapper.get('.test-result-text').text()).toContain(longModel);
  });

  it('enforces RouterOS host, username, and UTF-8 password size limits', async () => {
    const wrapper = mountView();
    await flushPromises();

    expect(wrapper.get('#wizard-router-host').attributes('maxlength')).toBe('253');
    expect(wrapper.get('#wizard-router-username').attributes('maxlength')).toBe('128');
    await wrapper.get('#wizard-router-password').setValue('界'.repeat(342));

    expect(wrapper.get('#wizard-router-password').attributes('aria-invalid')).toBe('true');
    expect(wrapper.get('button.btn-test').attributes('disabled')).toBeDefined();
    expect(wrapper.text()).toContain('1024 个 UTF-8 字节');
  });

  it('validates bounds and creates exactly one managed device with separate service writes', async () => {
    const wrapper = mountView();
    await flushPromises();
    await wrapper.get('#wizard-accept-invalid-certs').setValue(true);
    await verifyConnection(wrapper);
    await wrapper.get('button.btn-primary').trigger('click');

    await wrapper.get('#wizard-probe-interval').setValue('9');
    await wrapper.get('#wizard-raw-retention').setValue('15');
    await wrapper.get('#wizard-total-retention').setValue('14');
    const probeInput = wrapper.get('#wizard-probe-interval');
    const focus = vi.spyOn(probeInput.element as HTMLInputElement, 'focus');
    expect(wrapper.get('button.btn-primary').attributes('disabled')).toBeUndefined();
    expect(wrapper.findAll('.field-error')).toHaveLength(2);
    expect(probeInput.attributes('aria-describedby')).toContain('wizard-probe-interval-error');
    expect(wrapper.get('#wizard-total-retention').attributes('aria-describedby'))
      .toContain('wizard-total-retention-error');
    await wrapper.get('button.btn-primary').trigger('click');
    expect(focus).toHaveBeenCalledOnce();
    expect(wrapper.find('#wizard-router-host').exists()).toBe(false);

    await wrapper.get('#wizard-probe-interval').setValue('120');
    await wrapper.get('#wizard-total-retention').setValue('180');
    await wrapper.get('button.btn-primary').trigger('click');

    expect(wrapper.text()).toContain('120 秒');
    expect(wrapper.text()).toContain('15 天');
    expect(wrapper.text()).toContain('180 天');
    expect(wrapper.text()).toContain('允许自签证书');
    await wrapper.get('button.btn-primary').trigger('click');
    await flushPromises();

    expect(mocks.updateServiceConfig).toHaveBeenCalledWith({
      probe_interval_secs: 120,
      db_raw_retention_days: 15,
      db_total_retention_days: 180,
      theme: 'system',
    });
    expect(mocks.registerManagedDevice).toHaveBeenCalledOnce();
    expect(mocks.registerManagedDevice).toHaveBeenCalledWith({
      router_type: 'routeros',
      router_host: '192.168.88.1',
      router_port: 443,
      router_scheme: 'https',
      router_username: 'admin',
      router_password: 'router-secret',
      accept_invalid_certs: true,
      poll_interval_secs: 3,
    });
    expect(mocks.updateManagedDeviceConfig).toHaveBeenCalledWith('device-new', {
      wizard_completed: true,
    });
    expect(mocks.replace).toHaveBeenCalledWith({ name: 'dashboard' });
  });

  it('finishes a single pending device with its own revision instead of creating another', async () => {
    mocks.listManagedDevices.mockResolvedValue([deviceSummaryFixture()]);
    mocks.fetchManagedDeviceConfig.mockResolvedValue(deviceConfigFixture());
    const wrapper = mountView();
    await flushPromises();
    await advanceToSummary(wrapper);

    await wrapper.get('.wizard-footer .btn-primary').trigger('click');
    await flushPromises();

    expect(mocks.registerManagedDevice).not.toHaveBeenCalled();
    expect(mocks.updateServiceConfig).toHaveBeenCalledOnce();
    expect(mocks.updateManagedDeviceConfig).toHaveBeenCalledWith('device-a', {
      router_type: 'routeros',
      router_host: '192.168.88.1',
      router_port: 443,
      router_scheme: 'https',
      router_username: 'admin',
      router_password: 'router-secret',
      accept_invalid_certs: false,
      password_mode: 'replace',
      poll_interval_secs: 3,
      wizard_completed: true,
    });
    expect(mocks.replace).toHaveBeenCalledWith({ name: 'dashboard' });
  });

  it('never creates a second device when the registry changed before finish', async () => {
    mocks.listManagedDevices
      .mockResolvedValueOnce([])
      .mockResolvedValue([deviceSummaryFixture({ device_id: 'device-other' })]);
    mocks.fetchManagedDeviceConfig.mockResolvedValue(
      deviceConfigFixture({ device_id: 'device-other' }),
    );
    const wrapper = mountView();
    await flushPromises();
    await advanceToSummary(wrapper);

    await wrapper.get('.wizard-footer .btn-primary').trigger('click');
    await flushPromises();

    expect(mocks.registerManagedDevice).not.toHaveBeenCalled();
    expect(mocks.updateManagedDeviceConfig).not.toHaveBeenCalled();
    expect(mocks.replace).not.toHaveBeenCalled();
    expect(wrapper.get('.save-fail').text()).toContain('请重新输入密码并测试连接');
  });

  it('never selects a device when multiple managed devices exist', async () => {
    mocks.listManagedDevices.mockResolvedValue([
      deviceSummaryFixture(),
      deviceSummaryFixture({ device_id: 'device-b' }),
    ]);
    const wrapper = mountView();
    await flushPromises();

    expect(mocks.fetchManagedDeviceConfig).not.toHaveBeenCalled();
    expect(wrapper.get('.config-state.error').text()).toContain('检测到多个受管设备');
    expect(wrapper.find('#wizard-router-host').exists()).toBe(false);
    expect(wrapper.find('.wizard-footer').exists()).toBe(false);
    expect(mocks.replace).not.toHaveBeenCalled();
  });

  it('does not run the wizard for an already configured device', async () => {
    mocks.listManagedDevices.mockResolvedValue([
      deviceSummaryFixture({ onboarding_complete: true }),
    ]);
    const wrapper = mountView();
    await flushPromises();

    expect(mocks.fetchManagedDeviceConfig).not.toHaveBeenCalled();
    expect(wrapper.get('.config-state.error').text()).toContain('已完成初始配置');
    expect(wrapper.find('#wizard-router-host').exists()).toBe(false);
  });

  it('moves focus to the active step heading after navigation', async () => {
    const wrapper = mountView(document.body);
    try {
      await flushPromises();
      await verifyConnection(wrapper);
      await wrapper.get('button.btn-primary').trigger('click');
      await nextTick();

      const heading = wrapper.get('.wizard-section h2');
      expect(heading.text()).toBe('采集与保留');
      expect(heading.attributes('tabindex')).toBe('-1');
      expect(document.activeElement).toBe(heading.element);
    } finally {
      wrapper.unmount();
    }
  });

  it('locks every interactive step control while saving', async () => {
    const wrapper = mountView();
    await flushPromises();
    const vm = wrapper.vm as unknown as {
      saving: boolean;
      showPassword: boolean;
      currentStep: number;
      form: { theme: string };
      togglePasswordVisibility: () => void;
      runConnectionTest: () => Promise<void>;
      nextStep: () => Promise<void>;
      onThemeChange: (preference: 'dark') => void;
    };

    vm.saving = true;
    await nextTick();
    for (const selector of [
      '#wizard-router-host',
      '#wizard-router-port',
      '#wizard-router-scheme',
      '#wizard-router-username',
      '#wizard-router-password',
      '#wizard-accept-invalid-certs',
      '.toggle-vis-btn',
      '.btn-test',
      '.wizard-footer .btn-primary',
    ]) {
      expect(wrapper.get(selector).attributes('disabled')).toBeDefined();
    }
    vm.togglePasswordVisibility();
    await vm.runConnectionTest();
    await vm.nextStep();
    vm.onThemeChange('dark');
    expect(vm.showPassword).toBe(false);
    expect(vm.currentStep).toBe(1);
    expect(vm.form.theme).toBe('system');
    expect(mocks.testManagedDeviceDraft).not.toHaveBeenCalled();

    vm.saving = false;
    await nextTick();
    await verifyConnection(wrapper);
    await wrapper.get('button.btn-primary').trigger('click');
    vm.saving = true;
    await nextTick();

    for (const control of wrapper.findAll('.wizard-body input, .wizard-footer button')) {
      expect(control.attributes('disabled')).toBeDefined();
    }
  });

  it('prevents save re-entry and navigation while an update is pending', async () => {
    let resolveSave!: (value: {
      saved: string[];
      requires_restart: string[];
      revision: number;
    }) => void;
    mocks.updateServiceConfig.mockImplementationOnce(() => new Promise(resolve => {
      resolveSave = resolve;
    }));
    const wrapper = mountView();
    await flushPromises();
    await advanceToSummary(wrapper);

    const finish = wrapper.get('.wizard-footer .btn-primary');
    await finish.trigger('click');
    expect(finish.attributes('disabled')).toBeDefined();
    expect(wrapper.get('.wizard-footer .btn-secondary').attributes('disabled')).toBeDefined();
    await finish.trigger('click');
    await wrapper.get('.wizard-footer .btn-secondary').trigger('click');

    expect(mocks.updateServiceConfig).toHaveBeenCalledOnce();
    expect(mocks.registerManagedDevice).not.toHaveBeenCalled();
    expect(wrapper.text()).toContain('配置摘要');

    resolveSave({ saved: [], requires_restart: [], revision: 2 });
    await flushPromises();
  });

  it('reloads the whole form after a save conflict and requires a new connection test', async () => {
    mocks.registerManagedDevice.mockRejectedValueOnce(new mocks.ApiError(409));
    mocks.fetchServiceConfig
      .mockResolvedValueOnce(serviceFixture())
      .mockResolvedValueOnce(serviceFixture({
        probe_interval_secs: 120,
        db_raw_retention_days: 14,
        db_total_retention_days: 180,
        theme: 'dark',
      }));
    mocks.listManagedDevices
      .mockResolvedValueOnce([])
      .mockResolvedValueOnce([])
      .mockResolvedValueOnce([deviceSummaryFixture({ device_id: 'device-other' })]);
    mocks.fetchManagedDeviceConfig.mockResolvedValue(deviceConfigFixture({
      device_id: 'device-other',
      router_host: '10.0.0.1',
      router_port: 8443,
      router_username: 'operator',
      accept_invalid_certs: true,
      poll_interval_secs: 8,
    }));
    const wrapper = mountView();
    await flushPromises();
    await verifyConnection(wrapper);
    await wrapper.get('button.btn-primary').trigger('click');
    await wrapper.get('button.btn-primary').trigger('click');
    await wrapper.get('button.btn-primary').trigger('click');
    await flushPromises();

    expect((wrapper.get('#wizard-router-host').element as HTMLInputElement).value).toBe('10.0.0.1');
    expect((wrapper.get('#wizard-router-username').element as HTMLInputElement).value).toBe('operator');
    expect((wrapper.get('#wizard-router-password').element as HTMLInputElement).value).toBe('');
    expect(wrapper.find('.test-result').exists()).toBe(false);
    expect(wrapper.get('button.btn-primary').attributes('disabled')).toBeDefined();
    expect(wrapper.get('.save-fail').text()).toContain('请重新输入密码并测试连接');
  });

  it('clears the RouterOS password before a failed conflict reload', async () => {
    mocks.registerManagedDevice.mockRejectedValueOnce(new mocks.ApiError(409));
    mocks.fetchServiceConfig
      .mockResolvedValueOnce(serviceFixture())
      .mockRejectedValueOnce(new Error('reload unavailable'));
    const wrapper = mountView();
    await flushPromises();
    await advanceToSummary(wrapper);

    await wrapper.get('.wizard-footer .btn-primary').trigger('click');
    await flushPromises();

    const vm = wrapper.vm as unknown as { form: { router_password: string } };
    expect(vm.form.router_password).toBe('');
    expect(wrapper.get('.config-state.error').text()).toContain('reload unavailable');
    expect(mocks.replace).not.toHaveBeenCalled();
  });

  it('associates labels with numeric and certificate controls', async () => {
    const wrapper = mountView();
    await flushPromises();

    expect(wrapper.find('label[for="wizard-router-port"]').exists()).toBe(true);
    expect(wrapper.find('label[for="wizard-accept-invalid-certs"]').exists()).toBe(true);

    await verifyConnection(wrapper);
    await wrapper.get('button.btn-primary').trigger('click');
    for (const id of [
      'wizard-poll-interval',
      'wizard-probe-interval',
      'wizard-raw-retention',
      'wizard-total-retention',
    ]) {
      expect(wrapper.find(`label[for="${id}"]`).exists()).toBe(true);
    }
  });
});

describe('WizardView device edit ownership', () => {
  beforeEach(() => {
    for (const mock of Object.values(mocks)) {
      if (typeof mock === 'function' && 'mockReset' in mock) mock.mockReset();
    }
    mocks.fetchServiceConfig.mockResolvedValue(serviceFixture());
    mocks.listManagedDevices.mockResolvedValue([]);
    mocks.testManagedDeviceDraft.mockResolvedValue({
      success: true,
      model: 'RB5009',
      version: '7.20',
    });
    mocks.updateServiceConfig.mockResolvedValue({
      saved: [],
      requires_restart: [],
      revision: 2,
    });
    mocks.updateManagedDeviceConfig.mockResolvedValue({
      saved: [],
      requires_restart: [],
      revision: 5,
    });
  });

  it('captures the loaded device id and stops after editor disposal', async () => {
    const pendingService = deferred<{
      saved: string[];
      requires_restart: string[];
      revision: number;
    }>();
    mocks.updateServiceConfig.mockImplementationOnce(() => pendingService.promise);
    mocks.listManagedDevices.mockResolvedValue([deviceSummaryFixture()]);
    mocks.fetchManagedDeviceConfig.mockResolvedValue(deviceConfigFixture());
    const wrapper = mountView();
    await flushPromises();
    await advanceToSummary(wrapper);

    await wrapper.get('.wizard-footer .btn-primary').trigger('click');
    wrapper.unmount();
    pendingService.resolve({ saved: [], requires_restart: [], revision: 2 });
    await flushPromises();

    expect(mocks.updateManagedDeviceConfig).not.toHaveBeenCalled();
    expect(mocks.registerManagedDevice).not.toHaveBeenCalled();
    expect(mocks.replace).not.toHaveBeenCalled();
    expect(mocks.invalidateQueuedManagedDeviceConfig).toHaveBeenCalledWith('device-a');
  });

  it('ignores a stale load result after a newer reload', async () => {
    const firstLoad = deferred<Record<string, unknown>>();
    mocks.fetchManagedDeviceConfig
      .mockImplementationOnce(() => firstLoad.promise)
      .mockResolvedValueOnce(deviceConfigFixture({
        router_host: '10.0.0.9',
        router_port: 8443,
        router_username: 'operator',
        poll_interval_secs: 8,
      }));
    mocks.listManagedDevices.mockResolvedValue([deviceSummaryFixture()]);
    const wrapper = mountView();
    await flushPromises();

    const vm = wrapper.vm as unknown as { reloadCurrentConfig: () => Promise<boolean> };
    const reload = vm.reloadCurrentConfig();
    await flushPromises();
    expect(await reload).toBe(true);

    firstLoad.resolve(deviceConfigFixture({
      router_host: '192.168.88.1',
      poll_interval_secs: 3,
    }));
    await flushPromises();

    expect((wrapper.get('#wizard-router-host').element as HTMLInputElement).value)
      .toBe('10.0.0.9');
    expect((wrapper.get('#wizard-router-port').element as HTMLInputElement).value)
      .toBe('8443');
    expect((wrapper.get('#wizard-router-username').element as HTMLInputElement).value)
      .toBe('operator');
    expect((wrapper.get('#wizard-router-password').element as HTMLInputElement).value)
      .toBe('');
    expect(wrapper.find('.test-result').exists()).toBe(false);
  });
});
