// Texts of the restore views that depend on dates and outcomes, as pure functions with tests.

import type { ChangeEntry, RestoreOutcome, TimelineEntry } from "../backend/types";
import { calendarDaysBetween, formatDate, formatDayHeading, formatTime } from "../format";
import { displayName, type Language, type Translate } from "../i18n";

/** A folder path as the window shows it, with the platform's separator of the trash view. */
export function shownDir(path: string): string {
  return displayName(path).replaceAll("/", "\\");
}

/**
 * "geändert", "umbenannt, vorher „Plan.xlsx“", "verschoben, vorher in Projekte", and for both at
 * once "verschoben und umbenannt, vorher „Plan.xlsx“ in Projekte".
 */
export function changeWhat(entry: ChangeEntry, t: Translate): string {
  switch (entry.change) {
    case "added":
      return t("changes.added");
    case "changed":
      return t("changes.changed");
    case "deleted":
      return t("changes.deleted");
    case "renamed":
      return t("changes.renamed", { name: displayName(entry.from ?? "") });
    case "moved": {
      if (entry.fromName !== null) {
        const name = displayName(entry.fromName);
        return entry.from
          ? t("changes.movedRenamed", { name, dir: shownDir(entry.from) })
          : t("changes.movedRenamedFromTop", { name });
      }
      return entry.from
        ? t("changes.moved", { dir: shownDir(entry.from) })
        : t("changes.movedFromTop");
    }
  }
}

/** The second line of a change: what, when and on which device. */
export function changeLine(
  entry: ChangeEntry,
  language: Language,
  t: Translate,
  now: number,
): string {
  return t("changes.line", {
    what: changeWhat(entry, t),
    when: whenText(language, t, entry.at, now),
    device: entry.device || t("changes.unknownDevice"),
  });
}

/** The folder a row sits in, "" at the top. */
export function changeDir(entry: ChangeEntry): string {
  const cut = entry.path.lastIndexOf("/");
  return cut < 0 ? "" : shownDir(entry.path.slice(0, cut));
}

/** "heute, 11:20", "gestern, 18:02" or "23. Nov., 09:12". */
export function whenText(language: Language, t: Translate, at: number, now: number): string {
  const time = formatTime(language, at);
  const days = calendarDaysBetween(at, now);
  if (days === 0) return t("restore.whenToday", { time });
  if (days === 1) return t("restore.whenYesterday", { time });
  return t("restore.whenDate", { date: formatDate(language, at, now), time });
}

/** Day heading of the timeline. */
export function dayHeading(language: Language, t: Translate, at: number, now: number): string {
  const days = calendarDaysBetween(at, now);
  if (days === 0) return t("restore.today");
  if (days === 1) return t("restore.yesterday");
  return formatDayHeading(language, at, now);
}

/** "3 Dateien geändert, 1 Datei neu", only the parts that are not zero. */
export function entrySummary(entry: TimelineEntry, t: Translate): string {
  const parts: string[] = [];
  if (entry.changed > 0) parts.push(t("restore.entry.changed", { count: entry.changed }));
  if (entry.added > 0) parts.push(t("restore.entry.added", { count: entry.added }));
  if (entry.deleted > 0) parts.push(t("restore.entry.deleted", { count: entry.deleted }));
  return parts.join(", ");
}

/** "Gegenüber jetzt: 3 Dateien anders, 1 Datei fehlt jetzt" from one plural key per number. */
export function diffText(changed: number, missing: number, t: Translate): string {
  const changedText = changed > 0 ? t("restore.diff.changed", { count: changed }) : null;
  const missingText = missing > 0 ? t("restore.diff.missing", { count: missing }) : null;
  if (changedText && missingText)
    return t("restore.diff", { changed: changedText, missing: missingText });
  const part = changedText ?? missingText;
  return part ? t("restore.diffSingle", { part }) : t("restore.diffNone");
}

/** Groups entries by calendar day, newest first, keeping their order. */
export function groupByDay(entries: readonly TimelineEntry[], now: number): TimelineEntry[][] {
  const groups: TimelineEntry[][] = [];
  let lastDay: number | null = null;
  for (const entry of entries) {
    const day = calendarDaysBetween(entry.at, now);
    const current = groups[groups.length - 1];
    if (day === lastDay && current) current.push(entry);
    else groups.push([entry]);
    lastDay = day;
  }
  return groups;
}

export interface OutcomeView {
  readonly tone: "ok" | "error" | "info";
  readonly text: string;
  readonly undoToken: string | null;
  /** Set while the restore waits for the daily budget; the line offers "Cancel". */
  readonly jobId: string | null;
}

/** The feedback line next to the button that started a restore (UX 9.1, 9.2). */
export function outcomeView(
  outcome: RestoreOutcome,
  t: Translate,
  doneText: (count: number) => string,
): OutcomeView {
  switch (outcome.kind) {
    case "done":
      return {
        tone: "ok",
        text: outcome.renamedTo
          ? t("restore.file.doneRenamed", { name: outcome.renamedTo })
          : doneText(outcome.count),
        undoToken: outcome.undoToken,
        jobId: null,
      };
    case "waitBudget":
      return { tone: "info", text: t("restore.waitBudget"), undoToken: null, jobId: outcome.jobId };
    case "noSpace":
      return { tone: "error", text: t("restore.noSpace"), undoToken: null, jobId: null };
    case "expired":
      return { tone: "error", text: t("restore.expired"), undoToken: null, jobId: null };
    case "failed":
      return { tone: "error", text: t("error.restore.failed"), undoToken: null, jobId: null };
  }
}
