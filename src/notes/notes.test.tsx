// @vitest-environment happy-dom

// Hangar's notes folder in the window (ADR 0003, sections 4 and 5): the consent card with its
// input rules, the refusal that names the folder on the way, the switch in the settings and the
// stop of a second notes folder.

import { act } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { MockBackend } from "../backend/mock/mockBackend";
import { NOTES_PATH } from "../backend/mock/scenarios";
import type { NotesView } from "../backend/types";
import {
  advance,
  all,
  cleanup,
  click,
  field,
  flush,
  openMenu,
  renderApp,
  renderWith,
  text,
} from "../test/harness";
import { CARD_ARM_MS } from "./notesModel";

beforeEach(() => {
  vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout", "Date"] });
  vi.setSystemTime(new Date(2026, 10, 26, 14, 0, 0, 0));
});

afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

function card(): HTMLElement | null {
  return document.querySelector(".notes-card");
}

function cardButton(name: string): HTMLElement {
  const found = all(".notes-card button").find((element) => element.textContent === name);
  if (!found) throw new Error(`no card button "${name}"`);
  return found;
}

async function windowEvent(type: "focus" | "blur"): Promise<void> {
  await act(async () => {
    window.dispatchEvent(new Event(type));
    await Promise.resolve();
  });
  await flush();
}

/** The card is on screen in a focused window; the second of looking has started. */
async function showCard(scenario: Parameters<typeof renderApp>[0] = "notesCard") {
  const harness = await renderApp(scenario);
  await windowEvent("focus");
  return harness;
}

