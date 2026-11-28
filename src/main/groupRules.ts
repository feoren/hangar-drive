// The folder groups and the search of the main window (UX 6.3): which folders a tab shows, which
// of them match the search, and every change to the groups. Pure, so the rules are tested
// without a DOM; the views only call these. The shell checks the same rules again when it saves
// (`settings::sanitize_groups` in src-tauri/src/settings.rs).

import type { Folder, FolderGroup, FolderId } from "../backend/types";

/** The tab with every folder; the person's own groups follow it. */
export const ALL_TAB = "all";

/** At most this many groups (`MAX_GROUPS` in src-tauri/src/settings.rs). */
export const MAX_GROUPS = 50;
/** A group's name is at most this many characters (`MAX_GROUP_NAME_CHARS`). */
export const MAX_GROUP_NAME = 40;

/**
 * Spaces that only look like one (no-break, ideographic ...): they become a plain space. The same
 * list as `group_name_char` in src-tauri/src/settings.rs.
 */
const LOOKALIKE_SPACES = /[\u00a0\u1680\u2000-\u200a\u202f\u205f\u3000]/gu;

/**
 * Control characters and the characters that change how text looks without being seen: the set of
 * `handover::invisible` in src-tauri/src/handover.rs (bidi controls, zero width characters, line
 * separators, tag characters, Hangul fillers ...), less the zero width joiner and the emoji
 * variation selectors U+FE0E and U+FE0F, which keep emoji whole.
 */
const UNSEEN =
  // eslint-disable-next-line no-control-regex, no-misleading-character-class
  /[\u0000-\u001f\u007f-\u009f\u00ad\u0600-\u0605\u061c\u06dd\u070f\u0890\u0891\u08e2\u180e\u200b\u200c\u200e\u200f\u202a-\u202e\u2028\u2029\u2060-\u2064\u2066-\u206f\ufeff\ufff9-\ufffb\u{110bd}\u{110cd}\u{13430}-\u{1343f}\u{1bca0}-\u{1bca3}\u{1d173}-\u{1d17a}\u{e0001}\u{e0020}-\u{e007f}\u034f\ufe00-\ufe0d\u{e0100}-\u{e01ef}\u115f\u1160\u3164\uffa0]/gu;

/**
 * The name as it is kept: trimmed, without control and unseen characters, at most MAX_GROUP_NAME
 * long. The shell keeps the same rule (`group_name` in src-tauri/src/settings.rs).
 */
export function cleanGroupName(name: string): string {
  const clean = name.replace(LOOKALIKE_SPACES, " ").replace(UNSEEN, "").trim();
  return Array.from(clean).slice(0, MAX_GROUP_NAME).join("").trimEnd();
}

/**
 * Why a name cannot be used, or null: empty, or the name of another group (compared without
 * case and accents, so "Arbeit" and "arbeit" are not two tabs that look the same).
 */
export function groupNameProblem(
  groups: readonly FolderGroup[],
  name: string,
  except: string | null = null,
): "empty" | "taken" | null {
  const clean = cleanGroupName(name);
  if (clean === "") return "empty";
  const key = searchKey(clean);
  const taken = groups.some((group) => group.id !== except && searchKey(group.name) === key);
  return taken ? "taken" : null;
}

/** A new group at the end; unchanged when the name is not usable or the limit is reached. */
export function addGroup(
  groups: readonly FolderGroup[],
  id: string,
  name: string,
): readonly FolderGroup[] {
  if (groups.length >= MAX_GROUPS || groupNameProblem(groups, name) !== null) return groups;
  if (groups.some((group) => group.id === id)) return groups;
  return [...groups, { id, name: cleanGroupName(name), folders: [] }];
}

export function renameGroup(
  groups: readonly FolderGroup[],
  id: string,
  name: string,
): readonly FolderGroup[] {
  if (groupNameProblem(groups, name, id) !== null) return groups;
  return groups.map((group) =>
    group.id === id ? { ...group, name: cleanGroupName(name) } : group,
  );
}

/** Removes the group only; its folders stay, under "All". */
export function deleteGroup(groups: readonly FolderGroup[], id: string): readonly FolderGroup[] {
  return groups.filter((group) => group.id !== id);
}

