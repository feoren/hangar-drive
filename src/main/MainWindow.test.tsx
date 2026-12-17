// @vitest-environment happy-dom

import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, describe, expect, it, vi } from "vitest";

import { MockBackend } from "../backend/mock/mockBackend";
import type { ScenarioId } from "../backend/mock/scenarios";
import type { ExplorerRequest } from "../backend/types";
import {
  all,
  button,
  cleanup,
  click,
  dialog,
  dialogTitle,
  field,
  flush,
  key,
  maybeButton,
  menuLabel,
  openMenu,
  renderApp,
  renderWith,
  text,
  type,
} from "../test/harness";
import { pinClock } from "../test/clock";
import { FolderName } from "./FolderList";

// Relative times ("vor 1 Std.", "Heute") come from fixtures placed relative to now.
pinClock();

afterEach(() => {
  cleanup();
});

function status(): string {
  return document.querySelector(".status")?.textContent ?? "";
}

/** Opens the details of the compact status in the header. */
async function openStatus(): Promise<void> {
  const item = document.querySelector<HTMLElement>(".status-button");
  if (!item) throw new Error("no status in the header");
  await click(item);
}

function banner(): HTMLElement | null {
  return document.querySelector(".banner");
}

async function closeDialog(): Promise<void> {
  const current = dialog();
  if (current) await key(current, "Escape");
}

describe("status", () => {
  it.each<[ScenarioId, string, string]>([
    ["upToDate", "Alles aktuell", "Zuletzt synchronisiert um"],
    ["syncing", "Alles aktuell", "Zuletzt synchronisiert um"],
    ["paused", "Angehalten bis", "Fortsetzen"],
    ["offline", "Offline. Änderungen werden später synchronisiert.", "Deine Dateien sind hier"],
    ["serverSilent", "Offline.", "Dein Server antwortet gerade nicht."],
    ["metered", "Alles andere ist aktuell", "Große Dateien warten auf ein Netz ohne Datenlimit"],
    [
      "energySaver",
      "Alles andere ist aktuell",
      "Große Dateien warten, bis der Energiesparmodus aus ist oder das Gerät am Strom hängt",
    ],
    ["budget", "Alles andere ist aktuell", "48 Dateien warten"],
    ["massDelete", "Braucht deine Hilfe", "Sieh dir den Hinweis unten an."],
  ])("%s says %s", async (scenario, title, line) => {
    await renderApp(scenario);
    await closeDialog();
    expect(document.querySelector("h1")?.textContent).toContain(title);
    await openStatus();
    expect(status()).toContain(title);
    expect(status()).toContain(line);
  });

  it("shows the state compactly in the header, the details as tooltip and description", async () => {
    await renderApp("upToDate");
    const item = document.querySelector<HTMLElement>(".topbar .status-button");
    expect(item?.textContent).toBe("Alles aktuell");
    expect(item?.getAttribute("aria-label")).toBe("Alles aktuell");
    expect(item?.getAttribute("title")).toMatch(/^Alles aktuell\nZuletzt synchronisiert um /);
    const description = document.getElementById(item?.getAttribute("aria-describedby") ?? "");
    expect(description?.textContent).toMatch(/^Zuletzt synchronisiert um /);
    expect(item?.querySelector("[data-icon]")?.getAttribute("data-icon")).toBe("upToDate");
    expect(item?.querySelector(".status-mark")?.classList.contains("tone-ok")).toBe(true);
    // Not in the content any more: the folders come first there.
    expect(document.querySelector("main .status-button")).toBeNull();
  });

  it("says offline in one word in the header, the sentence in its name", async () => {
    await renderApp("offline");
    const item = document.querySelector<HTMLElement>(".status-button");
    expect(item?.textContent).toBe("Offline");
    expect(item?.getAttribute("aria-label")).toBe(
      "Offline. Änderungen werden später synchronisiert.",
    );
  });

  it("closes the details with Escape and gives the focus back", async () => {
    await renderApp("paused");
    await openStatus();
    const panel = document.querySelector<HTMLElement>(".status-panel");
    expect(document.activeElement).toBe(panel);
    await key(panel ?? document.body, "Escape");
    expect(document.querySelector(".status-panel")).toBeNull();
    expect(document.activeElement).toBe(document.querySelector(".status-button"));
  });

  it("opens the main menu before the logo, closes it with Escape and opens a dialog from it", async () => {
    await renderApp();
    const menu = button("Menü");
    expect(menu.closest(".topbar-start")?.querySelector(".brand .brand-mark")).toBeTruthy();
    expect(menu.tabIndex).toBe(0);
    expect(menu.getAttribute("aria-haspopup")).toBe("menu");
    expect(menu.getAttribute("aria-expanded")).toBe("false");
    await click(menu);
    expect(menu.getAttribute("aria-expanded")).toBe("true");
    // A menu bar like Hangar's: three menus, each opening a submenu, none open by itself.
    const groups = all('.menu-root > li > [role="menuitem"]');
    expect(groups.map(menuLabel)).toEqual(["Datei", "Ansicht", "Hilfe"]);
    expect(groups.map((item) => item.getAttribute("aria-haspopup"))).toEqual([
      "menu",
      "menu",
      "menu",
    ]);
    expect(all(".menu-sub")).toHaveLength(0);
    expect(document.activeElement).toBe(groups[0]);
    await key(document.activeElement ?? document.body, "Escape");
    expect(all('[role="menu"]')).toHaveLength(0);
    expect(document.activeElement).toBe(menu);
    await openMenu("Einstellungen");
    expect(dialogTitle()).toBe("Einstellungen");
    // The bar holds only the menu, the logo with the name and the status.
    expect(all(".topbar button").map((element) => element.className)).toEqual([
      "icon-button menu-button",
      "quiet-button status-button",
    ]);
  });

  it("groups the entries into File, View and Help, with shortcuts and the current view", async () => {
    await renderApp();
    await click(button("Menü"));
    const entriesOf = async (group: string) => {
      const item = all('.menu-root > li > [role="menuitem"]').find(
        (element) => menuLabel(element) === group,
      );
      await click(item ?? document.body);
      return all('.menu-sub [role^="menuitem"]').map((element) => ({
        label: menuLabel(element),
        role: element.getAttribute("role"),
        checked: element.getAttribute("aria-checked"),
        keys: element.getAttribute("aria-keyshortcuts"),
      }));
    };
    expect(await entriesOf("Datei")).toEqual([
      { label: "Ordner hinzufügen", role: "menuitem", checked: null, keys: null },
      { label: "Geräte", role: "menuitem", checked: null, keys: "Control+Shift+D" },
      { label: "Einstellungen", role: "menuitem", checked: null, keys: "Control+," },
      { label: "Hangar Drive beenden", role: "menuitem", checked: null, keys: null },
    ]);
    expect(await entriesOf("Ansicht")).toEqual([
      { label: "Liste", role: "menuitemradio", checked: "true", keys: null },
      { label: "Kacheln", role: "menuitemradio", checked: "false", keys: null },
      { label: "Letzte Aktivitäten", role: "menuitem", checked: null, keys: null },
      { label: "Speicherplatz", role: "menuitem", checked: null, keys: null },
    ]);
    expect(await entriesOf("Hilfe")).toEqual([
      { label: "Hilfe", role: "menuitem", checked: null, keys: "F1" },
      { label: "Nach Updates suchen", role: "menuitem", checked: null, keys: null },
    ]);
    // The shortcut is shown next to the entry, in the UI language.
    expect(document.querySelector(".menu-sub .menu-hint")?.textContent).toBe("F1");
  });

  it("walks the menus with the arrow keys and opens a submenu only on Right arrow", async () => {
    const { mock } = await renderApp();
    const menu = button("Menü");
    menu.focus();
    await key(menu, "ArrowDown");
    const focused = () => menuLabel(document.activeElement ?? document.body);
    expect(focused()).toBe("Datei");
    await key(document.activeElement ?? document.body, "ArrowDown");
    expect(focused()).toBe("Ansicht");
    expect(all(".menu-sub")).toHaveLength(0);
    await key(document.activeElement ?? document.body, "ArrowRight");
    const view = all('.menu-root > li > [role="menuitem"]')[1];
    expect(view?.getAttribute("aria-expanded")).toBe("true");
    expect(focused()).toBe("Liste");
    // Left arrow closes only the submenu and puts the focus back on its entry.
    await key(document.activeElement ?? document.body, "ArrowLeft");
    expect(all(".menu-sub")).toHaveLength(0);
    expect(view?.getAttribute("aria-expanded")).toBe("false");
    expect(document.activeElement).toBe(view);
    // Enter opens it as well, and Escape in a submenu closes one level only.
    await key(document.activeElement ?? document.body, "Enter");
    expect(focused()).toBe("Liste");
    await key(document.activeElement ?? document.body, "Escape");
    expect(document.activeElement).toBe(view);
    expect(all(".menu-root")).toHaveLength(1);
    // Choosing "Kacheln" switches and stores the view, closes the menu and returns the focus.
    await key(document.activeElement ?? document.body, "ArrowRight");
    await key(document.activeElement ?? document.body, "ArrowDown");
    expect(focused()).toBe("Kacheln");
    await key(document.activeElement ?? document.body, "Enter");
    expect(all('[role="menu"]')).toHaveLength(0);
    expect(document.activeElement).toBe(menu);
    expect(mock.calls).toContain("setFolderView:grid");
    expect(document.querySelector(".folder-list.is-grid")).not.toBeNull();
    expect(button("Kacheln").getAttribute("aria-pressed")).toBe("true");
  });

  it("closes the whole menu with Tab and gives the focus back to its button", async () => {
    await renderApp();
    const menu = button("Menü");
    await click(menu);
    await key(document.activeElement ?? document.body, "ArrowRight");
    await key(document.activeElement ?? document.body, "Tab");
    expect(all('[role="menu"]')).toHaveLength(0);
    expect(document.activeElement).toBe(menu);
  });

  it("quits from the File menu", async () => {
    const { mock } = await renderApp();
    await openMenu("Hangar Drive beenden");
    expect(mock.calls).toContain("quit");
  });

  it("shows the version below the name with the beta badge from the first paint", async () => {
    // The version comes from the build, so a backend that never answers getAbout (as seen in an
    // installed build) still gets it. The build number may or may not be there (vite define).
    const silent = new MockBackend({ scenario: "upToDate" });
    await silent.setLanguage("de");
    silent.getAbout = () => new Promise(() => undefined);
    await renderWith(silent);
    const version = document.querySelector(".topbar .brand-version");
    expect(document.querySelector(".topbar .brand-name")?.textContent).toBe("Hangar Drive");
    expect(version?.textContent).toMatch(/^\d+\.\d+\.\d+(-\d+)?beta$/);
    expect(version?.querySelector(".beta-badge")?.textContent).toBe("beta");
    expect(version?.getAttribute("aria-hidden")).toBeNull();
  });

  it("announces only changes of the state, not every file count", async () => {
    await renderApp("upToDate");
    const live = document.querySelector('main [role="status"]');
    expect(live?.textContent).toBe("Alles aktuell");
  });

  it("resumes, retries and lets waiting files go from the status", async () => {
    const paused = await renderApp("paused");
    await openStatus();
    await click("Fortsetzen");
    expect(paused.mock.calls).toContain("resume");
    expect(document.querySelector("h1")?.textContent).toBe("Alles aktuell");

    const silent = await renderApp("serverSilent");
    await openStatus();
    await click("Jetzt versuchen");
    expect(silent.mock.calls).toContain("retryConnection");

    const metered = await renderApp("metered");
    await openStatus();
    await click("Jetzt synchronisieren");
    expect(metered.mock.calls).toContain("syncNow");

    // "Sync now" lets the held files go whatever holds them, the energy saver too.
    const saver = await renderApp("energySaver");
    await openStatus();
    await click("Jetzt synchronisieren");
    expect(saver.mock.calls).toContain("syncNow");
    expect(status()).not.toContain("Energiesparmodus");
  });

  it("shows a failed action next to the button", async () => {
    const { mock } = await renderApp("paused");
    mock.controls.failNext = "unexpected";
    await openStatus();
    await click("Fortsetzen");
    expect(status()).toContain("Etwas ist schiefgegangen. Deine Dateien sind nicht betroffen.");
  });
});

