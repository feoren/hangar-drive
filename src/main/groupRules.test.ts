import { describe, expect, it } from "vitest";

import type { Folder, FolderGroup } from "../backend/types";
import {
  addGroup,
  ALL_TAB,
  cleanGroupName,
  deleteGroup,
  foldersOfTab,
  groupNameProblem,
  groupOf,
  matchesSearch,
  MAX_GROUP_NAME,
  MAX_GROUPS,
  moveFolder,
  moveFolders,
  newGroupId,
  pruneGroups,
  renameGroup,
  searchKey,
  sharedGroup,
  shownTab,
  visibleFolders,
} from "./groupRules";

function folder(id: string, name: string, path = `C:\\${name}`): Folder {
  return {
    id,
    name,
    path,
    status: { kind: "upToDate" },
    phase: { kind: "idle" },
    freezeDays: null,
    notSyncedCount: 0,
    heldCount: 0,
    bytes: null,
    fileCount: null,
    excludedCount: 0,
    oldGitBytes: 0,
  };
}

const FOTOS = folder("f1", "Fotos", "D:\\Fotos");
const PROJEKTE = folder("f2", "Projekte", "C:\\Users\\Alex\\Projekte");
const STEUER = folder("f3", "Müller Steuer", "C:\\Users\\Alex\\Documents\\Müller Steuer");
const FOLDERS = [FOTOS, PROJEKTE, STEUER];

const GROUPS: readonly FolderGroup[] = [
  { id: "g1", name: "Arbeit", folders: ["f2", "f3"] },
  { id: "g2", name: "Privat", folders: ["f1"] },
];

describe("folder groups", () => {
  it("shows every folder under All and only the members in a group, in list order", () => {
    expect(foldersOfTab(FOLDERS, GROUPS, ALL_TAB)).toBe(FOLDERS);
    expect(foldersOfTab(FOLDERS, GROUPS, "g1").map((f) => f.id)).toEqual(["f2", "f3"]);
    expect(foldersOfTab(FOLDERS, GROUPS, "g2").map((f) => f.id)).toEqual(["f1"]);
  });

  it("falls back to All for a tab whose group is gone", () => {
    expect(shownTab(GROUPS, "g2")).toBe("g2");
    expect(shownTab(GROUPS, "gone")).toBe(ALL_TAB);
    expect(shownTab([], "g1")).toBe(ALL_TAB);
  });

  it("adds a group with a clean name and refuses an empty, taken or one too many", () => {
    const added = addGroup(GROUPS, "g3", "  Reisen\u0007  ");
    expect(added.at(-1)).toEqual({ id: "g3", name: "Reisen", folders: [] });
    expect(addGroup(GROUPS, "g3", "   ")).toBe(GROUPS);
    // Another case or accent is still the same name: two tabs must not look alike.
    expect(addGroup(GROUPS, "g3", "arbeit")).toBe(GROUPS);
    expect(addGroup(GROUPS, "g1", "Neu")).toBe(GROUPS);
    const full = Array.from({ length: MAX_GROUPS }, (_, i) => ({
      id: `g${String(i)}`,
      name: `G${String(i)}`,
      folders: [],
    }));
    expect(addGroup(full, "gx", "Noch eine")).toBe(full);
  });

  it("names problems: empty and taken, but a group may keep its own name", () => {
    expect(groupNameProblem(GROUPS, "")).toBe("empty");
    expect(groupNameProblem(GROUPS, "ARBEIT")).toBe("taken");
    expect(groupNameProblem(GROUPS, "Arbeit", "g1")).toBeNull();
    expect(groupNameProblem(GROUPS, "Familie")).toBeNull();
  });

  it("cuts a long name at the limit, by characters not bytes", () => {
    const long = "ü".repeat(MAX_GROUP_NAME + 5);
    expect(Array.from(cleanGroupName(long))).toHaveLength(MAX_GROUP_NAME);
  });

  it("drops what changes a name's look unseen, as the shell does, but keeps emoji", () => {
    // The bidi override would show "Arbeit" reversed; the zero width space and the line
    // separator are unseen; the no-break space turns plain.
    expect(cleanGroupName("\u202eArbeit\u200b 2026\u2028\u00a0Privat\u2066")).toBe(
      "Arbeit 2026 Privat",
    );
    const family = "\u{1f468}\u200d\u{1f469}\u200d\u{1f467}";
    expect(cleanGroupName(`${family} \u2764\ufe0f`)).toBe(`${family} \u2764\ufe0f`);
    expect(groupNameProblem([], "\u200b\u202e")).toBe("empty");
  });

  it("renames and deletes a group; its folders stay, under All", () => {
    expect(renameGroup(GROUPS, "g2", "Familie")[1]?.name).toBe("Familie");
    expect(renameGroup(GROUPS, "g2", "Arbeit")).toBe(GROUPS);
    const left = deleteGroup(GROUPS, "g1");
    expect(left.map((group) => group.id)).toEqual(["g2"]);
    expect(foldersOfTab(FOLDERS, left, ALL_TAB)).toHaveLength(3);
  });

  it("moves a folder into one group only, or out of all of them", () => {
    const moved = moveFolder(GROUPS, "f2", "g2");
    expect(groupOf(moved, "f2")?.id).toBe("g2");
    expect(moved[0]?.folders).toEqual(["f3"]);
    expect(groupOf(moveFolder(moved, "f2", null), "f2")).toBeNull();
  });

  it("moves several folders at once to the group's end, keeping members in place", () => {
    const moved = moveFolders(GROUPS, ["f1", "f2", "f1"], "g1");
    expect(moved[0]?.folders).toEqual(["f2", "f3", "f1"]);
    expect(moved[1]?.folders).toEqual([]);
    const out = moveFolders(moved, ["f1", "f3"], null);
    expect(out.map((group) => group.folders)).toEqual([["f2"], []]);
  });

  it("names the group several folders share, none, or that they are spread", () => {
    expect(sharedGroup(GROUPS, ["f2", "f3"])).toBe("g1");
    expect(sharedGroup(moveFolder(GROUPS, "f1", null), ["f1"])).toBeNull();
    expect(sharedGroup(GROUPS, ["f1", "f2"])).toBeUndefined();
  });

  it("drops folders that no longer exist and leaves sound groups untouched", () => {
    expect(pruneGroups(GROUPS, FOLDERS)).toBe(GROUPS);
    const pruned = pruneGroups(GROUPS, FOLDERS.slice(0, 2));
    expect(pruned[0]?.folders).toEqual(["f2"]);
  });

  it("makes ids the shell accepts", () => {
    const id = newGroupId(() => 0.5);
    expect(id).toMatch(/^[A-Za-z0-9_-]{1,64}$/);
    expect(newGroupId()).not.toBe(newGroupId());
  });
});

describe("folder search", () => {
  it("finds by name and by path, without case and accents", () => {
    expect(matchesSearch(STEUER, "muller")).toBe(true);
    expect(matchesSearch(STEUER, "DOCUMENTS")).toBe(true);
    expect(matchesSearch(FOTOS, "projekte")).toBe(false);
    expect(searchKey("\u00c9clair")).toBe("eclair");
  });

  it("treats an empty or blank query as no search", () => {
    expect(visibleFolders(FOLDERS, GROUPS, ALL_TAB, "  ")).toHaveLength(3);
  });

  it("searches only the shown tab", () => {
    expect(visibleFolders(FOLDERS, GROUPS, "g1", "o").map((f) => f.id)).toEqual(["f2", "f3"]);
    expect(visibleFolders(FOLDERS, GROUPS, "g2", "projekte")).toEqual([]);
  });
});
