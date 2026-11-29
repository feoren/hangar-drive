// @vitest-environment happy-dom

import { act } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";

import type { MockBackend } from "../backend/mock/mockBackend";
import { revealScroll, wheelScroll } from "./FolderGroups";
import {
  all,
  button,
  cleanup,
  click,
  dialog,
  dialogTitle,
  field,
  key,
  renderApp,
  renderWith,
  text,
  type,
} from "../test/harness";

afterEach(() => {
  cleanup();
  window.localStorage.clear();
  vi.restoreAllMocks();
});

function tabs(): HTMLElement[] {
  return all('[role="tablist"] [role="tab"]');
}

function selectedTab(): string | null {
  return document.querySelector('[role="tab"][aria-selected="true"]')?.textContent ?? null;
}

function shownFolders(): string[] {
  return all(".folder-row .row-name").map((name) => name.textContent);
}

function search(): HTMLInputElement {
  const input = document.querySelector('input[type="search"]');
  if (!(input instanceof HTMLInputElement)) throw new Error("no search field");
  return input;
}

/** Creates a group through "Neue Gruppe" (the button next to the search, or "+" in the bar). */
async function newGroup(name: string): Promise<void> {
  await click(button(/^Neue Gruppe$/));
  expect(dialogTitle()).toBe("Neue Gruppe");
  await type(field("Name"), name);
  await click(button(/^Anlegen$/));
}

async function moveTo(folder: string, group: string): Promise<void> {
  await click(`Aktionen für „${folder}“`);
  await click("In Gruppe verschieben …");
  expect(dialogTitle()).toBe(`„${folder}“ verschieben`);
  await click(button(new RegExp(`^${group}$`)));
}

async function withGroups(mock: MockBackend): Promise<void> {
  await mock.setFolderGroups([
    { id: "g1", name: "Arbeit", folders: ["f-main"] },
    { id: "g2", name: "Privat", folders: ["f-photos"] },
  ]);
  await renderWith(mock);
}

