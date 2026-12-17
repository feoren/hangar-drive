// The links of the app (UX 4.2 to 4.4), told apart by their shape only. The backend reads and
// checks the content (`checkInvite`, `inspectLink`); the window only needs to know which kind a
// text is, so one link field can take any of them and send the person to the right place.
//
// | Kind | Forms |
// | --- | --- |
// | invite | `https://<server>[/<base>]/join#<token>[.<server ID>[.<pin>]]`, `hangar-drive://join#<invite>@<server URL>` |
// | pair | `hangar-drive://pair#<offer>` |
// | recover | `hangar-drive://recover#<sheet>` |

import type { LinkKind } from "../backend/types";

const DEEP = /^hangar-drive:\/\/(join|pair|recover)#\S/i;
const INVITE_HTTPS = /^https?:\/\/[^/#?\s]+(?:\/[^#?\s]*)?\/join#\S/i;

/**
 * A link as it should be sent: white space removed everywhere, because a link never contains any
 * and a link copied from a printed sheet or a mail often breaks over lines.
 */
export function cleanLink(text: string): string {
  return text.replace(/\s+/g, "");
}

/** Which kind of link a text is, or null when it is none of the app's links. */
export function linkKind(text: string): LinkKind | null {
  const link = cleanLink(text);
  const deep = DEEP.exec(link);
  if (deep) {
    const kind = (deep[1] ?? "").toLowerCase();
    return kind === "join" ? "invite" : kind === "pair" ? "pair" : "recover";
  }
  return INVITE_HTTPS.test(link) ? "invite" : null;
}

/**
 * A whole invite fragment as the server makes it: the 22 character token, optionally a dot and
 * the 32 hex digits of the server ID, optionally a dot and the 43 character pin. Nothing after
 * it may continue the fragment: a longer token, an ID cut short or a part on the next line
 * (white space, then a dot) is not a whole invite, and dropping the rest would lose the ID or pin.
 */
const FRAGMENT =
  "[A-Za-z0-9_-]{22}(?:\\.[0-9a-f]{32}(?:\\.[A-Za-z0-9_-]{43})?)?(?![A-Za-z0-9_-])(?!\\.[A-Za-z0-9_-])(?!\\s+\\.)(?!\\.\\s+[0-9a-f]{4})";
/**
 * A server URL inside running text: a host, maybe a port, and the path a proxy puts before
 * `/join`, with the same characters the backend accepts (`clipboard.rs`, `server_ok`), so a word
 * stuck to the link never becomes part of the address.
 */
const URL_IN_TEXT = "https?:\\/\\/[A-Za-z0-9.:\\[\\]-]+(?:\\/[A-Za-z0-9._~%\\/-]*)?";
/** The most a pasted text may hold to be searched, the backend's limit for the clipboard. */
const MAX_TEXT = 16 * 1024;
const INVITE_IN_TEXT = new RegExp(
  `${URL_IN_TEXT}\\/join#${FRAGMENT}|hangar-drive:\\/\\/join#${FRAGMENT}@${URL_IN_TEXT}`,
  "i",
);
/** Punctuation that ends a sentence or a bracket around a link, never the end of the link. */
const TRAILING = /[.,;:!?'"’“”»)\]}>]+$/;

/**
 * The first whole invite in a text a person pasted from a mail or a message ("Here is your link:
 * https://.../join#... . See you"), without the words and punctuation around it; null when the
 * text holds none. A text that is a link as a whole (also one broken over lines) is the field's
 * own business (`cleanLink`).
 */
export function findInvite(text: string): string | null {
  if (text.length > MAX_TEXT) return null;
  const found = INVITE_IN_TEXT.exec(text)?.[0];
  if (found === undefined) return null;
  // Only the deep form ends in a URL, which may have taken a full stop or a bracket with it.
  return /^hangar-drive:/i.test(found) ? found.replace(TRAILING, "") : found;
}

/** An ID in hex as groups of four, so it can be compared group by group ("3f9a 12c0 ..."). */
export function groupHex(id: string): string {
  const clean = id.replace(/\s+/g, "").toLowerCase();
  const groups: string[] = [];
  for (let i = 0; i < clean.length; i += 4) groups.push(clean.slice(i, i + 4));
  return groups.join(" ");
}
