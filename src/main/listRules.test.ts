import { describe, expect, it } from "vitest";

import type { Folder, FolderStatus } from "../backend/types";
import { folderLook, type FolderAlert, type FolderTone } from "./FolderList";
import {
  arrangeFolders,
  countStates,
  filterByState,
  folderState,
  formatSort,
  needsYouTone,
  nextFilter,
  nextSort,
  parseSort,
  sortFolders,
  STATE_FILTERS,
  type FolderSort,
} from "./listRules";

function folder(id: string, extra: Partial<Folder> = {}): Folder {
  return {
    id,
    name: id,
    path: `D:\\${id}`,
    status: { kind: "upToDate" },
    phase: { kind: "idle" },
    freezeDays: null,
    notSyncedCount: 0,
    heldCount: 0,
    bytes: null,
    fileCount: null,
    excludedCount: 0,
    ...extra,
  };
}

const collator = new Intl.Collator("de", { numeric: true, sensitivity: "base" });
const compare = (a: string, b: string) => collator.compare(a, b);

/** The tones by folder id, as the window reads them from each folder's look. */
function tones(map: Readonly<Record<string, FolderTone>>): (folder: Folder) => FolderTone {
  return (entry) => map[entry.id] ?? "ok";
}

const names = (list: readonly Folder[]) => list.map((entry) => entry.name);

describe("state filter", () => {
  it("gives every tone of the icon exactly one filter, both alerts in 'needs you'", () => {
    expect(folderState("ok")).toBe("done");
    expect(folderState("busy")).toBe("syncing");
    expect(folderState("quiet")).toBe("waiting");
    expect(folderState("ask")).toBe("needsYou");
    expect(folderState("error")).toBe("needsYou");
    expect(STATE_FILTERS).toEqual(["all", "syncing", "done", "needsYou", "waiting"]);
  });

  it("takes the state from the same look as the icon, so the two never disagree", () => {
    const state = (status: FolderStatus, online = true, alert: FolderAlert | null = null) =>
      folderState(folderLook(folder("x", { status }), online, alert).tone);
    expect(state({ kind: "upToDate" })).toBe("done");
    expect(state({ kind: "uploading", count: 3 })).toBe("syncing");
    expect(state({ kind: "downloading", count: 3 })).toBe("syncing");
    // Offline nothing moves: the work waits, and nothing is confirmed done.
    expect(state({ kind: "uploading", count: 3 }, false)).toBe("waiting");
    expect(state({ kind: "upToDate" }, false)).toBe("waiting");
    expect(state({ kind: "paused" })).toBe("waiting");
    expect(state({ kind: "stopped", reason: "missing" })).toBe("needsYou");
    // A banner about a running folder makes it ask, whatever it is doing.
    expect(state({ kind: "uploading", count: 3 }, true, "ask")).toBe("needsYou");
    const preparing = folderLook(
      folder("x", { phase: { kind: "scanning" }, status: { kind: "upToDate" } }),
      true,
      null,
    );
    expect(folderState(preparing.tone)).toBe("syncing");
  });

  const list = [folder("a"), folder("b"), folder("c"), folder("d"), folder("e")];
  const toneOf = tones({ a: "busy", b: "ok", c: "error", d: "ask", e: "busy" });

  it("counts each filter and lets only its folders through, in their order", () => {
    expect(countStates(list, toneOf)).toEqual({
      all: 5,
      syncing: 2,
      done: 1,
      needsYou: 2,
      waiting: 0,
    });
    expect(names(filterByState(list, "syncing", toneOf))).toEqual(["a", "e"]);
    expect(names(filterByState(list, "needsYou", toneOf))).toEqual(["c", "d"]);
    expect(filterByState(list, "waiting", toneOf)).toEqual([]);
    // "All" is the list itself, so nothing redraws for it.
    expect(filterByState(list, "all", toneOf)).toBe(list);
  });

  it("counts nothing for no folders", () => {
    expect(countStates([], toneOf)).toEqual({
      all: 0,
      syncing: 0,
      done: 0,
      needsYou: 0,
      waiting: 0,
    });
  });

  it("marks 'needs you' red when any of its folders is red, yellow when they only ask", () => {
    expect(needsYouTone(list, toneOf)).toBe("error");
    expect(needsYouTone([folder("d")], toneOf)).toBe("ask");
    expect(needsYouTone([folder("a"), folder("b")], toneOf)).toBeNull();
  });

  it("shows all again on a second click of the pressed filter", () => {
    expect(nextFilter("all", "syncing")).toBe("syncing");
    expect(nextFilter("syncing", "done")).toBe("done");
    expect(nextFilter("done", "done")).toBe("all");
    expect(nextFilter("all", "all")).toBe("all");
  });
});

