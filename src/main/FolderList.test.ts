import { describe, expect, it } from "vitest";

import type { Folder, FolderPhase, FolderStatus, Warning } from "../backend/types";
import { createTranslator, LANGUAGES, type Language } from "../i18n";
import {
  estimateText,
  folderAlerts,
  folderContentParts,
  folderContentText,
  folderCountText,
  folderHints,
  folderLook,
  folderShortStatusText,
  folderStatusText,
  folderTone,
  heldInStatus,
  nameParts,
  sameRowProps,
  unopened,
} from "./FolderList";

function folder(status: FolderStatus): Folder {
  return {
    id: "f",
    name: "Docs",
    path: "C:\\Docs",
    status,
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

function preparing(done: number, total: number): FolderPhase {
  return {
    kind: "preparing",
    filesDone: done,
    filesTotal: total,
    bytesDone: done * 1000,
    bytesTotal: total * 1000,
  };
}

describe("folder look", () => {
  const look = (status: FolderStatus, online = true, phase: FolderPhase = { kind: "idle" }) =>
    folderLook({ ...folder(status), phase }, online, null);

  it("is green with a check only for a folder that is done while the server answers", () => {
    expect(look({ kind: "upToDate" })).toEqual({ tone: "ok", sign: "check" });
    // Offline nothing can be confirmed; held files are no "up to date" either.
    expect(look({ kind: "upToDate" }, false)).toEqual({ tone: "quiet", sign: "none" });
    expect(folderLook({ ...folder({ kind: "upToDate" }), heldCount: 2 }, true, null)).toEqual({
      tone: "quiet",
      sign: "none",
    });
  });

  it("is blue with an arrow while uploading, downloading or preparing", () => {
    expect(look({ kind: "uploading", count: 3 })).toEqual({ tone: "busy", sign: "up" });
    expect(look({ kind: "downloading", count: 3 })).toEqual({ tone: "busy", sign: "down" });
    expect(look({ kind: "uploading", count: 3 }, true, preparing(1, 4))).toEqual({
      tone: "busy",
      sign: "up",
    });
    expect(look({ kind: "upToDate" }, true, { kind: "scanning" })).toEqual({
      tone: "busy",
      sign: "up",
    });
    // A preparation reads the disk, which needs no server; a transfer waits offline.
    expect(look({ kind: "uploading", count: 3 }, false, preparing(1, 4)).tone).toBe("busy");
    expect(look({ kind: "uploading", count: 3 }, false)).toEqual({ tone: "quiet", sign: "up" });
  });

  it("is gray with two bars while paused or waiting for the device's conditions", () => {
    expect(look({ kind: "paused" })).toEqual({ tone: "quiet", sign: "pause" });
    for (const reason of ["meteredNetwork", "energySaver"] as const) {
      expect(look({ kind: "upToDate" }, true, { kind: "waiting", reason })).toEqual({
        tone: "quiet",
        sign: "pause",
      });
    }
  });

  it("is yellow for a question and red for every stop, each with an exclamation mark", () => {
    // A stop syncs nothing until the person acts, also one that asks a question: always red.
    for (const reason of [
      "missing",
      "olderState",
      "removedHeads",
      "suspicious",
      "treeLimit",
      "tooLarge",
      "unknown",
      "unreadable",
      "profileMismatch",
      "secondNotesFolder",
    ] as const) {
      for (const online of [true, false]) {
        expect(look({ kind: "stopped", reason }, online)).toEqual({ tone: "error", sign: "alert" });
      }
    }
    // A banner about the folder wins over its work, and an error over a question.
    expect(folderLook(folder({ kind: "uploading", count: 3 }), true, "ask")).toEqual({
      tone: "ask",
      sign: "alert",
    });
    expect(folderLook(folder({ kind: "paused" }), true, "error")).toEqual({
      tone: "error",
      sign: "alert",
    });
    // A question about a stopped folder does not soften its stop.
    expect(folderLook(folder({ kind: "stopped", reason: "suspicious" }), true, "ask")).toEqual({
      tone: "error",
      sign: "alert",
    });
  });

  it("gives every tone its own sign, so color is never the only signal", () => {
    const signs = new Map<string, Set<string>>();
    const looks = [
      look({ kind: "upToDate" }),
      look({ kind: "uploading", count: 1 }),
      look({ kind: "paused" }),
      folderLook(folder({ kind: "upToDate" }), true, "ask"),
      look({ kind: "stopped", reason: "missing" }),
    ];
    for (const { tone, sign } of looks) signs.set(tone, (signs.get(tone) ?? new Set()).add(sign));
    expect([...signs.keys()]).toEqual(["ok", "busy", "quiet", "ask", "error"]);
    // Yellow and red share the shape; the words and the hue tell them apart.
    expect(looks.map((l) => l.sign)).toEqual(["check", "up", "pause", "alert", "alert"]);
  });

  it("colors the words from the same look", () => {
    expect(folderTone(look({ kind: "upToDate" }))).toBe("is-ok");
    expect(folderTone(look({ kind: "uploading", count: 1 }))).toBe("is-active");
    expect(folderTone(look({ kind: "paused" }))).toBe("is-quiet");
    expect(folderTone(folderLook(folder({ kind: "upToDate" }), true, "ask"))).toBe("is-asking");
    expect(folderTone(look({ kind: "stopped", reason: "missing" }))).toBe("is-stopped");
  });
});

describe("folder alerts", () => {
  it("asks about questions and warns about errors, by folder", () => {
    const warnings: Warning[] = [
      { kind: "generated", id: "g", folderId: "a", folderName: "A", entries: [] },
      { kind: "massDelete", id: "m", folderId: "b", folderName: "B", count: 3, sample: [] },
      { kind: "missingFolder", id: "x", folderId: "b", folderName: "B" },
      { kind: "conflicts", id: "c", count: 2 },
    ];
    const alerts = folderAlerts(warnings);
    expect(alerts.get("a")).toBe("ask");
    expect(alerts.get("b")).toBe("error");
    expect(alerts.size).toBe(2);
  });

  // Files that look encrypted get a red banner; the icon follows it, also on a running folder.
  it("warns about files that look encrypted like their banner", () => {
    const warnings: Warning[] = [
      { kind: "suspiciousChanges", id: "s", folderId: "a", folderName: "A", count: 214 },
      { kind: "removedHeads", id: "r", folderId: "a", folderName: "A", devices: [], count: 1 },
    ];
    expect(folderAlerts(warnings).get("a")).toBe("error");
  });

  // The icon's exclamation mark and the words never disagree: a running folder with a banner says
  // that it needs the person, a stopped one keeps its own reason.
  it("makes the words of a folder with a banner say that it needs the person", () => {
    const de = createTranslator("de");
    const running = folder({ kind: "upToDate" });
    expect(folderShortStatusText(running, de, "de", "ask")).toBe("Braucht dich");
    expect(folderStatusText(running, de, "de", "ask")).toBe(
      "Braucht deine Hilfe, sieh dir den Hinweis oben an",
    );
    expect(folderShortStatusText(folder({ kind: "uploading", count: 3 }), de, "de", "error")).toBe(
      "Braucht dich",
    );
    const missing = folder({ kind: "stopped", reason: "missing" });
    expect(folderShortStatusText(missing, de, "de", "error")).toBe("Ordner fehlt");
    for (const language of LANGUAGES) {
      const t = createTranslator(language);
      const short = folderShortStatusText(running, t, language, "ask");
      expect(short.length, language).toBeLessThanOrEqual(22);
      expect(short, language).not.toBe(folderShortStatusText(running, t, language));
    }
  });
});

describe("preparation in the row", () => {
  const de = createTranslator("de");

  it("says how far the preparation is instead of the files to upload", () => {
    const row = { ...folder({ kind: "uploading", count: 441_168 }), phase: preparing(38, 100) };
    expect(folderShortStatusText(row, de, "de")).toBe("Wird vorbereitet · 38\u00a0%");
    expect(folderStatusText(row, de, "de")).toBe("Ordner wird vorbereitet, 38\u00a0% erledigt");
    const walk = { ...folder({ kind: "upToDate" }), phase: { kind: "scanning" } as const };
    expect(folderShortStatusText(walk, de, "de")).toBe("Wird vorbereitet …");
  });

  it("keeps a pause or a stop in front of the preparation", () => {
    const paused = { ...folder({ kind: "paused" }), phase: preparing(1, 2) };
    expect(folderShortStatusText(paused, de, "de")).toBe("Angehalten");
  });

  it("names the wait for the device's conditions", () => {
    const waiting = {
      ...folder({ kind: "upToDate" }),
      phase: { kind: "waiting", reason: "energySaver" } as const,
    };
    expect(folderShortStatusText(waiting, de, "de")).toBe("Wartet");
    expect(folderStatusText(waiting, de, "de")).toContain("Energiesparmodus");
  });

  it("rounds the time left and never counts seconds", () => {
    expect(estimateText({ kind: "estimating" }, "de", de)).toBe("Restzeit wird geschätzt …");
    expect(estimateText({ kind: "left", ms: 20 * 60_000 }, "de", de)).toBe("noch etwa 20 Min.");
    expect(estimateText({ kind: "left", ms: 3 * 3_600_000 }, "de", de)).toBe("noch etwa 3 Std.");
    expect(estimateText({ kind: "left", ms: 40_000 }, "de", de)).toBe("gleich fertig");
    expect(estimateText({ kind: "left", ms: 20 * 60_000 }, "en", createTranslator("en"))).toBe(
      "about 20 min left",
    );
  });

  it("stays short on a card in every language", () => {
    const row = { ...folder({ kind: "uploading", count: 9 }), phase: preparing(99, 100) };
    for (const language of LANGUAGES) {
      const t = createTranslator(language);
      for (const phase of [preparing(99, 100), { kind: "scanning" } as const]) {
        const short = folderShortStatusText({ ...row, phase }, t, language);
        // "Wird vorbereitet · 99 %" is the owner's wording; a card shows it whole (checked in
        // the browser at 640 px).
        expect(short.length, language).toBeLessThanOrEqual(23);
      }
      const waiting = { ...row, phase: { kind: "waiting", reason: "meteredNetwork" } as const };
      expect(folderShortStatusText(waiting, t, language).length, language).toBeLessThanOrEqual(22);
    }
  });
});

describe("folder count", () => {
  const de = createTranslator("de");

  it("names the folders of the tab, with the separators of the language", () => {
    expect(folderCountText(40, 40, false, "de", de)).toBe("40");
    expect(folderCountText(1234, 1234, false, "de", de)).toBe("1.234");
    expect(folderCountText(1234, 1234, false, "en", createTranslator("en"))).toBe("1,234");
  });

  it("names the hits out of the tab's folders while searching, also when nothing matches", () => {
    expect(folderCountText(3, 40, true, "de", de)).toBe("3 von 40");
    expect(folderCountText(0, 40, true, "de", de)).toBe("0 von 40");
    expect(folderCountText(3, 40, true, "en", createTranslator("en"))).toBe("3 of 40");
  });

  it("shows nothing for a tab without folders", () => {
    expect(folderCountText(0, 0, false, "de", de)).toBeNull();
    expect(folderCountText(0, 0, true, "de", de)).toBeNull();
  });

  it("stays short in every language", () => {
    for (const language of LANGUAGES) {
      const text = folderCountText(123, 456, true, language, createTranslator(language)) ?? "";
      expect(text, language).toMatch(/123.*456/);
      expect(text.length, language).toBeLessThanOrEqual(14);
    }
  });
});

describe("folder status line", () => {
  const de = createTranslator("de");

  it("says the work and the files left in a few words, the sentence stays the long form", () => {
    const up = folder({ kind: "uploading", count: 9222 });
    expect(folderShortStatusText(up, de, "de")).toBe("Lädt hoch · 9.222");
    expect(folderStatusText(up, de, "de")).toBe("9.222 Dateien werden hochgeladen");
    const down = folder({ kind: "downloading", count: 1 });
    expect(folderShortStatusText(down, de, "de")).toBe("Lädt herunter · 1");
    expect(folderShortStatusText(up, createTranslator("en"), "en")).toBe("Uploading · 9,222");
  });

  it("keeps the states that are short already", () => {
    for (const status of [{ kind: "upToDate" }, { kind: "paused" }] as const) {
      expect(folderShortStatusText(folder(status), de, "de")).toBe(
        folderStatusText(folder(status), de, "de"),
      );
    }
  });

  // ADR 0001, amendment "suspicious local changes": files held back for looking encrypted are not
  // "up to date"; the status names them as skipped, and the hint would only say it twice.
  it("names files held back instead of 'up to date'", () => {
    const held = { ...folder({ kind: "upToDate" }), notSyncedCount: 3, heldCount: 2 };
    expect(folderShortStatusText(held, de, "de")).toBe("3 ausgelassen");
    expect(folderStatusText(held, de, "de")).toBe("Aktuell, 2 Dateien zurückgehalten");
    expect(heldInStatus(held)).toBe(true);
    expect(folderHints(held, de)).toEqual([]);
    // Without held files the skipped entries stay a hint next to "up to date".
    const skipped = { ...held, heldCount: 0 };
    expect(folderShortStatusText(skipped, de, "de")).toBe("Aktuell");
    expect(folderHints(skipped, de).map((hint) => hint.short)).toEqual(["3 ausgelassen"]);
    for (const language of LANGUAGES) {
      const t = createTranslator(language);
      const upToDate = folderStatusText(folder({ kind: "upToDate" }), t, language);
      for (const count of [1, 2, 5, 22]) {
        const text = folderStatusText({ ...held, heldCount: count }, t, language);
        expect(text, language).not.toBe(upToDate);
        expect(text, language).toContain(String(count));
      }
    }
  });

  // A folder the engine could not open: a damaged index reads differently from a newer version's
  // stop, and neither offers a command that would change it.
  it("tells a damaged folder from one a newer version stopped", () => {
    const damaged = folder({ kind: "stopped", reason: "unreadable" });
    const newer = folder({ kind: "stopped", reason: "unknown" });
    expect(folderShortStatusText(damaged, de, "de")).toBe("Zustand beschädigt");
    expect(folderShortStatusText(newer, de, "de")).toBe("Aktualisierung nötig");
    expect(folderStatusText(damaged, de, "de")).toBe(
      "Angehalten: gespeicherter Zustand nicht lesbar",
    );
    expect(unopened(damaged) && unopened(newer)).toBe(true);
    expect(unopened(folder({ kind: "stopped", reason: "missing" }))).toBe(false);
    // Held by its profile (ADR 0003, section 6): the engine answers, but a pause would hide
    // behind the stop and a restore would publish past it.
    expect(unopened(folder({ kind: "stopped", reason: "profileMismatch" }))).toBe(true);
    expect(unopened(folder({ kind: "stopped", reason: "secondNotesFolder" }))).toBe(true);
    expect(unopened(folder({ kind: "paused" }))).toBe(false);
  });

  it("names a stopped folder's reason in a few words", () => {
    const stopped = folder({ kind: "stopped", reason: "removedHeads" });
    expect(folderShortStatusText(stopped, de, "de")).toBe("Gerät entfernt");
    expect(folderStatusText(stopped, de, "de")).toBe(
      "Angehalten: Änderungen eines entfernten Geräts",
    );
    expect(folderShortStatusText(folder({ kind: "stopped", reason: "missing" }), de, "de")).toBe(
      "Ordner fehlt",
    );
  });

  it("is short in every language and state", () => {
    const statuses = [
      { kind: "uploading", count: 9222 },
      { kind: "downloading", count: 9222 },
      ...(
        [
          "missing",
          "olderState",
          "removedHeads",
          "treeLimit",
          "tooLarge",
          "suspicious",
          "unknown",
          "unreadable",
          "profileMismatch",
          "secondNotesFolder",
        ] as const
      ).map((reason) => ({ kind: "stopped", reason }) as const),
    ] as const;
    for (const language of LANGUAGES) {
      const t = createTranslator(language);
      for (const status of statuses) {
        const what = `${language} ${status.kind} ${"reason" in status ? status.reason : ""}`;
        const short = folderShortStatusText(folder(status), t, language);
        // A Chinese or Japanese sentence is about as short as its words; the others lose a word.
        if (language !== "zh" && language !== "ja") {
          expect(short.length, what).toBeLessThan(
            folderStatusText(folder(status), t, language).length,
          );
        }
        // A card's status line holds about this many characters (styles.css .row-status); a
        // browser measurement at 640 and 1100 px, list and grid, confirmed it.
        expect(short.length, what).toBeLessThanOrEqual(22);
      }
    }
  });
});

describe("folder content line", () => {
  // Intl puts a no-break space before some units, depending on the language; compared as space.
  const content = (language: Language, fileCount: number | null, bytes: number | null) =>
    folderContentText(
      { ...folder({ kind: "upToDate" }), fileCount, bytes },
      language,
      createTranslator(language),
    )?.replace(/\u00a0/g, " ") ?? null;

  it("names the files and the size, with localized numbers", () => {
    expect(content("de", 1234, 6_200_000_000)).toBe("1.234 Dateien · 6,2 GB");
    expect(content("en", 1234, 6_200_000_000)).toBe("1,234 files · 6.2 GB");
    expect(content("de", 1, 2_000)).toBe("1 Datei · 2 kB");
  });

  it("keeps the two parts apart, so a narrow list can drop the files", () => {
    const parts = folderContentParts(
      { ...folder({ kind: "upToDate" }), fileCount: 1234, bytes: 6_200_000_000 },
      "de",
      createTranslator("de"),
    );
    expect(parts.files).toBe("1.234 Dateien");
    expect(parts.size?.replace(/\u00a0/g, " ")).toBe("6,2 GB");
    expect(folderContentParts(folder({ kind: "upToDate" }), "de", createTranslator("de"))).toEqual({
      files: null,
      size: null,
    });
  });

  it("leaves out what is not known yet, and shows nothing when nothing is", () => {
    expect(content("de", null, 6_200_000_000)).toBe("6,2 GB");
    expect(content("de", 12, null)).toBe("12 Dateien");
    expect(content("de", null, null)).toBeNull();
    // An empty folder that was scanned says so.
    expect(content("de", 0, 0)).toBe("0 Dateien · 0 Byte");
  });

  it("uses the plural forms of each language", () => {
    const files = (language: Language, count: number) => content(language, count, null);
    expect([1, 2, 5, 22, 1001].map((n) => files("pl", n))).toEqual([
      "1 plik",
      "2 pliki",
      "5 plików",
      "22 pliki",
      "1001 plików",
    ]);
    expect([1, 3, 11, 21].map((n) => files("ru", n))).toEqual([
      "1 файл",
      "3 файла",
      "11 файлов",
      "21 файл",
    ]);
    expect(files("fr", 1)).toBe("1 fichier");
    expect(files("fr", 2)).toBe("2 fichiers");
    expect(files("fr", 1_000_000)).toBe("1 000 000 de fichiers");
    expect(files("ja", 3)).toBe("3 個のファイル");
    expect(files("zh", 3)).toBe("3 个文件");
  });
});

describe("folder row memo", () => {
  const open = () => undefined;
  const onDeleted = () => undefined;
  const onItemFocus = () => undefined;
  const props = (status: FolderStatus) => ({
    folder: folder(status),
    online: true,
    open,
    onDeleted,
    hasGroups: false,
    card: false,
    index: 0,
    tabIndex: 0 as const,
    onItemFocus,
    markedCount: 0,
    selection: null,
    alert: null,
    estimate: { kind: "estimating" } as const,
  });

  // Every snapshot brings new folder objects; a row draws again only when its folder changed.
  it("treats a new folder object with the same content as the same row", () => {
    expect(sameRowProps(props({ kind: "upToDate" }), props({ kind: "upToDate" }))).toBe(true);
    expect(
      sameRowProps(props({ kind: "uploading", count: 3 }), props({ kind: "uploading", count: 2 })),
    ).toBe(false);
    expect(
      sameRowProps(props({ kind: "upToDate" }), { ...props({ kind: "upToDate" }), online: false }),
    ).toBe(false);
    expect(
      sameRowProps(props({ kind: "upToDate" }), { ...props({ kind: "upToDate" }), tabIndex: -1 }),
    ).toBe(false);
    expect(
      sameRowProps(props({ kind: "upToDate" }), { ...props({ kind: "upToDate" }), card: true }),
    ).toBe(false);
    // The row menu offers "In Gruppe verschieben" once there are groups.
    expect(
      sameRowProps(props({ kind: "upToDate" }), {
        ...props({ kind: "upToDate" }),
        hasGroups: true,
      }),
    ).toBe(false);
    // A mark and the number of marks (the menu names it) draw the row again.
    expect(
      sameRowProps(props({ kind: "upToDate" }), {
        ...props({ kind: "upToDate" }),
        markedCount: 2,
      }),
    ).toBe(false);
  });
});

describe("folder name breaks", () => {
  it("allows a line break only after a dot, an underscore or a hyphen", () => {
    expect(nameParts("www.example.com")).toEqual(["www.", "example.", "com"]);
    expect(nameParts("drive.example.org")).toEqual(["drive.", "example.", "org"]);
    expect(nameParts("Kundenprojekt_Nordwind-2026")).toEqual([
      "Kundenprojekt_",
      "Nordwind-",
      "2026",
    ]);
  });

  it("keeps every letter, so the name reads and compares as before", () => {
    for (const name of ["Fotos", "a..b", "-x-", "Steuer 2025.pdf", "", "...", "name."]) {
      expect(nameParts(name).join(""), name).toBe(name);
    }
  });

  it("leaves a name without separators whole, spaces break by themselves", () => {
    expect(nameParts("Wedding photos of Anna")).toEqual(["Wedding photos of Anna"]);
  });
});
