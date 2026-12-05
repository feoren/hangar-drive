// @vitest-environment happy-dom

// Generated directories (ADR 0001, "generated directories excluded per device"): the calm banner
// that asks once, and the folder's list of exclusions with "sync again".

import { afterEach, describe, expect, it } from "vitest";

import {
  all,
  button,
  cleanup,
  click,
  dialog,
  dialogTitle,
  flush,
  maybeButton,
  renderApp,
} from "../test/harness";
import { pinClock } from "../test/clock";

pinClock();

afterEach(() => {
  cleanup();
});

function banner(): HTMLElement | null {
  return document.querySelector(".banner");
}

describe("generated directories", () => {
  it("asks once in a calm banner and excludes exactly the directories it named", async () => {
    const { mock } = await renderApp("generated");
    const shown = banner();
    expect(shown?.textContent).toContain("3 erzeugte Ordner in „Hangar Drive“");
    expect(shown?.textContent).toContain("web/node_modules");
    // Nothing is lost either way: the info tone, never red, and the tray stays calm.
    expect(shown?.className).not.toContain("danger");
    await click("Ausnehmen");
    expect(mock.calls).toContain("answerGenerated:f-main:g-web-modules,g-target,g-venv:true");
    expect(document.body.textContent).toContain("3 Ordner sind auf diesem Gerät ausgenommen.");
    expect(maybeButton("Weiter synchronisieren")).toBeUndefined();
  });

  it("keeps syncing on the second answer", async () => {
    const { mock } = await renderApp("generated");
    await click("Weiter synchronisieren");
    expect(mock.calls).toContain("answerGenerated:f-main:g-web-modules,g-target,g-venv:false");
    expect(document.body.textContent).toContain("3 Ordner werden weiter synchronisiert.");
  });

  it("lists the exclusions in the row menu and syncs one again", async () => {
    const { mock } = await renderApp("excluded");
    await click("Aktionen für „Hangar Drive“");
    await click("2 ausgenommene Ordner");
    expect(dialogTitle()).toBe("Auf diesem Gerät ausgenommen");
    const rows = all(".plain-item").map((row) => row.textContent);
    expect(rows).toHaveLength(2);
    expect(rows[0]).toContain("Node.js-Pakete");
    // Every button names its directory for screen readers.
    await click(button("Wieder synchronisieren: target"));
    expect(mock.calls).toContain("includeExcluded:f-main:x-target");
    expect(dialog()?.textContent).toContain("„target“ wird wieder synchronisiert.");
    expect(all(".plain-item")).toHaveLength(1);
    expect(document.activeElement).toBe(document.querySelector('[role="dialog"] h2'));
  });

  it("names a few of many and answers them only in the list, one by one or all seen", async () => {
    const { mock } = await renderApp("generatedMany");
    const shown = banner();
    expect(shown?.textContent).toContain("5 erzeugte Ordner in „Hangar Drive“");
    // The banner answers nothing it does not name in full.
    expect(maybeButton("Ausnehmen")).toBeUndefined();
    await click("Ansehen");
    expect(dialogTitle()).toBe("5 erzeugte Ordner in „Hangar Drive“");
    const rows = all(".plain-item").map((row) => row.textContent);
    expect(rows).toHaveLength(5);
    // Every row says what it is and how many files it holds.
    expect(rows[0]).toContain("Node.js-Pakete");
    expect(rows[0]).toContain("mehr als 100.000 Dateien");
    expect(rows[1]).toContain("1.351 Dateien");
    // A directory the count did not reach says what it is, without a number.
    expect(rows[4]).toContain("Zwischenspeicher eines Programms");
    expect(rows[4]).not.toContain("Dateien");
    expect(rows[4]).not.toContain("·");
    await click(button("Ausnehmen: target"));
    expect(mock.calls).toContain("answerGenerated:f-main:g-target:true");
    expect(dialog()?.textContent).toContain("1 Ordner ist auf diesem Gerät ausgenommen.");
    expect(all(".plain-item")).toHaveLength(4);
    // The title counts what is still open, and the keyboard stays in the dialog after the
    // answered row has gone.
    expect(dialogTitle()).toBe("4 erzeugte Ordner in „Hangar Drive“");
    expect(document.activeElement).toBe(document.querySelector('[role="dialog"] h2'));
    await click(button("Weiter synchronisieren: tools/.venv"));
    expect(mock.calls).toContain("answerGenerated:f-main:g-venv:false");
    await click("Alle ausnehmen");
    expect(mock.calls).toContain(
      "answerGenerated:f-main:g-web-modules,g-app-modules,g-docs-cache:true",
    );
    // Everything answered: the dialog stays, says so and keeps the last answer's line.
    expect(dialog()?.textContent).toContain("Alles beantwortet.");
    expect(dialog()?.textContent).toContain("3 Ordner sind auf diesem Gerät ausgenommen.");
    expect(maybeButton("Alle ausnehmen")).toBeUndefined();
  });

  it("lists the directories at once while the engine is busy, and answers without waiting", async () => {
    const { mock } = await renderApp("generatedMany");
    // The engine hashes a large folder: neither the count nor an answer comes back yet.
    mock.controls.holdGenerated = true;
    await click("Ansehen");
    expect(mock.calls).toContain("countGenerated:f-main");
    expect(dialogTitle()).toBe("5 erzeugte Ordner in „Hangar Drive“");
    const rows = all(".plain-item").map((row) => row.textContent);
    expect(rows).toHaveLength(5);
    expect(rows[0]).toContain("Node.js-Pakete · Dateien werden gezählt …");
    // An answered row leaves at once, before the engine has answered.
    await click(button("Ausnehmen: target"));
    expect(mock.calls).toContain("answerGenerated:f-main:g-target:true");
    expect(all(".plain-item")).toHaveLength(4);
    expect(dialogTitle()).toBe("4 erzeugte Ordner in „Hangar Drive“");
    expect(document.activeElement).toBe(document.querySelector('[role="dialog"] h2'));
    // "Exclude all" needs no count either: it names exactly the rows still shown.
    await click("Alle ausnehmen");
    expect(mock.calls).toContain(
      "answerGenerated:f-main:g-web-modules,g-venv,g-app-modules,g-docs-cache:true",
    );
    expect(dialog()?.textContent).toContain("Alles beantwortet.");
    // The engine catches up: the answers land, and the counts of the rows that are left.
    mock.controls.holdGenerated = false;
    mock.releaseGenerated();
    await flush();
    expect(dialog()?.textContent).toContain("4 Ordner sind auf diesem Gerät ausgenommen.");
    expect(all(".plain-item")).toHaveLength(0);
  });

  it("shows the counts once they are there", async () => {
    const { mock } = await renderApp("generatedMany");
    mock.controls.holdGenerated = true;
    await click("Ansehen");
    expect(all(".plain-item")[1]?.textContent).toContain("Dateien werden gezählt");
    mock.controls.holdGenerated = false;
    mock.releaseGenerated();
    await flush();
    const rows = all(".plain-item").map((row) => row.textContent);
    expect(rows[0]).toContain("mehr als 100.000 Dateien");
    expect(rows[1]).toContain("1.351 Dateien");
    expect(rows[4]).not.toContain("Dateien");
  });

  it("brings a row back with the error when its answer fails", async () => {
    const { mock } = await renderApp("generatedMany");
    await click("Ansehen");
    mock.controls.failNext = "unexpected";
    await click(button("Ausnehmen: target"));
    expect(all(".plain-item")).toHaveLength(5);
    expect(button("Ausnehmen: target")).toBeDefined();
    expect(dialog()?.querySelector(".feedback-error")?.textContent).toBeTruthy();
    expect(dialog()?.textContent).not.toContain("ausgenommen.");
  });

  it("says so when the folder cannot exclude more", async () => {
    const { mock } = await renderApp("generated");
    mock.controls.exclusionsFull = true;
    await click("Ausnehmen");
    expect(document.body.textContent).toContain("kein weiterer dazukommen kann");
    expect(banner()?.textContent).toContain("3 erzeugte Ordner");
  });

  it("syncs again without a question and names the possible conflict copies afterwards", async () => {
    const { mock } = await renderApp("excluded");
    // The native answer "no" would have stopped the old question; nothing is asked any more.
    mock.controls.nativeConfirm = "no";
    mock.controls.includeCopies = 3;
    await click("Aktionen für „Hangar Drive“");
    await click("2 ausgenommene Ordner");
    await click(button("Wieder synchronisieren: target"));
    expect(mock.calls).toContain("includeExcluded:f-main:x-target");
    const shown = dialog()?.textContent ?? "";
    expect(shown).toContain("„target“ wird wieder synchronisiert.");
    expect(shown).toContain("3 Einträge liegen hier und auf dem Server.");
    expect(all(".plain-item")).toHaveLength(1);
  });

  it("names no conflict copies when none can come of it", async () => {
    const { mock } = await renderApp("excluded");
    mock.controls.includeCopies = 0;
    await click("Aktionen für „Hangar Drive“");
    await click("2 ausgenommene Ordner");
    await click(button("Wieder synchronisieren: target"));
    const shown = dialog()?.textContent ?? "";
    expect(shown).toContain("„target“ wird wieder synchronisiert.");
    expect(shown).not.toContain("liegen hier und auf dem Server");
  });

  it("offers no exclusion list for a folder without one", async () => {
    await renderApp();
    await click("Aktionen für „Hangar Drive“");
    expect(all('[role="menuitem"]').map((item) => item.textContent)).not.toContainEqual(
      expect.stringContaining("ausgenommen"),
    );
  });
});

