import { describe, expect, it } from "vitest";

import type { NotesView } from "../backend/types";
import {
  acceptsInput,
  activeFrom,
  buttonsActive,
  CARD_ARM_MS,
  CARD_DISCARD_MS,
  gateBlurred,
  gateFocused,
  gateShown,
  notesPanel,
  notesSwitch,
  opensLocalShare,
  shownProblem,
  swallowsKey,
  switchRefusal,
} from "./notesModel";

const VIEW: NotesView = {
  available: true,
  consent: "none",
  folder: "missing",
  card: null,
  refusal: null,
  notesFolderId: null,
  problem: null,
};

const CARD = {
  path: "C:\\Users\\marker\\AppData\\Local\\com.feoren.hangar\\notes",
  joinsExisting: false,
};

describe("the input rules of the notes card (ADR 0003, section 4)", () => {
  it("keeps the buttons inactive for a second after the card appears in a focused window", () => {
    const gate = gateShown(1000, true);
    expect(buttonsActive(gate, 1000)).toBe(false);
    expect(buttonsActive(gate, 1000 + CARD_ARM_MS - 1)).toBe(false);
    expect(buttonsActive(gate, 1000 + CARD_ARM_MS)).toBe(true);
    expect(activeFrom(gate)).toBe(1000 + CARD_ARM_MS);
  });

  it("keeps them inactive while the window has no focus and counts the second from the focus", () => {
    const hidden = gateShown(1000, false);
    expect(buttonsActive(hidden, 60_000)).toBe(false);
    expect(activeFrom(hidden)).toBeNull();
    const focused = gateFocused(hidden, 5000);
    expect(buttonsActive(focused, 5000 + CARD_ARM_MS - 1)).toBe(false);
    expect(buttonsActive(focused, 5000 + CARD_ARM_MS)).toBe(true);
    // Losing the focus makes them inactive again; the next focus starts the second anew.
    const blurred = gateBlurred(focused);
    expect(buttonsActive(blurred, 9000)).toBe(false);
    expect(buttonsActive(gateFocused(blurred, 9000), 9500)).toBe(false);
    // A second focus event while focused does not restart the second.
    expect(gateFocused(focused, 5500)).toBe(focused);
  });

  it("discards input in the first 500 ms and on inactive buttons", () => {
    const gate = gateShown(1000, true);
    expect(acceptsInput(gate, 1000 + CARD_DISCARD_MS - 1)).toBe(false);
    expect(acceptsInput(gate, 1000 + CARD_DISCARD_MS)).toBe(false);
    expect(acceptsInput(gate, 1000 + CARD_ARM_MS)).toBe(true);
    // Focus gained long after the card appeared: the 500 ms are over, the second is not.
    const late = gateFocused(gateShown(1000, false), 3000);
    expect(acceptsInput(late, 3200)).toBe(false);
    expect(acceptsInput(late, 3000 + CARD_ARM_MS)).toBe(true);
  });

  it("swallows Enter, so neither button is a default one", () => {
    expect(swallowsKey("Enter")).toBe(true);
    expect(swallowsKey(" ")).toBe(false);
    expect(swallowsKey("Tab")).toBe(false);
  });

  it("passes over the second press of a double click without a word", () => {
    expect(shownProblem("inProgress")).toBeNull();
    expect(shownProblem("failed")).toBe("failed");
    expect(shownProblem("serverAdmitsOldApps")).toBe("serverAdmitsOldApps");
    expect(shownProblem("folderNotUsable")).toBe("folderNotUsable");
    expect(shownProblem("syncedElsewhere")).toBe("syncedElsewhere");
    expect(shownProblem(null)).toBeNull();
  });
});

describe("the notes panel of the main window", () => {
  it("shows the card unless it was closed with Escape", () => {
    const view: NotesView = { ...VIEW, consent: "requested", folder: "ok", card: CARD };
    expect(notesPanel(view, null, false)).toEqual({ kind: "card", card: CARD });
    expect(notesPanel(view, null, true)).toBeNull();
  });

  it("names a refusal once somebody asked or agreed, and shows nothing before", () => {
    const refusal = { kind: "foreignOwner" as const, level: "C:\\Users\\marker\\AppData\\Local" };
    const refused: NotesView = { ...VIEW, folder: "refused", refusal };
    expect(notesPanel(refused, null, false)).toBeNull();
    expect(notesPanel({ ...refused, consent: "declined" }, null, false)).toBeNull();
    expect(notesPanel({ ...refused, consent: "requested" }, null, false)).toEqual({
      kind: "refusal",
      refusal,
    });
    expect(notesPanel({ ...refused, consent: "granted" }, null, false)).toEqual({
      kind: "refusal",
      refusal,
    });
  });

  it("shows nothing while Hangar is too old", () => {
    expect(notesPanel({ ...VIEW, consent: "requested", folder: "hangarTooOld" }, null, false)).toBe(
      null,
    );
  });

  it("says why a grant did not apply when no card is left to say it on", () => {
    expect(notesPanel(VIEW, "folderNotUsable", false)).toEqual({
      kind: "problem",
      problem: "folderNotUsable",
    });
  });

  it("names chmod only for an open ~/.local/share", () => {
    const open = { kind: "openToOthers" as const, level: "/home/marker/.local/share" };
    expect(opensLocalShare(open)).toBe(true);
    expect(opensLocalShare({ ...open, level: "/home/marker/.local/share/" })).toBe(true);
    expect(opensLocalShare({ ...open, level: "/home/marker/.local" })).toBe(false);
    expect(opensLocalShare({ ...open, level: "/home/marker/Library/Application Support" })).toBe(
      false,
    );
    expect(opensLocalShare({ ...open, level: null })).toBe(false);
    expect(opensLocalShare({ ...open, kind: "foreignOwner" })).toBe(false);
  });
});

describe("the switch in the settings", () => {
  it("is not there without the service or without Hangar's notes folder", () => {
    expect(notesSwitch({ ...VIEW, available: false, folder: "ok" })).toBeNull();
    expect(notesSwitch(VIEW)).toBeNull();
    expect(notesSwitch({ ...VIEW, consent: "declined" })).toBeNull();
  });

  it("is off before a request, on while one waits or the folder syncs", () => {
    expect(notesSwitch({ ...VIEW, folder: "ok" })).toEqual({
      on: false,
      note: null,
      off: "decline",
    });
    expect(notesSwitch({ ...VIEW, consent: "requested", folder: "ok", card: CARD })).toEqual({
      on: true,
      note: "answerCard",
      off: "decline",
    });
    // Agreed, the folder gone for now: still on, and off ends the sync.
    expect(notesSwitch({ ...VIEW, consent: "granted", folder: "missing" })).toEqual({
      on: true,
      note: null,
      off: "end",
    });
  });

  it("is not shown while Hangar is too old, even with a request waiting", () => {
    expect(notesSwitch({ ...VIEW, folder: "hangarTooOld" })).toBeNull();
    expect(notesSwitch({ ...VIEW, consent: "requested", folder: "hangarTooOld" })).toBeNull();
    // Agreed before: the switch stays, so the sync can still be ended.
    expect(notesSwitch({ ...VIEW, consent: "granted", folder: "hangarTooOld" })).toEqual({
      on: true,
      note: null,
      off: "end",
    });
  });

  it("shows a refusal under the switch", () => {
    const refusal = { kind: "link" as const, level: "C:\\Users\\marker\\AppData\\Local" };
    expect(switchRefusal({ ...VIEW, folder: "refused", refusal })).toEqual(refusal);
    expect(switchRefusal({ ...VIEW, folder: "ok", refusal })).toBeNull();
  });
});
