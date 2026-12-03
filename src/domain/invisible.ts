// Characters a text shows as nothing, or that turn the text around it (security review of the
// comparison, N2): a right-to-left override can make two different lines look the same, and a
// zero-width space or a control character can hide that they differ. The comparison shows each
// of them as a visible code instead.

/** The leading byte order mark the backend leaves in a text, as it is on the disk. */
export const BOM = "\u{feff}";

/**
 * Whether the code point `code` is invisible or reorders text: C0 controls but the tab, DEL and
 * the C1 controls, the soft hyphen (U+00AD), the combining grapheme joiner (U+034F), the Arabic
 * letter mark (U+061C), the Mongolian vowel separator (U+180E), zero-width spaces and joiners and
 * the directional marks (U+200B to U+200F), the line and paragraph separators (U+2028, U+2029),
 * the directional embeddings and overrides (U+202A to U+202E), word joiner, invisible operators
 * and directional isolates (U+2060 to U+2069), the interlinear annotation marks (U+FFF9 to
 * U+FFFB), a byte order mark inside the text, and the tag characters (U+E0000 to U+E007F).
 */
export function isInvisible(code: number): boolean {
  return (
    (code <= 0x1f && code !== 0x09) ||
    (code >= 0x7f && code <= 0x9f) ||
    code === 0xad ||
    code === 0x34f ||
    code === 0x61c ||
    code === 0x180e ||
    (code >= 0x200b && code <= 0x200f) ||
    (code >= 0x2028 && code <= 0x202e) ||
    (code >= 0x2060 && code <= 0x2069) ||
    (code >= 0xfff9 && code <= 0xfffb) ||
    code === 0xfeff ||
    (code >= 0xe0000 && code <= 0xe007f)
  );
}

/** A piece of a line: plain text, or one invisible character as its code. */
export type Piece =
  | { readonly kind: "text"; readonly text: string }
  | { readonly kind: "invisible"; readonly code: string };

/** `U+202E` for the code point 0x202E. */
export function codeOf(code: number): string {
  return `U+${code.toString(16).toUpperCase().padStart(4, "0")}`;
}

/** The pieces of `text`, each invisible character on its own. */
export function pieces(text: string): Piece[] {
  const out: Piece[] = [];
  let plain = "";
  for (const char of text) {
    const code = char.codePointAt(0) ?? 0;
    if (isInvisible(code)) {
      if (plain) out.push({ kind: "text", text: plain });
      plain = "";
      out.push({ kind: "invisible", code: codeOf(code) });
    } else {
      plain += char;
    }
  }
  if (plain) out.push({ kind: "text", text: plain });
  return out;
}

/** Whether `line` (one line, without its line end) holds any invisible character. */
export function hasInvisible(line: string): boolean {
  for (const char of line) {
    if (isInvisible(char.codePointAt(0) ?? 0)) return true;
  }
  return false;
}

/** `text` without its leading byte order mark. */
export function withoutBom(text: string): string {
  return text.startsWith(BOM) ? text.slice(BOM.length) : text;
}
