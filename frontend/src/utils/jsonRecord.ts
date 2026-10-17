/**
 * Canonical JSON-object guard for wire payloads and parsed frames. Values that
 * pass this check still have `unknown` fields; callers validate the fields they
 * actually read.
 */
export function asJsonRecord(value: unknown): Record<string, unknown> | null {
  if (typeof value !== 'object' || value === null || Array.isArray(value)) return null;
  return value as Record<string, unknown>;
}
