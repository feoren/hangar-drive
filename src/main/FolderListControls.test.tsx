// @vitest-environment happy-dom

import { act } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";

import {
  all,
  button,
  cleanup,
  click,
  flush,
  key,
  renderApp,
  renderWith,
  type,
} from "../test/harness";

afterEach(() => {
  cleanup();
  window.localStorage.clear();
  vi.restoreAllMocks();
});

function shownFolders(): string[] {
  return all(".folder-row .row-name").map((name) => name.textContent);
}

function chips(): HTMLElement[] {
  return all(".state-filter button");
}

function chip(label: string): HTMLElement {
  const found = chips().find((element) =>
    (element.getAttribute("aria-label") ?? element.textContent).startsWith(label),
  );
  if (!found) throw new Error(`no filter "${label}"`);
  return found;
}

function count(): string {
  return document.querySelector(".section-count")?.textContent ?? "";
}

function head(key: "name" | "size" | "state"): HTMLElement {
  const found = document.querySelector<HTMLElement>(`.column-head.is-${key}`);
  if (!found) throw new Error(`no column head ${key}`);
  return found;
}

function search(): HTMLInputElement {
  const input = document.querySelector('input[type="search"]');
  if (!(input instanceof HTMLInputElement)) throw new Error("no search field");
  return input;
}

/** The mixed scenario in its own order (scenarios.ts `mixedStatesState`). */
const ALL_FOLDERS = [
  "Dokumente",
  "Fotos",
  "Projekte 10",
  "Projekte 2",
  "Videos",
  "Archiv",
  "Rohdaten",
  "Code",
  "USB-Stick",
  "Ärztebriefe",
  "Musik",
  "Fotos",
  "Rezepte",
  "Schule",
];