describe("the notes card (ADR 0003, section 4)", () => {
  it("names the folder, the server folder and the paths, with no default button", async () => {
    await showCard();
    const shown = card();
    expect(shown?.textContent).toContain("Notizen von Hangar und Hangar Note synchronisieren?");
    expect(shown?.textContent).toContain(NOTES_PATH);
    expect(shown?.textContent).toContain("kommen in den Ordner „Hangar Note“ auf deinem Server");
    expect(shown?.textContent).toContain("Die Notizen enthalten die Pfade deiner Projektordner");
    // Without a notes folder in the account there is nothing to join.
    expect(shown?.textContent).not.toContain("Deine Notizen kommen zu denen");
    const buttons = all(".notes-card button");
    expect(buttons.map((element) => element.textContent)).toEqual([
      "Nicht jetzt",
      "Synchronisieren",
    ]);
    for (const element of buttons) {
      expect(element.className).not.toContain("primary");
      expect(element.hasAttribute("data-autofocus")).toBe(false);
    }
    // No focus theft: the card does not take the focus.
    expect(shown?.contains(document.activeElement)).toBe(false);
  });

  it("says what joining does when the account has the notes folder", async () => {
    await showCard("notesCardJoin");
    expect(card()?.textContent).toContain(
      "Deine Notizen kommen zu denen deiner anderen Geräte dazu. Ist eine Notiz anders, bleiben beide Fassungen erhalten.",
    );
  });

  it("discards presses in the first second and syncs after it", async () => {
    const { mock } = await showCard();
    expect(cardButton("Synchronisieren").getAttribute("aria-disabled")).toBe("true");
    await click(cardButton("Synchronisieren"));
    await advance(400);
    await click(cardButton("Synchronisieren"));
    await click(cardButton("Nicht jetzt"));
    expect(mock.calls).not.toContain("notesGrant");
    expect(mock.calls).not.toContain("notesDecline");

    await advance(CARD_ARM_MS);
    expect(cardButton("Synchronisieren").hasAttribute("aria-disabled")).toBe(false);
    await click(cardButton("Synchronisieren"));
    expect(mock.calls).toContain("notesGrant");
    expect(card()).toBeNull();
    // The notes folder is listed now.
    expect(all('[aria-label="Aktionen für „Notizen“"]')).toHaveLength(1);
  });

  it("keeps the buttons inactive while the window has no focus", async () => {
    const { mock } = await showCard();
    await windowEvent("blur");
    await advance(5 * CARD_ARM_MS);
    expect(cardButton("Synchronisieren").getAttribute("aria-disabled")).toBe("true");
    await click(cardButton("Synchronisieren"));
    expect(mock.calls).not.toContain("notesGrant");
    // Back in focus, the second starts anew.
    await windowEvent("focus");
    await advance(CARD_ARM_MS - 100);
    expect(cardButton("Synchronisieren").getAttribute("aria-disabled")).toBe("true");
    await advance(100);
    await click(cardButton("Synchronisieren"));
    expect(mock.calls).toContain("notesGrant");
  });

  it("ignores Enter and closes on Escape without a decision, until the window is shown again", async () => {
    const { mock } = await showCard();
    await advance(CARD_ARM_MS);
    const sync = cardButton("Synchronisieren");
    const enter = new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true });
    await act(async () => {
      sync.dispatchEvent(enter);
      await Promise.resolve();
    });
    expect(enter.defaultPrevented).toBe(true);
    expect(mock.calls).not.toContain("notesGrant");

    await act(async () => {
      sync.dispatchEvent(
        new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }),
      );
      await Promise.resolve();
    });
    await flush();
    expect(card()).toBeNull();
    expect(mock.calls).not.toContain("notesDecline");

    await act(async () => {
      document.dispatchEvent(new Event("visibilitychange"));
      await Promise.resolve();
    });
    await flush();
    expect(card()).not.toBeNull();
  });

  it("answers 'Nicht jetzt' with no card", async () => {
    const { mock } = await showCard();
    await advance(CARD_ARM_MS);
    await click(cardButton("Nicht jetzt"));
    expect(mock.calls).toContain("notesDecline");
    expect(card()).toBeNull();
  });

  it("changes nothing when the native question is answered with no", async () => {
    const { mock } = await showCard();
    mock.controls.nativeConfirm = "no";
    await advance(CARD_ARM_MS);
    await click(cardButton("Synchronisieren"));
    expect(mock.calls).toContain("notesGrant");
    expect(card()).not.toBeNull();
    expect((await mock.getNotes()).consent).toBe("requested");
  });

  it("says that the server still admits old apps", async () => {
    await showCard("notesServerOld");
    await advance(CARD_ARM_MS);
    await click(cardButton("Synchronisieren"));
    expect(card()?.textContent).toContain(
      "Dein Server lässt noch Versionen von Hangar Drive zu, die Notizordner nicht kennen.",
    );
  });

  it("says to stop the notes folder at its other place first", async () => {
    await showCard("notesSyncedElsewhere");
    await advance(CARD_ARM_MS);
    await click(cardButton("Synchronisieren"));
    expect(card()?.textContent).toContain(
      "Dein Notizordner wird auf diesem Gerät schon an einem anderen Ort synchronisiert. Wähle dort zuerst „Auf diesem Gerät nicht mehr synchronisieren“",
    );
  });

  it("passes over the second 'Synchronisieren' of a double click without a word", async () => {
    class Busy extends MockBackend {
      override async notesGrant(): Promise<NotesView> {
        return { ...(await this.getNotes()), problem: "inProgress" };
      }
    }
    const mock = new Busy({ scenario: "notesCard" });
    await mock.setLanguage("de");
    await renderWith(mock);
    await windowEvent("focus");
    await advance(CARD_ARM_MS);
    await click(cardButton("Synchronisieren"));
    expect(card()).not.toBeNull();
    expect(all(".notes-card .feedback")).toHaveLength(0);
    expect(text()).not.toContain("Das hat nicht geklappt");
  });
});

describe("a refused notes folder (ADR 0003, section 5)", () => {
  it("names the folder on the way and, on Linux, the command, and offers no button", async () => {
    await renderApp("notesRefusedOpen");
    const shown = card();
    expect(shown?.textContent).toContain("Notizen können nicht synchronisiert werden");
    expect(shown?.textContent).toContain(
      "Andere Benutzer dieses Computers dürfen in diesen Ordner schreiben:",
    );
    expect(shown?.textContent).toContain("/home/alex/.local/share");
    expect(shown?.querySelector("code")?.textContent).toBe("chmod go-w ~/.local/share");
    expect(shown?.textContent).toContain("Hangar Drive ändert daran selbst nichts.");
    expect(shown?.querySelectorAll("button")).toHaveLength(0);
  });

  it("names the folder of another owner without a command", async () => {
    await renderApp("notesRefusedOwner");
    const shown = card();
    expect(shown?.textContent).toContain("Dieser Ordner gehört einem anderen Benutzer:");
    expect(shown?.textContent).toContain("com.feoren.hangar");
    expect(shown?.querySelector("code")).toBeNull();
  });
});