describe("banners", () => {
  it.each<[ScenarioId, string, string[]]>([
    ["suspect", "Auf „Büro-PC“ wurden sehr viele Dateien verändert", ["Was jetzt?", "Das war ich"]],
    [
      "suspicious",
      "In „Hangar Drive“ wirken 214 Dateien plötzlich verschlüsselt",
      ["Stand vom Server zurückholen", "Was jetzt?"],
    ],
    ["massDelete", "342 Dateien gelöscht", ["Entscheiden"]],
    ["incomingDelete", "Büro-PC hat 342 Dateien in „Fotos“ gelöscht", ["Entscheiden"]],
    [
      "incomingDeleteUnknown",
      "Ein anderes Gerät hat 342 Dateien in „Fotos“ gelöscht",
      ["Entscheiden"],
    ],
    [
      "removed",
      "Dieses Gerät wurde von „Büro-PC“ entfernt.",
      ["Wieder koppeln", "Das war ich nicht"],
    ],
    [
      "refused",
      "Dein Server lässt dieses Gerät nicht mehr herein.",
      ["Wieder koppeln", "Fehlerbericht kopieren"],
    ],
    [
      "updateRequired",
      "Hangar Drive braucht ein Update",
      ["Jetzt aktualisieren", "Jetzt versuchen"],
    ],
    ["updateOff", "Hangar Drive braucht ein Update", ["Jetzt versuchen"]],
    [
      "serverIdentity",
      "Dein Server weist sich anders aus als sonst.",
      ["Code von einem anderen Gerät scannen", "Mit dem Betreiber vergleichen"],
    ],
    [
      "serverIdentityAlone",
      "Dein Server weist sich anders aus als sonst.",
      ["Mit dem Betreiber vergleichen"],
    ],
    ["olderState", "„Hangar Drive“ ist angehalten", ["Fortsetzen …", "Jetzt noch mal prüfen"]],
    ["missingFolder", "„Fotos“ ist nicht mehr da", ["Ordner suchen", "Neu herunterladen"]],
    ["quotaFull", "Dein Speicher auf dem Server ist ganz voll", ["Fehlerbericht kopieren"]],
    ["quota", "Dein Speicher auf dem Server ist voll", ["Was belegt Platz?"]],
    ["serverDisk", "Dein Server hat keinen Platz mehr", ["Fehlerbericht kopieren"]],
    ["diskFull", "Auf diesem Computer ist der Speicher voll", ["Speicher anzeigen"]],
    ["serverLong", "Dein Server antwortet seit", ["Fehlerbericht kopieren", "Jetzt versuchen"]],
    [
      "conflicts",
      "2 Dateien gibt es in zwei Fassungen",
      ["Neueste behalten", "Beide behalten", "Ansehen"],
    ],
    ["names", "4 Dateien können auf diesem Gerät nicht gespeichert werden", ["Ansehen"]],
    ["noRecoveryCode", "Kein gültiger Schlüssel", ["Neuen Schlüssel erstellen"]],
    ["renewKeyNotSaved", "Sichere deinen Schlüssel", ["Neuen Schlüssel erstellen"]],
    ["renewKeyServerChanged", "Neuer Schlüssel nötig", ["Neuen Schlüssel erstellen"]],
    ["foldersUnreadable", "Noch nicht erreichbar: Fotos und Musik", []],
    ["foldersNeedUpdate", "Neuere Version nötig: Fotos", ["Jetzt aktualisieren"]],
    ["foldersNeedUpdateMany", "Neuere Version nötig: Fotos und Musik", []],
    ["scopeLocked", "Notizen in „Notizen“ warten", []],
    [
      "scopeLockedProject",
      "Hangar oder Hangar Note sperrt die Notizen von 1 Projekt schon länger.",
      [],
    ],
    [
      "scopeLockedGeneral",
      "Hangar oder Hangar Note sperrt die allgemeinen Notizen schon länger. Änderungen daran warten, bis die Sperre endet.",
      [],
    ],
    ["recoveryOldSheet", "Neuer Schlüssel empfohlen", ["Neu erstellen", "Ich habe ihn noch"]],
    ["recoveryPeriodic", "Hast du deinen Schlüssel noch?", ["Ich habe ihn noch", "Neu erstellen"]],
    ["folderListUnreadable", "Ordnerliste neu begonnen", ["Ausblenden"]],
  ])("%s shows its banner", async (scenario, title, buttons) => {
    await renderApp(scenario);
    await closeDialog();
    const shown = banner();
    expect(shown?.textContent).toContain(title);
    const names = Array.from(
      shown?.querySelectorAll(".banner-actions button") ?? [],
      (b) => b.textContent,
    );
    expect(names).toEqual(buttons);
  });

  it("ends every conflict with one answer, however many calls it takes", async () => {
    const { mock } = await renderApp("conflicts");
    const real = mock.settleConflicts.bind(mock);
    // The first call runs out of time after one conflict.
    const settle = vi
      .spyOn(mock, "settleConflicts")
      .mockImplementationOnce((choice) => real(choice, 1));
    expect(banner()?.querySelector(".banner-body")?.textContent).toBe(
      "Was soll bleiben? Ältere Fassungen findest du unter „Frühere Versionen“.",
    );
    await click("Neueste behalten");
    expect(settle.mock.calls).toEqual([
      ["newest", 2],
      ["newest", 1],
    ]);
    expect(dialog()).toBeNull();
    expect(banner()).toBeNull();
    expect(text()).toContain("Erledigt. Die neueste Fassung ist geblieben.");
  });

  it("says done although new conflicts came in meanwhile", async () => {
    const { mock } = await renderApp("conflicts");
    vi.spyOn(mock, "settleConflicts").mockResolvedValueOnce({ settled: 2, left: 2 });
    await click("Neueste behalten");
    expect(text()).toContain("Erledigt. Die neueste Fassung ist geblieben.");
    expect(text()).not.toContain("Versuch es gleich noch mal.");
  });

  it("keeps every version with one answer", async () => {
    const { mock } = await renderApp("conflicts");
    await click("Beide behalten");
    expect(mock.calls).toContain("settleConflicts:both");
    expect(text()).toContain("Erledigt. Alle Fassungen bleiben als eigene Dateien.");
  });

  it("asks again about conflicts that could not be ended", async () => {
    const { mock } = await renderApp("conflicts");
    mock.controls.conflictsInUse = 1;
    await click("Neueste behalten");
    expect(banner()?.textContent).toContain("1 Datei gibt es in zwei Fassungen");
    expect(banner()?.textContent).toContain("Versuch es gleich noch mal.");
  });

  it("offers no endless list when there are many conflicts", async () => {
    const { mock } = await renderApp("conflicts");
    await act(async () => {
      mock.manyConflicts(1400);
      await Promise.resolve();
    });
    expect(banner()?.textContent).toContain("1.400 Dateien gibt es in zwei Fassungen");
    expect(all(".banner-actions button").map((b) => b.textContent)).toEqual([
      "Neueste behalten",
      "Beide behalten",
    ]);
  });

  it("uses red only for a suspected attack and alerts only for decisions", async () => {
    await renderApp("suspect");
    expect(banner()?.className).toContain("banner-danger");
    expect(banner()?.getAttribute("role")).toBe("alert");
    await renderApp("conflicts");
    expect(banner()?.className).toContain("banner-info");
    expect(banner()?.getAttribute("role")).toBe("status");
  });

  it("shows one banner and counts the others", async () => {
    await renderApp("many");
    await closeDialog();
    expect(all(".banner")).toHaveLength(1);
    expect(banner()?.textContent).toContain("342 Dateien gelöscht");
    await click("Noch 3 weitere Hinweise");
    expect(banner()?.textContent).toContain("„Fotos“ ist nicht mehr da");
    await click("Noch 3 weitere Hinweise");
    expect(banner()?.textContent).toContain("2 Dateien gibt es in zwei Fassungen");
  });

  it("opens the mass deletion question by itself, once", async () => {
    const { mock } = await renderApp("massDelete");
    expect(dialogTitle()).toBe("342 Dateien gelöscht");
    expect(document.activeElement?.textContent).toBe("Wiederherstellen");
    await key(dialog() ?? document.body, "Escape");
    expect(dialog()).toBeNull();
    expect(banner()?.textContent).toContain("342 Dateien gelöscht");
    await click("Entscheiden");
    await click("Liste ansehen");
    expect(text()).toContain("Urlaub/Urlaub 342.jpg");
    await click("Wiederherstellen");
    expect(mock.calls).toContain("resolveMassDelete:restore");
    expect(text()).toContain("342 Dateien sind wieder da.");
    await click("Schließen");
    expect(banner()).toBeNull();
  });

  it("deletes for good only through the danger button", async () => {
    const { mock } = await renderApp("massDelete");
    expect(button("Ja, löschen").className).toContain("danger");
    // The shell asks natively with the folder and the number (security review M4); "no" there
    // leaves the question open and shows no error.
    mock.controls.nativeConfirm = "no";
    await click("Ja, löschen");
    expect(mock.calls).toContain("resolveMassDelete:delete");
    expect(dialogTitle()).toBe("342 Dateien gelöscht");
    expect(text()).not.toContain("auf deinen anderen Geräten gelöscht.");
    mock.controls.nativeConfirm = "yes";
    await click("Ja, löschen");
    expect(mock.calls).toContain("resolveMassDelete:delete");
    expect(text()).toContain("342 Dateien sind jetzt auch auf deinen anderen Geräten gelöscht.");
  });

  // ADR 0001, amendment "incoming mass deletes": the same dialog in its incoming variant.
  it("asks about many deletes of another device, restore first", async () => {
    const { mock } = await renderApp("incomingDelete");
    expect(dialogTitle()).toBe("Büro-PC hat 342 Dateien in „Fotos“ gelöscht");
    expect(text()).toContain("Hier liegen sie noch. Sollen sie auch hier gelöscht werden?");
    // The day the device joined, from the verified log, so a look-alike name stands out (L5).
    expect(text()).toMatch(/Büro-PC ist seit .+ in deinem Konto\./);
    expect(text()).not.toContain("Im Papierkorb bleiben sie");
    const restore = button("Wiederherstellen");
    expect(document.activeElement).toBe(restore);
    expect(restore.className).toContain("primary");
    const hint = document.getElementById(restore.getAttribute("aria-describedby") ?? "");
    expect(hint?.textContent).toBe("Die Dateien kommen auf allen Geräten zurück.");
    expect(dialog()?.getAttribute("role")).toBe("alertdialog");
    await key(dialog() ?? document.body, "Escape");
    expect(dialog()).toBeNull();
    expect(mock.calls.some((call) => call.startsWith("resolveIncomingDelete"))).toBe(false);
    expect(banner()?.textContent).toContain("Hier liegen sie noch.");
    await click("Entscheiden");
    await click("Liste ansehen");
    expect(mock.calls).toContain("listIncomingDelete");
    expect(text()).toContain("Urlaub/Urlaub 342.jpg");
    await click("Wiederherstellen");
    expect(mock.calls).toContain("resolveIncomingDelete:restore");
    expect(text()).toContain("342 Dateien sind wieder da, auf allen Geräten.");
    await click("Schließen");
    expect(banner()).toBeNull();
  });

  it("names no device it does not know and deletes here only through the danger button", async () => {
    const { mock } = await renderApp("incomingDeleteUnknown");
    expect(dialogTitle()).toBe("Ein anderes Gerät hat 342 Dateien in „Fotos“ gelöscht");
    expect(text()).not.toContain("in deinem Konto");
    expect(button("Ja, hier löschen").className).toContain("danger");
    mock.controls.nativeConfirm = "no";
    await click("Ja, hier löschen");
    expect(mock.calls).toContain("resolveIncomingDelete:delete");
    expect(text()).not.toContain("jetzt auch hier gelöscht");
    mock.controls.nativeConfirm = "yes";
    await click("Ja, hier löschen");
    expect(text()).toContain("342 Dateien sind jetzt auch hier gelöscht.");
    expect(mock.calls.some((call) => call.startsWith("resolveMassDelete"))).toBe(false);
  });

  it("finds a missing folder, or says it is the wrong one", async () => {
    const { mock } = await renderApp("missingFolder");
    mock.controls.pick = "wrongFolder";
    await click("Ordner suchen");
    expect(banner()?.textContent).toContain("Das ist nicht der Ordner „Fotos“.");
    mock.controls.pick = "ok";
    await click("Ordner suchen");
    expect(banner()).toBeNull();
  });

  it("downloads a missing folder again", async () => {
    const { mock } = await renderApp("missingFolder");
    await click("Neu herunterladen");
    expect(mock.calls).toContain("redownloadFolder");
    expect(banner()).toBeNull();
  });

  it("hides the attack warning on this device only, and says so", async () => {
    const { mock } = await renderApp("suspect");
    await click("Das war ich");
    expect(mock.calls).toContain("dismissSuspect");
    expect(text()).toContain(
      "Ausgeblendet auf diesem Gerät. Auf deinen anderen Geräten siehst du den Hinweis noch.",
    );
  });

  // ADR 0001, amendment "suspicious local changes": the versions from before come back from the
  // red banner after the native question; "no" there leaves the banner as it is.
  it("takes the server's state back from the banner after the native question", async () => {
    const { mock } = await renderApp("suspicious");
    expect(banner()?.className).toContain("banner-danger");
    expect(banner()?.textContent).toContain(
      "Auf dem Server und deinen anderen Geräten sind sie noch wie vorher.",
    );
    mock.controls.nativeConfirm = "no";
    await click("Stand vom Server zurückholen");
    expect(mock.calls).toContain("resolveSuspicious:revert");
    expect(text()).not.toContain("214 Dateien kommen vom Server zurück.");
    expect(banner()?.className).toContain("banner-danger");
    mock.controls.nativeConfirm = "yes";
    await click("Stand vom Server zurückholen");
    expect(text()).toContain("214 Dateien kommen vom Server zurück.");
  });

  it("lets the changes go only after the native question", async () => {
    const { mock } = await renderApp("suspicious");
    await click("Was jetzt?");
    expect(dialog()?.getAttribute("role")).toBe("alertdialog");
    expect(dialogTitle()).toBe("In „Hangar Drive“ wirken 214 Dateien plötzlich verschlüsselt");
    const revert = button("Stand vom Server zurückholen");
    expect(document.activeElement).toBe(revert);
    expect(revert.className).toContain("primary");
    expect(text()).toContain("Trenne dieses Gerät vom Netz");
    expect(text()).toContain("gerade gelöschte Originale kommen wieder");
    // "No" in the native question leaves the folder stopped and the dialog open.
    mock.controls.nativeConfirm = "no";
    await click("Das war ich");
    expect(mock.calls).toContain("resolveSuspicious:continue");
    expect(text()).not.toContain("Der Abgleich läuft weiter.");
    mock.controls.nativeConfirm = "yes";
    await click("Das war ich");
    expect(text()).toContain("Der Abgleich läuft weiter.");
    expect(maybeButton("Einen früheren Stand wählen")).toBeUndefined();
    await click("Schließen");
    expect(banner()).toBeNull();
  });

  it("offers an earlier state of the folder once the server's state is back", async () => {
    const { mock } = await renderApp("suspicious");
    await click("Was jetzt?");
    await click("Stand vom Server zurückholen");
    expect(mock.calls).toContain("resolveSuspicious:revert");
    expect(text()).toContain("214 Dateien kommen vom Server zurück.");
    await click("Einen früheren Stand wählen");
    expect(mock.calls.some((call) => call.startsWith("getTimeline"))).toBe(true);
  });

  it("checks an older state again", async () => {
    const { mock } = await renderApp("olderState");
    await click("Jetzt noch mal prüfen");
    expect(banner()?.textContent).toContain("Der Server zeigt noch den älteren Stand.");
    mock.controls.olderCheck = "resolved";
    await click("Jetzt noch mal prüfen");
    expect(banner()).toBeNull();
  });

  it("copies the error report for the operator", async () => {
    const { mock } = await renderApp("serverDisk");
    await click("Fehlerbericht kopieren");
    expect(mock.calls).toContain("copyErrorReport");
    expect(banner()?.textContent).toContain("Fehlerbericht kopiert.");
  });

  it("opens the storage settings and the update", async () => {
    const disk = await renderApp("diskFull");
    await click("Speicher anzeigen");
    expect(disk.mock.calls).toContain("openStorageSettings");
    const update = await renderApp("updateRequired");
    await click("Jetzt aktualisieren");
    expect(update.mock.calls).toContain("installUpdate");
    expect(banner()?.textContent).toContain("Version 0.2.0 ist installiert.");
    // The installed build restarts; a second click there does nothing, so a fresh window asks.
    const none = await renderApp("updateRequired");
    none.mock.controls.update = "upToDate";
    await click("Jetzt aktualisieren");
    expect(banner()?.textContent).toContain("Es gibt noch keine neuere Version.");
  });

  // ADR 0001, amendment "minimum app version": the engine asks a server that refused this
  // version only once an hour; "Try now" asks at once, with and without the update button.
  it("asks the server again at once from the update banner", async () => {
    for (const scenario of ["updateRequired", "updateOff"] as const) {
      const { mock } = await renderApp(scenario);
      await click("Jetzt versuchen");
      expect(mock.calls).toContain("retryConnection");
      expect(document.querySelector(".feedback-error")).toBeNull();
      cleanup();
    }
  });

  it("hides the update button while this build cannot update itself", async () => {
    const { mock } = await renderApp("updateOff");
    expect(mock.calls).toContain("getAbout");
    expect(maybeButton("Jetzt aktualisieren")).toBeUndefined();
    expect(banner()?.textContent).toContain(
      "Installiere die neue Version, dann geht es von selbst weiter.",
    );
  });

  it("hides the update button when the shell says updates are off, without an error", async () => {
    const { mock } = await renderApp("updateRequired");
    mock.controls.update = "off";
    await click("Jetzt aktualisieren");
    expect(mock.calls).toContain("installUpdate");
    expect(maybeButton("Jetzt aktualisieren")).toBeUndefined();
    expect(document.querySelector(".feedback-error")).toBeNull();
    expect(banner()?.textContent).toContain("Installiere die neue Version");
  });

  // Security review H2: a removal only the server reports is forgotten here after the native
  // question; "no" there keeps the account, and nothing is shown as an error.
  it("forgets the account after a reported removal only when the person confirms", async () => {
    const { mock } = await renderApp("removalReported");
    expect(banner()?.textContent).toContain(
      "Dein Server meldet, dass dieses Gerät aus deinem Konto entfernt wurde.",
    );
    mock.controls.nativeConfirm = "no";
    await click("Bestätigen");
    expect(mock.calls).toContain("confirmDeviceRemoved");
    expect(banner()?.textContent).toContain("Dein Server meldet");
    expect(document.querySelector(".feedback-error")).toBeNull();
    mock.controls.nativeConfirm = "yes";
    await click("Bestätigen");
    expect(text()).toContain("Willkommen bei Hangar Drive");
  });

  // Security review M3: a version of a folder beyond the limits leads to the earlier versions.
  it("leads from an oversized server version to the earlier versions", async () => {
    await renderApp("treeLimit");
    expect(banner()?.textContent).toContain("Ein zu großer Stand von „Hangar Drive“");
    // The row says it short, the full sentence is its tooltip.
    expect(
      document.querySelector('.row-status[title="Angehalten: zu großer Stand auf dem Server"]')
        ?.textContent,
    ).toBe("Stand zu groß");
    await click("Frühere Versionen");
    expect(dialogTitle()).toBe("Frühere Versionen von „Hangar Drive“");
  });

  // UX 12: never color alone. The short status names only the reason, so the icon's shape says
  // stopped.
  it("marks a stopped folder with an exclamation mark in its icon, a running one without", async () => {
    await renderApp("treeLimit");
    const rows = Array.from(document.querySelectorAll(".folder-row"));
    const stopped = rows.filter((row) => row.classList.contains("is-stopped"));
    const others = rows.filter((row) => !row.classList.contains("is-stopped"));
    expect(stopped.length).toBeGreaterThan(0);
    expect(others.length).toBeGreaterThan(0);
    for (const row of stopped) {
      const icon = row.querySelector(".row-icon");
      expect(icon?.getAttribute("data-sign")).toBe("alert");
      expect(icon?.getAttribute("data-tone")).toBe("error");
      expect(icon?.querySelector("svg[aria-hidden='true'] .sign-glyph")).not.toBeNull();
    }
    for (const row of others) {
      expect(row.querySelector(".row-icon")?.getAttribute("data-sign")).not.toBe("alert");
      expect(row.querySelector(".row-icon svg")).not.toBeNull();
    }
  });

  // Security review "recovery" L1: an account without a valid recovery code says so until a new
  // code is confirmed; the banner cannot be hidden, and it leads through the code's steps.
  it("leads from 'no valid recovery code' to a new code, and the banner goes", async () => {
    const { mock } = await renderApp("noRecoveryCode");
    const shown = banner();
    expect(shown?.className).toContain("banner-attention");
    expect(shown?.getAttribute("role")).toBe("alert");
    expect(shown?.textContent).toContain(
      "Erstelle einen neuen. Ohne ihn kommst du nicht mehr an deine Dateien, wenn du alle Geräte verlierst.",
    );
    await click("Neuen Schlüssel erstellen");
    expect(mock.calls).toContain("renewRecoveryCode");
    expect(dialog()?.textContent).toContain(
      "Dein Konto hatte keinen gültigen Schlüssel. Dieser hier gilt, sobald du ihn bestätigt hast.",
    );
    const groups = all(".code-group").map((group) => group.textContent);
    await click("Drucken");
    await click("Ich habe ihn gedruckt");
    const index = Number(/Tippe die (\d)\./.exec(text())?.[1]);
    await type(field(`Gruppe ${String(index)}`), groups[index - 1] ?? "");
    expect(mock.calls).toContain("confirmRecoveryGroup");
    expect(dialog()).toBeNull();
    expect(banner()).toBeNull();
  });

  it.each([
    [
      "renewKeyNotSaved",
      "Dein neuer Schlüssel wurde noch nicht gesichert. Erstelle einen neuen und speichere ihn.",
    ],
    [
      "renewKeyServerChanged",
      "Dein Server hat sich geändert. Dein bisheriger Schlüssel passt nicht mehr dazu. Erstelle einen neuen.",
    ],
  ] as const)("leads from %s to a new key, and the banner goes", async (scenario, body) => {
    const { mock } = await renderApp(scenario);
    expect(banner()?.className).toContain("banner-attention");
    expect(banner()?.getAttribute("role")).toBe("alert");
    expect(banner()?.textContent).toContain(body);
    await click("Neuen Schlüssel erstellen");
    expect(mock.calls).toContain("renewRecoveryCode");
    // The account has a key, so the intro is the one of Devices.
    expect(dialog()?.textContent).toContain("Der neue Schlüssel ersetzt den alten.");
    await click("Abbrechen");
    expect(banner()?.textContent).toContain(body);
    await click("Neuen Schlüssel erstellen");
    await click("Schlüssel speichern");
    expect(dialog()).toBeNull();
    expect(banner()).toBeNull();
  });

  // Follow-up review LOW 2: folders whose key could not be read after the recovery are named
  // calmly and come back by themselves; nothing to hide while a folder is named.
  it("names the folders not readable after a recovery, calmly", async () => {
    await renderApp("foldersUnreadable");
    const shown = banner();
    expect(shown?.className).toContain("banner-info");
    expect(shown?.getAttribute("role")).toBe("status");
    expect(shown?.textContent).toContain(
      "Diese Ordner ließen sich nach der Wiederherstellung noch nicht öffnen. Sobald dein Server oder ein anderes Gerät sie liefert, sind sie von selbst wieder da.",
    );
    expect(shown?.textContent).not.toContain("Ordnerliste");
  });

  // Folders another device set up with a newer version wait here until the update; the banner
  // says so in one sentence per case, offers the existing update and cannot be hidden.
  it("names the folders that need a newer version and offers the update", async () => {
    const { mock } = await renderApp("foldersNeedUpdate");
    const shown = banner();
    expect(shown?.className).toContain("banner-attention");
    expect(shown?.getAttribute("role")).toBe("alert");
    expect(shown?.textContent).toContain(
      "Diesen Ordner kann erst eine neuere Version von Hangar Drive öffnen. Auf diesem Gerät ist er angehalten, bis du Hangar Drive aktualisierst. Alle anderen Ordner synchronisieren weiter.",
    );
    expect(document.body.textContent).toContain("Aktualisierung nötig");
    await click("Jetzt aktualisieren");
    expect(mock.calls).toContain("installUpdate");
    expect(banner()?.textContent).toContain("Version 0.2.0 ist installiert.");
  });

  it("names several folders that need a newer version without an update button", async () => {
    await renderApp("foldersNeedUpdateMany");
    expect(banner()?.textContent).toContain(
      "Diese Ordner kann erst eine neuere Version von Hangar Drive öffnen. Auf diesem Gerät sind sie angehalten, bis du Hangar Drive aktualisierst.",
    );
    expect(maybeButton("Jetzt aktualisieren")).toBeUndefined();
  });

  // ADR 0003, section 7: a notes scope another app held for about 10 minutes. The banner names
  // the folder and the area, counts project scopes without showing their hashed names, and has
  // nothing to answer: it goes by itself.
  it("says which notes wait for Hangar or Hangar Note, without a project's key", async () => {
    const { mock } = await renderApp("scopeLocked");
    const shown = banner();
    expect(shown?.className).toContain("banner-attention");
    expect(shown?.textContent).toContain("Notizen in „Notizen“ warten");
    expect(shown?.textContent).toContain(
      "Hangar oder Hangar Note sperrt die allgemeinen Notizen und die von 2 Projekten schon länger. Änderungen daran warten, bis die Sperre endet. Alles andere synchronisiert weiter. Wenn das so bleibt, beende Hangar oder Hangar Note und starte die App neu.",
    );
    expect(document.body.textContent).not.toMatch(/[0-9a-f]{32}/);
    expect(shown?.querySelectorAll(".banner-actions button")).toHaveLength(0);
    await expect(mock.dismissSuspect("scopeLocked-f-notes")).rejects.toMatchObject({
      code: "unexpected",
    });
  });

  it("hides the started-over folder list on request", async () => {
    const { mock } = await renderApp("folderListUnreadable");
    expect(banner()?.textContent).toContain(
      "Die Liste deiner Ordner ließ sich nach der Wiederherstellung nicht lesen und wurde leer neu begonnen.",
    );
    await click("Ausblenden");
    expect(mock.calls).toContain("dismissSuspect");
    expect(banner()).toBeNull();
  });

  // UX 10.3: the reminder of the recovery sheet is calm, says why per reason and goes on either
  // answer: "Ich habe ihn noch" confirms, "Neu erstellen" leads through a new code.
  it("reminds of the recovery sheet calmly and ends on 'I still have it'", async () => {
    const { mock } = await renderApp("recoveryPeriodic");
    const shown = banner();
    expect(shown?.className).toContain("banner-info");
    expect(shown?.getAttribute("role")).toBe("status");
    expect(shown?.textContent).toContain(
      "Ohne Gerät holt nur dein Schlüssel deine Dateien zurück. Ist er weg oder hat ihn jemand gesehen, erstelle einen neuen.",
    );
    // A reminder never turns the status to "needs you".
    expect(document.querySelector("h1")?.textContent).toBe("Alles aktuell");
    await click("Ich habe ihn noch");
    expect(mock.calls).toContain("confirmRecoveryReminder");
    expect(banner()).toBeNull();
    expect(text()).toContain("Danke. Bewahre ihn weiter sicher auf.");
  });

  it("prints a new recovery sheet from the reminder of an old one, and the reminder goes", async () => {
    const { mock } = await renderApp("recoveryOldSheet");
    expect(banner()?.textContent).toContain(
      "Dein Schlüssel ist von einer älteren Version von Hangar Drive. Ein neuer schützt dich besser, weil er auch festhält, zu welchem Server er gehört.",
    );
    await click("Neu erstellen");
    expect(mock.calls).toContain("renewRecoveryCode");
    // The new code replaces a working one, so the intro is the one of Devices.
    expect(dialog()?.textContent).toContain("Der neue Schlüssel ersetzt den alten.");
    const groups = all(".code-group").map((group) => group.textContent);
    await click("Drucken");
    await click("Ich habe ihn gedruckt");
    const index = Number(/Tippe die (\d)\./.exec(text())?.[1]);
    await type(field(`Gruppe ${String(index)}`), groups[index - 1] ?? "");
    expect(dialog()).toBeNull();
    await flush();
    expect(banner()).toBeNull();
    expect(mock.calls).not.toContain("confirmRecoveryReminder");
  });

  it("keeps the reminder when the new sheet is cancelled", async () => {
    await renderApp("recoveryOldSheet");
    await click("Neu erstellen");
    await click("Abbrechen");
    expect(dialog()).toBeNull();
    await flush();
    expect(banner()?.textContent).toContain("Neuer Schlüssel empfohlen");
  });

  it("keeps 'no valid recovery code' when the new code is cancelled", async () => {
    await renderApp("noRecoveryCode");
    await click("Neuen Schlüssel erstellen");
    await click("Abbrechen");
    expect(dialog()).toBeNull();
    expect(banner()?.textContent).toContain("Kein gültiger Schlüssel");
  });

  it("names no device when the server only said this device was removed", async () => {
    await renderApp("removedUnknown");
    expect(banner()?.textContent).toContain(
      "Dieses Gerät wurde aus deinem Konto entfernt. Deine Dateien bleiben hier",
    );
    expect(banner()?.textContent).not.toContain("„“");
    expect(button("Wieder koppeln")).toBeTruthy();
  });

  it("explains 'that was not me' after a removal", async () => {
    await renderApp("removed");
    await click("Das war ich nicht");
    expect(dialog()?.textContent).toContain("Richte Hangar Drive mit deinem Schlüssel neu ein");
  });
});