// Excluded without a question (the default setting) and the folder's ignore list (ADR 0001,
// amendment "ignore file per folder").
describe("generated directories excluded without a question", () => {
  it("names them in a calm notice that Got it acknowledges, and the exclusions stay", async () => {
    const { mock } = await renderApp("generatedExcluded");
    const shown = banner();
    expect(shown?.textContent).toContain("2 erzeugte Ordner in „Hangar Drive“ ausgenommen");
    expect(shown?.textContent).toContain("web/node_modules");
    expect(shown?.className).not.toContain("danger");
    expect(shown?.className).not.toContain("attention");
    // Two of them: each is decided on its own in the list.
    await click("Ansehen");
    expect(dialogTitle()).toBe("Auf diesem Gerät ausgenommen");
    expect(all(".plain-item")).toHaveLength(2);
    await click(button("Wieder synchronisieren: target"));
    expect(mock.calls).toContain("includeExcluded:f-main:x-target");
    await click("Schließen");
    // One left: the notice names only it, in the singular.
    expect(banner()?.textContent).toContain("1 erzeugter Ordner in „Hangar Drive“ ausgenommen");
    expect(banner()?.textContent).toContain("web/node_modules");
    expect(banner()?.textContent).not.toContain("target");
    await click("Verstanden");
    expect(mock.calls).toContain("dismissSuspect");
    expect(banner()).toBeNull();
    await click("Aktionen für „Hangar Drive“");
    expect(all('[role="menuitem"]').map((item) => item.textContent)).toContain(
      "1 ausgenommener Ordner",
    );
  });

  it("syncs a single directory again from the notice", async () => {
    const { mock } = await renderApp("generatedExcluded");
    await click("Ansehen");
    await click(button("Wieder synchronisieren: target"));
    await click("Schließen");
    await click("Wieder synchronisieren");
    expect(mock.calls).toContain("includeExcluded:f-main:x-web-modules");
    expect(document.body.textContent).toContain("„web/node_modules“ wird wieder synchronisiert.");
    expect(banner()).toBeNull();
  });

  it("opens the ignore list from the row menu and says what it does", async () => {
    const { mock } = await renderApp();
    await click("Aktionen für „Hangar Drive“");
    await click("Ignorier-Liste bearbeiten");
    expect(mock.calls).toContain("editIgnoreFile:f-main");
    expect(document.body.textContent).toContain(
      "Die Ignorier-Liste ist in deinem Texteditor offen.",
    );
    // The next look into the menu ends the line, as it does every action's.
    await click("Aktionen für „Hangar Drive“");
    expect(document.body.textContent).not.toContain("Die Ignorier-Liste ist in deinem");
  });

  it("shows why the ignore list did not open", async () => {
    const { mock } = await renderApp();
    mock.controls.failNext = "unexpected";
    await click("Aktionen für „Hangar Drive“");
    await click("Ignorier-Liste bearbeiten");
    expect(document.querySelector(".folder-row .feedback-error")?.textContent).toBeTruthy();
    expect(document.body.textContent).not.toContain("Die Ignorier-Liste ist in deinem");
  });
});

