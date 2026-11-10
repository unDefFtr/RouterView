import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { flushPromises, mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { nextTick } from 'vue';
import SettingsView from './SettingsView.vue';
import type { ManagedDeviceSummary } from '@/api';
import { useDashboardStore } from '@/stores/dashboard';
import { useDeviceRegistryStore } from '@/stores/deviceRegistry';
import { deferred } from '@/test/deferred';

const apiMocks = vi.hoisted(() => {
  class TestApiError extends Error {
    constructor(readonly status: number) {
      super(`HTTP ${status}`);
    }
  }
  return {
    ApiError: TestApiError,
    fetchServiceConfig: vi.fn(),
    fetchHealth: vi.fn(),
    fetchManagedDeviceConfig: vi.fn(),
    listManagedDevices: vi.fn(),
    updateManagedDeviceConfig: vi.fn(),
    invalidateQueuedManagedDeviceConfig: vi.fn(),
    updateServiceConfig: vi.fn(),
    testManagedDeviceDraft: vi.fn(),
    testManagedDeviceSaved: vi.fn(),
    fetchProbeTargets: vi.fn(),
    updateProbeTargets: vi.fn(),
    resetProbeTargets: vi.fn(),
  };
});

vi.mock('@/api', () => apiMocks);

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

function deviceConfigFixture(overrides: Record<string, unknown> = {}) {
  return {
    device_id: 'device-a',
    display_name: null,
    revision: 2,
    router_type: 'routeros',
    router_host: '192.168.88.1',
    router_port: 443,
    router_scheme: 'https',
    router_username: 'admin',
    password_set: true,
    accept_invalid_certs: false,
    poll_interval_secs: 5,
    onboarding_state: 'complete',
    wizard_completed: true,
    allow_insecure_router_http: false,
    ...overrides,
  };
}

function deviceSummaryFixture(overrides: Record<string, unknown> = {}) {
  return {
    device_id: 'device-a',
    display_name: null,
    lifecycle: 'managed',
    hardware_identity: null,
    configured: true,
    onboarding_complete: true,
    config_revision: 2,
    poll_interval_secs: 5,
    deleted_at_ms: null,
    readiness: {
      state: 'degraded',
      reason: 'degraded',
      fresh: false,
      router_connected: false,
      consecutive_failures: 1,
      last_successful_poll: null,
      stale_after_secs: 15,
      last_error: null,
    },
    ...overrides,
  };
}

function mountSettings() {
  return mount(SettingsView, {
    global: {
      plugins: [createPinia()],
      stubs: { FeatherIcon: true, ProbeTargetEditor: true },
    },
  });
}

describe('SettingsView', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    apiMocks.fetchServiceConfig.mockReset();
    apiMocks.fetchHealth.mockReset();
    apiMocks.fetchManagedDeviceConfig.mockReset();
    apiMocks.listManagedDevices.mockReset();
    apiMocks.updateManagedDeviceConfig.mockReset();
    apiMocks.invalidateQueuedManagedDeviceConfig.mockReset();
    apiMocks.updateServiceConfig.mockReset();
    apiMocks.testManagedDeviceDraft.mockReset();
    apiMocks.testManagedDeviceSaved.mockReset();
    apiMocks.fetchHealth.mockResolvedValue({ status: 'ok', version: '0.2.0' });
    apiMocks.fetchServiceConfig.mockResolvedValue(serviceFixture());
    apiMocks.listManagedDevices.mockResolvedValue([deviceSummaryFixture()]);
    apiMocks.fetchManagedDeviceConfig.mockResolvedValue(deviceConfigFixture());
  });

  afterEach(() => vi.useRealTimers());

  it('shows the actual health contract and reacts to router connection changes', async () => {
    const pinia = createPinia();
    setActivePinia(pinia);
    const dashboard = useDashboardStore();
    const registry = useDeviceRegistryStore();
    const wrapper = mount(SettingsView, {
      global: {
        plugins: [pinia],
        stubs: {
          FeatherIcon: true,
          ProbeTargetEditor: true,
        },
      },
    });
    await flushPromises();

    const statuses = wrapper.findAll('.status-item');
    expect(statuses[0].text()).toContain('未连接');
    expect(statuses[1].text()).toContain('ok');
    expect(statuses[2].text()).toContain('0.2.0');

    registry.devices = [{
      device_id: 'device-a',
      display_name: null,
      lifecycle: 'managed',
      hardware_identity: null,
      configured: true,
      onboarding_complete: true,
      config_revision: 2,
      poll_interval_secs: 5,
      deleted_at_ms: null,
      workspace_id: 'workspace-a',
      asset_id: null,
      readiness: null,
    }];
    registry.state = 'ready';
    expect(registry.selectDevice('device-a')).toBe(true);
    dashboard.applyConnectionStatus('device-a', true, null);
    await nextTick();

    expect(statuses[0].text()).toContain('已连接');
  });

  it('disables plain HTTP under deployment policy and enables it when allowed', async () => {
    const wrapper = mountSettings();
    await flushPromises();

    expect(wrapper.get('#settings-router-scheme option[value="http"]').attributes('disabled'))
      .toBeDefined();
    expect(wrapper.text()).toContain('部署策略已禁用明文 RouterOS HTTP');
    wrapper.unmount();

    apiMocks.fetchServiceConfig.mockResolvedValue(
      serviceFixture({ allow_insecure_router_http: true }),
    );
    apiMocks.fetchManagedDeviceConfig.mockResolvedValue(
      deviceConfigFixture({ allow_insecure_router_http: true }),
    );
    const allowedWrapper = mountSettings();
    await flushPromises();

    expect(allowedWrapper.get('#settings-router-scheme option[value="http"]')
      .attributes('disabled')).toBeUndefined();
    expect(allowedWrapper.text()).not.toContain('部署策略已禁用明文 RouterOS HTTP');
  });

  it('leaves service settings editable with zero managed devices and no device requests', async () => {
    apiMocks.listManagedDevices.mockResolvedValue([]);
    apiMocks.updateServiceConfig.mockResolvedValue({
      saved: ['probe_interval_secs'], requires_restart: [], revision: 5,
    });
    const wrapper = mountSettings();
    await flushPromises();

    expect(apiMocks.fetchManagedDeviceConfig).not.toHaveBeenCalled();
    expect(wrapper.text()).toContain('尚未配置受管设备');
    expect(wrapper.find('#settings-router-host').exists()).toBe(false);
    expect(wrapper.find('button.btn-secondary').exists()).toBe(false);
    expect(wrapper.find('button.btn-primary').exists()).toBe(false);

    vi.useFakeTimers();
    await wrapper.get('#settings-probe-interval').setValue('90');
    await vi.advanceTimersByTimeAsync(600);
    await flushPromises();

    expect(apiMocks.updateServiceConfig).toHaveBeenCalledWith({ probe_interval_secs: 90 });
  });

  it('tests and atomically saves a complete canonical connection draft', async () => {
    apiMocks.testManagedDeviceDraft.mockResolvedValue({ success: true, model: 'RB5009' });
    apiMocks.updateManagedDeviceConfig.mockResolvedValue({
      saved: ['router_host', 'router_password'], requires_restart: [], revision: 3,
    });
    const wrapper = mountSettings();
    await flushPromises();

    await wrapper.get('#settings-router-password').setValue('router-secret');
    await wrapper.get('button.btn-secondary').trigger('click');
    await flushPromises();
    await wrapper.get('button.btn-primary').trigger('click');
    await flushPromises();

    expect(apiMocks.testManagedDeviceDraft).toHaveBeenCalledWith(
      expect.objectContaining({
        router_host: '192.168.88.1', router_username: 'admin', router_password: 'router-secret',
      }),
      expect.any(AbortSignal),
    );
    expect(apiMocks.updateManagedDeviceConfig).toHaveBeenCalledWith('device-a', expect.objectContaining({
      router_type: 'routeros', router_host: '192.168.88.1',
      router_password: 'router-secret', password_mode: 'replace',
    }));
    expect(apiMocks.updateServiceConfig).not.toHaveBeenCalled();
    expect((wrapper.get('#settings-router-password').element as HTMLInputElement).value).toBe('');
  });

  it('saves the device poll interval through the device endpoint', async () => {
    apiMocks.updateManagedDeviceConfig.mockResolvedValue({
      saved: ['poll_interval_secs'], requires_restart: [], revision: 3,
    });
    const wrapper = mountSettings();
    await flushPromises();
    vi.useFakeTimers();

    await wrapper.get('#settings-poll-interval').setValue('9');
    await vi.advanceTimersByTimeAsync(600);
    await flushPromises();

    expect(apiMocks.updateManagedDeviceConfig).toHaveBeenCalledWith('device-a', {
      poll_interval_secs: 9,
    });
    expect(apiMocks.updateServiceConfig).not.toHaveBeenCalled();
  });

  it('shows an unavailable state and sends no device request with multiple devices', async () => {
    apiMocks.listManagedDevices.mockResolvedValue([
      deviceSummaryFixture(),
      deviceSummaryFixture({ device_id: 'device-b' }),
    ]);
    apiMocks.updateServiceConfig.mockResolvedValue({
      saved: ['probe_interval_secs'], requires_restart: [], revision: 5,
    });
    const wrapper = mountSettings();
    await flushPromises();

    expect(apiMocks.fetchManagedDeviceConfig).not.toHaveBeenCalled();
    expect(wrapper.text()).toContain('检测到多个受管设备');
    expect(wrapper.find('#settings-router-host').exists()).toBe(false);
    expect(wrapper.find('#settings-poll-interval').exists()).toBe(false);

    vi.useFakeTimers();
    await wrapper.get('#settings-probe-interval').setValue('90');
    await vi.advanceTimersByTimeAsync(600);
    await flushPromises();

    expect(apiMocks.updateServiceConfig).toHaveBeenCalledWith({ probe_interval_secs: 90 });
    expect(apiMocks.updateManagedDeviceConfig).not.toHaveBeenCalled();
    expect(apiMocks.testManagedDeviceDraft).not.toHaveBeenCalled();
  });

  it('freezes connection controls and preserves a newer draft while a save is pending', async () => {
    let resolveSave!: (result: {
      saved: string[];
      requires_restart: string[];
      revision: number;
    }) => void;
    apiMocks.testManagedDeviceDraft.mockResolvedValue({ success: true, model: 'RB5009' });
    apiMocks.updateManagedDeviceConfig.mockImplementationOnce(() => new Promise((resolve) => {
      resolveSave = resolve;
    }));
    const wrapper = mountSettings();
    await flushPromises();

    await wrapper.get('#settings-router-password').setValue('old-secret');
    await wrapper.get('button.btn-secondary').trigger('click');
    await flushPromises();
    await wrapper.get('button.btn-primary').trigger('click');
    await nextTick();

    for (const selector of [
      '#settings-router-host',
      '#settings-router-port',
      '#settings-router-scheme',
      '#settings-router-username',
      '#settings-router-password',
      '#settings-accept-invalid-certs',
    ]) {
      expect(wrapper.get(selector).attributes('disabled')).toBeDefined();
    }

    // Programmatic edits can still occur while native controls are disabled. A
    // stale response must not clear or mark that newer draft as saved.
    const vm = wrapper.vm as unknown as {
      connection: { router_host: string; router_password: string };
    };
    vm.connection.router_host = '192.168.88.2';
    vm.connection.router_password = 'new-secret';
    await nextTick();
    resolveSave({ saved: ['router_host', 'router_password'], requires_restart: [], revision: 5 });
    await flushPromises();

    expect((wrapper.get('#settings-router-host').element as HTMLInputElement).value)
      .toBe('192.168.88.2');
    expect((wrapper.get('#settings-router-password').element as HTMLInputElement).value)
      .toBe('new-secret');
    expect(wrapper.find('.action-row > .save-badge').exists()).toBe(false);
  });

  it('aborts an in-flight connection test when connection fields change', async () => {
    apiMocks.testManagedDeviceDraft.mockImplementation((_draft, signal: AbortSignal) => (
      new Promise((_resolve, reject) => {
        signal.addEventListener('abort', () => reject(signal.reason), { once: true });
      })
    ));
    const wrapper = mountSettings();
    await flushPromises();

    await wrapper.get('#settings-router-password').setValue('router-secret');
    await wrapper.get('button.btn-secondary').trigger('click');
    const signal = apiMocks.testManagedDeviceDraft.mock.calls[0][1] as AbortSignal;
    await wrapper.get('#settings-router-host').setValue('192.168.88.2');
    await flushPromises();

    expect(signal.aborted).toBe(true);
    expect(wrapper.find('.test-result').exists()).toBe(false);
  });

  it('cancels pending service field edits when a conflict reloads the form', async () => {
    const wrapper = mountSettings();
    await flushPromises();
    vi.useFakeTimers();
    apiMocks.updateServiceConfig.mockRejectedValueOnce(new apiMocks.ApiError(409));

    await wrapper.get('#settings-probe-interval').setValue('90');
    await wrapper.get('input[name="theme"][value="dark"]').setValue();
    await flushPromises();
    await vi.advanceTimersByTimeAsync(1_000);

    expect(apiMocks.updateServiceConfig).toHaveBeenCalledTimes(1);
    expect(wrapper.get('.settings-error').text()).toContain('已重新加载');
  });

  it('reloads only the device when a device field conflicts', async () => {
    apiMocks.updateManagedDeviceConfig.mockRejectedValueOnce(new apiMocks.ApiError(409));
    const wrapper = mountSettings();
    await flushPromises();
    vi.useFakeTimers();

    await wrapper.get('#settings-poll-interval').setValue('9');
    await vi.advanceTimersByTimeAsync(600);
    await flushPromises();

    expect(apiMocks.updateManagedDeviceConfig).toHaveBeenCalledTimes(1);
    expect(apiMocks.listManagedDevices).toHaveBeenCalledTimes(2);
    expect(apiMocks.fetchManagedDeviceConfig).toHaveBeenCalledTimes(2);
    expect(wrapper.get('.settings-error').text()).toContain('设备配置');
  });

  it('drops stale field saves that were queued before a conflict was observed', async () => {
    let rejectFirst!: (error: Error) => void;
    apiMocks.updateServiceConfig.mockImplementationOnce(() => new Promise((_resolve, reject) => {
      rejectFirst = reject;
    }));
    const wrapper = mountSettings();
    await flushPromises();
    vi.useFakeTimers();

    await wrapper.get('#settings-probe-interval').setValue('90');
    await wrapper.get('#settings-latency-good').setValue('25');
    await vi.advanceTimersByTimeAsync(600);
    expect(apiMocks.updateServiceConfig).toHaveBeenCalledTimes(1);

    rejectFirst(new apiMocks.ApiError(409));
    await vi.advanceTimersByTimeAsync(0);
    await Promise.resolve();

    expect(apiMocks.updateServiceConfig).toHaveBeenCalledTimes(1);
    expect(wrapper.get('.settings-error').text()).toContain('已重新加载');
  });

  it('cancels pending field edits when the view unmounts', async () => {
    const wrapper = mountSettings();
    await flushPromises();
    vi.useFakeTimers();

    await wrapper.get('#settings-probe-interval').setValue('90');
    wrapper.unmount();
    await vi.advanceTimersByTimeAsync(1_000);

    expect(apiMocks.updateServiceConfig).not.toHaveBeenCalled();
  });

  it('labels numeric and certificate controls and surfaces every field save failure', async () => {
    const wrapper = mountSettings();
    await flushPromises();

    for (const input of wrapper.findAll('input[type="number"], input[type="checkbox"]')) {
      const id = input.attributes('id');
      expect(id).toBeTruthy();
      expect(wrapper.find(`label[for="${id}"]`).exists()).toBe(true);
    }

    vi.useFakeTimers();
    apiMocks.updateServiceConfig.mockRejectedValueOnce(new Error('write denied'));
    await wrapper.get('#settings-probe-interval').setValue('90');
    await vi.advanceTimersByTimeAsync(600);
    await flushPromises();

    expect(wrapper.get('.settings-error').text()).toContain('write denied');
    expect(wrapper.find('.save-badge.error').exists()).toBe(true);
  });
});