describe("folders", () => {
  it("shows name, path and status in one accessible name", async () => {
    await renderApp("syncing");
    expect(button("Fotos, D:\\Fotos, 117 Dateien werden hochgeladen")).toBeTruthy();
  });

  it("shows the files and the size of each folder, also in the accessible name", async () => {
    await renderApp();
    // Intl puts a no-break space between number and unit.
    const sizes = all(".folder-row .row-size").map((size) => size.textContent.replace(/\s/g, " "));
    expect(sizes).toEqual(["1.234 Dateien · 2,4 GB", "18.406 Dateien · 86,3 GB"]);
    expect(button(/^Fotos, D:\\Fotos, Aktuell, 18\.406 Dateien · 86,3\sGB$/)).toBeTruthy();
  });

  it.each<[ScenarioId, string, string[]]>([
    ["upToDate", "done", ["is-ok", "is-ok"]],
    ["syncing", "syncing", ["is-active", "is-active"]],
    ["offline", "offline", ["is-quiet", "is-quiet"]],
    ["paused", "paused", ["is-quiet", "is-quiet"]],
    ["missingFolder", "needs you", ["is-ok", "is-stopped"]],
  ])("marks the folders of %s as %s", async (scenario, _what, tones) => {
    await renderApp(scenario);
    await closeDialog();
    const rows = all(".folder-row").map((row) =>
      ["is-ok", "is-active", "is-stopped", "is-quiet"].find((tone) => row.classList.contains(tone)),
    );
    expect(rows).toEqual(tones);
  });

  it("switches between list and grid and keeps the choice in the settings", async () => {
    const { mock } = await renderApp();
    const list = button("Liste");
    const grid = button("Kacheln");
    expect(list.closest('[role="group"]')?.getAttribute("aria-label")).toBe("Ansicht");
    expect(list.getAttribute("aria-pressed")).toBe("true");
    expect(document.querySelector(".folder-list.is-grid")).toBeNull();
    await click(grid);
    expect(mock.calls).toContain("setFolderView:grid");
    expect(grid.getAttribute("aria-pressed")).toBe("true");
    expect(list.getAttribute("aria-pressed")).toBe("false");
    // The cards keep everything: name, status, size and the menu; "Add folder" stays a button
    // next to the search, never a card among the folders.
    const cards = all(".folder-list.is-grid .folder-row");
    expect(cards).toHaveLength(2);
    // A card names only the size, which always fits; the files stay in its tooltip, in the
    // card's accessible name and in the list.
    const size = cards[1]?.querySelector(".row-size");
    expect(size?.textContent.replace(/\s/g, " ")).toBe("86,3 GB");
    expect(size?.getAttribute("title")?.replace(/\s/g, " ")).toBe("18.406 Dateien · 86,3 GB");
    expect(cards[1]?.querySelector(".row-main")?.getAttribute("aria-label")).toContain(
      "18.406 Dateien",
    );
    expect(button("Fotos, D:\\Fotos, Aktuell").getAttribute("title")).toBe("Fotos\nD:\\Fotos");
    expect(button("Aktionen für „Fotos“")).toBeTruthy();
    expect(document.querySelector(".folder-list .add-row")).toBeNull();
    expect(button(/^Ordner hinzufügen$/).closest(".folder-tools")).not.toBeNull();
    // Read again on the next start.
    await renderWith(mock);
    expect(document.querySelector(".folder-list.is-grid")).not.toBeNull();
  });

  it("shows no size for a folder that was not scanned yet", async () => {
    const { mock } = await renderApp();
    mock.controls.pick = "ok";
    await click("Ordner hinzufügen");
    await click("Anderen Ordner wählen …");
    const added = button("Projekte 2027").closest(".folder-row");
    expect(added?.querySelector(".row-size")).toBeNull();
    expect(button("Projekte 2027").getAttribute("aria-label")).not.toMatch(/\d B$/);
  });

  it("opens a folder with Enter and offers the row menu", async () => {
    const { mock } = await renderApp();
    const row = button("Hangar Drive, C:\\Users\\Alex\\Hangar Drive, Aktuell");
    await click(row);
    expect(mock.calls).toContain("openFolder:f-main");
    await key(row, "F10", { shiftKey: true });
    const items = all('[role="menuitem"]').map((item) => item.textContent);
    expect(items).toEqual([
      "Im Explorer öffnen",
      "Letzte Änderungen",
      "Frühere Versionen",
      "Papierkorb",
      "Pausieren",
      "Ordnernummer anzeigen",
      "Ignorier-Liste bearbeiten",
      "Auf diesem Gerät nicht mehr synchronisieren",
      "Auf allen Geräten löschen",
    ]);
    expect(document.activeElement?.textContent).toBe("Im Explorer öffnen");
    await key(document.activeElement ?? document.body, "ArrowDown");
    expect(document.activeElement?.textContent).toBe("Letzte Änderungen");
    await key(document.activeElement ?? document.body, "Escape");
    expect(all('[role="menu"]')).toHaveLength(0);
    expect(document.activeElement).toBe(row);
  });

  it("moves through the list with the arrow keys as one tab stop", async () => {
    await renderApp();
    // Only the folders: "Add folder" is a button in the head, not the list's last entry.
    const rows = all(".folder-list [data-roving]");
    expect(rows.map((row) => row.tabIndex)).toEqual([0, -1]);
    rows[0]?.focus();
    await key(rows[0] ?? document.body, "ArrowDown");
    expect(document.activeElement).toBe(rows[1]);
    await key(rows[1] ?? document.body, "ArrowDown");
    expect(document.activeElement).toBe(rows[1]);
    await key(rows[1] ?? document.body, "Home");
    expect(document.activeElement).toBe(rows[0]);
    await key(rows[0] ?? document.body, "End");
    expect(document.activeElement?.textContent).toContain("Fotos");
  });

  it("pauses one folder from its menu", async () => {
    const { mock } = await renderApp();
    await click("Aktionen für „Fotos“");
    await click("Pausieren");
    expect(mock.calls).toContain("pauseFolder");
    expect(button("Fotos, D:\\Fotos, Angehalten")).toBeTruthy();
  });

  it("stops syncing a folder after saying the files stay", async () => {
    const { mock } = await renderApp();
    await click("Aktionen für „Fotos“");
    await click("Auf diesem Gerät nicht mehr synchronisieren");
    expect(dialog()?.textContent).toContain(
      "Die Dateien bleiben in diesem Ordner und auf deinem Server.",
    );
    expect(document.activeElement?.textContent).toBe("Abbrechen");
    await click("Nicht mehr synchronisieren");
    expect(mock.calls).toContain("stopFolder");
    expect(maybeButton("Fotos, D:\\Fotos")).toBeUndefined();
  });

  // The shell asks natively (security review L2); the window does not ask a second time.
  it("deletes a folder everywhere after the native question, with the retention window named", async () => {
    const { mock } = await renderApp();
    await click("Aktionen für „Fotos“");
    await click("Auf allen Geräten löschen");
    expect(dialog()).toBeNull();
    expect(mock.calls).toContain("deleteFolderEverywhere");
    expect(maybeButton("Fotos, D:\\Fotos")).toBeUndefined();
    expect(text()).toContain(
      "„Fotos“ ist gelöscht. Der Ordner verschwindet von allen deinen Geräten. 30 Tage lang kannst du ihn unter Ordner hinzufügen zurückholen.",
    );
  });

  it("keeps the folder quietly when the native question is answered with no", async () => {
    const { mock } = await renderApp();
    mock.controls.nativeConfirm = "no";
    await click("Aktionen für „Fotos“");
    await click("Auf allen Geräten löschen");
    expect(mock.calls).toContain("deleteFolderEverywhere");
    expect(button("Fotos, D:\\Fotos")).toBeTruthy();
    expect(text()).not.toContain("ist gelöscht");
    expect(document.querySelector(".feedback-error")).toBeNull();
  });

  it("shows the folder number, or why it cannot", async () => {
    const { mock } = await renderApp();
    await click("Aktionen für „Fotos“");
    await click("Ordnernummer anzeigen");
    expect(all(".number-group")).toHaveLength(6);
    expect(all(".number-group")[0]?.getAttribute("aria-label")).toMatch(
      /^Gruppe 1: \d \d \d \d \d$/,
    );
    await click("Schließen");
    mock.controls.folderNumber = "offline";
    await click("Aktionen für „Fotos“");
    await click("Ordnernummer anzeigen");
    expect(dialog()?.textContent).toContain("Gerade keine Verbindung zum Server.");
  });

  it("puts a folder's hints into its row: no news, and what is never synced", async () => {
    await renderApp("freeze");
    const hints = all(".folder-row .row-hint");
    expect(hints.map((hint) => hint.textContent)).toEqual(["14 Tage ohne Neues", "3 ausgelassen"]);
    // The whole sentences are the tooltips and part of the row's accessible name.
    expect(hints[0]?.getAttribute("title")).toBe(
      "Seit 14 Tagen nichts Neues von deinen anderen Geräten. Wenn du dort etwas geändert hast, vergleiche die Ordnernummer.",
    );
    expect(hints[1]?.getAttribute("title")).toBe("3 Einträge werden nicht synchronisiert");
    const row = hints[1]?.closest(".row-main");
    expect(row?.getAttribute("aria-label")).toContain("3 Einträge werden nicht synchronisiert");
    // No loose line below the row any more.
    expect(document.querySelector(".folder-row > .row-note")).toBeNull();
    const hint = hints[1];
    if (!hint) throw new Error("no hint");
    await click(hint);
    expect(dialogTitle()).toBe("3 Einträge werden nicht synchronisiert");
    expect(dialog()?.textContent).toContain("Verknüpfungen und Links werden nicht synchronisiert.");
    expect(dialog()?.textContent).toContain("desktop.ini");
  });

  it("opens the folder number with the whole no-news sentence from that hint", async () => {
    await renderApp("freeze");
    const hint = document.querySelector<HTMLElement>('.row-hint[data-hint="freeze"]');
    if (!hint) throw new Error("no hint");
    await click(hint);
    expect(dialog()?.textContent).toContain(
      "Seit 14 Tagen nichts Neues von deinen anderen Geräten.",
    );
  });

  it("breaks a name only on a card, never in the one line of the list", async () => {
    await renderApp("manyFolders");
    const nameIn = () =>
      all(".folder-row .row-name").find((n) => n.textContent === "www.example.com");
    // In the list the name may not wrap inside its title line, which pushed the path away.
    expect(nameIn()?.innerHTML).toBe("www.example.com");
    await click(button("Kacheln"));
    expect(nameIn()?.innerHTML).toBe("www.<wbr>example.<wbr>com");
  });

  it("lets a name end a line only after a dot, an underscore or a hyphen", async () => {
    const host = document.createElement("div");
    document.body.append(host);
    const root = createRoot(host);
    await act(async () => {
      root.render(<FolderName name="www.example.com" />);
      await Promise.resolve();
    });
    const name = host.querySelector(".row-name");
    // The text stays the same; the break opportunities sit after the dots only.
    expect(name?.textContent).toBe("www.example.com");
    expect(name?.innerHTML).toBe("www.<wbr>example.<wbr>com");
    act(() => {
      root.unmount();
    });
    host.remove();
  });

  it("keeps name and path together before the hints, so a path without room drops out whole", async () => {
    await renderApp("freeze");
    const row = document.querySelector('.row-hint[data-hint="notSynced"]')?.closest(".row-text");
    const parts = Array.from(row?.children ?? [], (child) => child.className);
    expect(parts).toEqual(["row-title", "row-hints"]);
    const title = row?.querySelector(".row-title");
    expect(Array.from(title?.children ?? [], (child) => child.className)).toEqual([
      "row-name",
      "path row-sub",
    ]);
    // The whole path stays the tooltip and part of the row's name.
    const path = title?.querySelector(".row-sub")?.getAttribute("title") ?? "";
    expect(path).not.toBe("");
    expect(row?.closest(".row-main")?.getAttribute("aria-label")).toContain(path);
  });

  // ADR 0001, amendment "suspicious local changes": files held back below the threshold are not
  // "up to date"; the status names them as skipped and opens their list with the reason.
  it("names files held back for looking encrypted in the status and their list", async () => {
    const { mock } = await renderApp("suspiciousHeld");
    const status = document.querySelector<HTMLElement>('.row-status[data-hint="notSynced"]');
    expect(status?.textContent).toBe("2 ausgelassen");
    expect(status?.getAttribute("title")).toBe("Aktuell, 2 Dateien zurückgehalten");
    expect(document.querySelector('.row-hint[data-hint="notSynced"]')).toBeNull();
    if (status === null) throw new Error("no status");
    await click(status);
    expect(mock.calls).toContain("listNotSynced:f-main");
    expect(dialogTitle()).toBe("2 Einträge werden nicht synchronisiert");
    expect(text()).toContain("Wirkt verschlüsselt, wird bis");
  });

  // ADR 0003, section 6: a second notes folder says why it stopped, and the notes folder's list
  // names the entries beyond its limits.
  it("names a second notes folder and the notes beyond the notes folder's limits", async () => {
    const { mock } = await renderApp("notesFolder");
    const statuses = [...document.querySelectorAll<HTMLElement>(".row-status")];
    const second = statuses.find((status) => status.textContent === "Zweiter Notizordner");
    expect(second?.getAttribute("title")).toBe(
      "Angehalten: es gibt schon einen Notizordner von Hangar Note",
    );
    const hint = document.querySelector<HTMLElement>('.row-hint[data-hint="notSynced"]');
    if (hint === null) throw new Error("no hint");
    await click(hint);
    expect(mock.calls).toContain("listNotSynced:f-notes");
    expect(dialogTitle()).toBe("2 Einträge werden nicht synchronisiert");
    expect(text()).toContain("Zu groß für den Notizordner oder zu viele Dateien darin.");
  });

  it("names a folder stopped for security reasons", async () => {
    await renderApp("profileMismatch");
    const statuses = [...document.querySelectorAll<HTMLElement>(".row-status")];
    const stopped = statuses.find((status) => status.textContent === "Sicherheitsstopp");
    expect(stopped?.getAttribute("title")).toBe(
      "Angehalten: aus Sicherheitsgründen, nichts wird hochgeladen",
    );
    // Held by its profile, it offers no command that would change it: no pause hidden behind
    // the stop, no restore that would publish past it.
    const row = stopped?.closest(".folder-row")?.querySelector<HTMLElement>(".row-main");
    if (row === null || row === undefined) throw new Error("no row");
    await key(row, "F10", { shiftKey: true });
    expect(all('[role="menuitem"]').map((item) => item.textContent)).toEqual([
      "Im Explorer öffnen",
    ]);
  });

  it("reaches the entries left out from the row menu too, for the keyboard", async () => {
    await renderApp("freeze");
    const hint = document.querySelector('.row-hint[data-hint="notSynced"]');
    const name = hint?.closest(".folder-row")?.querySelector(".row-name")?.textContent ?? "";
    await click(`Aktionen für „${name}“`);
    await click("3 Einträge werden nicht synchronisiert");
    expect(dialogTitle()).toBe("3 Einträge werden nicht synchronisiert");
  });

  it("keeps the list to the folders and offers 'Add folder' in the head above them", async () => {
    await renderApp();
    expect(document.querySelector(".add-row")).toBeNull();
    expect(all('.folder-list > [role="listitem"]')).toHaveLength(2);
    const head = document.querySelector(".folder-head");
    // The head stays on top while the list scrolls: heading, count, search, view and "add".
    expect(head?.querySelector("#folders-title")?.textContent).toBe("Ordner");
    expect(head?.querySelector(".section-count")?.textContent).toBe("2");
    expect(head?.querySelector('input[type="search"]')).not.toBeNull();
    expect(head?.querySelector(".segmented")).not.toBeNull();
    const add = button(/^Ordner hinzufügen$/);
    expect(head?.contains(add)).toBe(true);
    await click(add);
    expect(dialogTitle()).toBe("Ordner hinzufügen");
  });

  it("counts the hits of a search next to the heading", async () => {
    await renderApp();
    const search = document.querySelector<HTMLInputElement>('input[type="search"]');
    if (!search) throw new Error("no search");
    await type(search, "foto");
    expect(document.querySelector(".section-count")?.textContent).toBe("1 von 2");
    expect(document.querySelector(".section-count")?.getAttribute("role")).toBe("status");
    await type(search, "nichts davon");
    expect(document.querySelector(".section-count")?.textContent).toBe("0 von 2");
  });

  it("opens the row menu with a right click on the row", async () => {
    await renderApp();
    const row = button("Fotos, D:\\Fotos").closest<HTMLElement>(".folder-row");
    if (!row) throw new Error("no row");
    await act(async () => {
      row.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, cancelable: true }));
      await Promise.resolve();
    });
    await flush();
    expect(all('[role="menuitem"]').map((item) => item.textContent)).toContain(
      "Im Explorer öffnen",
    );
    expect(document.querySelector('[role="menu"]')?.getAttribute("aria-label")).toBe(
      "Aktionen für „Fotos“",
    );
    // A right click inside the open menu (a portal, but React still bubbles the event to the row)
    // leaves the focus on the menu, so the arrow keys keep working there.
    const first = all('[role="menuitem"]')[0];
    if (!first) throw new Error("no menu item");
    first.focus();
    await act(async () => {
      first.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, cancelable: true }));
      await Promise.resolve();
    });
    expect(document.activeElement).toBe(first);
  });

  it("shows each status in the folder icon, never as a second mark next to the words", async () => {
    await renderApp("syncing");
    const icons = all(".folder-row .row-icon");
    expect(icons.length).toBeGreaterThan(0);
    expect(icons.map((icon) => icon.getAttribute("data-tone"))).toContain("busy");
    // The row names the state in words already: the icon stays out of the accessibility tree.
    expect(icons.every((icon) => icon.querySelector("svg")?.getAttribute("aria-hidden"))).toBe(
      true,
    );
    expect(all(".folder-row .row-mark")).toEqual([]);
  });

  it("invites to add the first folder", async () => {
    await renderApp("empty");
    expect(text()).toContain("Noch kein Ordner");
    expect(document.querySelector(".segmented")).toBeNull();
    await click(button(/^Ordner hinzufügen$/));
    expect(dialogTitle()).toBe("Ordner hinzufügen");
  });
});

