// Reading a saved recovery file, or any text with parts of it (UX 4.4): the sheet's link, the key
// and the server address. The file is worded in the language it was saved in and its lines changed
// order between versions, so nothing here looks at labels or positions, only at the shape of the
// values. Everything stays in the window; nothing read here is stored or logged.

import { cleanLink, linkKind } from "./links";
import { looksLikeRecoveryCode, splitGroups } from "./codes";

export interface KeyText {
  /** The link `hangar-drive://recover#...` without white space; not yet checked. */
  readonly link: string | null;
  /** The key as eight groups of four. */
  readonly key: string | null;
  /** The server address as written (`https://...`). */
  readonly address: string | null;
}

/** A saved file is below 2 KB; anything far larger is another file and is not read. */
export const KEY_FILE_LIMIT = 64 * 1024;

const LINK_START = /hangar-drive:\/\/recover#/i;
const ADDRESS = /\bhttps?:\/\/[^\s"'<>«»“”„]+/i;
/** A whole run of groups of four, apart or not; only a run of exactly eight can be a key. */
const GROUPS = /(?<![0-9A-Za-z])[0-9A-Za-z]{4}(?:[ \t-]*[0-9A-Za-z]{4})*(?![0-9A-Za-z])/g;

export function readKeyText(text: string): KeyText {
  const lines = text.replace(/^\uFEFF/, "").split(/\r\n|\r|\n/);
  const at = lines.findIndex((line) => LINK_START.test(line));
  const { link, end } = at < 0 ? { link: null, end: -1 } : readLink(lines, at);
  // The link's own groups look like a key, so its lines are out of the search.
  const rest = lines.filter((_, index) => at < 0 || index < at || index > end);
  return { link, key: findKey(rest), address: findAddress(rest) };
}

/** The link from its line on; a link broken over lines (a mail, a narrow window) goes on. */
function readLink(lines: readonly string[], at: number): { link: string | null; end: number } {
  const first = lines[at] ?? "";
  const start = first.search(LINK_START);
  let link = cleanLink(first.slice(start));
  let end = at;
  for (let index = at + 1; index < lines.length; index += 1) {
    const line = lines[index] ?? "";
    if (!/^[\w\s-]+$/.test(line) || line.trim() === "" || findKey([line]) !== null) break;
    link += cleanLink(line);
    end = index;
  }
  return { link: linkKind(link) === "recover" ? link : null, end };
}

function findKey(lines: readonly string[]): string | null {
  const all = lines.flatMap((line) => line.match(GROUPS) ?? []).filter(looksLikeRecoveryCode);
  // The IDs on the sheet have the same shape, but they are hex in lower case; a key is written
  // in upper case. A key typed in lower case still counts when it is all there is.
  const found = all.find((text) => !/^[0-9a-f\s-]+$/.test(text)) ?? null;
  if (found !== null) return splitGroups(found).join(" ");
  const whole = lines.join(" ");
  return looksLikeRecoveryCode(whole) ? splitGroups(whole).join(" ") : null;
}

function findAddress(lines: readonly string[]): string | null {
  for (const line of lines) {
    const found = ADDRESS.exec(line)?.[0];
    if (found !== undefined && linkKind(found) === null) return found;
  }
  return null;
}

/** An address as a person names it: without `https://` and the closing slash. */
export function shortAddress(address: string): string {
  return address
    .trim()
    .replace(/^https:\/\//i, "")
    .replace(/\/+$/, "");
}