describe("the notes switch in the settings", () => {
  const label = "Notizen von Hangar Note synchronisieren";

  it("is not there without Hangar's notes folder", async () => {
    await renderApp();
    await openMenu("Einstellungen");
    expect(text()).not.toContain(label);
  });

  it("asks for the card when turned on", async () => {
    const { mock } = await renderApp("notesOffered");
    await openMenu("Einstellungen");
    expect(field(label).checked).toBe(false);
    await click(field(label));
    expect(mock.calls).toContain("notesEnable");
    expect(field(label).checked).toBe(true);
    expect(text()).toContain("Schließ die Einstellungen und beantworte die Frage oben im Fenster.");
  });

  it("ends the sync after the native question, and a no keeps it", async () => {
    const { mock } = await renderApp("notesFolder");
    await openMenu("Einstellungen");
    expect(field(label).checked).toBe(true);
    mock.controls.nativeConfirm = "no";
    await click(field(label));
    expect(mock.calls).toContain("notesEnd");
    expect(field(label).checked).toBe(true);
    mock.controls.nativeConfirm = "yes";
    await click(field(label));
    expect(field(label).checked).toBe(false);
    expect((await mock.getNotes()).consent).toBe("declined");
  });

  it("is not shown while Hangar is too old, and the main window shows nothing either", async () => {
    await renderApp("notesHangarTooOld");
    expect(card()).toBeNull();
    await openMenu("Einstellungen");
    expect(text()).not.toContain(label);
    expect(text()).not.toContain("Aktualisiere zuerst Hangar");
  });
});

describe("the notes folder gone from its place", () => {
  it("offers no 'Ordner suchen' and no new download, since its place is Hangar's own", async () => {
    // "Fotos" of the missing folder scenario stands in for the notes folder this device syncs.
    class NotesMissing extends MockBackend {
      override async getNotes(): Promise<NotesView> {
        return { ...(await super.getNotes()), consent: "granted", notesFolderId: "f-photos" };
      }
    }
    const mock = new NotesMissing({ scenario: "missingFolder" });
    await mock.setLanguage("de");
    await renderWith(mock);
    const shown = document.querySelector(".banner");
    expect(shown?.textContent).toContain("„Fotos“ ist nicht mehr da");
    const buttons = all(".banner .banner-actions button").map((button) => button.textContent);
    expect(buttons).not.toContain("Ordner suchen");
    expect(buttons).not.toContain("Neu herunterladen");
    expect(shown?.textContent).toContain("Das ist der Notizordner von Hangar");
    expect(mock.calls).not.toContain("redownloadFolder");
  });

  it("still offers both for any other missing folder", async () => {
    const mock = new MockBackend({ scenario: "missingFolder" });
    await mock.setLanguage("de");
    await renderWith(mock);
    const buttons = all(".banner .banner-actions button").map((button) => button.textContent);
    expect(buttons).toContain("Ordner suchen");
    expect(buttons).toContain("Neu herunterladen");
    expect(document.querySelector(".banner")?.textContent).not.toContain("Notizordner");
  });
});

describe("the notes folders in the folder list", () => {
  it("offers no ignore list for the notes folder, but for any other folder", async () => {
    await renderApp("notesFolder");
    const rows = all('[aria-label="Aktionen für „Notizen“"]');
    const first = rows[0];
    if (!first) throw new Error("no notes folder");
    await click(first);
    const items = all('[role="menuitem"]').map((item) => item.textContent);
    expect(items).toContain("Auf diesem Gerät nicht mehr synchronisieren");
    expect(items).not.toContain("Ignorier-Liste bearbeiten");
    cleanup();
    await renderApp("notesFolder");
    await click("Aktionen für „Hangar Drive“");
    expect(all('[role="menuitem"]').map((item) => item.textContent)).toContain(
      "Ignorier-Liste bearbeiten",
    );
  });

  it("offers to stop a second notes folder on this device", async () => {
    const { mock } = await renderApp("notesFolder");
    const rows = all('[aria-label="Aktionen für „Notizen“"]');
    expect(rows).toHaveLength(2);
    const second = rows[1];
    if (!second) throw new Error("no second notes folder");
    await click(second);
    expect(all('[role="menuitem"]').map((item) => item.textContent)).toEqual([
      "Im Explorer öffnen",
      "Auf diesem Gerät nicht mehr synchronisieren",
    ]);
    await click("Auf diesem Gerät nicht mehr synchronisieren");
    await click("Nicht mehr synchronisieren");
    expect(mock.calls).toContain("stopFolder");
  });
});