describe("folder groups (UX 6.3)", () => {
  it("shows no tab bar before the first group, only a quiet button next to the search", async () => {
    await renderApp();
    expect(document.querySelector('[role="tablist"]')).toBeNull();
    const add = button(/^Neue Gruppe$/);
    expect(add.closest(".folder-tools")).not.toBeNull();
  });

  it("creates a group, shows it as a tab and keeps it in the settings", async () => {
    const { mock } = await renderApp();
    await newGroup("Arbeit");
    expect(mock.calls).toContain("setFolderGroups:Arbeit");
    expect(tabs().map((tab) => tab.textContent)).toEqual(["Alle", "Arbeit"]);
    // The new group is shown at once, still empty, with a word on how to fill it.
    expect(selectedTab()).toBe("Arbeit");
    expect(text()).toContain("In dieser Gruppe ist noch kein Ordner.");
    expect(shownFolders()).toEqual([]);
    await renderWith(mock);
    expect(tabs().map((tab) => tab.textContent)).toEqual(["Alle", "Arbeit"]);
  });

  it("refuses a name that is empty or already taken", async () => {
    const { mock } = await renderApp();
    await withGroups(mock);
    await click(button(/^Neue Gruppe$/));
    await click(button(/^Anlegen$/));
    expect(dialog()?.textContent).toContain("Gib einen Namen ein.");
    await type(field("Name"), "privat");
    expect(dialog()?.textContent).toContain("Eine Gruppe mit diesem Namen gibt es schon.");
    await click(button(/^Anlegen$/));
    expect(dialog()).not.toBeNull();
  });

  it("moves a folder into a group from its row menu; it is in one group only", async () => {
    const { mock } = await renderApp();
    await newGroup("Arbeit");
    await click(button(/^Alle$/));
    expect(shownFolders()).toEqual(["Hangar Drive", "Fotos"]);
    await moveTo("Fotos", "Arbeit");
    expect(dialog()).toBeNull();
    await click(button(/^Arbeit$/));
    expect(shownFolders()).toEqual(["Fotos"]);
    // "Add folder" belongs to "Alle"; a group shows its own folders only.
    expect(document.querySelector(".add-row")).toBeNull();
    // The dialog marks where the folder is, and "Keine Gruppe" takes it out again.
    await click(`Aktionen für „Fotos“`);
    await click("In Gruppe verschieben …");
    expect(button(/^Arbeit$/).getAttribute("aria-pressed")).toBe("true");
    await click(button(/^Keine Gruppe$/));
    expect(shownFolders()).toEqual([]);
    expect(mock.calls.filter((call) => call.startsWith("setFolderGroups"))).toHaveLength(3);
  });

  it("is a tablist: arrow keys, Home and End move and show the tab", async () => {
    const { mock } = await renderApp();
    await withGroups(mock);
    const list = document.querySelector('[role="tablist"]');
    expect(list?.getAttribute("aria-label")).toBe("Ordnergruppen");
    const [first] = tabs();
    if (!first || !list) throw new Error("no tabs");
    expect(tabs().map((tab) => tab.tabIndex)).toEqual([0, -1, -1]);
    first.focus();
    await key(first, "ArrowRight");
    expect(selectedTab()).toBe("Arbeit");
    expect(document.activeElement?.textContent).toBe("Arbeit");
    expect(shownFolders()).toEqual(["Hangar Drive"]);
    await key(document.activeElement ?? list, "End");
    expect(selectedTab()).toBe("Privat");
    expect(shownFolders()).toEqual(["Fotos"]);
    await key(document.activeElement ?? list, "ArrowRight");
    expect(selectedTab()).toBe("Alle");
    await key(document.activeElement ?? list, "ArrowLeft");
    expect(selectedTab()).toBe("Privat");
    await key(document.activeElement ?? list, "Home");
    expect(selectedTab()).toBe("Alle");
    // The panel is labelled by the shown tab.
    const panel = document.querySelector('[role="tabpanel"]');
    expect(panel?.getAttribute("aria-labelledby")).toBe(
      document.querySelector('[role="tab"][aria-selected="true"]')?.id,
    );
  });

  it("renames and deletes a group from its menu; the folders stay under Alle", async () => {
    const { mock } = await renderApp();
    await withGroups(mock);
    await click(button(/^Privat$/));
    await click("Aktionen für „Privat“");
    await click("Umbenennen");
    expect(dialogTitle()).toBe("Gruppe umbenennen");
    await type(field("Name"), "Familie");
    await click(button(/^Speichern$/));
    expect(tabs().map((tab) => tab.textContent)).toEqual(["Alle", "Arbeit", "Familie"]);
    await click("Aktionen für „Familie“");
    await click("Gruppe löschen");
    expect(tabs().map((tab) => tab.textContent)).toEqual(["Alle", "Arbeit"]);
    expect(selectedTab()).toBe("Alle");
    expect(text()).toContain("„Familie“ ist gelöscht. Die Ordner bleiben unter „Alle“.");
    expect(shownFolders()).toEqual(["Hangar Drive", "Fotos"]);
  });

  it("takes a deletion back from its line, with the group's folders", async () => {
    const { mock } = await renderApp();
    await withGroups(mock);
    await click(button(/^Privat$/));
    await click("Aktionen für „Privat“");
    await click("Gruppe löschen");
    expect(tabs().map((tab) => tab.textContent)).toEqual(["Alle", "Arbeit"]);
    await click(button(/^Rückgängig$/));
    expect(tabs().map((tab) => tab.textContent)).toEqual(["Alle", "Arbeit", "Privat"]);
    expect(selectedTab()).toBe("Privat");
    expect(shownFolders()).toEqual(["Fotos"]);
    expect(text()).not.toContain("ist gelöscht");
    // Kept: the next start shows the group again.
    await renderWith(mock);
    expect(tabs().map((tab) => tab.textContent)).toEqual(["Alle", "Arbeit", "Privat"]);
  });

  it("opens the group menu with Shift+F10 on the shown tab", async () => {
    const { mock } = await renderApp();
    await withGroups(mock);
    await click(button(/^Arbeit$/));
    const tab = document.querySelector<HTMLElement>('[role="tab"][aria-selected="true"]');
    if (!tab) throw new Error("no tab");
    await key(tab, "F10", { shiftKey: true });
    expect(all('[role="menuitem"]').map((item) => item.textContent)).toEqual([
      "Umbenennen",
      "Gruppe löschen",
    ]);
  });

  it("remembers the shown tab for the next start of the window", async () => {
    const { mock } = await renderApp();
    await withGroups(mock);
    await click(button(/^Privat$/));
    await renderWith(mock);
    expect(selectedTab()).toBe("Privat");
  });
});

