/**
 * Identity of one configuration editing session for one device. A -> B -> A
 * produces a new generation for the second A, so a late response from the
 * first A session can never be applied to the second.
 */
export interface ConfigEditSession {
  readonly deviceId: string;
  readonly generation: number;
}

export interface ConfigEditSessionTracker {
  current(): ConfigEditSession | null;
  begin(deviceId: string): ConfigEditSession;
  end(): void;
  matches(session: ConfigEditSession): boolean;
}

export function createConfigEditSessionTracker(): ConfigEditSessionTracker {
  let generation = 0;
  let current: ConfigEditSession | null = null;

  return {
    current: () => current,
    begin(deviceId: string): ConfigEditSession {
      generation++;
      current = { deviceId, generation };
      return current;
    },
    end(): void {
      generation++;
      current = null;
    },
    matches(session: ConfigEditSession): boolean {
      return current !== null
        && current.generation === session.generation
        && current.deviceId === session.deviceId;
    },
  };
}
