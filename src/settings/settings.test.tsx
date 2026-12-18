// @vitest-environment happy-dom

import { afterEach, describe, expect, it, vi } from "vitest";

import {
  all,
  cleanup,
  click,
  dialogTitle,
  button,
  field,
  flush,
  maybeButton,
  openMenu,
  renderApp,
  renderWith,
  text,
} from "../test/harness";
import { pinClock } from "../test/clock";

// Relative times ("vor 1 Std.", "Heute") come from fixtures placed relative to now.
pinClock();

afterEach(() => {
  cleanup();
});

/** The account's label and value pairs as the settings show them, with plain spaces. */
function accountFacts(): [string, string][] {
  const plain = (element: Element | null) => (element?.textContent ?? "").replace(/\s/g, " ");
  return all('[role="dialog"] dl.settings-card .setting-row').map((row) => [
    plain(row.querySelector("dt")),
    plain(row.querySelector("dd")),
  ]);
}

describe("settings (UX 11)", () => {
  it("has only autostart, the network tiles, generated folders, the language and updates, then account, the family and help", async () => {
    await renderApp();
    await openMenu("Einstellungen");
    expect(dialogTitle()).toBe("Einstellungen");
    expect(all('[role="dialog"] input[type="checkbox"], [role="dialog"] select')).toHaveLength(5);
    // Most used on top, starting over at the bottom.
    expect(all('[role="dialog"] h3').map((heading) => heading.textContent)).toEqual([
      "Allgemein",
      "Updates",
      "Konto",
      "Hangar-Familie",
      "Bei Problemen",
    ]);
    expect(accountFacts()).toEqual([
      ["Server", "drive.example.org"],
      ["Speicherplatz", "107 GB von 200 GB belegt"],
      ["Frühere Versionen", "30 Tage aufbewahrt"],
    ]);
    expect(text()).toContain("Version 0.1.0");
    expect(text()).toContain("Deine Dateien liegen auf diesem Computer unverschlüsselt.");
    expect(text()).toContain("Auf dem Server sind deine Dateien verschlüsselt.");
  });

  it("names each switch by its title and describes it by its help line", async () => {
    await renderApp();
    await openMenu("Einstellungen");
    const toggle = field("Beim Anmelden starten");
    const name = document.getElementById(toggle.getAttribute("aria-labelledby") ?? "");
    const help = document.getElementById(toggle.getAttribute("aria-describedby") ?? "");
    expect(name?.textContent).toBe("Beim Anmelden starten");
    expect(help?.textContent).toBe(
      "Dann bleiben deine Ordner aktuell, ohne dass du daran denken musst.",
    );
    const language = document.querySelector<HTMLSelectElement>('[role="dialog"] select');
    expect(document.querySelector(`label[for="${language?.id ?? ""}"]`)?.textContent).toBe(
      "Sprache",
    );
  });

  it("keeps the title and Close in place while only the groups scroll", async () => {
    await renderApp();
    await openMenu("Einstellungen");
    const settings = document.querySelector('[role="dialog"] .settings');
    expect(settings?.querySelector("h2")).toBeNull();
    expect(settings?.contains(button("Schließen"))).toBe(false);
  });

  it("shows the account's notices with the account", async () => {
    await renderApp("storage");
    await openMenu("Einstellungen");
    const notes = all('[role="dialog"] .settings-note').map((note) => note.textContent);
    expect(notes.length).toBeGreaterThan(2);
    expect(notes.at(-1)).toContain("Deine Dateien liegen auf diesem Computer unverschlüsselt.");
  });

  it("switches autostart", async () => {
    const { mock } = await renderApp();
    await openMenu("Einstellungen");
    const toggle = field("Beim Anmelden starten");
    expect(toggle.checked).toBe(true);
    expect(toggle.getAttribute("role")).toBe("switch");
    await click(toggle);
    expect(mock.calls).toContain("setAutostart");
    expect(field("Beim Anmelden starten").checked).toBe(false);
  });

  it("excludes generated folders without a question by default, and asks once it is off", async () => {
    const { mock } = await renderApp();
    await openMenu("Einstellungen");
    const toggle = field("Erzeugte Ordner automatisch ausnehmen");
    expect(toggle.checked).toBe(true);
    expect(toggle.getAttribute("role")).toBe("switch");
    expect(document.body.textContent).toContain("Aus: Du wirst jedes Mal gefragt.");
    await click(toggle);
    expect(mock.calls).toContain("setAutoExcludeGenerated:false");
    expect(field("Erzeugte Ordner automatisch ausnehmen").checked).toBe(false);
  });

  it("opens the ignore list for all folders in the editor and says when it applies", async () => {
    const { mock } = await renderApp();
    await openMenu("Einstellungen");
    expect(text()).toContain("Ignorier-Liste für alle Ordner");
    // Nothing is opened before the button is pressed, and no hint is shown yet.
    expect(mock.calls).not.toContain("editGlobalIgnoreFile");
    expect(text()).not.toContain("Sobald du speicherst, gilt sie in jedem Ordner");
    await click(button("Bearbeiten"));
    expect(mock.calls).toContain("editGlobalIgnoreFile");
    expect(text()).toContain("Sobald du speicherst, gilt sie in jedem Ordner auf diesem Gerät");
    // The window names no folder and no path: the folder's own list is a different call.
    expect(mock.calls.some((call) => call.startsWith("editIgnoreFile"))).toBe(false);
  });

  it("shows an error from opening the ignore list below its row instead of the hint", async () => {
    const { mock } = await renderApp();
    await openMenu("Einstellungen");
    mock.controls.failNext = "unexpected";
    const open = button("Bearbeiten");
    await click(open);
    const row = open.closest(".setting-row");
    expect(row?.querySelector('[role="alert"]')?.textContent).toContain(
      "Etwas ist schiefgegangen.",
    );
    expect(text()).not.toContain("Sobald du speicherst, gilt sie in jedem Ordner");
  });

  it("shows or hides the network tiles in the header at once and keeps the choice", async () => {
    const { mock } = await renderApp();
    expect(document.querySelector(".topbar .traffic")).not.toBeNull();
    await openMenu("Einstellungen");
    const toggle = field("Netzwerkanzeige in der Kopfzeile");
    expect(toggle.checked).toBe(true);
    expect(toggle.getAttribute("role")).toBe("switch");
    await click(toggle);
    expect(mock.calls).toContain("setShowTraffic:false");
    expect(field("Netzwerkanzeige in der Kopfzeile").checked).toBe(false);
    expect(document.querySelector(".topbar .traffic")).toBeNull();
    // Read again on the next start.
    await renderWith(mock);
    expect(document.querySelector(".topbar .traffic")).toBeNull();
    await openMenu("Einstellungen");
    await click(field("Netzwerkanzeige in der Kopfzeile"));
    expect(mock.calls).toContain("setShowTraffic:true");
    expect(document.querySelector(".topbar .traffic")).not.toBeNull();
  });

  it("lists every language by its own name, the system first", async () => {
    await renderApp();
    await openMenu("Einstellungen");
    const options = all("select option").map((option) => option.textContent);
    expect(options[0]).toBe("Wie das System");
    expect(options).toContain("Ελληνικά");
    expect(options).toContain("简体中文");
    expect(options).toHaveLength(13);
  });

  it("shows the error report before saving it", async () => {
    const { mock } = await renderApp();
    await openMenu("Einstellungen");
    await click("Fehlerbericht speichern");
    expect(text()).toContain("Das steht im Fehlerbericht");
    expect(document.querySelector(".report-preview")?.textContent).toContain("Hangar Drive 0.1.0");
    await click("Speichern");
    expect(mock.calls).toContain("saveErrorReport");
    expect(text()).toContain("Gespeichert: C:\\Users\\Alex\\Documents");
    // Saved: the preview closes and the button is back for the next report.
    expect(document.querySelector(".report-preview")).toBeNull();
    expect(maybeButton("Fehlerbericht speichern")).toBeDefined();
  });

  it("titles both troubleshooting rows like every other row and names their buttons in full", async () => {
    await renderApp();
    await openMenu("Einstellungen");
    const cards = all('[role="dialog"] .settings-card').slice(-2);
    expect(cards.map((card) => card.querySelector(".setting-title")?.textContent)).toEqual([
      "Fehlerbericht",
      "Dieses Gerät zurücksetzen",
    ]);
    const buttons = cards.map((card) => card.querySelector("button"));
    expect(buttons.map((element) => element?.textContent)).toEqual(["Speichern …", "Zurücksetzen"]);
    expect(buttons.map((element) => element?.getAttribute("aria-label"))).toEqual([
      "Fehlerbericht speichern",
      "Dieses Gerät zurücksetzen",
    ]);
    const help = buttons.map(
      (element) =>
        document.getElementById(element?.getAttribute("aria-describedby") ?? "")?.textContent,
    );
    expect(help).toEqual([
      "Enthält Versionen, Zustände und Fehlercodes. Keine Dateinamen, keine Inhalte, keine Schlüssel.",
      "Für einen Neuanfang: Hangar Drive vergisst dein Konto auf diesem Gerät. Deine Dateien bleiben hier.",
    ]);
  });

  it("cancels the error report without saving it", async () => {
    const { mock } = await renderApp();
    await openMenu("Einstellungen");
    await click("Fehlerbericht speichern");
    await click("Abbrechen");
    expect(document.querySelector(".report-preview")).toBeNull();
    expect(mock.calls).not.toContain("saveErrorReport");
  });

  it("shows an error from saving autostart below its switch", async () => {
    const { mock } = await renderApp();
    await openMenu("Einstellungen");
    mock.controls.failNext = "unexpected";
    const toggle = field("Beim Anmelden starten");
    await click(toggle);
    const row = toggle.closest(".setting-row");
    expect(row?.querySelector('[role="alert"]')?.textContent).toContain(
      "Etwas ist schiefgegangen.",
    );
  });

  it("lists the keyboard shortcuts in the help", async () => {
    await renderApp();
    await openMenu("Hilfe");
    expect(all("kbd").map((element) => element.textContent)).toEqual([
      "F1",
      "Strg+,",
      "Strg+Umschalt+D",
      "Esc",
      "Umschalt+F10",
      "Leertaste",
    ]);
  });

  // ADR 0002: internally X.Y.Z+B, shown as X.Y.Z-B, whether the build number comes with the version
  // (release build) or separately (development build).
  it.each([
    { version: "0.1.0+12", build: null },
    { version: "0.1.0", build: 12 },
    { version: "0.1.0+12", build: 12 },
  ])("shows $version with build $build as Version 0.1.0-12", async (about) => {
    const { mock } = await renderApp();
    vi.spyOn(mock, "getAbout").mockResolvedValue({ ...about, updates: true });
    await openMenu("Einstellungen");
    const line = all('[role="dialog"] .setting-title')
      .map((element) => element.textContent)
      .find((content) => content.startsWith("Version "));
    expect(line).toBe("Version 0.1.0-12");
  });
});

