import type { ManagedDeviceSummary } from '@/api';
import { useDeviceRegistryStore } from '@/stores/deviceRegistry';

export function managedDevice(deviceId: string): ManagedDeviceSummary {
  return {
    device_id: deviceId,
    display_name: null,
    lifecycle: 'managed',
    hardware_identity: null,
    configured: true,
    config_revision: 0,
    poll_interval_secs: 3,
    deleted_at_ms: null,
    workspace_id: 'workspace-a',
    asset_id: null,
    readiness: null,
  };
}

/** Mount a device-only child in the state its parent route supplies. */
export function enterDevice(deviceId: string, ids: string[] = [deviceId]): void {
  const registry = useDeviceRegistryStore();
  registry.devices = ids.map(managedDevice);
  registry.state = 'ready';
  registry.routeDeviceId = deviceId;
  registry.routeResolution = 'selected';
}