describe("add folder", () => {
  it("brings a folder of the other devices here", async () => {
    const { mock } = await renderApp();
    await click("Ordner hinzufügen");
    expect(dialog()?.textContent).toContain("Auf deinen anderen Geräten gibt es noch:");
    await click("Hierher holen");
    expect(mock.calls.join(",")).toContain("addAccountFolder");
    expect(dialog()).toBeNull();
    // Proposed below the app's folder, never in the home folder itself (H1, N8).
    expect(button("Musik, C:\\Users\\Alex\\Hangar Drive\\Musik")).toBeTruthy();
  });

  // Security review H1: a place that holds files is asked about natively by the shell, with the
  // place, the number of files and the server; "Choose another folder" there opens the picker.
  it("joins a folder that is not empty only after the native question", async () => {
    const { mock } = await renderApp();
    mock.controls.localFiles = 1;
    mock.controls.nativeConfirm = "no";
    mock.controls.pick = "cancel";
    await click("Ordner hinzufügen");
    await click("Hierher holen");
    expect(mock.calls).toContain("addAccountFolder");
    expect(mock.calls).toContain("pickFolder");
    expect(dialog()?.textContent).toContain("Auf deinen anderen Geräten gibt es noch:");
    expect(text()).not.toContain("86 Dateien werden heruntergeladen");
    mock.controls.nativeConfirm = "yes";
    await click("Hierher holen");
    expect(dialog()).toBeNull();
    expect(button("Musik, C:\\Users\\Alex\\Hangar Drive\\Musik")).toBeTruthy();
  });

  it("adds any folder and explains a refused one", async () => {
    const { mock } = await renderApp();
    mock.controls.pick = "network";
    await click("Ordner hinzufügen");
    await click("Anderen Ordner wählen …");
    expect(dialog()?.textContent).toContain("Netzlaufwerke gehen nicht.");
    mock.controls.pick = "ok";
    await click("Anderen Ordner wählen …");
    expect(mock.calls).toContain("addFolder");
    expect(button("Projekte 2027")).toBeTruthy();
  });

  it("brings back a deleted folder", async () => {
    const { mock } = await renderApp();
    await click("Ordner hinzufügen");
    expect(dialog()?.textContent).toContain("Altes Projekt noch 12 Tage");
    await click("Zurückholen");
    expect(mock.calls).toContain("restoreDeletedFolder");
  });
});