/** The rows of the Hangar family: name, line and the button's text and accessible name. */
function familyRows(): { name: string; line: string; button: string; label: string }[] {
  return all('[role="dialog"] .family-row').map((row) => {
    const control = row.querySelector("button");
    return {
      name: row.querySelector(".setting-title")?.textContent ?? "",
      line: row.querySelector(".setting-help")?.textContent ?? "",
      button: control?.textContent ?? "",
      label: control?.getAttribute("aria-label") ?? "",
    };
  });
}

describe("Hangar family (UX 11)", () => {
  it("introduces Hangar, Hangar Note and Hangar Backup with Open when installed and Learn more otherwise", async () => {
    await renderApp();
    await openMenu("Einstellungen");
    expect(familyRows()).toEqual([
      {
        name: "Hangar",
        line: "Lass KI-Coding-Agenten Seite an Seite arbeiten, als ein Team.",
        button: "Öffnen",
        label: "Hangar öffnen",
      },
      {
        name: "Hangar Note",
        line: "Deine Hangar-Notizen in einer eigenen App und auf deinem Desktop.",
        button: "Mehr erfahren",
        label: "Mehr erfahren über Hangar Note",
      },
      {
        name: "Hangar Backup",
        line: "Backups deiner Computer auf deinen eigenen Server.",
        button: "Mehr erfahren",
        label: "Mehr erfahren über Hangar Backup",
      },
    ]);
    // The logos are decoration beside the name, at a small fixed size.
    const logos = all('[role="dialog"] .family-row img');
    expect(logos).toHaveLength(3);
    for (const logo of logos) {
      expect(logo.getAttribute("alt")).toBe("");
      expect(logo.getAttribute("width")).toBe("28");
    }
  });

  it("opens an installed sister and the product page of the other, by name only", async () => {
    const { mock } = await renderApp();
    await openMenu("Einstellungen");
    await click("Hangar öffnen");
    expect(mock.calls).toContain("openSibling:hangar");
    await click("Mehr erfahren über Hangar Note");
    expect(mock.calls).toContain("openSiblingPage:hangar-note");
    expect(mock.calls).not.toContain("openSibling:hangar-note");
    expect(document.querySelector('[role="dialog"] .family-row .feedback')).toBeNull();
  });

  it("asks again when the window gets the focus back", async () => {
    const { mock } = await renderApp();
    await openMenu("Einstellungen");
    expect(familyRows().map((row) => row.button)).toEqual([
      "Öffnen",
      "Mehr erfahren",
      "Mehr erfahren",
    ]);
    mock.controls.family = ["hangar", "hangar-note", "hangar-backup"];
    window.dispatchEvent(new Event("focus"));
    await flush();
    expect(familyRows().map((row) => row.button)).toEqual(["Öffnen", "Öffnen", "Öffnen"]);
  });

  it("says under the row when a sister does not start and then offers its page", async () => {
    const { mock } = await renderApp();
    await openMenu("Einstellungen");
    // Uninstalled since the settings opened.
    mock.controls.family = [];
    await click("Hangar öffnen");
    await flush();
    const row = all('[role="dialog"] .family-row')[0];
    expect(row?.querySelector(".feedback")?.textContent).toBeTruthy();
    expect(familyRows()[0]?.button).toBe("Mehr erfahren");
  });

  it("leaves the group out while the shell does not answer", async () => {
    const { mock } = await renderApp();
    mock.getFamily = () => Promise.reject(new Error("not found"));
    await openMenu("Einstellungen");
    expect(all('[role="dialog"] h3').map((heading) => heading.textContent)).not.toContain(
      "Hangar-Familie",
    );
  });
});