describe("state filter (UX 6.3)", () => {
  it("offers every state with its count, 'All' pressed, in one labelled group", async () => {
    await renderApp("mixedStates");
    const group = document.querySelector(".state-filter");
    expect(group?.getAttribute("role")).toBe("group");
    expect(group?.getAttribute("aria-label")).toBe("Ordner nach Zustand zeigen");
    expect(chips().map((element) => element.textContent)).toEqual([
      "Alle",
      "Wird synchronisiert4",
      "Fertig6",
      "Braucht dich2",
      "Wartet2",
    ]);
    // The count is read with its state, never as a lone number.
    expect(chip("Wird synchronisiert").getAttribute("aria-label")).toBe(
      "Wird synchronisiert, 4 Ordner",
    );
    expect(chip("Alle").getAttribute("aria-pressed")).toBe("true");
    expect(chip("Fertig").getAttribute("aria-pressed")).toBe("false");
    // Plain buttons in the tab order: Enter and Space work as for any button.
    for (const element of chips()) {
      expect(element.tagName).toBe("BUTTON");
      expect(element.getAttribute("type")).toBe("button");
      expect(element.tabIndex).toBe(0);
    }
    expect(shownFolders()).toEqual(ALL_FOLDERS);
    expect(count()).toBe("14");
  });

  it("sorts the folders into the filters by the same look as their icons", async () => {
    await renderApp("mixedStates");
    const toneFilter: Record<string, string> = {
      ok: "Fertig",
      busy: "Wird synchronisiert",
      quiet: "Wartet",
      ask: "Braucht dich",
      error: "Braucht dich",
    };
    for (const label of ["Wird synchronisiert", "Fertig", "Braucht dich", "Wartet"]) {
      await click(chip(label));
      const tones = all(".folder-row .row-icon").map((icon) => icon.dataset.tone ?? "");
      expect(tones.length).toBeGreaterThan(0);
      for (const tone of tones) expect(toneFilter[tone], `${label}: ${tone}`).toBe(label);
      await click(chip(label));
    }
  });

  it("shows only the chosen state, says how many in the count, and all again on a second click", async () => {
    await renderApp("mixedStates");
    await click(chip("Wird synchronisiert"));
    expect(shownFolders()).toEqual(["Fotos", "Projekte 10", "Videos", "Musik"]);
    expect(chip("Wird synchronisiert").getAttribute("aria-pressed")).toBe("true");
    expect(chip("Alle").getAttribute("aria-pressed")).toBe("false");
    // The polite status next to the heading reads the hits once.
    expect(count()).toBe("4 von 14");
    expect(document.querySelector(".section-count")?.getAttribute("role")).toBe("status");
    await click(chip("Braucht dich"));
    expect(shownFolders()).toEqual(["Code", "USB-Stick"]);
    await click(chip("Braucht dich"));
    expect(shownFolders()).toEqual(ALL_FOLDERS);
    expect(count()).toBe("14");
  });

  it("keeps a state without folders in place but muted, and it does nothing", async () => {
    await renderApp("mixedStates");
    await type(search(), "Fotos");
    const asking = chip("Braucht dich");
    expect(asking.getAttribute("aria-disabled")).toBe("true");
    expect(asking.getAttribute("aria-label")).toBe("Braucht dich, 0 Ordner");
    await click(asking);
    expect(asking.getAttribute("aria-pressed")).toBe("false");
    expect(shownFolders()).toEqual(["Fotos", "Fotos"]);
  });

  it("says kindly when nothing is left and leads back to all folders", async () => {
    await renderApp("mixedStates");
    await click(chip("Braucht dich"));
    // The search narrows the filtered list down to nothing: the filter's own sentence speaks.
    await type(search(), "Fotos");
    expect(shownFolders()).toEqual([]);
    expect(document.querySelector(".list-empty")?.textContent).toContain(
      "Kein Ordner braucht dich gerade.",
    );
    expect(count()).toBe("0 von 14");
    // The pressed filter stays usable although it holds nothing now.
    expect(chip("Braucht dich").getAttribute("aria-disabled")).toBeNull();
    const back = vi.spyOn(window, "requestAnimationFrame").mockImplementation((callback) => {
      callback(0);
      return 0;
    });
    await click(button(/^Alle Ordner zeigen$/));
    expect(back).toHaveBeenCalled();
    expect(shownFolders()).toEqual(["Fotos", "Fotos"]);
    expect(document.activeElement).toBe(chip("Alle"));
  });

  it("keeps the search's own sentence when the search alone finds nothing", async () => {
    await renderApp("mixedStates");
    await click(chip("Fertig"));
    await type(search(), "gibt es nicht");
    expect(document.querySelector(".list-empty")?.textContent).toBe(
      "Kein Ordner passt zu „gibt es nicht“.",
    );
    expect(document.querySelector(".list-empty button")).toBeNull();
  });

  it("is not kept: a new window starts with every folder", async () => {
    const { mock } = await renderApp("mixedStates");
    await click(chip("Fertig"));
    expect(shownFolders()).toHaveLength(6);
    await renderWith(mock);
    expect(chip("Alle").getAttribute("aria-pressed")).toBe("true");
    expect(shownFolders()).toHaveLength(14);
  });

  it("counts the folders of the shown group only, and an empty result names the filter", async () => {
    const { mock } = await renderApp("mixedStates");
    await mock.setFolderGroups([{ id: "g1", name: "Arbeit", folders: ["f-code", "f-docs"] }]);
    await renderWith(mock);
    await click(button(/^Arbeit$/));
    expect(shownFolders()).toEqual(["Dokumente", "Code"]);
    expect(chip("Fertig").getAttribute("aria-label")).toBe("Fertig, 1 Ordner");
    expect(chip("Wird synchronisiert").getAttribute("aria-disabled")).toBe("true");
    await click(chip("Braucht dich"));
    expect(shownFolders()).toEqual(["Code"]);
    expect(count()).toBe("1 von 2");
  });

  it("shows no filter while a few folders fit in sight at once", async () => {
    await renderApp();
    expect(document.querySelector(".state-filter")).toBeNull();
    await renderApp("empty");
    expect(document.querySelector(".state-filter")).toBeNull();
  });
});