/** Puts the folder into the group (out of any other), or into none with `null`. */
export function moveFolder(
  groups: readonly FolderGroup[],
  folderId: FolderId,
  groupId: string | null,
): readonly FolderGroup[] {
  return moveFolders(groups, [folderId], groupId);
}

/**
 * Puts the folders into the group (out of any other), or into none with `null`; they join the
 * group's end in the given order, and a folder already in it keeps its place.
 */
export function moveFolders(
  groups: readonly FolderGroup[],
  folderIds: readonly FolderId[],
  groupId: string | null,
): readonly FolderGroup[] {
  const moving = new Set(folderIds);
  return groups.map((group) => {
    if (group.id !== groupId) {
      return { ...group, folders: group.folders.filter((id) => !moving.has(id)) };
    }
    const present = new Set(group.folders);
    const joining = folderIds.filter(
      (id, index) => !present.has(id) && folderIds.indexOf(id) === index,
    );
    return { ...group, folders: [...group.folders, ...joining] };
  });
}

/**
 * The group all the folders are in: its id, null when none of them is in a group, undefined when
 * they are spread over several (a move dialog then marks no choice).
 */
export function sharedGroup(
  groups: readonly FolderGroup[],
  folderIds: readonly FolderId[],
): string | null | undefined {
  const ids = new Set(folderIds.map((id) => groupOf(groups, id)?.id ?? null));
  return ids.size === 1 ? [...ids][0] : undefined;
}

/** The group a folder is in, or null. */
export function groupOf(groups: readonly FolderGroup[], folderId: FolderId): FolderGroup | null {
  return groups.find((group) => group.folders.includes(folderId)) ?? null;
}

/**
 * The groups without folders that no longer exist; the same object when nothing was dropped, so
 * a caller can tell whether there is anything to save.
 */
export function pruneGroups(
  groups: readonly FolderGroup[],
  folders: readonly Folder[],
): readonly FolderGroup[] {
  const known = new Set(folders.map((folder) => folder.id));
  const stale = groups.some((group) => group.folders.some((id) => !known.has(id)));
  if (!stale) return groups;
  return groups.map((group) => ({
    ...group,
    folders: group.folders.filter((id) => known.has(id)),
  }));
}

/** The tab that is shown: the chosen one while it exists, "All" otherwise. */
export function shownTab(groups: readonly FolderGroup[], chosen: string): string {
  return groups.some((group) => group.id === chosen) ? chosen : ALL_TAB;
}

/** The folders of a tab, in the order of the list. */
export function foldersOfTab(
  folders: readonly Folder[],
  groups: readonly FolderGroup[],
  tab: string,
): readonly Folder[] {
  if (tab === ALL_TAB) return folders;
  const group = groups.find((entry) => entry.id === tab);
  if (!group) return folders;
  const members = new Set(group.folders);
  return folders.filter((folder) => members.has(folder.id));
}

/** Lower case without accents, so "muller" finds "Müller" and "e" finds "\u00c9". */
export function searchKey(text: string): string {
  return text.normalize("NFD").replace(/\p{M}/gu, "").toLocaleLowerCase();
}

/** Whether the folder's name or path contains the query; an empty query matches everything. */
export function matchesSearch(folder: Folder, query: string): boolean {
  const key = searchKey(query.trim());
  if (key === "") return true;
  return searchKey(folder.name).includes(key) || searchKey(folder.path).includes(key);
}

/** The folders the list shows: those of the tab that match the search. */
export function visibleFolders(
  folders: readonly Folder[],
  groups: readonly FolderGroup[],
  tab: string,
  query: string,
): readonly Folder[] {
  return foldersOfTab(folders, groups, tab).filter((folder) => matchesSearch(folder, query));
}

/** A new group id the shell accepts (letters, digits, `-`), unlikely to repeat. */
export function newGroupId(random: () => number = Math.random): string {
  const part = () =>
    Math.floor(random() * 36 ** 6)
      .toString(36)
      .padStart(6, "0");
  return `g-${Date.now().toString(36)}-${part()}`;
}