describe("activity", () => {
  it("lives in the main menu, not in the window, and says when nothing happened yet", async () => {
    await renderApp("empty");
    expect(text()).not.toContain("Letzte Aktivitäten");
    await openMenu("Letzte Aktivitäten");
    expect(dialogTitle()).toBe("Letzte Aktivitäten");
    expect(dialog()?.textContent).toContain("Hier erscheint, was sich in deinen Ordnern ändert.");
    await click("Schließen");
    expect(dialog()).toBeNull();
  });

  it("lists what happened with folder, action and time", async () => {
    await renderApp();
    await openMenu("Letzte Aktivitäten");
    expect(button("Bericht.docx, Hangar Drive, geändert, vor 2 Min.")).toBeTruthy();
    expect(button("Urlaub 014.jpg, Fotos, von Büro-PC, vor 1 Std.")).toBeTruthy();
    expect(button("Fotos: 120 neue Dateien")).toBeTruthy();
  });

  it("says yesterday for an hour old entry shortly after midnight", async () => {
    vi.setSystemTime(new Date(2026, 10, 27, 0, 7));
    await renderApp();
    await openMenu("Letzte Aktivitäten");
    expect(button("Bericht.docx, Hangar Drive, geändert, vor 2 Min.")).toBeTruthy();
    expect(button("Urlaub 014.jpg, Fotos, von Büro-PC, gestern")).toBeTruthy();
  });

  it("shows a file in Explorer and opens its versions", async () => {
    const { mock } = await renderApp();
    await openMenu("Letzte Aktivitäten");
    await click(button("Bericht.docx, Hangar Drive"));
    expect(mock.calls).toContain("openFolder:f-main:Projekte/Bericht.docx");
    await click("Aktionen für „Bericht.docx“");
    await click(
      all('[role="menuitem"]').find((item) => item.textContent === "Frühere Versionen") ??
        document.body,
    );
    await flush();
    expect(dialogTitle()).toBe("Frühere Versionen von „Hangar Drive“");
    expect(text()).toContain("Nur Versionen von „Bericht.docx“");
  });

  it("brings back files another device deleted", async () => {
    const { mock } = await renderApp();
    await openMenu("Letzte Aktivitäten");
    const restore = all(".activity-row .row-note button")[0];
    await click(restore ?? document.body);
    expect(mock.calls).toContain("restoreRemoteDeleted");
    expect(text()).toContain("14 Dateien sind wieder da.");
  });
});

