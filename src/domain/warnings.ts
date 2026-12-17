// Which problems the window shows, in which order, and which of them raise the tray to "needs
// you". Pure functions, so the tray model and the banner area agree and both have tests.

import type { Millis, RecoveryReminder, Snapshot, Warning } from "../backend/types";

/** A server that stays silent this long is promoted from offline to a problem (UX 8.3). */
export const SERVER_SILENT_PROBLEM_MS = 24 * 60 * 60 * 1000;

/** The backend's warnings plus the ones the window derives itself. */
export type ShownWarning =
  | Warning
  | { readonly kind: "serverLong"; readonly id: string; readonly since: Millis }
  /** The reminder of the recovery sheet (UX 10.3): not a problem, the last and calmest banner. */
  | {
      readonly kind: "recoveryReminder";
      readonly id: string;
      readonly reason: "oldSheet" | "periodic";
    };

export type ShownWarningKind = ShownWarning["kind"];

/** Most urgent first. Data at risk, then blocked sync, then storage, then the quiet ones. */
const PRIORITY = [
  "suspiciousChanges",
  "suspect",
  "massDelete",
  "incomingDelete",
  "ignoreHeld",
  "removedHeads",
  "removed",
  "removalReported",
  "refused",
  "updateRequired",
  "serverIdentity",
  "olderState",
  "treeLimit",
  "missingFolder",
  "foldersNeedUpdate",
  "scopeLocked",
  "noRecoveryCode",
  "renewKey",
  "quotaFull",
  "quota",
  "serverDisk",
  "diskFull",
  "serverLong",
  "recoveryPending",
  "foldersUnreadable",
  "ignoreChanged",
  "conflicts",
  "names",
  "generated",
  "generatedExcluded",
  "recoveryReminder",
] as const satisfies readonly ShownWarningKind[];

/**
 * Every kind has a place: a new warning kind without one is a type error here, not a banner that
 * silently jumps to the front (indexOf -1).
 */
function everyKind<const T extends readonly ShownWarningKind[]>(
  list: T & (Exclude<ShownWarningKind, T[number]> extends never ? unknown : never),
): readonly ShownWarningKind[] {
  return list;
}

const ORDER = everyKind(PRIORITY);

/**
 * Informational banners: nothing is lost, the tray stays calm (UX 7.1, 7.2). A pending recovery
 * finishes by itself, and folders that could not be opened after a recovery come back by
 * themselves, so neither asks for the person.
 */
const QUIET: ReadonlySet<ShownWarningKind> = new Set([
  "conflicts",
  "names",
  "generated",
  "generatedExcluded",
  "ignoreChanged",
  "recoveryPending",
  "foldersUnreadable",
  "recoveryReminder",
]);

export function rank(kind: ShownWarningKind): number {
  return ORDER.indexOf(kind);
}

export function needsAttention(warning: ShownWarning): boolean {
  return !QUIET.has(warning.kind);
}

/**
 * Banner tone: red only for a suspected attack, by another device (UX 9.4) or on this one (UX 9.6);
 * no other banner is red.
 */
export function tone(warning: ShownWarning): "danger" | "attention" | "info" {
  if (warning.kind === "suspect" || warning.kind === "suspiciousChanges") return "danger";
  return needsAttention(warning) ? "attention" : "info";
}

/** Warnings to show, most urgent first; equal kinds keep the backend's order. */
export function shownWarnings(snapshot: Snapshot, now: Millis): ShownWarning[] {
  const list: ShownWarning[] = snapshot.warnings.filter(
    (warning) =>
      (!("count" in warning) || warning.count > 0) &&
      (warning.kind !== "foldersUnreadable" || warning.folders.length > 0 || warning.folderList) &&
      (warning.kind !== "foldersNeedUpdate" || warning.folders.length > 0) &&
      (warning.kind !== "scopeLocked" || warning.scopes.length > 0),
  );
  const connection = snapshot.sync.connection;
  if (connection.kind === "serverSilent" && now - connection.since >= SERVER_SILENT_PROBLEM_MS) {
    list.push({ kind: "serverLong", id: "server-long", since: connection.since });
  }
  return list
    .map((warning, index) => ({ warning, index }))
    .sort((a, b) => rank(a.warning.kind) - rank(b.warning.kind) || a.index - b.index)
    .map(({ warning }) => warning);
}

/** The scope directory of a notes folder's General area (ADR 0003); every other one is a project. */
export const GENERAL_SCOPE = "general";

/**
 * What a `scopeLocked` banner names: whether the General area waits and how many project scopes
 * do. A project scope's directory is a hash of its path with no readable name, so it is counted,
 * never shown.
 */
export function lockedScopes(scopes: readonly string[]): {
  readonly general: boolean;
  readonly projects: number;
} {
  const projects = new Set(scopes.filter((scope) => scope !== GENERAL_SCOPE));
  return { general: scopes.includes(GENERAL_SCOPE), projects: projects.size };
}

export function anyAttention(snapshot: Snapshot, now: Millis): boolean {
  return shownWarnings(snapshot, now).some(needsAttention);
}

/**
 * The shown warnings with the recovery sheet reminder at the end, while it is due. It never
 * reaches `anyAttention`: a reminder must not turn the tray to "needs you".
 */
export function withRecoveryReminder(
  warnings: readonly ShownWarning[],
  reminder: RecoveryReminder | null,
): ShownWarning[] {
  if (!reminder?.due || reminder.reason === null) return [...warnings];
  return [
    ...warnings,
    { kind: "recoveryReminder", id: "recovery-reminder", reason: reminder.reason },
  ];
}
