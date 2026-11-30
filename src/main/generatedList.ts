// The dialog of a folder's generated directories works without waiting for the engine: its rows
// come from the warning at once, the file counts follow from a walk that may take a while, and
// an answered row leaves at once and comes back if the answer fails.

import type { GeneratedEntry, GeneratedFiles } from "../backend/types";
import type { Loaded } from "../ui/useAsync";

/** What a row says about the files below its directory. */
export type FilesLine =
  | { readonly kind: "counting" }
  | { readonly kind: "counted"; readonly files: number }
  | { readonly kind: "none" };

/** The rows still to decide: the folder's open entries without the ones answered here. */
export function openRows(
  entries: readonly GeneratedEntry[],
  answered: ReadonlySet<string>,
): readonly GeneratedEntry[] {
  return entries.filter((entry) => !answered.has(entry.id));
}

/** `answered` with `ids` added: their rows leave before the engine has answered. */
export function withAnswered(
  answered: ReadonlySet<string>,
  ids: readonly string[],
): ReadonlySet<string> {
  return new Set([...answered, ...ids]);
}

/** `answered` without `ids`: an answer that failed brings its rows back. */
export function withoutAnswered(
  answered: ReadonlySet<string>,
  ids: readonly string[],
): ReadonlySet<string> {
  const left = new Set(answered);
  for (const id of ids) left.delete(id);
  return left;
}

/**
 * The files line of entry `id`. While the count runs it says so; a count that failed, did not
 * reach the directory or does not know it (a directory found after the dialog opened) says
 * nothing, and the row names only what the directory is.
 */
export function filesLine(counts: Loaded<readonly GeneratedFiles[]>, id: string): FilesLine {
  if (counts.status === "loading") return { kind: "counting" };
  if (counts.status === "failed") return { kind: "none" };
  const files = counts.data.find((count) => count.id === id)?.files ?? null;
  return files === null ? { kind: "none" } : { kind: "counted", files };
}