describe("quiet lines", () => {
  it("shows the storage line only above 80 % and the server notices", async () => {
    await renderApp("upToDate");
    expect(text()).not.toContain("auf deinem Server belegt");
    await renderApp("storage");
    expect(text()).toContain("173 GB von 200 GB auf deinem Server belegt");
    expect(text()).toContain("Frühere Versionen belegen auf deinem Server gerade viel Platz.");
    expect(text()).toContain("„Büro-PC“ hat heute sehr viel hochgeladen.");
    expect(text()).toContain("nur noch 14 Tage auf");
    expect(text()).toContain("Dein Speicher auf dem Server ist fast voll.");
    expect(text()).toContain("Deine Geräte haben heute sehr viel hochgeladen.");
    expect(text()).toContain("Auf deinem Server wird der Platz knapp.");
  });
});

describe("keyboard", () => {
  it("opens help, settings and devices with their shortcuts", async () => {
    await renderApp();
    await key(document.body, "F1");
    expect(dialogTitle()).toBe("Hilfe");
    expect(dialog()?.textContent).toContain("Strg+Umschalt+D");
    await key(dialog() ?? document.body, "Escape");
    await key(document.body, ",", { ctrlKey: true });
    expect(dialogTitle()).toBe("Einstellungen");
    await key(dialog() ?? document.body, "Escape");
    await key(document.body, "D", { ctrlKey: true, shiftKey: true });
    expect(dialogTitle()).toBe("Deine Geräte");
  });

  it("ignores Ctrl plus a letter", async () => {
    await renderApp();
    await key(document.body, "d", { ctrlKey: true });
    expect(dialog()).toBeNull();
  });

  it("returns focus to the opener when a dialog closes", async () => {
    await renderApp();
    await openMenu("Einstellungen");
    expect(dialog()).not.toBeNull();
    await key(dialog() ?? document.body, "Escape");
    expect(document.activeElement).toBe(button("Menü"));
  });

  it("keeps Tab inside a dialog", async () => {
    await renderApp();
    await openMenu("Hilfe");
    const close = button("Schließen");
    close.focus();
    await key(close, "Tab");
    expect(dialog()?.contains(document.activeElement)).toBe(true);
  });

  it("puts the header buttons last in the tab order", async () => {
    await renderApp();
    const order = all("button, [tabindex='0']").filter((element) => element.tabIndex >= 0);
    const menu = order.findIndex((element) => element.getAttribute("aria-label") === "Menü");
    const content = order.filter((element) => element.closest("main") !== null);
    const lastContent = order.indexOf(content[content.length - 1] ?? document.body);
    // The folder list and the view switch are in the content, the header follows all of it.
    expect(content.some((element) => element.closest(".folder-list") !== null)).toBe(true);
    expect(content.some((element) => element.closest(".segmented") !== null)).toBe(true);
    expect(lastContent).toBeGreaterThanOrEqual(0);
    expect(menu).toBeGreaterThan(lastContent);
    expect(order[menu + 1]?.classList.contains("status-button")).toBe(true);
  });
});

