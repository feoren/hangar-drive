// @vitest-environment happy-dom

import { afterEach, describe, expect, it } from "vitest";

import { all, button, cleanup, click, dialogTitle, key, renderApp, text } from "../test/harness";
import { pinClock } from "../test/clock";
import { tabAfterKey } from "./RestoreDialog";

pinClock();

afterEach(() => {
  cleanup();
});

async function openChanges() {
  const harness = await renderApp();
  await click("Aktionen für „Hangar Drive“");
  await click("Letzte Änderungen");
  return harness;
}

function rowOf(name: string): HTMLElement {
  const row = all(".trash-list > li").find(
    (li) => li.querySelector(".trash-name")?.textContent === name,
  );
  if (!row) throw new Error(`no row ${name}`);
  return row;
}

function selectedTab(): string {
  return document.querySelector('[role="tab"][aria-selected="true"]')?.textContent ?? "";
}

describe("recent changes (UX 9.5)", () => {
  it("lists each file with what happened, when and on which device, newest first", async () => {
    const { mock } = await openChanges();
    expect(dialogTitle()).toBe("Letzte Änderungen in „Hangar Drive“");
    expect(selectedTab()).toBe("Änderungen");
    expect(mock.calls).toContain("getChanges:f-main:");
    expect(all(".trash-name").map((name) => name.textContent)).toEqual([
      "Bericht.docx",
      "Skizze.png",
      "Plan 2.xlsx",
      "Notizen.txt",
      "Archiv",
    ]);
    expect(rowOf("Bericht.docx").textContent).toMatch(
      /^Bericht\.docxProjekte\\ geändert · heute, \d\d:\d\d · Arbeitslaptop/,
    );
    expect(rowOf("Plan 2.xlsx").textContent).toContain("umbenannt, vorher „Plan.xlsx“");
    expect(rowOf("Archiv").textContent).toContain("verschoben, vorher in Projekte");
    expect(rowOf("Notizen.txt").textContent).toContain("gelöscht · gestern");
    expect(text()).toContain("5 Änderungen angezeigt");
  });

  it("loads older changes below and ends with the expired and retention lines", async () => {
    const { mock } = await openChanges();
    expect(text()).not.toContain("nicht mehr verfügbar");
    await click("Ältere Änderungen laden");
    expect(mock.calls).toContain("getChanges:f-main:5");
    expect(all(".trash-list > li")).toHaveLength(8);
    expect(text()).toContain("8 Änderungen angezeigt");
    expect(maybeLoadMore()).toBeUndefined();
    // The button left with the last page; its focus goes to the count line, not the page.
    expect(document.activeElement?.textContent).toBe("8 Änderungen angezeigt");
    expect(text()).toContain("2 ältere Versionen sind nicht mehr verfügbar");
    expect(text()).toContain("Versionen bleiben 30 Tage erhalten.");
    // A device no longer in the account, and a deleted file that is back already.
    const offer = rowOf("Angebot Müller.pdf");
    expect(offer.textContent).toContain("unbekanntes Gerät");
    expect(offer.textContent).toContain("wieder da");
    expect(offer.querySelector("button")).toBeNull();
    // Moved and renamed at once: the old name stays visible.
    expect(rowOf("Einkauf 2025.md").textContent).toContain(
      "verschoben und umbenannt, vorher „Einkauf.md“ ganz oben",
    );
  });

  it("offers older changes instead of saying there are none when the first page is empty", async () => {
    const { mock } = await renderApp();
    mock.controls.changesEmptyFirstPage = true;
    await click("Aktionen für „Hangar Drive“");
    await click("Letzte Änderungen");
    expect(all(".trash-list > li")).toHaveLength(0);
    expect(text()).not.toContain("Noch keine Änderungen.");
    expect(maybeLoadMore()).toBeDefined();
    await click("Ältere Änderungen laden");
    expect(mock.calls).toContain("getChanges:f-main:0");
    expect(all(".trash-list > li")).toHaveLength(5);
  });

  it("brings a deleted file back with one click, through the trash, with undo", async () => {
    const { mock } = await openChanges();
    await click(button("„Notizen.txt“ wiederherstellen"));
    expect(mock.calls).toContain("restoreTrash:1");
    expect(rowOf("Notizen.txt").textContent).toContain("1 Datei wiederhergestellt");
    expect(rowOf("Notizen.txt").querySelector("button.small")).toBeNull();
    expect(rowOf("Notizen.txt").querySelector(".feedback button")?.textContent).toBe("Rückgängig");
    // The trash knows it is back, so it no longer lists it there either.
    await click("Papierkorb");
    expect(all(".trash-name").map((name) => name.textContent)).not.toContain("Notizen.txt");
  });

  it("says why nothing changed when the restore is held back", async () => {
    const { mock } = await openChanges();
    mock.controls.restore = "noSpace";
    await click(button("„Notizen.txt“ wiederherstellen"));
    expect(text()).toContain("Dafür ist auf deinem Server kein Platz.");
    expect(button("„Notizen.txt“ wiederherstellen")).toBeTruthy();
  });

  it("leads from a changed file to the version before the change", async () => {
    await openChanges();
    await click(button("Frühere Fassung von „Bericht.docx“"));
    expect(selectedTab()).toBe("Versionen");
    expect(dialogTitle()).toBe("Frühere Versionen von „Hangar Drive“");
    expect(document.activeElement?.textContent).toBe("Versionen");
    const selected = document.querySelector('[role="option"][aria-selected="true"]');
    expect(selected?.textContent).toContain("12 Dateien neu");
  });

  it("moves between the three tabs with the arrow keys, Home and End", async () => {
    await openChanges();
    const tab = () => {
      const found = document.querySelector('[role="tab"][aria-selected="true"]');
      if (!(found instanceof HTMLElement)) throw new Error("no tab");
      return found;
    };
    await key(tab(), "ArrowRight");
    expect(selectedTab()).toBe("Versionen");
    await key(tab(), "End");
    expect(selectedTab()).toBe("Papierkorb");
    await key(tab(), "ArrowRight");
    expect(selectedTab()).toBe("Änderungen");
    await key(tab(), "ArrowLeft");
    expect(selectedTab()).toBe("Papierkorb");
    await key(tab(), "Home");
    expect(selectedTab()).toBe("Änderungen");
  });

  it("opens from the folder menu next to the earlier versions and the trash", async () => {
    await renderApp();
    await click("Aktionen für „Hangar Drive“");
    const items = all('[role="menuitem"]').map((item) => item.textContent);
    const at = items.indexOf("Letzte Änderungen");
    expect(at).toBeGreaterThanOrEqual(0);
    expect(items[at + 1]).toBe("Frühere Versionen");
  });
});

describe("tabAfterKey", () => {
  it("wraps with the arrows and jumps with Home and End", () => {
    expect(tabAfterKey("changes", "ArrowLeft")).toBe("trash");
    expect(tabAfterKey("trash", "ArrowRight")).toBe("changes");
    expect(tabAfterKey("versions", "Home")).toBe("changes");
    expect(tabAfterKey("versions", "End")).toBe("trash");
    expect(tabAfterKey("versions", "a")).toBeNull();
  });
});

function maybeLoadMore(): HTMLElement | undefined {
  return all("button").find((b) => b.textContent === "Ältere Änderungen laden");
}
