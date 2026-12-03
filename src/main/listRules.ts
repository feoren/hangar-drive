// The state filter, the column sort and the summed size of the folder list (UX 6.3). Pure, so the
// rules are tested without a DOM; the views only call these. A folder's state comes from the tone
// of its icon (FolderList.tsx `folderLook`), so the filter never disagrees with the color and sign
// a row shows.

import type { Folder } from "../backend/types";
import { formatSize } from "../format";
import type { Language, Translate } from "../i18n";
import type { FolderTone } from "./FolderList";

/** What the filter bar sorts the folders into: one state per icon tone, the two alerts together. */
export type FolderState = "syncing" | "done" | "needsYou" | "waiting";

export type StateFilter = "all" | FolderState;

/** The filters in the order of the bar: the two everyday questions first, then the exceptions. */
export const STATE_FILTERS: readonly StateFilter[] = [
  "all",
  "syncing",
  "done",
  "needsYou",
  "waiting",
];

/**
 * Below this many folders the whole list is in sight at once and its status column answers the
 * question already, so the window shows no filter bar (fewer controls, UX 6.3).
 */
export const FILTER_MIN_FOLDERS = 4;

/** The state a tone stands for: green done, blue at work, gray waiting, yellow and red need you. */
export function folderState(tone: FolderTone): FolderState {
  switch (tone) {
    case "ok":
      return "done";
    case "busy":
      return "syncing";
    case "quiet":
      return "waiting";
    case "ask":
    case "error":
      return "needsYou";
  }
}

export type StateCounts = Readonly<Record<StateFilter, number>>;

/** How many of the folders each filter shows; "all" counts every folder. */
export function countStates(
  folders: readonly Folder[],
  toneOf: (folder: Folder) => FolderTone,
): StateCounts {
  const counts = { all: folders.length, syncing: 0, done: 0, needsYou: 0, waiting: 0 };
  for (const folder of folders) counts[folderState(toneOf(folder))] += 1;
  return counts;
}

/**
 * The tone of the "needs you" filter's mark: red when one of its folders stopped or warns, yellow
 * when they only ask; null without such a folder.
 */
export function needsYouTone(
  folders: readonly Folder[],
  toneOf: (folder: Folder) => FolderTone,
): "ask" | "error" | null {
  let tone: "ask" | "error" | null = null;
  for (const folder of folders) {
    const own = toneOf(folder);
    if (own === "error") return "error";
    if (own === "ask") tone = "ask";
  }
  return tone;
}

/** The folders the filter lets through, in their order; all of them for "all". */
export function filterByState(
  folders: readonly Folder[],
  filter: StateFilter,
  toneOf: (folder: Folder) => FolderTone,
): readonly Folder[] {
  if (filter === "all") return folders;
  return folders.filter((folder) => folderState(toneOf(folder)) === filter);
}

/** The filter after a click on `chosen`: a second click on the pressed filter shows all again. */
export function nextFilter(current: StateFilter, chosen: StateFilter): StateFilter {
  return chosen === current ? "all" : chosen;
}

/** The columns of the list a person can sort by. */
export type SortKey = "name" | "size" | "state";

export type SortDirection = "asc" | "desc";

export interface FolderSort {
  readonly key: SortKey;
  readonly direction: SortDirection;
}

export const SORT_KEYS: readonly SortKey[] = ["name", "size", "state"];

/**
 * The direction of a column's first click, the one people look for most: names from A, the
 * largest folders first, the folders that need the person first (`asc` in `TONE_RANK`).
 */
const FIRST_DIRECTION: Readonly<Record<SortKey, SortDirection>> = {
  name: "asc",
  size: "desc",
  state: "asc",
};

/**
 * The sort after a click on a column's head: a new column starts with its first direction, the
 * second click turns it around, the third gives the list back its own order (null).
 */
export function nextSort(current: FolderSort | null, key: SortKey): FolderSort | null {
  const first = FIRST_DIRECTION[key];
  if (current?.key !== key) return { key, direction: first };
  if (current.direction === first) return { key, direction: first === "asc" ? "desc" : "asc" };
  return null;
}

/** The order of the tones for the state column, most urgent first. */
const TONE_RANK: Readonly<Record<FolderTone, number>> = {
  error: 0,
  ask: 1,
  busy: 2,
  quiet: 3,
  ok: 4,
};