// The Explorer's context menu (Windows): the shell checked the item; the window only shows the
// folder or opens the file's history.
describe("Explorer context menu", () => {
  /** The shell's event, as it arrives while the window runs. */
  async function ask(mock: MockBackend, request: ExplorerRequest): Promise<void> {
    await act(async () => {
      mock.explorerRequest(request);
      await Promise.resolve();
    });
    await flush();
  }

  function focusedRow(): HTMLElement | null {
    const active = document.activeElement;
    return active instanceof HTMLElement && active.dataset.folderId !== undefined ? active : null;
  }

  it("shows the folder marked and focused, and names a file in it with its history", async () => {
    const { mock } = await renderApp();
    const search = document.querySelector<HTMLInputElement>('input[type="search"]');
    if (!search) throw new Error("no search");
    // A search that hides the folder is cleared, so the folder is in sight.
    await type(search, "hangar");
    await ask(mock, {
      kind: "show",
      folderId: "f-photos",
      path: "Urlaub 2026/Strand Ü.jpg",
      file: true,
    });
    expect(mock.calls).toContain("showWindow");
    expect(search.value).toBe("");
    const row = focusedRow();
    expect(row?.dataset.folderId).toBe("f-photos");
    expect(row?.closest(".folder-row")?.classList.contains("is-marked")).toBe(true);
    expect(text()).toContain("„Strand Ü.jpg“ liegt im Ordner „Fotos“.");
    await click("Frühere Versionen");
    expect(dialogTitle()).toBe("Frühere Versionen von „Fotos“");
    expect(mock.calls).toContain("getTimeline:f-photos:Urlaub 2026/Strand Ü.jpg");
  });

  it("shows a folder itself or a subfolder without a way to a history", async () => {
    const { mock } = await renderApp();
    await ask(mock, { kind: "show", folderId: "f-main", path: null, file: false });
    expect(focusedRow()?.dataset.folderId).toBe("f-main");
    expect(text()).not.toContain("liegt im Ordner");
    await ask(mock, { kind: "show", folderId: "f-photos", path: "Urlaub", file: false });
    expect(focusedRow()?.dataset.folderId).toBe("f-photos");
    expect(text()).toContain("„Urlaub“ liegt im Ordner „Fotos“.");
    expect(maybeButton("Frühere Versionen")).toBeUndefined();
  });

  it("opens the earlier versions of a file at once", async () => {
    const { mock } = await renderApp();
    await ask(mock, { kind: "versions", folderId: "f-main", path: "Notizen/Plan.txt" });
    expect(dialogTitle()).toBe("Frühere Versionen von „Hangar Drive“");
    expect(mock.calls).toContain("getTimeline:f-main:Notizen/Plan.txt");
  });

  it("waits while a dialog is open and is handled once it is closed", async () => {
    const { mock } = await renderApp();
    await ask(mock, { kind: "versions", folderId: "f-main", path: "Notizen/Plan.txt" });
    expect(dialogTitle()).toBe("Frühere Versionen von „Hangar Drive“");
    const open = dialog();
    const inside = document.activeElement;
    expect(open?.contains(inside)).toBe(true);
    // Neither request replaces the dialog or takes the focus out of it; the newest one waits.
    await ask(mock, { kind: "versions", folderId: "f-photos", path: "a.jpg" });
    await ask(mock, { kind: "show", folderId: "f-photos", path: "Urlaub/b.jpg", file: true });
    expect(dialogTitle()).toBe("Frühere Versionen von „Hangar Drive“");
    expect(document.activeElement).toBe(inside);
    expect(mock.calls).not.toContain("getTimeline:f-photos:a.jpg");
    expect(text()).not.toContain("liegt im Ordner");
    await click("Schließen");
    expect(dialogTitle()).toBe("");
    expect(focusedRow()?.dataset.folderId).toBe("f-photos");
    expect(text()).toContain("„b.jpg“ liegt im Ordner „Fotos“.");
    expect(mock.calls).not.toContain("getTimeline:f-photos:a.jpg");
  });

  it("does nothing for a folder the window does not know", async () => {
    const { mock } = await renderApp();
    await ask(mock, { kind: "versions", folderId: "gone", path: "a.txt" });
    await ask(mock, { kind: "show", folderId: "gone", path: null, file: false });
    expect(dialogTitle()).toBe("");
    expect(focusedRow()).toBeNull();
  });
});
