import { describe, expect, it } from 'vitest';
import { createConfigEditSessionTracker } from './configEditSession';

describe('config edit session tracker', () => {
  it('distinguishes a new editing session for the same device', () => {
    const tracker = createConfigEditSessionTracker();
    expect(tracker.current()).toBeNull();

    const firstA = tracker.begin('device-a');
    expect(tracker.matches(firstA)).toBe(true);
    const b = tracker.begin('device-b');
    expect(tracker.matches(firstA)).toBe(false);
    expect(tracker.matches(b)).toBe(true);

    const secondA = tracker.begin('device-a');
    expect(secondA.deviceId).toBe('device-a');
    expect(tracker.matches(firstA)).toBe(false);
    expect(tracker.matches(secondA)).toBe(true);
    expect(tracker.current()).toEqual(secondA);

    tracker.end();
    expect(tracker.current()).toBeNull();
    expect(tracker.matches(secondA)).toBe(false);
  });
});
