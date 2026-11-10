import { describe, expect, it } from 'vitest';
import { codePointLength, normalizeWorkspaceName } from './workspaceText';

// Unicode `White_Space`, the property used by Rust `char::is_whitespace`.
const RUST_WHITE_SPACE = [
  '\u0009', '\u000A', '\u000B', '\u000C', '\u000D', '\u0020', '\u0085',
  '\u00A0', '\u1680', '\u2000', '\u2001', '\u2002', '\u2003', '\u2004',
  '\u2005', '\u2006', '\u2007', '\u2008', '\u2009', '\u200A', '\u2028',
  '\u2029', '\u202F', '\u205F', '\u3000',
];

// White_Space excludes these, although ECMAScript `trim` removes U+FEFF.
const NOT_RUST_WHITE_SPACE = ['\u180E', '\u200B', '\u2060', '\uFEFF'];

describe('workspaceText', () => {
  it.each(RUST_WHITE_SPACE)('trims U+%s at both edges like Rust', (whiteSpace) => {
    expect(normalizeWorkspaceName(`${whiteSpace}name${whiteSpace}`)).toBe('name');
  });

  it.each(NOT_RUST_WHITE_SPACE)(
    'keeps U+%s at both edges unlike ECMAScript trim',
    (character) => {
      expect(normalizeWorkspaceName(`${character}name${character}`))
        .toBe(`${character}name${character}`);
    },
  );

  it('strips U+0085 from a 64-code-point supplementary-plane name', () => {
    const name = '\u0085' + '𐐷'.repeat(64);
    expect(normalizeWorkspaceName(name)).toBe('𐐷'.repeat(64));
    expect(codePointLength(normalizeWorkspaceName(name))).toBe(64);
  });

  it('keeps a leading U+FEFF, making the stored name too long', () => {
    const name = '\uFEFF' + '𐐷'.repeat(64);
    expect(normalizeWorkspaceName(name)).toBe(name);
    expect(codePointLength(normalizeWorkspaceName(name))).toBe(65);
  });

  it('counts code points rather than UTF-16 code units', () => {
    expect(codePointLength('𐐷')).toBe(1);
    expect(codePointLength('😀')).toBe(1);
    expect(codePointLength('𐐷'.repeat(500))).toBe(500);
  });
});