describe("folder search (UX 6.3)", () => {
  it("sits before the view switch and 'Add folder' at the same height", async () => {
    await renderApp();
    const tools = document.querySelector(".folder-tools");
    expect(Array.from(tools?.children ?? [], (child) => child.className)).toEqual([
      "search",
      "tool-button",
      "segmented",
      "tool-button add-button",
    ]);
    expect(search().getAttribute("placeholder")).toBe("Ordner suchen");
  });

  it("filters by name and path, without case and accents, and clears with ✕ and Escape", async () => {
    await renderApp();
    await type(search(), "FOTO");
    expect(shownFolders()).toEqual(["Fotos"]);
    expect(document.querySelector(".add-row")).toBeNull();
    await click(button(/^Suche leeren$/));
    expect(search().value).toBe("");
    expect(shownFolders()).toEqual(["Hangar Drive", "Fotos"]);
    await type(search(), "users\\alex");
    expect(shownFolders()).toEqual(["Hangar Drive"]);
    await key(search(), "Escape");
    expect(search().value).toBe("");
    expect(shownFolders()).toEqual(["Hangar Drive", "Fotos"]);
  });

  it("says so in a short line when nothing matches", async () => {
    await renderApp();
    await type(search(), "Steuer");
    expect(shownFolders()).toEqual([]);
    expect(text()).toContain("Kein Ordner passt zu „Steuer“.");
  });

  it("searches only the shown group", async () => {
    const { mock } = await renderApp();
    await withGroups(mock);
    await click(button(/^Arbeit$/));
    await type(search(), "fotos");
    expect(shownFolders()).toEqual([]);
    await click(button(/^Alle$/));
    expect(shownFolders()).toEqual(["Fotos"]);
  });
});

describe("a tab bar wider than the window", () => {
  it("scrolls a tab into sight as little as needed, and not at all when it is in sight", () => {
    const bar = { scrollLeft: 100, width: 300 };
    expect(revealScroll(bar, { left: 150, width: 60 })).toBe(100);
    // Cut at the left: its start comes to the left edge.
    expect(revealScroll(bar, { left: 80, width: 60 })).toBe(80);
    // Cut at the right: its end comes to the right edge.
    expect(revealScroll(bar, { left: 380, width: 60 })).toBe(140);
    // Wider than the bar: its start shows.
    expect(revealScroll(bar, { left: 500, width: 400 })).toBe(500);
  });

  it("turns the mouse wheel sideways only while there is room to scroll", () => {
    const bar = { scrollLeft: 0, width: 300, content: 900 };
    expect(wheelScroll(bar, 0, 120)).toBe(120);
    expect(wheelScroll({ ...bar, scrollLeft: 550 }, 0, 120)).toBe(600);
    // At the end the turn goes to the page; a bar that fits never takes the wheel.
    expect(wheelScroll({ ...bar, scrollLeft: 600 }, 0, 120)).toBeNull();
    expect(wheelScroll({ ...bar, scrollLeft: 0 }, 0, -120)).toBeNull();
    expect(wheelScroll({ ...bar, content: 300 }, 0, 120)).toBeNull();
    // A touchpad's sideways swipe scrolls the bar by itself.
    expect(wheelScroll(bar, 80, 10)).toBeNull();
  });

  it("brings the shown tab into sight and scrolls with the wheel in the window", async () => {
    const { mock } = await renderApp();
    await mock.setFolderGroups(
      Array.from({ length: 12 }, (_, index) => ({
        id: `g${String(index)}`,
        name: `Gruppe ${String(index + 1)}`,
        folders: [],
      })),
    );
    await renderWith(mock);
    const list = document.querySelector<HTMLElement>('[role="tablist"]');
    if (!list) throw new Error("no tablist");
    // happy-dom lays nothing out: 13 tabs of 80 px in a bar of 300 px.
    Object.defineProperty(list, "clientWidth", { configurable: true, value: 300 });
    Object.defineProperty(list, "scrollWidth", { configurable: true, value: 13 * 80 });
    tabs().forEach((tab, index) => {
      Object.defineProperty(tab, "offsetLeft", { configurable: true, value: index * 80 });
      Object.defineProperty(tab, "offsetWidth", { configurable: true, value: 80 });
    });
    await click(button(/^Gruppe 12$/));
    // The last tab (index 12) ends at 1040: the bar scrolls to 740.
    expect(list.scrollLeft).toBe(740);
    const turn = new WheelEvent("wheel", { deltaY: -100, cancelable: true, bubbles: true });
    list.dispatchEvent(turn);
    expect(list.scrollLeft).toBe(640);
    expect(turn.defaultPrevented).toBe(true);
  });
});

/** The row's main button of a folder. */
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

/** A mouse click as a person makes it (`detail` 1), optionally with Ctrl or Shift. */
async function mouseClick(target: HTMLElement, init: MouseEventInit = {}): Promise<void> {
  await act(async () => {
    target.dispatchEvent(
      new MouseEvent("click", { bubbles: true, cancelable: true, detail: 1, ...init }),
    );
    await Promise.resolve();
  });
}