// Security review M1: a change of the ignore list is never silent, and one from another device
// that would take much off the sync waits for the person.
describe("changes of the ignore list", () => {
  it("names what changed and where, and Got it only acknowledges", async () => {
    const { mock } = await renderApp("ignoreChanged");
    const shown = banner();
    expect(shown?.textContent).toContain("Ignorier-Liste von „Hangar Drive“ geändert");
    expect(shown?.textContent).toContain("12 Dateien werden ab jetzt nicht mehr synchronisiert");
    expect(shown?.textContent).toContain("3 Dateien werden wieder synchronisiert");
    expect(shown?.textContent).toContain("Geändert auf „Büro-PC“.");
    // Calm: nothing is lost, the tray stays quiet.
    expect(shown?.className).not.toContain("attention");
    expect(shown?.className).not.toContain("danger");
    await click("Ignorier-Liste öffnen");
    expect(mock.calls).toContain("editIgnoreFile:f-main");
    await click("Verstanden");
    expect(mock.calls).toContain("dismissSuspect");
    expect(banner()).toBeNull();
  });

  // Review N2: the global list of the settings names itself, and its button opens that list.
  it("names the global list and opens it, not the folder's own list", async () => {
    const { mock } = await renderApp("ignoreChangedGlobal");
    const shown = banner();
    expect(shown?.textContent).toContain(
      "Ignorier-Liste für alle Ordner gilt jetzt in „Hangar Drive“",
    );
    expect(shown?.textContent).not.toContain("Ignorier-Liste von „Hangar Drive“ geändert");
    expect(shown?.textContent).toContain("7 Dateien werden ab jetzt nicht mehr synchronisiert");
    await click("Ignorier-Liste öffnen");
    expect(mock.calls).toContain("editGlobalIgnoreFile");
    expect(mock.calls.some((call) => call.startsWith("editIgnoreFile"))).toBe(false);
    expect(document.body.textContent).toContain(
      "Die Ignorier-Liste für alle Ordner ist in deinem Texteditor offen.",
    );
    await click("Verstanden");
    expect(banner()).toBeNull();
  });

  // Review R1: a change of another device that takes no file now still decides about new ones.
  it("names a change of another device that takes no file now", async () => {
    await renderApp("ignoreChangedRules");
    const shown = banner();
    expect(shown?.textContent).toContain("Ignorier-Liste von „Hangar Drive“ geändert");
    expect(shown?.textContent).toContain(
      "Für Dateien, die es schon gibt, ändert sich nichts. Neue Dateien, die zur Liste passen, werden nicht synchronisiert.",
    );
    expect(shown?.textContent).toContain("Geändert auf „Büro-PC“.");
  });

  it("keeps the previous list as the calm first answer", async () => {
    const { mock } = await renderApp("ignoreHeld");
    const shown = banner();
    expect(shown?.textContent).toContain("Neue Ignorier-Liste für „Hangar Drive“ wartet");
    expect(shown?.textContent).toContain("1.284 Dateien");
    expect(shown?.textContent).toContain("Geändert auf „Büro-PC“.");
    expect(shown?.className).toContain("attention");
    await click("Bisherige behalten");
    expect(mock.calls).toContain("resolveIgnoreChange:keep");
    expect(document.body.textContent).toContain("Die bisherige Ignorier-Liste gilt wieder");
    expect(banner()).toBeNull();
  });

  it("applies the new list only after the native question, and names it then", async () => {
    const { mock } = await renderApp("ignoreHeld");
    mock.controls.nativeConfirm = "no";
    await click("Übernehmen");
    expect(mock.calls).toContain("resolveIgnoreChange:accept");
    expect(banner()?.textContent).toContain("wartet");
    mock.controls.nativeConfirm = "yes";
    await click("Übernehmen");
    await flush();
    expect(document.body.textContent).toContain("Die neue Ignorier-Liste gilt jetzt");
    expect(banner()?.textContent).toContain("Ignorier-Liste von „Hangar Drive“ geändert");
  });
});
