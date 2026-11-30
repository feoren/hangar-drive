import { describe, expect, it } from "vitest";

import type { Folder, FolderStatus } from "../backend/types";
import { createTranslator, LANGUAGES, type Language } from "../i18n";
import {
  folderContentParts,
  folderContentText,
  folderCountText,
  folderHints,
  folderMark,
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
    freezeDays: null,
    notSyncedCount: 0,
    heldCount: 0,
    bytes: null,
    fileCount: null,
    excludedCount: 0,
  };
}

describe("folder tone", () => {
  it("is green only for a folder that is done while the server answers", () => {
    expect(folderTone(folder({ kind: "upToDate" }), true)).toBe("is-ok");
    expect(folderTone(folder({ kind: "upToDate" }), false)).toBe("is-quiet");
  });

  it("is red for every state that needs the person, online or not", () => {
    for (const reason of [
      "missing",
      "olderState",
      "removedHeads",
      "treeLimit",
      "tooLarge",
      "suspicious",
      "unknown",
      "unreadable",
    ] as const) {
      for (const online of [true, false]) {
        expect(folderTone(folder({ kind: "stopped", reason }), online)).toBe("is-stopped");
      }
    }
  });

  it("stays neutral while syncing or paused", () => {
    expect(folderTone(folder({ kind: "uploading", count: 3 }), true)).toBe("is-active");
    expect(folderTone(folder({ kind: "downloading", count: 3 }), true)).toBe("is-active");
    expect(folderTone(folder({ kind: "paused" }), true)).toBe("is-quiet");
  });
});

describe("folder mark", () => {
  it("gives every state its own shape, so color is never the only signal", () => {
    const marks = [
      folderMark(folder({ kind: "upToDate" }), true),
      folderMark(folder({ kind: "uploading", count: 3 }), true),
      folderMark(folder({ kind: "downloading", count: 3 }), true),
      folderMark(folder({ kind: "paused" }), true),
      folderMark(folder({ kind: "stopped", reason: "missing" }), true),
    ];
    expect(marks).toEqual(["ok", "up", "down", "paused", "stopped"]);
  });

  it("shows a done folder as quiet while the server does not answer", () => {
    expect(folderMark(folder({ kind: "upToDate" }), false)).toBe("quiet");
    expect(folderMark(folder({ kind: "stopped", reason: "tooLarge" }), false)).toBe("stopped");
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
    expect(folderShortStatusText(up, de)).toBe("Lädt hoch · 9.222");
    expect(folderStatusText(up, de)).toBe("9.222 Dateien werden hochgeladen");
    const down = folder({ kind: "downloading", count: 1 });
    expect(folderShortStatusText(down, de)).toBe("Lädt herunter · 1");
    expect(folderShortStatusText(up, createTranslator("en"))).toBe("Uploading · 9,222");
  });

  it("keeps the states that are short already", () => {
    for (const status of [{ kind: "upToDate" }, { kind: "paused" }] as const) {
      expect(folderShortStatusText(folder(status), de)).toBe(folderStatusText(folder(status), de));
    }
  });

  // ADR 0001, amendment "suspicious local changes": files held back for looking encrypted are not
  // "up to date"; the status names them as skipped, and the hint would only say it twice.
  it("names files held back instead of 'up to date'", () => {
    const held = { ...folder({ kind: "upToDate" }), notSyncedCount: 3, heldCount: 2 };
    expect(folderShortStatusText(held, de)).toBe("3 ausgelassen");
    expect(folderStatusText(held, de)).toBe("Aktuell, 2 Dateien zurückgehalten");
    expect(heldInStatus(held)).toBe(true);
    expect(folderHints(held, de)).toEqual([]);
    // Without held files the skipped entries stay a hint next to "up to date".
    const skipped = { ...held, heldCount: 0 };
    expect(folderShortStatusText(skipped, de)).toBe("Aktuell");
    expect(folderHints(skipped, de).map((hint) => hint.short)).toEqual(["3 ausgelassen"]);
    for (const language of LANGUAGES) {
      const t = createTranslator(language);
      const upToDate = folderStatusText(folder({ kind: "upToDate" }), t);
      for (const count of [1, 2, 5, 22]) {
        const text = folderStatusText({ ...held, heldCount: count }, t);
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
    expect(folderShortStatusText(damaged, de)).toBe("Zustand beschädigt");
    expect(folderShortStatusText(newer, de)).toBe("Aktualisierung nötig");
    expect(folderStatusText(damaged, de)).toBe("Angehalten: gespeicherter Zustand nicht lesbar");
    expect(unopened(damaged) && unopened(newer)).toBe(true);
    expect(unopened(folder({ kind: "stopped", reason: "missing" }))).toBe(false);
  });

  it("names a stopped folder's reason in a few words", () => {
    const stopped = folder({ kind: "stopped", reason: "removedHeads" });
    expect(folderShortStatusText(stopped, de)).toBe("Gerät entfernt");
    expect(folderStatusText(stopped, de)).toBe("Angehalten: Änderungen eines entfernten Geräts");
    expect(folderShortStatusText(folder({ kind: "stopped", reason: "missing" }), de)).toBe(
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
        ] as const
      ).map((reason) => ({ kind: "stopped", reason }) as const),
    ] as const;
    for (const language of LANGUAGES) {
      const t = createTranslator(language);
      for (const status of statuses) {
        const what = `${language} ${status.kind} ${"reason" in status ? status.reason : ""}`;
        const short = folderShortStatusText(folder(status), t);
        // A Chinese or Japanese sentence is about as short as its words; the others lose a word.
        if (language !== "zh" && language !== "ja") {
          expect(short.length, what).toBeLessThan(folderStatusText(folder(status), t).length);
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