describe("column heads (UX 6.3)", () => {
  it("label the list's columns in reading order, in a labelled group", async () => {
    await renderApp("mixedStates");
    const group = document.querySelector(".folder-columns");
    expect(group?.getAttribute("role")).toBe("group");
    expect(group?.getAttribute("aria-label")).toBe("Sortieren");
    expect(all(".column-head").map((element) => element.textContent)).toEqual([
      "Name",
      "Größe",
      "Zustand",
    ]);
    expect(head("size").getAttribute("title")).toBe("Nach Größe sortieren");
    expect(all(".column-head").every((element) => element.tagName === "BUTTON")).toBe(true);
  });

  it("sort by name, turn around on the second click and give the order back on the third", async () => {
    await renderApp("mixedStates");
    await click(head("name"));
    expect(shownFolders()).toEqual([
      "Archiv",
      "Ärztebriefe",
      "Code",
      "Dokumente",
      "Fotos",
      "Fotos",
      "Musik",
      "Projekte 2",
      "Projekte 10",
      "Rezepte",
      "Rohdaten",
      "Schule",
      "USB-Stick",
      "Videos",
    ]);
    // Equal names stay in a fixed order: by their path.
    const photos = all(".folder-row")
      .filter((row) => row.querySelector(".row-name")?.textContent === "Fotos")
      .map((row) => row.querySelector(".row-sub")?.getAttribute("title"));
    expect(photos).toEqual(["D:\\Fotos", "E:\\Sicherung\\Fotos"]);
    expect(head("name").dataset.sorted).toBe("asc");
    expect(head("name").getAttribute("aria-label")).toBe("Name, sortiert von A bis Z");
    expect(head("name").querySelector(".column-arrow")).not.toBeNull();
    expect(head("size").querySelector(".column-arrow")).toBeNull();
    expect(document.querySelector(".folder-columns [role='status']")?.textContent).toBe(
      "Name, sortiert von A bis Z",
    );
    await click(head("name"));
    expect(shownFolders()[0]).toBe("Videos");
    expect(head("name").getAttribute("aria-label")).toBe("Name, sortiert von Z bis A");
    await click(head("name"));
    expect(shownFolders()).toEqual(ALL_FOLDERS);
    expect(head("name").dataset.sorted).toBeUndefined();
    expect(document.querySelector(".folder-columns [role='status']")?.textContent).toBe(
      "Ursprüngliche Reihenfolge",
    );
  });

  it("sort the largest first, a size not known yet last, and by state from what needs you", async () => {
    await renderApp("mixedStates");
    await click(head("size"));
    const bySize = shownFolders();
    expect(bySize.slice(0, 3)).toEqual(["Videos", "Fotos", "Fotos"]);
    expect(bySize.at(-1)).toBe("Musik");
    expect(head("size").getAttribute("aria-label")).toBe("Größe, sortiert: größte zuerst");
    await click(head("state"));
    expect(shownFolders().slice(0, 2)).toEqual(["USB-Stick", "Code"]);
    expect(shownFolders().at(-1)).toBe("Schule");
    expect(head("size").dataset.sorted).toBeUndefined();
  });

  it("keep the sort for the next window, and ignore a kept value they do not know", async () => {
    const { mock } = await renderApp("mixedStates");
    await click(head("size"));
    expect(window.localStorage.getItem("hangar-drive.folderSort")).toBe("size:desc");
    await renderWith(mock);
    expect(head("size").dataset.sorted).toBe("desc");
    expect(shownFolders()[0]).toBe("Videos");
    window.localStorage.setItem("hangar-drive.folderSort", "date:sideways");
    await renderWith(mock);
    expect(shownFolders()).toEqual(ALL_FOLDERS);
    // Back to the list's own order, nothing is kept.
    await click(head("size"));
    await click(head("size"));
    await click(head("size"));
    expect(window.localStorage.getItem("hangar-drive.folderSort")).toBeNull();
  });

  it("start in the list's own order when the storage is blocked", async () => {
    vi.spyOn(Storage.prototype, "getItem").mockImplementation(() => {
      throw new Error("blocked");
    });
    vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
      throw new Error("blocked");
    });
    await renderApp("mixedStates");
    expect(shownFolders()).toEqual(ALL_FOLDERS);
    await click(head("name"));
    expect(shownFolders()[0]).toBe("Archiv");
  });

  it("belong to the list: the cards keep their own order and have no heads", async () => {
    await renderApp("mixedStates");
    await click(head("name"));
    await click(button("Kacheln"));
    await flush();
    expect(document.querySelector(".folder-columns")).toBeNull();
    expect(shownFolders()).toEqual(ALL_FOLDERS);
    // The filter works on the cards too.
    await click(chip("Wartet"));
    expect(shownFolders()).toEqual(["Archiv", "Rohdaten"]);
  });

  it("mark a Shift+click run and move the arrow keys in the order shown, not the list's own", async () => {
    await renderApp("mixedStates");
    await click(head("name"));
    // Sorted: Archiv, Ärztebriefe, Code, Dokumente; in the list's own order Dokumente is first and
    // Archiv sixth, so a run in that order would take along Fotos, Projekte and Videos.
    await mouseClick(row("Archiv"));
    await mouseClick(row("Dokumente"), { shiftKey: true });
    expect(marked()).toEqual(["Archiv", "Ärztebriefe", "Code", "Dokumente"]);
    row("Archiv").focus();
    await key(row("Archiv"), "ArrowDown");
    expect(document.activeElement).toBe(row("Ärztebriefe"));
    // Narrowed by the filter, a run takes only the folders in sight.
    await click(chip("Wartet"));
    await mouseClick(row("Archiv"));
    await mouseClick(row("Rohdaten"), { shiftKey: true });
    expect(marked()).toEqual(["Archiv", "Rohdaten"]);
  });
});