describe("reset this device", () => {
  // Security review M4: the shell asks natively, so the window asks nothing before it; "no"
  // there keeps everything as it was and shows no error.
  it("asks natively only, then goes back to the welcome", async () => {
    const { mock } = await renderApp();
    await openMenu("Einstellungen");
    // The last thing in the window, in a card of its own after the error report.
    const cards = all('[role="dialog"] .settings-card');
    expect(cards.at(-1)?.classList.contains("is-danger")).toBe(true);
    expect(cards.at(-1)?.textContent).toContain("Dieses Gerät zurücksetzen");
    expect(cards.at(-2)?.textContent).toContain("Fehlerbericht");
    mock.controls.nativeConfirm = "no";
    await click("Dieses Gerät zurücksetzen");
    expect(mock.calls).toContain("resetDevice");
    expect(text()).not.toContain("Dieses Gerät wirklich zurücksetzen?");
    expect(text()).toContain("Einstellungen");
    expect(document.querySelector(".error-text, .feedback.error")).toBeNull();
    mock.controls.nativeConfirm = "yes";
    await click("Dieses Gerät zurücksetzen");
    expect(document.querySelector("h1")?.textContent).toBe("Willkommen bei Hangar Drive");
  });

  // Follow-up review LOW 7: a recovery that is not finished makes the shell refuse the plain
  // reset without a question; the window says what is at stake, and only "Reset anyway" plus
  // the native question resets.
  it("explains a pending recovery before it resets anyway", async () => {
    const { mock } = await renderApp();
    mock.resetDevice = () => Promise.resolve("recoveryPending");
    await openMenu("Einstellungen");
    await click("Dieses Gerät zurücksetzen");
    expect(text()).toContain("Die Wiederherstellung ist noch nicht abgeschlossen");
    expect(text()).toContain(
      "Setzt du dieses Gerät jetzt zurück, geht die begonnene Wiederherstellung verloren. Hast du kein anderes Gerät mehr, kommst du dann vielleicht nie mehr an dein Konto.",
    );
    await click("Abbrechen");
    expect(text()).not.toContain("Die Wiederherstellung ist noch nicht abgeschlossen");
    await click("Dieses Gerät zurücksetzen");
    mock.controls.nativeConfirm = "no";
    await click("Trotzdem zurücksetzen");
    expect(mock.calls).toContain("resetDeviceDiscardingRecovery");
    expect(text()).toContain("Die Wiederherstellung ist noch nicht abgeschlossen");
    mock.controls.nativeConfirm = "yes";
    await click("Trotzdem zurücksetzen");
    expect(document.querySelector("h1")?.textContent).toBe("Willkommen bei Hangar Drive");
  });

  // Security review M4: turning autostart off asks natively; "no" leaves it on.
  it("turns autostart off only after the native question", async () => {
    const { mock } = await renderApp();
    await openMenu("Einstellungen");
    const autostart = () => document.querySelector<HTMLInputElement>('input[role="switch"]');
    expect(autostart()?.checked).toBe(true);
    mock.controls.nativeConfirm = "no";
    await click(autostart() ?? document.body);
    expect(mock.calls).toContain("setAutostart");
    expect(autostart()?.checked).toBe(true);
    mock.controls.nativeConfirm = "yes";
    await click(autostart() ?? document.body);
    expect(autostart()?.checked).toBe(false);
  });
});