describe("column sort", () => {
  it("starts each column in its own direction, turns it around, then gives the order back", () => {
    expect(nextSort(null, "name")).toEqual({ key: "name", direction: "asc" });
    expect(nextSort({ key: "name", direction: "asc" }, "name")).toEqual({
      key: "name",
      direction: "desc",
    });
    expect(nextSort({ key: "name", direction: "desc" }, "name")).toBeNull();
    // The largest folders first, and the folders that need the person first.
    expect(nextSort(null, "size")).toEqual({ key: "size", direction: "desc" });
    expect(nextSort({ key: "size", direction: "desc" }, "size")).toEqual({
      key: "size",
      direction: "asc",
    });
    expect(nextSort({ key: "size", direction: "asc" }, "size")).toBeNull();
    expect(nextSort(null, "state")).toEqual({ key: "state", direction: "asc" });
    // Another column starts fresh, whatever the direction before.
    expect(nextSort({ key: "name", direction: "desc" }, "size")).toEqual({
      key: "size",
      direction: "desc",
    });
  });

  const context = { toneOf: tones({}), compare };

  it("keeps the list's own order without a sort", () => {
    const list = [folder("b"), folder("a")];
    expect(sortFolders(list, null, context)).toBe(list);
  });

  it("sorts names as people read them: without case and accents, numbers by value", () => {
    const list = [
      folder("1", { name: "Ordner 10" }),
      folder("2", { name: "ordner 2" }),
      folder("3", { name: "Äpfel" }),
      folder("4", { name: "Zebra" }),
    ];
    const asc = sortFolders(list, { key: "name", direction: "asc" }, context);
    expect(names(asc)).toEqual(["Äpfel", "ordner 2", "Ordner 10", "Zebra"]);
    const desc = sortFolders(list, { key: "name", direction: "desc" }, context);
    expect(names(desc)).toEqual(["Zebra", "Ordner 10", "ordner 2", "Äpfel"]);
  });

  it("breaks a tie by the path, then by the list's own order", () => {
    const list = [
      folder("1", { name: "Fotos", path: "E:\\Fotos" }),
      folder("2", { name: "Fotos", path: "D:\\Fotos" }),
      folder("3", { name: "Fotos", path: "D:\\Fotos" }),
    ];
    const asc = sortFolders(list, { key: "name", direction: "asc" }, context);
    expect(asc.map((entry) => entry.id)).toEqual(["2", "3", "1"]);
  });

  it("sorts sizes either way and puts a size not known yet last in both", () => {
    const list = [
      folder("small", { bytes: 10 }),
      folder("unknown", { bytes: null }),
      folder("big", { bytes: 3000 }),
      folder("same-b", { bytes: 500 }),
      folder("same-a", { bytes: 500 }),
    ];
    const desc = sortFolders(list, { key: "size", direction: "desc" }, context);
    // Equal sizes fall back to the name from A in both directions.
    expect(names(desc)).toEqual(["big", "same-a", "same-b", "small", "unknown"]);
    const asc = sortFolders(list, { key: "size", direction: "asc" }, context);
    expect(names(asc)).toEqual(["small", "same-a", "same-b", "big", "unknown"]);
  });

  it("sorts by state from what needs the person to what is done, and back", () => {
    const list = [
      folder("done"),
      folder("work"),
      folder("asks"),
      folder("gray"),
      folder("red"),
      folder("also-done"),
    ];
    const toneOf = tones({
      done: "ok",
      "also-done": "ok",
      work: "busy",
      asks: "ask",
      gray: "quiet",
      red: "error",
    });
    const asc = sortFolders(list, { key: "state", direction: "asc" }, { toneOf, compare });
    expect(names(asc)).toEqual(["red", "asks", "work", "gray", "also-done", "done"]);
    const desc = sortFolders(list, { key: "state", direction: "desc" }, { toneOf, compare });
    expect(names(desc)).toEqual(["also-done", "done", "gray", "work", "asks", "red"]);
  });

  it("leaves the given list as it was", () => {
    const list = [folder("b"), folder("a")];
    sortFolders(list, { key: "name", direction: "asc" }, context);
    expect(names(list)).toEqual(["b", "a"]);
  });

  it("keeps a sort as text and reads back only what it knows", () => {
    const sorts: (FolderSort | null)[] = [
      { key: "name", direction: "asc" },
      { key: "size", direction: "desc" },
      { key: "state", direction: "asc" },
      null,
    ];
    for (const sort of sorts) expect(parseSort(formatSort(sort))).toEqual(sort);
    expect(formatSort({ key: "size", direction: "desc" })).toBe("size:desc");
    for (const broken of ["", "size", "date:asc", "name:up", "name:asc:x", "NAME:ASC"]) {
      expect(parseSort(broken), broken).toBeNull();
    }
  });
});

describe("arranging the folders in sight", () => {
  it("counts over all of them, shows the filtered ones and sorts only those", () => {
    const list = [
      folder("Zebra", { bytes: 1 }),
      folder("Apfel", { bytes: 2 }),
      folder("Mitte", { bytes: 3 }),
    ];
    const toneOf = tones({ Zebra: "busy", Apfel: "busy", Mitte: "ok" });
    const { counts, shown } = arrangeFolders(list, {
      filter: "syncing",
      sort: { key: "name", direction: "asc" },
      toneOf,
      compare,
    });
    expect(counts.all).toBe(3);
    expect(counts.syncing).toBe(2);
    expect(names(shown)).toEqual(["Apfel", "Zebra"]);
  });
});