async function pointer(
  target: EventTarget,
  kind: "pointerdown" | "pointermove" | "pointerup",
  x: number,
  y: number,
): Promise<void> {
  await act(async () => {
    target.dispatchEvent(
      new PointerEvent(kind, {
        bubbles: true,
        button: 0,
        pointerType: "mouse",
        clientX: x,
        clientY: y,
      }),
    );
    await Promise.resolve();
  });
}

function tab(name: string): HTMLElement {
  const found = tabs().find((entry) => entry.textContent === name);
  if (!found) throw new Error(`no tab ${name}`);
  return found;
}

describe("several folders at once", () => {
  it("marks with a click, adds with Ctrl+click and clears with Escape", async () => {
    const { mock } = await renderApp();
    await newGroup("Arbeit");
    await click(button(/^Alle$/));
    await mouseClick(row("Hangar Drive"));
    expect(marked()).toEqual(["Hangar Drive"]);
    await mouseClick(row("Fotos"), { ctrlKey: true });
    expect(marked()).toEqual(["Hangar Drive", "Fotos"]);
    expect(document.querySelector(".section-count")?.textContent).toBe("2 · 2 ausgewählt");
    expect(row("Fotos").getAttribute("aria-label")).toContain("ausgewählt");
    // A plain click opens nothing: only Enter and a double click open a folder.
    expect(mock.calls.filter((call) => call.startsWith("openFolder"))).toEqual([]);
    await key(row("Fotos"), "Escape");
    expect(marked()).toEqual([]);
  });

  it("marks and unmarks the focused folder with Space", async () => {
    await renderApp();
    await key(row("Fotos"), " ");
    expect(marked()).toEqual(["Fotos"]);
    await key(row("Fotos"), " ");
    expect(marked()).toEqual([]);
  });

  it("moves every marked folder through the row menu of one of them", async () => {
    await renderApp();
    await newGroup("Arbeit");
    await click(button(/^Alle$/));
    await mouseClick(row("Hangar Drive"));
    await mouseClick(row("Fotos"), { shiftKey: true });
    await click(`Aktionen für „Fotos“`);
    await click("2 Ordner in Gruppe verschieben …");
    expect(dialogTitle()).toBe("2 Ordner verschieben");
    await click(button(/^Arbeit$/));
    await click(button(/^Arbeit$/));
    expect(shownFolders()).toEqual(["Hangar Drive", "Fotos"]);
  });

  it("moves marked folders by dragging them onto a tab, and out again onto Alle", async () => {
    const { mock } = await withGroupsAndRender();
    await click(button(/^Alle$/));
    await mouseClick(row("Hangar Drive"));
    await mouseClick(row("Fotos"), { ctrlKey: true });
    const target = tab("Privat");
    const spot = vi.spyOn(document, "elementFromPoint").mockReturnValue(target);
    await pointer(row("Fotos"), "pointerdown", 100, 100);
    // A few pixels are still a click; past the threshold the drag starts.
    await pointer(window, "pointermove", 102, 101);
    expect(document.querySelector(".drag-ghost")).toBeNull();
    await pointer(window, "pointermove", 140, 60);
    expect(document.querySelector(".drag-ghost")?.textContent).toBe("2 Ordner");
    expect(target.classList.contains("is-drop-target")).toBe(true);
    await pointer(window, "pointerup", 140, 60);
    expect(document.querySelector(".drag-ghost")).toBeNull();
    expect(marked()).toEqual([]);
    await click(tab("Privat"));
    expect(shownFolders()).toEqual(["Hangar Drive", "Fotos"]);
    // Dragging an unmarked folder carries it alone; "Alle" takes it out of every group.
    spot.mockReturnValue(tab("Alle"));
    await pointer(row("Fotos"), "pointerdown", 100, 100);
    await pointer(window, "pointermove", 160, 60);
    expect(document.querySelector(".drag-ghost")?.textContent).toBe("Fotos");
    await pointer(window, "pointerup", 160, 60);
    expect(shownFolders()).toEqual(["Hangar Drive"]);
    expect(mock.calls.filter((call) => call.startsWith("setFolderGroups")).length).toBeGreaterThan(
      2,
    );
  });

  it("ignores the click of a release and the second click of a double click", async () => {
    const { mock } = await withGroupsAndRender();
    await click(button(/^Alle$/));
    await mouseClick(row("Hangar Drive"));
    await mouseClick(row("Fotos"), { ctrlKey: true });
    // Released over the row itself, nowhere to drop: the click that follows keeps the marks.
    vi.spyOn(document, "elementFromPoint").mockReturnValue(row("Fotos"));
    await pointer(row("Fotos"), "pointerdown", 100, 100);
    await pointer(window, "pointermove", 140, 100);
    await pointer(window, "pointerup", 140, 100);
    await mouseClick(row("Fotos"));
    expect(marked()).toEqual(["Hangar Drive", "Fotos"]);
    // The second click of a double click leaves the marks; the double click opens the folder.
    await mouseClick(row("Fotos"), { detail: 2 });
    expect(marked()).toEqual(["Hangar Drive", "Fotos"]);
    await act(async () => {
      row("Fotos").dispatchEvent(new MouseEvent("dblclick", { bubbles: true, cancelable: true }));
      await Promise.resolve();
    });
    expect(mock.calls.filter((call) => call.startsWith("openFolder")).length).toBe(1);
  });

  it("marks a folder alone on a right click unless it is marked already", async () => {
    await withGroupsAndRender();
    await click(button(/^Alle$/));
    await mouseClick(row("Hangar Drive"));
    await mouseClick(row("Fotos"), { ctrlKey: true });
    const rightClick = async (name: string) => {
      await act(async () => {
        row(name)
          .closest(".folder-row")
          ?.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, cancelable: true }));
        await Promise.resolve();
      });
    };
    await rightClick("Fotos");
    expect(marked()).toEqual(["Hangar Drive", "Fotos"]);
    expect(text()).toContain("2 Ordner in Gruppe verschieben …");
    await key(document.activeElement ?? document.body, "Escape");
    await mouseClick(row("Hangar Drive"));
    await rightClick("Fotos");
    expect(marked()).toEqual(["Fotos"]);
    expect(text()).toContain("In Gruppe verschieben …");
    expect(text()).not.toContain("2 Ordner in Gruppe verschieben …");
  });

  it("drops marks of folders a search hides, also after the search is cleared", async () => {
    await renderApp();
    await mouseClick(row("Hangar Drive"));
    await mouseClick(row("Fotos"), { ctrlKey: true });
    await type(search(), "fotos");
    expect(marked()).toEqual(["Fotos"]);
    await type(search(), "");
    expect(marked()).toEqual(["Fotos"]);
  });

  it("cancels a drag with Escape and moves nothing", async () => {
    await withGroupsAndRender();
    await click(button(/^Alle$/));
    vi.spyOn(document, "elementFromPoint").mockReturnValue(tab("Privat"));
    await pointer(row("Hangar Drive"), "pointerdown", 100, 100);
    await pointer(window, "pointermove", 160, 60);
    expect(document.querySelector(".drag-ghost")).not.toBeNull();
    await key(document.body, "Escape");
    expect(document.querySelector(".drag-ghost")).toBeNull();
    await pointer(window, "pointerup", 160, 60);
    await click(tab("Arbeit"));
    expect(shownFolders()).toEqual(["Hangar Drive"]);
  });
});