function row(name: string): HTMLElement {
  const found = all(".folder-row .row-main").find(
    (entry) => entry.querySelector(".row-name")?.textContent === name,
  );
  if (!found) throw new Error(`no row ${name}`);
  return found;
}

function marked(): string[] {
  return all(".folder-row.is-marked .row-name").map((name) => name.textContent);
}

/** A mouse click as a person makes it (`detail` 1), optionally with Shift. */
async function mouseClick(target: HTMLElement, init: MouseEventInit = {}): Promise<void> {
  await act(async () => {
    target.dispatchEvent(
      new MouseEvent("click", { bubbles: true, cancelable: true, detail: 1, ...init }),
    );
    await Promise.resolve();
  });
}

describe("the size of the folders beside their count", () => {
  /** The size as a screen reader reads it: without the separator, which is decoration. */
  function size(): string | null {
    const element = document.querySelector(".section-size");
    if (element === null) return null;
    const separator = element.querySelector(".section-separator")?.textContent ?? "";
    // The narrow and the no-break spaces `Intl` puts before a unit, made plain.
    return element.textContent.slice(separator.length).replace(/[\u00a0\u202f]/g, " ");
  }

  it("adds up the folders, as a floor while one is not scanned yet, outside the live count", async () => {
    await renderApp("mixedStates");
    // "Musik" has no size before its first scan, so the sum of the others is only a floor.
    expect(size()).toBe("mindestens 360 GB");
    expect(count()).toBe("14");
    expect(document.querySelector(".section-size")?.closest('[role="status"]')).toBeNull();
    const separator = document.querySelector(".section-size .section-separator");
    expect(separator?.getAttribute("aria-hidden")).toBe("true");
    expect(separator?.textContent).toBe("·");
  });

  it("names the part in sight of the whole while a filter or a search narrows the list", async () => {
    await renderApp("mixedStates");
    await click(chip("Fertig"));
    expect(count()).toBe("6 von 14");
    expect(size()).toBe("64,2 GB von mindestens 360 GB");
    await click(chip("Fertig"));
    await type(search(), "Musik");
    // The only hit has no size yet: no sum rather than a made-up one.
    expect(count()).toBe("1 von 14");
    expect(size()).toBeNull();
  });
});