describe('SettingsView device edit sessions', () => {
  function deviceFixtureFor(deviceId: string): Record<string, unknown> {
    return deviceId === 'device-b'
      ? deviceConfigFixture({
        device_id: 'device-b',
        display_name: 'Branch B',
        router_host: '10.0.0.2',
        poll_interval_secs: 7,
      })
      : deviceConfigFixture({
        device_id: 'device-a',
        display_name: 'Branch A',
        router_host: '10.0.0.1',
        poll_interval_secs: 5,
      });
  }

  function readyRegistry(deviceIds: string[], selected: string | null) {
    const pinia = createPinia();
    setActivePinia(pinia);
    const registry = useDeviceRegistryStore();
    registry.devices = deviceIds.map(deviceId => deviceSummaryFixture({
      device_id: deviceId,
    })) as unknown as ManagedDeviceSummary[];
    registry.state = 'ready';
    if (selected !== null) registry.selectDevice(selected);
    const wrapper = mount(SettingsView, {
      global: {
        plugins: [pinia],
        stubs: { FeatherIcon: true, ProbeTargetEditor: true },
      },
    });
    return { wrapper, registry };
  }

  const passwordValue = (wrapper: ReturnType<typeof mountSettings>): string =>
    (wrapper.get('#settings-router-password').element as HTMLInputElement).value;

  beforeEach(() => {
    setActivePinia(createPinia());
    apiMocks.fetchServiceConfig.mockReset();
    apiMocks.fetchHealth.mockReset();
    apiMocks.fetchManagedDeviceConfig.mockReset();
    apiMocks.listManagedDevices.mockReset();
    apiMocks.updateManagedDeviceConfig.mockReset();
    apiMocks.invalidateQueuedManagedDeviceConfig.mockReset();
    apiMocks.updateServiceConfig.mockReset();
    apiMocks.testManagedDeviceDraft.mockReset();
    apiMocks.fetchHealth.mockResolvedValue({ status: 'ok', version: '0.2.0' });
    apiMocks.fetchServiceConfig.mockResolvedValue(serviceFixture());
    apiMocks.listManagedDevices.mockResolvedValue([
      deviceSummaryFixture({ device_id: 'device-a' }),
      deviceSummaryFixture({ device_id: 'device-b' }),
    ]);
    apiMocks.fetchManagedDeviceConfig.mockImplementation((deviceId: string) => (
      Promise.resolve(deviceFixtureFor(deviceId))
    ));
  });

  it('keeps device A pending save and password out of device B', async () => {
    const pendingSave = deferred<{
      saved: string[];
      requires_restart: string[];
      revision: number;
    }>();
    apiMocks.updateManagedDeviceConfig.mockImplementationOnce(() => pendingSave.promise);
    const { wrapper, registry } = readyRegistry(['device-a', 'device-b'], 'device-a');
    await flushPromises();

    expect((wrapper.get('#settings-router-host').element as HTMLInputElement).value)
      .toBe('10.0.0.1');
    await wrapper.get('#settings-router-password').setValue('a-secret');

    vi.useFakeTimers();
    await wrapper.get('#settings-poll-interval').setValue('9');
    await vi.advanceTimersByTimeAsync(600);
    vi.useRealTimers();
    await flushPromises();
    expect(apiMocks.updateManagedDeviceConfig).toHaveBeenCalledTimes(1);
    expect(apiMocks.updateManagedDeviceConfig).toHaveBeenCalledWith('device-a', {
      poll_interval_secs: 9,
    });

    registry.selectDevice('device-b');
    await flushPromises();

    expect((wrapper.get('#settings-router-host').element as HTMLInputElement).value)
      .toBe('10.0.0.2');
    expect((wrapper.get('#settings-poll-interval').element as HTMLInputElement).value)
      .toBe('7');
    expect(passwordValue(wrapper)).toBe('');

    pendingSave.resolve({ saved: ['poll_interval_secs'], requires_restart: [], revision: 3 });
    await flushPromises();

    expect(apiMocks.updateManagedDeviceConfig).toHaveBeenCalledTimes(1);
    expect((wrapper.get('#settings-poll-interval').element as HTMLInputElement).value)
      .toBe('7');
    expect(passwordValue(wrapper)).toBe('');
  });

  it('never applies a late response from the first A editing session after A to B to A', async () => {
    const firstLoad = deferred<Record<string, unknown>>();
    apiMocks.fetchManagedDeviceConfig
      .mockImplementationOnce(() => firstLoad.promise)
      .mockImplementation((deviceId: string) => Promise.resolve(deviceFixtureFor(deviceId)));
    const { wrapper, registry } = readyRegistry(['device-a', 'device-b'], 'device-a');
    await flushPromises();

    registry.selectDevice('device-b');
    await flushPromises();
    registry.selectDevice('device-a');
    await flushPromises();

    expect((wrapper.get('#settings-router-host').element as HTMLInputElement).value)
      .toBe('10.0.0.1');

    firstLoad.resolve(deviceConfigFixture({
      device_id: 'device-a',
      display_name: 'Stale A',
      router_host: '10.0.0.99',
      poll_interval_secs: 30,
    }));
    await flushPromises();

    expect((wrapper.get('#settings-router-host').element as HTMLInputElement).value)
      .toBe('10.0.0.1');
    expect((wrapper.get('#settings-poll-interval').element as HTMLInputElement).value)
      .toBe('5');
    expect((wrapper.get('#settings-device-name').element as HTMLInputElement).value)
      .toBe('Branch A');
  });

  it('drops a late device load when the registry refresh selects another device', async () => {
    const firstLoad = deferred<Record<string, unknown>>();
    apiMocks.fetchManagedDeviceConfig
      .mockImplementationOnce(() => firstLoad.promise)
      .mockImplementation((deviceId: string) => Promise.resolve(deviceFixtureFor(deviceId)));
    const { wrapper, registry } = readyRegistry(['device-a'], 'device-a');
    await flushPromises();

    registry.devices = [
      deviceSummaryFixture({ device_id: 'device-a' }),
      deviceSummaryFixture({ device_id: 'device-b' }),
    ] as unknown as ManagedDeviceSummary[];
    await nextTick();
    registry.selectDevice('device-b');
    await flushPromises();

    firstLoad.resolve(deviceConfigFixture({
      device_id: 'device-a',
      router_host: '10.0.0.1',
      poll_interval_secs: 5,
    }));
    await flushPromises();

    expect((wrapper.get('#settings-router-host').element as HTMLInputElement).value)
      .toBe('10.0.0.2');
    expect((wrapper.get('#settings-poll-interval').element as HTMLInputElement).value)
      .toBe('7');
  });

  it('keeps global service settings independent when the selected device changes', async () => {
    apiMocks.updateServiceConfig.mockResolvedValue({
      saved: ['probe_interval_secs'], requires_restart: [], revision: 5,
    });
    const { wrapper } = readyRegistry(['device-a', 'device-b'], 'device-b');
    await flushPromises();

    vi.useFakeTimers();
    await wrapper.get('#settings-probe-interval').setValue('90');
    await vi.advanceTimersByTimeAsync(600);
    await flushPromises();

    expect(apiMocks.updateServiceConfig).toHaveBeenCalledWith({ probe_interval_secs: 90 });
    expect(apiMocks.updateManagedDeviceConfig).not.toHaveBeenCalled();
  });

  it('clears sensitive drafts on device switch and after a successful connection save', async () => {
    apiMocks.testManagedDeviceDraft.mockResolvedValue({ success: true, model: 'RB5009' });
    apiMocks.updateManagedDeviceConfig.mockResolvedValue({
      saved: ['router_host', 'router_password'], requires_restart: [], revision: 3,
    });
    const { wrapper, registry } = readyRegistry(['device-a', 'device-b'], 'device-a');
    await flushPromises();

    await wrapper.get('#settings-router-password').setValue('a-secret');
    registry.selectDevice('device-b');
    await flushPromises();
    expect(passwordValue(wrapper)).toBe('');

    await wrapper.get('#settings-router-password').setValue('b-secret');
    await wrapper.get('button.btn-secondary').trigger('click');
    await flushPromises();
    await wrapper.get('button.btn-primary').trigger('click');
    await flushPromises();

    expect(apiMocks.updateManagedDeviceConfig).toHaveBeenCalledTimes(1);
    const savePatch = apiMocks.updateManagedDeviceConfig.mock.calls[0] as [
      string,
      Record<string, unknown>,
    ];
    expect(savePatch[0]).toBe('device-b');
    expect(savePatch[1]).toMatchObject({
      router_password: 'b-secret',
      password_mode: 'replace',
    });
    expect(passwordValue(wrapper)).toBe('');

    vi.useFakeTimers();
    await wrapper.get('#settings-device-name').setValue('Branch B renamed');
    await vi.advanceTimersByTimeAsync(600);
    await flushPromises();
    await wrapper.get('#settings-poll-interval').setValue('11');
    await vi.advanceTimersByTimeAsync(600);
    await flushPromises();

    expect(apiMocks.updateManagedDeviceConfig).toHaveBeenCalledTimes(3);
    const fieldPatches = apiMocks.updateManagedDeviceConfig.mock.calls.slice(1) as [
      string,
      Record<string, unknown>,
    ][];
    expect(fieldPatches.map(([deviceId]) => deviceId)).toEqual(['device-b', 'device-b']);
    expect(fieldPatches[0][1]).toEqual({ display_name: 'Branch B renamed' });
    expect(fieldPatches[1][1]).toEqual({ poll_interval_secs: 11 });
    for (const [, patch] of fieldPatches) {
      expect('router_password' in patch).toBe(false);
      expect('password_mode' in patch).toBe(false);
    }
    expect(passwordValue(wrapper)).toBe('');
  });
});