export interface SortContext {
  readonly toneOf: (folder: Folder) => FolderTone;
  /** Compares two names the way the person reads them (a collator of the UI language). */
  readonly compare: (a: string, b: string) => number;
}

/**
 * The folders in the order of the sort; the same array without one. Equal values fall back to the
 * name from A, then the path, then the list's own order, so the result never flickers between
 * snapshots. A size not known yet (before the first scan) always comes last, in both directions.
 */
export function sortFolders(
  folders: readonly Folder[],
  sort: FolderSort | null,
  context: SortContext,
): readonly Folder[] {
  if (sort === null) return folders;
  const sign = sort.direction === "asc" ? 1 : -1;
  const entries = folders.map((folder, index) => ({
    folder,
    index,
    rank: sort.key === "state" ? TONE_RANK[context.toneOf(folder)] : 0,
  }));
  const byName = (a: Folder, b: Folder) =>
    context.compare(a.name, b.name) || context.compare(a.path, b.path);
  entries.sort((a, b) => {
    let primary = 0;
    switch (sort.key) {
      case "name":
        primary = sign * byName(a.folder, b.folder);
        break;
      case "size": {
        const left = a.folder.bytes;
        const right = b.folder.bytes;
        if (left === null || right === null) {
          primary = left === right ? 0 : left === null ? 1 : -1;
        } else {
          primary = sign * (left - right);
        }
        break;
      }
      case "state":
        primary = sign * (a.rank - b.rank);
        break;
    }
    return primary || byName(a.folder, b.folder) || a.index - b.index;
  });
  return entries.map((entry) => entry.folder);
}

/** The sort as the window keeps it ("size:desc"); null for the list's own order. */
export function formatSort(sort: FolderSort | null): string | null {
  return sort === null ? null : `${sort.key}:${sort.direction}`;
}

/** A kept sort read back; anything it does not know (an older or a broken value) is no sort. */
export function parseSort(text: string | null): FolderSort | null {
  if (text === null) return null;
  const [key, direction, ...rest] = text.split(":");
  if (rest.length > 0) return null;
  const knownKey = SORT_KEYS.find((candidate) => candidate === key);
  const knownDirection = direction === "asc" || direction === "desc" ? direction : null;
  return knownKey === undefined || knownDirection === null
    ? null
    : { key: knownKey, direction: knownDirection };
}

/**
 * What the list shows of the folders in sight (a tab, a search): the filter's counts over all of
 * them, and those the filter lets through, sorted when the view has columns to sort by.
 */
export function arrangeFolders(
  folders: readonly Folder[],
  options: {
    readonly filter: StateFilter;
    readonly sort: FolderSort | null;
  } & SortContext,
): { readonly counts: StateCounts; readonly shown: readonly Folder[] } {
  const counts = countStates(folders, options.toneOf);
  const filtered = filterByState(folders, options.filter, options.toneOf);
  return { counts, shown: sortFolders(filtered, options.sort, options) };
}

/** The folders' sizes added up. */
export interface SizeSum {
  readonly bytes: number;
  /** False while a folder's size is not known yet (before its first scan): the sum is a floor. */
  readonly complete: boolean;
}

/** The size of the folders together; null when none of their sizes is known yet. */
export function sumSizes(folders: readonly Folder[]): SizeSum | null {
  let bytes = 0;
  let known = 0;
  for (const folder of folders) {
    if (folder.bytes === null) continue;
    bytes += folder.bytes;
    known += 1;
  }
  return known === 0 ? null : { bytes, complete: known === folders.length };
}

/**
 * The size beside the folder count ("1.2 TB"): of the folders in sight, so it always describes the
 * list below it. A search or a filter narrows it like the count, and then it names the whole as
 * well ("120 GB of 1.2 TB"), so the part is never read as the total. A sum that leaves out a
 * folder not scanned yet says "at least"; null while no size in sight is known.
 */
export function folderSizeText(
  shown: readonly Folder[],
  all: readonly Folder[],
  narrowed: boolean,
  language: Language,
  t: Translate,
): string | null {
  const part = sumSizes(shown);
  if (part === null) return null;
  const text = (sum: SizeSum) => {
    const size = formatSize(language, sum.bytes);
    return sum.complete ? size : t("main.size.atLeast", { size });
  };
  if (!narrowed) return text(part);
  // The shown folders are some of all, so the whole has a known size whenever the part has one.
  return t("main.size.of", { shown: text(part), total: text(sumSizes(all) ?? part) });
}