async function withGroupsAndRender(): Promise<{ readonly mock: MockBackend }> {
  const { mock } = await renderApp();
  await withGroups(mock);
  return { mock };
}

describe("the line after a move", () => {
  function line(): string | null {
    return (
      all(".feedback").find((entry) => entry.textContent.includes("jetzt"))?.textContent ?? null
    );
  }

  it("says where dragged folders are now and takes the move back", async () => {
    await withGroupsAndRender();
    await click(button(/^Alle$/));
    await mouseClick(row("Hangar Drive"));
    await mouseClick(row("Fotos"), { ctrlKey: true });
    vi.spyOn(document, "elementFromPoint").mockReturnValue(tab("Privat"));
    await pointer(row("Fotos"), "pointerdown", 100, 100);
    await pointer(window, "pointermove", 160, 60);
    await pointer(window, "pointerup", 160, 60);
    expect(line()).toContain("2 Ordner sind jetzt in „Privat“.");
    await click(button(/^Rückgängig$/));
    expect(line()).toBeNull();
    await click(tab("Privat"));
    expect(shownFolders()).toEqual(["Fotos"]);
  });

  it("names the folder after a move in the dialog, and no group after a drop on Alle", async () => {
    await withGroupsAndRender();
    await click(button(/^Alle$/));
    await moveTo("Fotos", "Arbeit");
    expect(line()).toContain("„Fotos“ ist jetzt in „Arbeit“.");
    vi.spyOn(document, "elementFromPoint").mockReturnValue(tab("Alle"));
    await pointer(row("Fotos"), "pointerdown", 100, 100);
    await pointer(window, "pointermove", 160, 60);
    await pointer(window, "pointerup", 160, 60);
    expect(line()).toContain("„Fotos“ ist jetzt in keiner Gruppe.");
  });
});
