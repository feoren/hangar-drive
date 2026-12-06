// What the window shows for Hangar's notes folder (ADR 0003, sections 4 and 5), as pure functions:
// the input rules of the consent card, the panel at the top of the main window and the switch in
// the settings. The views (NotesCard.tsx, NotesSetting.tsx) only draw what these decide.

import type { NotesCard, NotesProblem, NotesRefusal, NotesView } from "../backend/types";

/** The card's buttons stay inactive until it was on screen in a focused window this long. */
export const CARD_ARM_MS = 1000;

/** Input within this time after the card appeared is discarded, whatever the buttons show. */
export const CARD_DISCARD_MS = 500;

/**
 * The input rules of the card (ADR 0003, section 4, M2): a click or key press meant for
 * something else when the card appears must not answer it. `focusedSince` is when the card was
 * last seen in a focused window, null while the window has no focus.
 */
export interface CardGate {
  readonly shownAt: number;
  readonly focusedSince: number | null;
}

/** The card appears at `now`, in a window that has the focus or not. */
export function gateShown(now: number, focused: boolean): CardGate {
  return { shownAt: now, focusedSince: focused ? now : null };
}

/** The window got the focus: the second of looking starts again. */
export function gateFocused(gate: CardGate, now: number): CardGate {
  return gate.focusedSince === null ? { ...gate, focusedSince: now } : gate;
}

/** The window lost the focus: the buttons go inactive. */
export function gateBlurred(gate: CardGate): CardGate {
  return gate.focusedSince === null ? gate : { ...gate, focusedSince: null };
}

/** Whether the buttons are active at `now`: the card was seen for a second in a focused window. */
export function buttonsActive(gate: CardGate, now: number): boolean {
  return gate.focusedSince !== null && now - gate.focusedSince >= CARD_ARM_MS;
}

/** When the buttons become active, null while the window has no focus. */
export function activeFrom(gate: CardGate): number | null {
  return gate.focusedSince === null ? null : gate.focusedSince + CARD_ARM_MS;
}

/** Whether a press at `at` counts: never in the first 500 ms, never on inactive buttons. */
export function acceptsInput(gate: CardGate, at: number): boolean {
  return at - gate.shownAt >= CARD_DISCARD_MS && buttonsActive(gate, at);
}

/**
 * Keys the card swallows: Enter presses neither button (there is no default one). Space still
 * presses the focused button, which the person reached on purpose.
 */
export function swallowsKey(key: string): boolean {
  return key === "Enter";
}

/**
 * The problem the window shows: a second "Synchronisieren" while the first one still attaches
 * the folder (a double click) is passed over without a word.
 */
export function shownProblem(problem: NotesProblem | null): NotesProblem | null {
  return problem === "inProgress" ? null : problem;
}

/** What the top of the main window shows for the notes folder. */
export type NotesPanel =
  /** The consent card. */
  | { readonly kind: "card"; readonly card: NotesCard }
  /** The folder is refused: why, and the folder on the way that caused it. */
  | { readonly kind: "refusal"; readonly refusal: NotesRefusal }
  /** The last action did not apply and no card is left to say it on. */
  | { readonly kind: "problem"; readonly problem: NotesProblem };

/**
 * The panel for `view`. The card comes while a request waits and the folder is `ok`, unless the
 * person closed it with Escape (it comes back the next time the window opens). A refusal is shown
 * once somebody asked for the folder or agreed to it, so the person learns what to change; before
 * that nothing is shown. `hangarTooOld` shows nothing here (ADR 0003, section 4, M3).
 */
export function notesPanel(
  view: NotesView,
  problem: NotesProblem | null,
  dismissed: boolean,
): NotesPanel | null {
  if (view.card !== null) return dismissed ? null : { kind: "card", card: view.card };
  const asked = view.consent === "requested" || view.consent === "granted";
  if (asked && view.folder === "refused" && view.refusal !== null) {
    return { kind: "refusal", refusal: view.refusal };
  }
  return problem === null ? null : { kind: "problem", problem };
}

/** The command that closes `~/.local/share` to other users on Linux. */
export const LOCAL_SHARE_FIX = "chmod go-w ~/.local/share";

/**
 * Whether the refusal is the XDG data folder `~/.local/share` open to others: the usual case on
 * Linux, where the card names the command that fixes it. Drive never runs it itself.
 */
export function opensLocalShare(refusal: NotesRefusal): boolean {
  return (
    refusal.kind === "openToOthers" &&
    refusal.level !== null &&
    /^\/.+\/\.local\/share\/?$/.test(refusal.level)
  );
}

/** The switch "Notizen von Hangar Note synchronisieren" in the settings. */
export interface NotesSwitch {
  readonly on: boolean;
  /** The line under the switch, if any. */
  readonly note: "answerCard" | null;
  /** What turning it off does: the end of the sync, or the "no" to a waiting request. */
  readonly off: "end" | "decline";
}

/**
 * The switch for `view`, or null when there is nothing to switch: the service is not up,
 * Hangar's notes folder does not exist on this device and nothing syncs (ADR 0003, section 4,
 * "Devices with Hangar but without Hangar Note"), or Hangar is too old for it. Until a Hangar
 * release reports it is ready, every release build is `hangarTooOld`; a locked switch asking for
 * a Hangar update nobody can install yet would only confuse, so it is not shown at all.
 */
export function notesSwitch(view: NotesView): NotesSwitch | null {
  if (!view.available) return null;
  const granted = view.consent === "granted";
  if (!granted && (view.folder === "missing" || view.folder === "hangarTooOld")) return null;
  return {
    on: granted || view.consent === "requested",
    note: view.card !== null ? "answerCard" : null,
    off: granted ? "end" : "decline",
  };
}

/** Whether the settings show the refusal under the switch. */
export function switchRefusal(view: NotesView): NotesRefusal | null {
  return view.folder === "refused" ? view.refusal : null;
}