describe("place for new folders (UX 11)", () => {
  const row = () => document.querySelector<HTMLElement>('[role="dialog"] .location-row');
  const shownPath = () => row()?.querySelector(".location-path")?.getAttribute("title");
  const rowButtons = () =>
    Array.from(row()?.querySelectorAll("button") ?? []).map((element) => element.textContent);
  const rowButton = (name: string) =>
    Array.from(row()?.querySelectorAll("button") ?? []).find(
      (element) => element.textContent === name,
    ) ?? document.body;

  it("shows the default with its help, and a change keeps the place from the native dialog", async () => {
    const { mock } = await renderApp();
    await openMenu("Einstellungen");
    expect(row()?.querySelector(".setting-title")?.textContent).toBe("Ort für neue Ordner");
    expect(row()?.querySelector(".setting-help")?.textContent).toBe(
      "Hier legt Hangar Drive die Ordner an, die du aus deinem Konto auf dieses Gerät holst. Bestehende Ordner bleiben, wo sie sind.",
    );
    expect(shownPath()).toBe("C:\\Users\\Alex\\Hangar Drive");
    // The default has nothing to reset.
    expect(rowButtons()).toEqual(["Ändern …"]);
    const change = rowButton("Ändern …");
    const described = (change.getAttribute("aria-describedby") ?? "")
      .split(" ")
      .map((id) => document.getElementById(id)?.textContent);
    expect(described[0]).toBe("Ort für neue Ordner");
    await click(change);
    expect(mock.calls).toContain("chooseFolderLocation");
    expect(shownPath()).toBe("D:\\Sync");
    expect(rowButtons()).toEqual(["Zurücksetzen", "Ändern …"]);
    // New folders from the account are proposed there now.
    const proposals = await mock.listAccountFolders();
    expect(proposals.folders.map((folder) => folder.proposedPath)).toContain("D:\\Sync\\Fotos");
    // Kept across a new start of the window.
    await renderWith(mock);
    await openMenu("Einstellungen");
    expect(shownPath()).toBe("D:\\Sync");
  });

  it("resets to the default", async () => {
    const { mock } = await renderApp();
    await openMenu("Einstellungen");
    await click(rowButton("Ändern …"));
    expect(shownPath()).toBe("D:\\Sync");
    const reset = rowButton("Zurücksetzen");
    reset.focus();
    await click(reset);
    expect(mock.calls).toContain("resetFolderLocation");
    expect(shownPath()).toBe("C:\\Users\\Alex\\Hangar Drive");
    expect(rowButtons()).toEqual(["Ändern …"]);
    // "Reset" goes away with the chosen place; the keyboard focus stays in the row (UX 12).
    expect(document.activeElement?.textContent).toBe("Ändern …");
    const proposals = await mock.listAccountFolders();
    expect(proposals.folders.map((folder) => folder.proposedPath)).toContain(
      "C:\\Users\\Alex\\Hangar Drive\\Fotos",
    );
  });

  it("says where new folders go while the chosen place cannot be reached", async () => {
    const { mock } = await renderApp();
    await openMenu("Einstellungen");
    await click(rowButton("Ändern …"));
    mock.controls.locationNow = "unreachable";
    await renderWith(mock);
    await openMenu("Einstellungen");
    expect(shownPath()).toBe("D:\\Sync");
    expect(row()?.querySelector(".feedback")?.textContent).toBe(
      "„D:\\Sync“ ist gerade nicht erreichbar. Bis es wieder da ist, legt Hangar Drive neue Ordner in „C:\\Users\\Alex\\Hangar Drive“ an.",
    );
    expect(rowButtons()).toEqual(["Zurücksetzen", "Ändern …"]);
    const place = await mock.defaultFolderPlace();
    expect(place.path).toBe("C:\\Users\\Alex\\Hangar Drive");
    // Reset ends the notice.
    await click(rowButton("Zurücksetzen"));
    expect(row()?.querySelector(".feedback")).toBeNull();
  });

  it("says where new folders go while the checks refuse the chosen place now", async () => {
    const { mock } = await renderApp();
    await openMenu("Einstellungen");
    await click(rowButton("Ändern …"));
    // A folder that syncs since holds the place: the shell no longer uses it.
    mock.controls.locationNow = "refused";
    await renderWith(mock);
    await openMenu("Einstellungen");
    expect(shownPath()).toBe("D:\\Sync");
    expect(row()?.querySelector(".feedback")?.textContent).toBe(
      "„D:\\Sync“ geht nicht mehr, etwa weil es jetzt in einem synchronisierten Ordner liegt. Bis du einen anderen Ort wählst, legt Hangar Drive neue Ordner in „C:\\Users\\Alex\\Hangar Drive“ an.",
    );
    expect(rowButtons()).toEqual(["Zurücksetzen", "Ändern …"]);
    expect((await mock.defaultFolderPlace()).path).toBe("C:\\Users\\Alex\\Hangar Drive");
    // A new choice ends the notice.
    await click(rowButton("Ändern …"));
    expect(row()?.querySelector(".feedback")).toBeNull();
  });

  it("proposes a new folder in a chosen place as the first folder of a new account", async () => {
    const { mock } = await renderApp();
    await openMenu("Einstellungen");
    expect((await mock.defaultFolderPlace()).path).toBe("C:\\Users\\Alex\\Hangar Drive");
    await click(rowButton("Ändern …"));
    const place = await mock.defaultFolderPlace();
    expect(place.path).toBe("D:\\Sync\\Hangar Drive");
    expect(place.name).toBe("Hangar Drive");
  });

  // Settings changes are sent one after the other (`saveSetting`); the folder dialog is not one
  // of them, so a dialog left open never holds the language back. The row itself takes one
  // action at a time, so a reset cannot overtake a choice.
  it("keeps the other settings usable while the folder dialog is open", async () => {
    const { mock } = await renderApp();
    await openMenu("Einstellungen");
    let close: () => void = () => undefined;
    const original = mock.chooseFolderLocation.bind(mock);
    vi.spyOn(mock, "chooseFolderLocation").mockImplementation(
      () => new Promise((resolve) => (close = () => void original().then(resolve))),
    );
    await click(rowButton("Ändern …"));
    const change = rowButton("Ändern …");
    expect(change instanceof HTMLButtonElement && change.disabled).toBe(true);
    const language = document.querySelector<HTMLSelectElement>('[role="dialog"] select');
    if (language === null) throw new Error("no language select");
    language.value = "en";
    language.dispatchEvent(new Event("change", { bubbles: true }));
    await flush();
    expect(mock.calls).toContain("setLanguage:en");
    expect(document.documentElement.lang).toBe("en");
    close();
    await flush();
    expect(shownPath()).toBe("D:\\Sync");
  });

  it("explains a refused place and keeps the one before", async () => {
    const { mock } = await renderApp();
    await openMenu("Einstellungen");
    mock.controls.location = "nested";
    await click(rowButton("Ändern …"));
    expect(row()?.querySelector('[role="alert"]')?.textContent).toBe(
      "Dieser Ort liegt in deinem Ordner „Hangar Drive“. Neue Ordner dürfen nicht in einem synchronisierten Ordner liegen. Wähle einen Ort außerhalb.",
    );
    expect(shownPath()).toBe("C:\\Users\\Alex\\Hangar Drive");
    mock.controls.location = "system";
    await click(rowButton("Ändern …"));
    expect(row()?.querySelector('[role="alert"]')?.textContent).toBe(
      "Dieser Ordner gehört zum System. Wähle einen eigenen Ordner.",
    );
    // Cancelling the dialog changes nothing; a good place clears the refusal.
    mock.controls.location = "cancel";
    await click(rowButton("Ändern …"));
    expect(shownPath()).toBe("C:\\Users\\Alex\\Hangar Drive");
    mock.controls.location = "ok";
    await click(rowButton("Ändern …"));
    expect(row()?.querySelector('[role="alert"]')).toBeNull();
    expect(shownPath()).toBe("D:\\Sync");
  });
});
