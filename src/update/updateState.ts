// What the window knows about a new version of the app, as one explicit state with its
// transitions, and the texts read from it. Pure, so every transition can be tested; the
// provider (UpdatesContext.tsx) only feeds it the backend's answers.
//
// Automatic checks stay silent: they only ever make an update appear (or go away when the release
// was withdrawn). A check the person started says what it found, also "you have the newest
// version" and a failure.

import { errorCode } from "../backend/errors";
import type { UpdateCheck, UpdateOutcome } from "../backend/types";
import { formatDate, formatTime } from "../format";
import type { Language, Translate } from "../i18n";
import { formatVersion } from "../version";

/** First automatic check after the start, so it never competes with the first sync round. */
export const FIRST_CHECK_DELAY_MS = 5_000;
/** Then every six hours while the app runs (it usually runs for days in the tray). */
export const CHECK_INTERVAL_MS = 6 * 60 * 60 * 1000;

export type UpdateState =
  /** This build has no updater key: it cannot update itself (`About.updates`). */
  | { readonly kind: "off" }
  /** Nothing to show: before the first check, or an automatic one found nothing. */
  | { readonly kind: "idle" }
  /**
   * A check the person started is running. `version`: the update that waited before it, kept
   * so a failed or closed check does not take it away.
   */
  | { readonly kind: "checking"; readonly version: string | null }
  /** A check the person started found nothing newer. */
  | { readonly kind: "current" }
  /** `version` is announced and not installed yet. */
  | { readonly kind: "available"; readonly version: string }
  /**
   * The native question, then the download; `percent` is null while the size is unknown.
   * `version` is null when the install started without a check before (the banner of a needed
   * update): the native question names it then.
   */
  | {
      readonly kind: "installing";
      readonly version: string | null;
      readonly percent: number | null;
    }
  /** Installed; the app ends and starts the new version. */
  | { readonly kind: "restarting"; readonly version: string }
  /**
   * A check the person started (`during` "check") or an install failed. `version`: the update
   * that still waits, so it stays offered and can be tried again; null when none is known.
   */
  | {
      readonly kind: "failed";
      readonly during: "check" | "install";
      readonly error: unknown;
      readonly version: string | null;
    };

export type UpdateEvent =
  /** The shell said this build cannot update itself. */
  | { readonly type: "off" }
  /** The person started a check. */
  | { readonly type: "checkStarted" }
  | { readonly type: "checked"; readonly result: UpdateCheck; readonly manual: boolean }
  | { readonly type: "checkFailed"; readonly error: unknown; readonly manual: boolean }
  | { readonly type: "installStarted"; readonly version: string | null }
  | { readonly type: "progress"; readonly percent: number | null }
  | { readonly type: "installed"; readonly outcome: UpdateOutcome }
  | { readonly type: "installFailed"; readonly error: unknown }
  /** The person closed the result of a check or a failure. */
  | { readonly type: "dismiss" };

export const INITIAL_UPDATE_STATE: UpdateState = { kind: "idle" };

/** While an update installs nothing else may change the state, except its own steps. */
function busy(state: UpdateState): boolean {
  return state.kind === "installing" || state.kind === "restarting";
}

/** The update that waits in `state`, if any. */
export function waitingVersion(state: UpdateState): string | null {
  switch (state.kind) {
    case "checking":
    case "available":
    case "installing":
    case "restarting":
    case "failed":
      return state.version;
    default:
      return null;
  }
}

export function nextUpdateState(state: UpdateState, event: UpdateEvent): UpdateState {
  if (state.kind === "off") return state;
  // A refusal "updates are off" is no failure: the build simply has no key.
  if (
    event.type === "off" ||
    ((event.type === "checkFailed" || event.type === "installFailed") &&
      errorCode(event.error) === "updatesOff")
  ) {
    return { kind: "off" };
  }
  switch (event.type) {
    case "checkStarted":
      return busy(state) ? state : { kind: "checking", version: waitingVersion(state) };
    case "checked": {
      if (busy(state)) return state;
      if (event.result.kind === "available") {
        return { kind: "available", version: event.result.version };
      }
      // An automatic answer while the person waits for theirs is the answer they wait for.
      if (event.manual || state.kind === "checking") return { kind: "current" };
      // A release that was withdrawn takes its update away, and a check that went through ends
      // an older failure; anything else stays as it was.
      return waitingVersion(state) === null && state.kind !== "failed" ? state : { kind: "idle" };
    }
    case "checkFailed":
      if (busy(state)) return state;
      // Offline or the release page unreachable: only a check the person started says so.
      return event.manual || state.kind === "checking"
        ? { kind: "failed", during: "check", error: event.error, version: waitingVersion(state) }
        : state;
    case "installStarted":
      return busy(state) ? state : { kind: "installing", version: event.version, percent: null };
    case "progress":
      return state.kind === "installing" ? { ...state, percent: event.percent } : state;
    case "installed": {
      const version = waitingVersion(state);
      switch (event.outcome.kind) {
        case "installed":
          return { kind: "restarting", version: event.outcome.version };
        // "No" in the native question: the update keeps waiting.
        case "declined":
          return version === null ? { kind: "idle" } : { kind: "available", version };
        case "upToDate":
          return { kind: "current" };
      }
      break;
    }
    case "installFailed":
      return {
        kind: "failed",
        during: "install",
        error: event.error,
        version: waitingVersion(state),
      };
    case "dismiss": {
      if (busy(state)) return state;
      const version = waitingVersion(state);
      return version === null ? { kind: "idle" } : { kind: "available", version };
    }
  }
  return state;
}

