import { describe, expect, it } from "vitest";

import type { ChangeEntry, TimelineEntry } from "../backend/types";
import { createTranslator } from "../i18n";
import {
  changeDir,
  changeLine,
  changeWhat,
  dayHeading,
  diffText,
  entrySummary,
  groupByDay,
  outcomeView,
  whenText,
} from "./restoreText";

const NOW = new Date(2026, 10, 26, 14, 0).getTime();
const de = createTranslator("de");

function entry(id: string, at: number, patch: Partial<TimelineEntry> = {}): TimelineEntry {
  return {
    id,
    at,
    device: "Laptop",
    changed: 0,
    added: 0,
    deleted: 0,
    reanchored: false,
    ...patch,
  };
}

describe("restore texts", () => {
  it("names the moment of a version", () => {
    expect(whenText("de", de, new Date(2026, 10, 26, 11, 20).getTime(), NOW)).toBe("heute, 11:20");
    expect(whenText("de", de, new Date(2026, 10, 25, 18, 2).getTime(), NOW)).toBe("gestern, 18:02");
    expect(whenText("de", de, new Date(2026, 10, 23, 9, 5).getTime(), NOW)).toBe("23. Nov., 09:05");
  });

  it("heads each day", () => {
    expect(dayHeading("de", de, NOW, NOW)).toBe("Heute");
    expect(dayHeading("de", de, NOW - 86_400_000, NOW)).toBe("Gestern");
    expect(dayHeading("de", de, new Date(2026, 10, 23).getTime(), NOW)).toBe(
      "Montag, 23. November",
    );
  });

  it("moves a version from today to yesterday at midnight, not after 24 hours", () => {
    const justAfterMidnight = new Date(2026, 10, 27, 0, 7).getTime();
    const beforeMidnight = new Date(2026, 10, 26, 23, 47).getTime();
    expect(dayHeading("de", de, beforeMidnight, justAfterMidnight)).toBe("Gestern");
    expect(whenText("de", de, beforeMidnight, justAfterMidnight)).toBe("gestern, 23:47");
    expect(dayHeading("de", de, new Date(2026, 10, 27, 0, 1).getTime(), justAfterMidnight)).toBe(
      "Heute",
    );
    const newYear = new Date(2027, 0, 1, 0, 7).getTime();
    expect(dayHeading("de", de, new Date(2026, 11, 31, 23, 0).getTime(), newYear)).toBe("Gestern");
    expect(dayHeading("de", de, new Date(2026, 11, 30, 23, 0).getTime(), newYear)).toBe(
      "Mittwoch, 30. Dezember 2026",
    );
  });

  it("summarizes only what is not zero", () => {
    expect(entrySummary(entry("a", NOW, { changed: 3 }), de)).toBe("3 Dateien geändert");
    expect(entrySummary(entry("a", NOW, { changed: 1, added: 12 }), de)).toBe(
      "1 Datei geändert, 12 Dateien neu",
    );
  });

  it("builds the difference from one plural text per number", () => {
    expect(diffText(3, 1, de)).toBe("Gegenüber jetzt: 3 Dateien anders, 1 Datei fehlt jetzt");
    expect(diffText(0, 2, de)).toBe("Gegenüber jetzt: 2 Dateien fehlen jetzt");
    expect(diffText(1, 0, de)).toBe("Gegenüber jetzt: 1 Datei anders");
    expect(diffText(0, 0, de)).toBe("Gegenüber jetzt: keine Unterschiede");
  });

  it("groups entries by calendar day in order", () => {
    const groups = groupByDay(
      [entry("a", NOW - 1000), entry("b", NOW - 2000), entry("c", NOW - 86_400_000)],
      NOW,
    );
    expect(groups.map((group) => group.map((item) => item.id))).toEqual([["a", "b"], ["c"]]);
  });

  it("puts every restore outcome into words", () => {
    const done = (count: number) => `done ${String(count)}`;
    expect(
      outcomeView({ kind: "done", count: 2, renamedTo: null, undoToken: "u" }, de, done),
    ).toEqual({ tone: "ok", text: "done 2", undoToken: "u", jobId: null });
    expect(
      outcomeView({ kind: "done", count: 1, renamedTo: "a (x).txt", undoToken: null }, de, done)
        .text,
    ).toBe("Wiederhergestellt als „a (x).txt“, weil der Name schon vergeben war.");
    expect(outcomeView({ kind: "waitBudget", jobId: "j" }, de, done)).toMatchObject({
      tone: "info",
      jobId: "j",
    });
    expect(outcomeView({ kind: "noSpace" }, de, done).text).toContain("kein Platz");
    expect(outcomeView({ kind: "expired" }, de, done).text).toContain("nicht mehr verfügbar");
    expect(outcomeView({ kind: "failed" }, de, done).text).toContain("nicht geklappt");
  });
});

describe("change texts (UX 9.5)", () => {
  function change(patch: Partial<ChangeEntry>): ChangeEntry {
    return {
      id: "c",
      path: "Projekte/Alt/Plan.xlsx",
      name: "Plan.xlsx",
      kind: "file",
      change: "changed",
      from: null,
      fromName: null,
      device: "Laptop",
      at: NOW - 60_000,
      beforeId: "t",
      trashId: null,
      ...patch,
    };
  }

  it("names what happened in the words of the list", () => {
    expect(changeWhat(change({ change: "added" }), de)).toBe("neu");
    expect(changeWhat(change({ change: "deleted" }), de)).toBe("gelöscht");
    expect(changeWhat(change({ change: "renamed", from: "Plan alt.xlsx" }), de)).toBe(
      "umbenannt, vorher „Plan alt.xlsx“",
    );
    expect(changeWhat(change({ change: "moved", from: "Kunden/2025" }), de)).toBe(
      "verschoben, vorher in Kunden\\2025",
    );
    expect(changeWhat(change({ change: "moved", from: "" }), de)).toBe(
      "verschoben, vorher ganz oben",
    );
  });

  it("keeps the old name of a file that was moved and renamed at once", () => {
    expect(
      changeWhat(change({ change: "moved", from: "Kunden/2025", fromName: "Plan alt.xlsx" }), de),
    ).toBe("verschoben und umbenannt, vorher „Plan alt.xlsx“ in Kunden\\2025");
    expect(changeWhat(change({ change: "moved", from: "", fromName: "Plan alt.xlsx" }), de)).toBe(
      "verschoben und umbenannt, vorher „Plan alt.xlsx“ ganz oben",
    );
  });

  it("puts what, when and the device in one line, with a word for a device that left", () => {
    expect(changeLine(change({}), "de", de, NOW)).toBe("geändert · heute, 13:59 · Laptop");
    expect(changeLine(change({ device: "" }), "de", de, NOW)).toBe(
      "geändert · heute, 13:59 · unbekanntes Gerät",
    );
  });

  it("shows the folder a row sits in, nothing at the top", () => {
    expect(changeDir(change({}))).toBe("Projekte\\Alt");
    expect(changeDir(change({ path: "Plan.xlsx" }))).toBe("");
  });
});
