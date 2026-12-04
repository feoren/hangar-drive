import { describe, expect, it } from "vitest";

import type { Folder, FolderStatus } from "../backend/types";
import { createTranslator, LANGUAGES } from "../i18n";
import { folderLook, type FolderAlert, type FolderTone } from "./FolderList";
import {
  arrangeFolders,
  countStates,
  filterByState,
  folderSizeText,
  folderState,
  formatSort,
  needsYouTone,
  nextFilter,
  nextSort,
  parseSort,
  sortFolders,
  STATE_FILTERS,
  sumSizes,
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
    oldGitBytes: 0,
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

describe("the size of the folders together", () => {
  const GB = 1_000_000_000;
  const de = createTranslator("de");
  const sized = (id: string, gb: number | null) =>
    folder(id, { bytes: gb === null ? null : gb * GB });
  /** The text with the narrow and the no-break spaces `Intl` puts before a unit made plain. */
  const sizeText = (...args: Parameters<typeof folderSizeText>) =>
    folderSizeText(...args)?.replace(/[\u00a0\u202f]/g, " ") ?? null;

  it("adds up every known size and says whether it knows them all", () => {
    expect(sumSizes([sized("a", 1), sized("b", 2.5)])).toEqual({ bytes: 3.5 * GB, complete: true });
    expect(sumSizes([sized("a", 1), sized("b", null)])).toEqual({ bytes: GB, complete: false });
    // An empty folder is known to be empty: it counts as known.
    expect(sumSizes([sized("a", 0)])).toEqual({ bytes: 0, complete: true });
  });

  it("knows no sum while no size is known, nor for no folders", () => {
    expect(sumSizes([sized("a", null), sized("b", null)])).toBeNull();
    expect(sumSizes([])).toBeNull();
  });

  it("names the size of the list, in the units of the rows", () => {
    const list = [sized("a", 1000), sized("b", 200)];
    expect(sizeText(list, list, false, "de", de)).toBe("1,2 TB");
    expect(sizeText(list, list, false, "en", createTranslator("en"))).toBe("1.2 TB");
    expect(sizeText([sized("a", 0.004)], [], false, "de", de)).toBe("4 MB");
  });

  it("calls a sum that leaves a folder out a floor, and shows none without a known size", () => {
    expect(sizeText([sized("a", 360), sized("b", null)], [], false, "de", de)).toBe(
      "mindestens 360 GB",
    );
    const unknown = [sized("a", null), sized("b", null)];
    expect(sizeText(unknown, unknown, false, "de", de)).toBeNull();
  });

  it("names the part in sight of the whole while a search or a filter narrows the list", () => {
    const all = [sized("a", 100), sized("b", 20), sized("c", 1080)];
    const shown = all.slice(0, 2);
    expect(sizeText(shown, all, true, "de", de)).toBe("120 GB von 1,2 TB");
    expect(sizeText(shown, all, true, "en", createTranslator("en"))).toBe("120 GB of 1.2 TB");
    // Each number says for itself whether it leaves a folder out.
    const partly = [...all, sized("d", null)];
    expect(sizeText(shown, partly, true, "de", de)).toBe("120 GB von mindestens 1,2 TB");
    expect(sizeText([...shown, sized("d", null)], partly, true, "de", de)).toBe(
      "mindestens 120 GB von mindestens 1,2 TB",
    );
    // Nothing in sight, or nothing in sight with a known size: no size, like no rows.
    expect(sizeText([], all, true, "de", de)).toBeNull();
    expect(sizeText([sized("d", null)], partly, true, "de", de)).toBeNull();
  });

  it("puts both sizes and the floor into the words of every language", () => {
    const all = [sized("a", 100), sized("b", null)];
    for (const language of LANGUAGES) {
      const t = createTranslator(language);
      const text = folderSizeText(all.slice(0, 1), all, true, language, t) ?? "";
      expect(text, language).toMatch(/100.*100/);
      expect(text, language).toContain(t("main.size.atLeast", { size: "" }).trim());
    }
  });
});