/**
 * Whether the window looks on its own: only where updates are set up, the person left the
 * setting on, and not in a development build, which has no release to compare with (the menu
 * item still looks when asked).
 */
export function checksOnItsOwn(
  state: UpdateState,
  setting: boolean,
  development: boolean,
): boolean {
  return state.kind !== "off" && setting && !development;
}

/** The download as a whole percent between 0 and 100, null while unknown. */
export function shownPercent(percent: number | null): number | null {
  if (percent === null || !Number.isFinite(percent)) return null;
  return Math.min(100, Math.max(0, Math.round(percent)));
}

/** The header's quiet hint: there only while an update waits, installs or failed to install. */
export type UpdateHint =
  | { readonly kind: "available"; readonly version: string }
  | { readonly kind: "installing"; readonly percent: number | null }
  | { readonly kind: "restarting"; readonly version: string }
  | { readonly kind: "failed"; readonly version: string };

export function updateHint(state: UpdateState): UpdateHint | null {
  switch (state.kind) {
    case "available":
      return { kind: "available", version: state.version };
    // A check the person started, running or failed, leaves a known update where it was.
    case "checking":
      return state.version === null ? null : { kind: "available", version: state.version };
    case "installing":
      return { kind: "installing", percent: shownPercent(state.percent) };
    case "restarting":
      return { kind: "restarting", version: state.version };
    case "failed":
      if (state.version === null) return null;
      return state.during === "install"
        ? { kind: "failed", version: state.version }
        : { kind: "available", version: state.version };
    default:
      return null;
  }
}

/** The hint's short label. */
export function hintLabel(hint: UpdateHint, t: Translate): string {
  switch (hint.kind) {
    case "available":
      return t("updater.hint");
    case "installing":
      return hint.percent === null
        ? t("updater.installing")
        : t("updater.installingPercent", { percent: hint.percent });
    case "restarting":
      return t("updater.restartingShort");
    case "failed":
      return t("updater.failedShort");
  }
}

/** The hint's tooltip and accessible name: the version and what a click does. */
export function hintTitle(hint: UpdateHint, t: Translate): string {
  const app = t("app.name");
  switch (hint.kind) {
    case "available":
      return t("updater.hintTitle", { version: formatVersion(hint.version), app });
    case "installing":
      return hint.percent === null
        ? t("updater.installing")
        : t("updater.installingPercent", { percent: hint.percent });
    case "restarting":
      return t("updater.restarting", { version: formatVersion(hint.version), app });
    case "failed":
      return t("updater.failedTitle", { version: formatVersion(hint.version) });
  }
}

/** The sentence for a failure: the general one for "busy" and the like, else the update's own. */
export function failureText(
  state: UpdateState & { readonly kind: "failed" },
  t: Translate,
): string {
  const code = errorCode(state.error);
  if (code === "busy" || code === "notImplemented") {
    return t(code === "busy" ? "error.busy" : "error.notReady", { app: t("app.name") });
  }
  return state.during === "check" ? t("updater.checkFailed") : t("updater.installFailed");
}

/**
 * When the last successful check was: the time alone today, with the date before that (with the
 * switch off, the last check can be days ago).
 */
export function lastCheckedText(
  checkedAt: number,
  language: Language,
  t: Translate,
  now: number = Date.now(),
): string {
  const time = formatTime(language, checkedAt);
  const today = new Date(checkedAt).toDateString() === new Date(now).toDateString();
  return today
    ? t("updater.lastChecked", { time })
    : t("updater.lastCheckedDay", { date: formatDate(language, checkedAt, now), time });
}

/**
 * The status line of the Updates section in Settings. "Idle" also follows an automatic check
 * that found nothing, so it names the time of the last successful check, or stays empty before
 * the first one.
 */
export function updateStatusLine(
  state: UpdateState,
  checkedAt: number | null,
  language: Language,
  t: Translate,
  now: number = Date.now(),
): string {
  const app = t("app.name");
  switch (state.kind) {
    case "off":
      return t("updater.off", { app });
    case "idle":
      return checkedAt === null ? "" : lastCheckedText(checkedAt, language, t, now);
    case "checking":
      return t("updater.checking");
    case "current":
      return t("updater.current", { app });
    case "available":
      return t("updater.available", { version: formatVersion(state.version) });
    case "installing": {
      const percent = shownPercent(state.percent);
      return percent === null
        ? t("updater.installing")
        : t("updater.installingPercent", { percent });
    }
    case "restarting":
      return t("updater.restarting", { version: formatVersion(state.version), app });
    case "failed":
      return failureText(state, t);
  }
}