describe('SettingsView route scope', () => {
  function scopedMount(scope: 'auto' | 'device' | 'global', deviceIds: string[], selected: string | null) {
    const pinia = createPinia();
    setActivePinia(pinia);
    const registry = useDeviceRegistryStore();
    registry.devices = deviceIds.map(deviceId => deviceSummaryFixture({
      device_id: deviceId,
    })) as unknown as ManagedDeviceSummary[];
    registry.state = 'ready';
    if (selected !== null) registry.selectDevice(selected);
    const wrapper = mount(SettingsView, {
      props: { scope },
      global: {
        plugins: [pinia],
        stubs: {
          FeatherIcon: true,
          ProbeTargetEditor: true,
          RouterLink: {
            props: ['to'],
            template: '<a class="router-link" :data-name="to && to.name" :data-params="JSON.stringify(to && to.params)"><slot /></a>',
          },
        },
      },
    });
    return { wrapper, registry };
  }

  beforeEach(() => {
    setActivePinia(createPinia());
    apiMocks.fetchServiceConfig.mockReset();
    apiMocks.fetchHealth.mockReset();
    apiMocks.fetchManagedDeviceConfig.mockReset();
    apiMocks.listManagedDevices.mockReset();
    apiMocks.updateManagedDeviceConfig.mockReset();
    apiMocks.invalidateQueuedManagedDeviceConfig.mockReset();
    apiMocks.updateServiceConfig.mockReset();
    apiMocks.testManagedDeviceDraft.mockReset();
    apiMocks.fetchHealth.mockResolvedValue({ status: 'ok', version: '0.2.0' });
    apiMocks.fetchServiceConfig.mockResolvedValue(serviceFixture());
    apiMocks.listManagedDevices.mockResolvedValue([
      deviceSummaryFixture({ device_id: 'device-a' }),
      deviceSummaryFixture({ device_id: 'device-b' }),
    ]);
    apiMocks.fetchManagedDeviceConfig.mockImplementation((deviceId: string) => Promise.resolve(
      deviceId === 'device-b'
        ? deviceConfigFixture({ device_id: 'device-b', router_host: '10.0.0.2' })
        : deviceConfigFixture({ device_id: 'device-a', router_host: '10.0.0.1' }),
    ));
    apiMocks.updateServiceConfig.mockResolvedValue({
      saved: ['probe_interval_secs'], requires_restart: [], revision: 5,
    });
  });

  it('renders the global page without reading any device state', async () => {
    const { wrapper } = scopedMount('global', ['device-a', 'device-b'], null);
    await flushPromises();

    expect(apiMocks.listManagedDevices).not.toHaveBeenCalled();
    expect(apiMocks.fetchManagedDeviceConfig).not.toHaveBeenCalled();
    expect(wrapper.find('#settings-router-host').exists()).toBe(false);
    expect(wrapper.find('#settings-router-password').exists()).toBe(false);
    expect(wrapper.find('#settings-poll-interval').exists()).toBe(false);
    expect(wrapper.find('button.btn-secondary').exists()).toBe(false);
    expect(wrapper.text()).toContain('设备连接、名称与凭据属于具体受管设备');
    expect(wrapper.text()).toContain('主题');
    expect(wrapper.find('#settings-probe-interval').exists()).toBe(true);
    expect(wrapper.get('.settings-device-link').attributes('data-name')).toBe('managed-devices');
  });

  it('links the global page to the selected device editor', async () => {
    const { wrapper } = scopedMount('global', ['device-a', 'device-b'], 'device-b');
    await flushPromises();

    const link = wrapper.get('.settings-device-link');
    expect(link.attributes('data-name')).toBe('device-settings');
    expect(link.attributes('data-params')).toContain('device-b');
    expect(apiMocks.fetchManagedDeviceConfig).not.toHaveBeenCalled();
  });

  it('keeps global service edits independent while devices exist', async () => {
    const { wrapper } = scopedMount('global', ['device-a'], 'device-a');
    await flushPromises();
    vi.useFakeTimers();

    await wrapper.get('#settings-probe-interval').setValue('90');
    await vi.advanceTimersByTimeAsync(600);
    await flushPromises();

    expect(apiMocks.updateServiceConfig).toHaveBeenCalledWith({ probe_interval_secs: 90 });
    expect(apiMocks.updateManagedDeviceConfig).not.toHaveBeenCalled();
    expect(apiMocks.testManagedDeviceDraft).not.toHaveBeenCalled();
  });

  it('edits the registry-selected device in device scope', async () => {
    const { wrapper, registry } = scopedMount('device', ['device-a', 'device-b'], 'device-a');
    await flushPromises();

    await wrapper.get('#settings-router-password').setValue('a-secret');
    expect((wrapper.get('#settings-router-host').element as HTMLInputElement).value)
      .toBe('10.0.0.1');

    registry.selectDevice('device-b');
    await flushPromises();

    expect((wrapper.get('#settings-router-host').element as HTMLInputElement).value)
      .toBe('10.0.0.2');
    expect((wrapper.get('#settings-router-password').element as HTMLInputElement).value).toBe('');
    expect(apiMocks.fetchManagedDeviceConfig).toHaveBeenLastCalledWith(
      'device-b',
      expect.any(AbortSignal),
    );
  });

  it('ends the editor when the active device is deleted and promotes nothing', async () => {
    const { wrapper, registry } = scopedMount('device', ['device-a', 'device-b'], 'device-a');
    await flushPromises();

    await wrapper.get('#settings-router-password').setValue('a-secret');
    registry.removeDevice('device-a');
    await flushPromises();

    expect(registry.selectedDeviceId).toBeNull();
    expect(wrapper.find('#settings-router-host').exists()).toBe(false);
    expect(wrapper.find('#settings-router-password').exists()).toBe(false);
    expect(apiMocks.invalidateQueuedManagedDeviceConfig).toHaveBeenCalledWith('device-a');
    expect(apiMocks.fetchManagedDeviceConfig).not.toHaveBeenCalledWith(
      'device-b',
      expect.anything(),
    );
  });

  it('drops a pending device edit when the session is cleared', async () => {
    const { wrapper, registry } = scopedMount('device', ['device-a'], 'device-a');
    await flushPromises();

    await wrapper.get('#settings-router-password').setValue('a-secret');
    vi.useFakeTimers();
    await wrapper.get('#settings-poll-interval').setValue('9');
    registry.clear();
    await flushPromises();
    await vi.advanceTimersByTimeAsync(600);
    await flushPromises();

    expect(apiMocks.updateManagedDeviceConfig).not.toHaveBeenCalled();
    expect(apiMocks.invalidateQueuedManagedDeviceConfig).toHaveBeenCalledWith('device-a');
    expect(wrapper.find('#settings-router-password').exists()).toBe(false);
  });

  it('invalidates unsent device edits when the view unmounts', async () => {
    const { wrapper } = scopedMount('device', ['device-a'], 'device-a');
    await flushPromises();

    await wrapper.get('#settings-router-password').setValue('a-secret');
    vi.useFakeTimers();
    await wrapper.get('#settings-poll-interval').setValue('9');
    wrapper.unmount();
    await vi.advanceTimersByTimeAsync(600);
    await flushPromises();

    expect(apiMocks.updateManagedDeviceConfig).not.toHaveBeenCalled();
    expect(apiMocks.invalidateQueuedManagedDeviceConfig).toHaveBeenCalledWith('device-a');
  });
});
