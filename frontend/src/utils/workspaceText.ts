export const WORKSPACE_NAME_MAX_CODE_POINTS = 64;
export const WORKSPACE_DESCRIPTION_MAX_CODE_POINTS = 500;

// Rust `str::trim` removes the Unicode `White_Space` property. ECMAScript
// `String.prototype.trim` also removes U+FEFF, which Rust keeps, so the two
// disagree for names that start or end with a byte-order mark.
const EDGE_WHITE_SPACE = /^\p{White_Space}+|\p{White_Space}+$/gu;

/** Matches the backend's `name.trim()` normalization. */
export function normalizeWorkspaceName(value: string): string {
  return value.replace(EDGE_WHITE_SPACE, '');
}

/** Code points, not UTF-16 code units. */
export function codePointLength(value: string): number {
  return Array.from(value).length;
}
