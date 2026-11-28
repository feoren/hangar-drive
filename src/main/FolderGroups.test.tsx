// @vitest-environment happy-dom

import { afterEach, describe, expect, it } from "vitest";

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
