import { describe, expect, it, vi } from 'vitest';
import type { ManagedDeviceSummary } from '@/api';
import { resolveSingleManagedDeviceScope } from './deviceScope';

const apiMocks = vi.hoisted(() => ({
  listManagedDevices: vi.fn(),
}));

vi.mock('../api', () => ({ listManagedDevices: apiMocks.listManagedDevices }));

function managedDevice(deviceId: string): ManagedDeviceSummary {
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
    readiness: null,
  };
}

describe('resolveSingleManagedDeviceScope', () => {
  it('reports an empty scope without inventing a device', async () => {
    apiMocks.listManagedDevices.mockResolvedValue([]);

    await expect(resolveSingleManagedDeviceScope()).resolves.toEqual({ state: 'empty' });
  });

  it('resolves the only managed device', async () => {
    apiMocks.listManagedDevices.mockResolvedValue([managedDevice('device-a')]);

    await expect(resolveSingleManagedDeviceScope()).resolves.toEqual({
      state: 'ready',
      deviceId: 'device-a',
    });
  });

  it('reports multiple devices instead of picking one', async () => {
    apiMocks.listManagedDevices.mockResolvedValue([
      managedDevice('device-a'),
      managedDevice('device-b'),
    ]);

    await expect(resolveSingleManagedDeviceScope()).resolves.toEqual({
      state: 'multiple',
      deviceIds: ['device-a', 'device-b'],
    });
  });

  it('forwards the abort signal to the device listing', async () => {
    apiMocks.listManagedDevices.mockResolvedValue([managedDevice('device-a')]);
    const controller = new AbortController();

    await resolveSingleManagedDeviceScope(controller.signal);

    expect(apiMocks.listManagedDevices).toHaveBeenCalledWith(controller.signal);
  });
});
