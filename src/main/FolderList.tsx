// The folder rows (UX 6.3), one line each so that many folders stay easy to scan: the name, the
// path truncated in the middle, the folder's hints (entries left out, no news from the other
// devices), then the number of files and the size, the status as a mark and a few words in a
// column of its own, and the row menu. As a grid, the same rows are small cards of one height (the
// path is the tooltip, the hints a badge on the icon); the choice is kept in the shell's settings.
// "Add folder" is a button next to the search (MainWindow.tsx), not an entry of the list.
// One tab stop for the list; arrow keys move, Enter opens the folder, Shift+F10, the context menu
// key and a right click open the row menu. A click marks a folder, Ctrl+click and Shift+click mark
// several (selection.ts), Space marks the focused one and Escape clears; marked folders move to a
// group together, by their row menu or by dragging them onto a tab (folderDrag.ts).

import { Fragment, memo, useEffect, useRef, useState } from "react";

import type { Folder, FolderId, FolderView, StopReason } from "../backend/types";
import {
  folderEstimate,
  preparationRatio,
  roundLeft,
  shownPercent,
  type Estimate,
} from "../domain/preparation";
import type { ShownWarning } from "../domain/warnings";
import { formatPercent, formatSize, formatSpan } from "../format";
import {
  displayName,
  LOCALES,
  useLanguage,
  useT,
  type Language,
  type MessageKey,
  type Translate,
} from "../i18n";
import { useNotes } from "../notes/NotesContext";
import { usePreparations } from "../ui/appContext";
import { useBackend, useIntents } from "../ui/backendContext";
import {
  ClockIcon,
  FolderStateIcon,
  GridIcon,
  InfoIcon,
  ListIcon,
  type FolderSign,
} from "../ui/icons";
import { RowMenu, type MenuItem } from "../ui/Menu";
import { Feedback, PathText } from "../ui/parts";
import { isMenuKey, useRoving } from "../ui/roving";
import { errorText, useAction } from "../ui/useAsync";
import type { Open } from "./openDialog";
import { clickKind, type ClickKind } from "./selection";

/** How long the line about the ignore list stays below its folder after it opened. */
const IGNORE_HINT_MS = 15_000;

/** Why a folder stopped, in words. */
const STOP_REASON_TEXT: Readonly<Record<StopReason, MessageKey>> = {
  missing: "folder.reason.missing",
  olderState: "folder.reason.olderState",
  removedHeads: "folder.reason.removedHeads",
  treeLimit: "folder.reason.treeLimit",
  tooLarge: "folder.reason.tooLarge",
  suspicious: "folder.reason.suspicious",
  unknown: "folder.reason.unknown",
  unreadable: "folder.reason.unreadable",
  profileMismatch: "folder.reason.profileMismatch",
  secondNotesFolder: "folder.reason.secondNotesFolder",
};

/**
 * A stopped folder on the row's one line: only the reason ("Ordner fehlt"). "Angehalten" in front
 * of it would not fit a card at any width in Russian or Greek; the red tone and the icon say
 * stopped, the full sentence stays the name and the tooltip.
 */
const STOP_SHORT_TEXT: Readonly<Record<StopReason, MessageKey>> = {
  missing: "folder.short.stopped.missing",
  olderState: "folder.short.stopped.olderState",
  removedHeads: "folder.short.stopped.removedHeads",
  treeLimit: "folder.short.stopped.treeLimit",
  tooLarge: "folder.short.stopped.tooLarge",
  suspicious: "folder.short.stopped.suspicious",
  unknown: "folder.short.stopped.unknown",
  unreadable: "folder.short.stopped.unreadable",
  profileMismatch: "folder.short.stopped.profileMismatch",
  secondNotesFolder: "folder.short.stopped.secondNotesFolder",
};

/** The percent of a preparing folder as text ("38 %"), null in any other phase. */
export function preparedPercentText(folder: Folder, language: Language): string | null {
  const ratio = preparationRatio(folder.phase);
  return ratio === null ? null : formatPercent(language, shownPercent(ratio));
}

/**
 * What the local work says, when there is any: the preparation (with its percent once known) or
 * the wait for the device's conditions. Null for a folder without local work, which then names
 * its transfers.
 */
function phaseText(
  folder: Folder,
  language: Language,
  t: Translate,
  short: boolean,
): string | null {
  const phase = folder.phase;
  switch (phase.kind) {
    case "idle":
      return null;
    case "scanning":
      return short ? t("folder.short.scanning") : t("folder.status.scanning");
    case "preparing": {
      const percent = preparedPercentText(folder, language) ?? "";
      return short
        ? t("folder.short.preparing", { percent })
        : t("folder.status.preparing", { percent });
    }
    case "waiting":
      if (short) return t("folder.short.waiting");
      return t(phase.reason === "energySaver" ? "tray.energySaver" : "tray.metered");
  }
}

/**
 * A pause or resume of the folder the engine has not confirmed yet (src/ui/intents.ts): short
 * enough for the row's first line as well; null when none is under way. A stopped folder takes
 * none, so its reason still speaks.
 */
function changingText(folder: Folder, t: Translate): string | null {
  if (folder.status.kind === "stopped" || folder.changing === undefined) return null;
  return folder.changing === "pausing" ? t("tray.state.pausing") : t("tray.state.resuming");
}

/**
 * The full status sentence. A banner about a running folder (`alert`) speaks first, so the words
 * say what the icon's exclamation mark says; a stopped folder names its own reason.
 */
export function folderStatusText(
  folder: Folder,
  t: Translate,
  language: Language,
  alert: FolderAlert | null = null,
): string {
  const status = folder.status;
  if (alert !== null && status.kind !== "stopped") return t("folder.status.needsYou");
  const changing = changingText(folder, t);
  if (changing !== null) return changing;
  const local = phaseText(folder, language, t, false);
  if (local !== null && status.kind !== "paused" && status.kind !== "stopped") return local;
  switch (status.kind) {
    case "upToDate":
      return folder.heldCount > 0
        ? t("folder.status.held", { count: folder.heldCount })
        : t("folder.status.upToDate");
    case "uploading":
      return t("folder.status.uploading", { count: status.count });
    case "downloading":
      return t("folder.status.downloading", { count: status.count });
    case "paused":
      return t("folder.status.paused");
    case "stopped":
      return t("folder.status.stopped", {
        reason: t(STOP_REASON_TEXT[status.reason]),
      });
  }
}

/**
 * The status on the row's first line: the work as a verb and the files left ("Lädt hoch · 9.222"),
 * so it fits one line next to the content line, which names the files and the size. A stopped
 * folder names only its reason; "Aktuell" and "Angehalten" are short already.
 * The full sentence stays the row's accessible name and tooltip.
 */
export function folderShortStatusText(
  folder: Folder,
  t: Translate,
  language: Language,
  alert: FolderAlert | null = null,
): string {
  const status = folder.status;
  if (alert !== null && status.kind !== "stopped") return t("folder.short.needsYou");
  const changing = changingText(folder, t);
  if (changing !== null) return changing;
  const local = phaseText(folder, language, t, true);
  if (local !== null && status.kind !== "paused" && status.kind !== "stopped") return local;
  switch (status.kind) {
    case "uploading":
      return t("folder.short.uploading", { count: status.count });
    case "downloading":
      return t("folder.short.downloading", { count: status.count });
    case "stopped":
      return t(STOP_SHORT_TEXT[status.reason]);
    case "upToDate":
      // Files held back for looking encrypted: not "up to date", but skipped for now, like the
      // entries that are never synced (the status itself opens their list then).
      return folder.heldCount > 0
        ? t("names.notSynced.short", { count: folder.notSyncedCount })
        : folderStatusText(folder, t, language);
    default:
      return folderStatusText(folder, t, language);
  }
}

/**
 * What the row says about the folder's content: "1.234 Dateien · 6,2 GB". A part that is not
 * known yet (before the first scan, or from an older shell) is left out rather than shown as 0,
 * which would read as empty; null when neither is known.
 */
export function folderContentText(folder: Folder, language: Language, t: Translate): string | null {
  const { files, size } = folderContentParts(folder, language, t);
  const parts = [files, size].filter((part) => part !== null);
  return parts.length === 0 ? null : parts.join(" · ");
}

/** The two parts of the content line, each null while unknown; a narrow list drops the files. */
export function folderContentParts(
  folder: Folder,
  language: Language,
  t: Translate,
): { readonly files: string | null; readonly size: string | null } {
  return {
    files: folder.fileCount === null ? null : t("folder.files", { count: folder.fileCount }),
    size: folder.bytes === null ? null : formatSize(language, folder.bytes),
  };
}

/**
 * What a folder's icon shows: a color and a sign, one per state, so color is never the only signal
 * (UX 12). Green with a check: up to date. Blue with an arrow: uploading, downloading or being
 * prepared. Gray: paused or waiting (two bars), offline or files held back (no sign, nothing can be
 * confirmed). Yellow with "!": a question waits for the person. Red with "!": an error, the folder
 * stopped, is missing or could not be opened. The row's words come from the same state, so the
 * icon and the words never disagree.
 */
export type FolderTone = "ok" | "busy" | "quiet" | "ask" | "error";

export interface FolderLook {
  readonly tone: FolderTone;
  readonly sign: FolderSign;
}

/** What a banner about one folder makes of it: a question (yellow) or an error (red). */
export type FolderAlert = "ask" | "error";

/**
 * The folders the banners are about, by ID: deletes waiting for a decision, generated directories,
 * changes of a removed device ask a question; suspected ransomware, files that look encrypted and
 * the states a folder stops in are errors, red like their banner. Banners without a folder
 * (conflicts, names) stay with the header's attention state.
 */
export function folderAlerts(
  warnings: readonly ShownWarning[],
): ReadonlyMap<FolderId, FolderAlert> {
  const alerts = new Map<FolderId, FolderAlert>();
  for (const warning of warnings) {
    switch (warning.kind) {
      case "massDelete":
      case "incomingDelete":
      case "generated":
      case "removedHeads":
        if (alerts.get(warning.folderId) !== "error") alerts.set(warning.folderId, "ask");
        break;
      case "suspect":
      case "suspiciousChanges":
      case "missingFolder":
      case "olderState":
      case "treeLimit":
        alerts.set(warning.folderId, "error");
        break;
      default:
        break;
    }
  }
  return alerts;
}

export function folderLook(folder: Folder, online: boolean, alert: FolderAlert | null): FolderLook {
  const status = folder.status;
  // A stopped folder syncs nothing until the person acts, also when the stop asks a question (files
  // that look encrypted, changes of a removed device): red, as the card for the icon says.
  if (status.kind === "stopped") return { tone: "error", sign: "alert" };
  if (alert !== null) return { tone: alert, sign: "alert" };
  // A pause or resume under way is work the engine still does: blue, never "up to date" or
  // "paused" before the engine says so.
  if (folder.changing === "pausing") return { tone: "busy", sign: "pause" };
  if (folder.changing === "resuming") return { tone: "busy", sign: "up" };
  if (status.kind === "paused") return { tone: "quiet", sign: "pause" };
  switch (folder.phase.kind) {
    // Local work goes on without the server.
    case "scanning":
    case "preparing":
      return { tone: "busy", sign: "up" };
    case "waiting":
      return { tone: "quiet", sign: "pause" };
    case "idle":
      break;
  }
  // Offline nothing moves: the arrow still says there is work, the gray that it waits.
  if (status.kind === "uploading") return { tone: online ? "busy" : "quiet", sign: "up" };
  if (status.kind === "downloading") return { tone: online ? "busy" : "quiet", sign: "down" };
  if (!online || folder.heldCount > 0) return { tone: "quiet", sign: "none" };
  return { tone: "ok", sign: "check" };
}

/** The row's color class for its words, from the same look as the icon. */
export function folderTone(look: FolderLook): string {
  switch (look.tone) {
    case "ok":
      return "is-ok";
    case "busy":
      return "is-active";
    case "quiet":
      return "is-quiet";
    case "ask":
      return "is-asking";
    case "error":
      return "is-stopped";
  }
}

/**
 * The time left of a preparation in words: "about 20 min left", "almost done", or, in its first
 * minute and without a steady rate, "Estimating time left …".
 */
export function estimateText(estimate: Estimate, language: Language, t: Translate): string {
  if (estimate.kind === "estimating") return t("prep.estimating");
  const left = roundLeft(estimate.ms);
  return left.unit === "almostDone"
    ? t("prep.almostDone")
    : t("prep.left", { time: formatSpan(language, left.value, left.unit) });
}

/**
 * The quiet count next to the "Folders" heading: the folders of the shown tab, and while a search
 * or the state filter narrows them the hits out of those ("3 von 40"); null without folders.
 */
export function folderCountText(
  shown: number,
  total: number,
  narrowed: boolean,
  language: Language,
  t: Translate,
): string | null {
  if (total === 0) return null;
  if (!narrowed) return new Intl.NumberFormat(LOCALES[language]).format(total);
  return t("main.folders.count", { shown, total });
}

/** A hint in a folder's row: what it says in short, the sentence behind it, what it opens. */
export interface FolderHint {
  readonly kind: "freeze" | "notSynced";
  readonly short: string;
  readonly sentence: string;
  /** The warning tone: no news from the other devices may mean a frozen server (UX 8.7). */
  readonly warn: boolean;
}

/** The stops that keep every command off a folder ({@link unopened}). */
const UNOPENED_REASONS: ReadonlySet<StopReason> = new Set<StopReason>([
  "unknown",
  "unreadable",
  "profileMismatch",
  "secondNotesFolder",
]);

/**
 * Whether the folder takes no command that would change it: the engine could not open it (its
 * stored state does not read), or holds it whatever its own state says (a newer version stopped
 * it, or its profile does, ADR 0003, section 6). A held folder still answers, but a pause would
 * stay invisible behind the stop and a restore would publish past it, so its menu offers neither.
 */
export function unopened(folder: Folder): boolean {
  return folder.status.kind === "stopped" && UNOPENED_REASONS.has(folder.status.reason);
}

/**
 * Whether a held folder still offers "Auf diesem Gerät nicht mehr synchronisieren": a second notes
 * folder of Hangar Note (ADR 0003, section 6) stays stopped for good, so this device may let go
 * of it with the general stop. A single rule, so it can go again on its own.
 */
export function offersStopWhileHeld(folder: Folder): boolean {
  return folder.status.kind === "stopped" && folder.status.reason === "secondNotesFolder";
}

/**
 * Whether the row menu offers "Ignorier-Liste bearbeiten": not for the notes folder this device
 * syncs at Hangar's notes path, where the file would land in Hangar's folder (the shell refuses
 * it as well).
 */
export function offersIgnoreFile(folder: Folder, notesFolderId: FolderId | null): boolean {
  return folder.id !== notesFolderId;
}

/** Whether the row's status names the skipped entries, because files are held back. */
export function heldInStatus(folder: Folder): boolean {
  return folder.status.kind === "upToDate" && folder.heldCount > 0;
}

/** The hints of a folder, most important first; none for most folders. */
export function folderHints(folder: Folder, t: Translate): FolderHint[] {
  const hints: FolderHint[] = [];
  if (folder.freezeDays !== null) {
    hints.push({
      kind: "freeze",
      short: t("freeze.short", { days: folder.freezeDays }),
      sentence: t("freeze.line", { days: folder.freezeDays }),
      warn: true,
    });
  }
  // With files held back the status line says it already and opens the list (`heldInStatus`).
  if (folder.notSyncedCount > 0 && !heldInStatus(folder)) {
    hints.push({
      kind: "notSynced",
      short: t("names.notSynced.short", { count: folder.notSyncedCount }),
      sentence: t("names.notSynced", { count: folder.notSyncedCount }),
      warn: false,
    });
  }
  return hints;
}

/**
 * A folder name in pieces that may end a line: after a dot, an underscore or a hyphen, so
 * "www.example.com" breaks as "www.example." and "com", never inside "com". Spaces break by
 * themselves; a piece that fits no line alone ends in an ellipsis (styles.css).
 */
export function nameParts(name: string): string[] {
  return name.match(/[^._-]*[._-]+|[^._-]+$/g) ?? [name];
}

/** The name with a line break opportunity after each piece; the text itself is unchanged. */
export function FolderName({ name }: { readonly name: string }) {
  const parts = nameParts(name);
  return (
    <span className="row-name">
      {parts.map((part, index) => (
        <Fragment key={index}>
          {part}
          {index < parts.length - 1 && <wbr />}
        </Fragment>
      ))}
    </span>
  );
}

/** The hint a click inside a row landed on, if any. */
function clickedHint(target: EventTarget): FolderHint["kind"] | null {
  if (!(target instanceof Element)) return null;
  const kind = target.closest<HTMLElement>("[data-hint]")?.dataset.hint;
  return kind === "freeze" || kind === "notSynced" ? kind : null;
}

/** The folder view of the settings, "list" until they are read; a change is saved at once. */
export function useFolderView(): [FolderView, (view: FolderView) => void] {
  const backend = useBackend();
  const [view, setView] = useState<FolderView>("list");
  // A click before the settings arrive wins over the stored view they bring.
  const chosen = useRef(false);
  useEffect(() => {
    let current = true;
    backend.getSettings().then(
      (settings) => {
        if (current && !chosen.current) setView(settings.folderView);
      },
      () => undefined,
    );
    return () => {
      current = false;
    };
  }, [backend]);
  const change = (next: FolderView) => {
    chosen.current = true;
    setView(next);
    backend.setFolderView(next).catch((error: unknown) => {
      console.error("Hangar Drive: saving the folder view failed", error);
    });
  };
  return [view, change];
}

/** Two icon buttons next to the "Folders" heading; the pressed one is the current view. */
export function FolderViewSwitch({
  view,
  onChange,
}: {
  readonly view: FolderView;
  readonly onChange: (view: FolderView) => void;
}) {
  const t = useT();
  const options = [
    { id: "list", label: t("main.view.list"), icon: <ListIcon size={18} /> },
    { id: "grid", label: t("main.view.grid"), icon: <GridIcon size={18} /> },
  ] as const;
  return (
    <div className="segmented" role="group" aria-label={t("main.view")}>
      {options.map((option) => (
        <button
          key={option.id}
          type="button"
          className="segment"
          aria-pressed={view === option.id}
          aria-label={option.label}
          title={option.label}
          onClick={() => {
            onChange(option.id);
          }}
        >
          {option.icon}
        </button>
      ))}
    </div>
  );
}

/**
 * What a row may do with the marks, stable for the window's life (the rows are memoized): mark by
 * a click, clear, tell the folders an action applies to, and start a drag.
 */
export interface SelectionActions {
  readonly select: (id: FolderId, kind: ClickKind) => void;
  readonly clear: () => void;
  /** All marked folders when `id` is one of them, else `id` alone (selection.ts `actedOn`). */
  readonly actedOn: (id: FolderId) => readonly FolderId[];
  /** A row was pressed with the mouse: a drag may follow (only with groups to drop on). */
  readonly press: ((event: React.PointerEvent, id: FolderId) => void) | null;
  /** True once after a drag ended, so the click of the release does not mark anew. */
  readonly consumeClick: () => boolean;
}

const NO_SELECTION: ReadonlySet<FolderId> = new Set();
const NO_ALERTS: ReadonlyMap<FolderId, FolderAlert> = new Map();

export function FolderList({
  folders,
  view = "list",
  online,
  open,
  onDeleted,
  hasGroups = false,
  selected = NO_SELECTION,
  selection = null,
  alerts = NO_ALERTS,
}: {
  readonly folders: readonly Folder[];
  readonly view?: FolderView;
  /** The server answers; without it no folder is shown as done. */
  readonly online: boolean;
  readonly open: Open;
  /** A folder was deleted everywhere (the person said yes in the native question). */
  readonly onDeleted: (name: string) => void;
  /** The person has groups, so the row menu offers "In Gruppe verschieben". */
  readonly hasGroups?: boolean;
  /** The marked folders. */
  readonly selected?: ReadonlySet<FolderId>;
  /** Marking; without it a click only focuses, as before. */
  readonly selection?: SelectionActions | null;
  /** The folders the banners are about (`folderAlerts`). */
  readonly alerts?: ReadonlyMap<FolderId, FolderAlert>;
}) {
  const roving = useRoving(folders.length);
  const preparations = usePreparations();
  return (
    <div
      className={view === "grid" ? "folder-list is-grid" : "list folder-list"}
      role="list"
      onKeyDown={(event) => {
        if (event.key === "Escape" && selection !== null && selected.size > 0) {
          event.preventDefault();
          event.stopPropagation();
          selection.clear();
          return;
        }
        roving.onKeyDown(event);
      }}
    >
      {folders.map((folder, index) => (
        <FolderRow
          key={folder.id}
          folder={folder}
          online={online}
          open={open}
          onDeleted={onDeleted}
          hasGroups={hasGroups}
          card={view === "grid"}
          index={index}
          tabIndex={roving.tabIndex(index)}
          onItemFocus={roving.onItemFocus}
          markedCount={selected.has(folder.id) ? selected.size : 0}
          selection={selection}
          alert={alerts.get(folder.id) ?? null}
          estimate={folderEstimate(preparations, folder.id)}
        />
      ))}
    </div>
  );
}

interface FolderRowProps {
  readonly folder: Folder;
  readonly online: boolean;
  readonly open: Open;
  readonly onDeleted: (name: string) => void;
  readonly hasGroups: boolean;
  /** Shown as a card: the content line names only the size, which always fits. */
  readonly card: boolean;
  readonly index: number;
  readonly tabIndex: 0 | -1;
  /** Stable (the roving list's state setter), so a row's props compare equal. */
  readonly onItemFocus: (index: number) => void;
  /** How many folders are marked when this one is, 0 when it is not: the menu names the count. */
  readonly markedCount: number;
  readonly selection: SelectionActions | null;
  /** A banner about this folder: its icon asks or warns. */
  readonly alert: FolderAlert | null;
  /** The time left of its preparation; kept by the window across snapshots. */
  readonly estimate: Estimate;
}

/**
 * Whether a row would draw the same: every snapshot brings new folder objects, so the folder is
 * compared by its content (a few short fields), the rest by identity.
 */
export function sameRowProps(a: FolderRowProps, b: FolderRowProps): boolean {
  return (
    a.online === b.online &&
    a.open === b.open &&
    a.onDeleted === b.onDeleted &&
    a.hasGroups === b.hasGroups &&
    a.card === b.card &&
    a.index === b.index &&
    a.tabIndex === b.tabIndex &&
    a.onItemFocus === b.onItemFocus &&
    a.markedCount === b.markedCount &&
    a.selection === b.selection &&
    a.alert === b.alert &&
    (a.estimate === b.estimate || JSON.stringify(a.estimate) === JSON.stringify(b.estimate)) &&
    (a.folder === b.folder || JSON.stringify(a.folder) === JSON.stringify(b.folder))
  );
}

// A snapshot arrives for every slice of the engine's work; only the rows whose folder changed
// draw again.
const FolderRow = memo(FolderRowView, sameRowProps);

function FolderRowView({
  folder,
  online,
  open,
  onDeleted,
  hasGroups,
  card,
  index,
  tabIndex,
  onItemFocus,
  markedCount,
  selection,
  alert,
  estimate,
}: FolderRowProps) {
  const t = useT();
  const language = useLanguage();
  const backend = useBackend();
  const intents = useIntents();
  const action = useAction();
  // Pause and resume of the row go out in the order chosen, each once the engine answered the last
  // (`intents.run` chains the choices about one thing, also when the row leaves the list for a
  // while); a second choice while the first waits is never dropped. The error shown is the last
  // choice's.
  const lastToggle = useRef(0);
  const [toggleError, setToggleError] = useState<unknown>(null);
  // The line under the row after a menu action that has no dialog of its own to answer in.
  const [done, setDone] = useState<string | null>(null);
  // What the ignore list does, said once below the row after it opened in the editor.
  const [ignoreHint, setIgnoreHint] = useState(false);
  useEffect(() => {
    if (!ignoreHint) return undefined;
    const timer = window.setTimeout(() => {
      setIgnoreHint(false);
    }, IGNORE_HINT_MS);
    return () => {
      window.clearTimeout(timer);
    };
  }, [ignoreHint]);
  const [menuOpen, setMenuOpen] = useState(false);
  // The next look into the menu ends the line of the last action, so two never stand together.
  const showMenu = (next: boolean) => {
    if (next) {
      setDone(null);
      setIgnoreHint(false);
    }
    setMenuOpen(next);
  };
  const main = useRef<HTMLButtonElement>(null);
  const notesFolderId = useNotes()?.view?.notesFolderId ?? null;
  const status = folderStatusText(folder, t, language, alert);
  const shortStatus = folderShortStatusText(folder, t, language, alert);
  const size = folderContentText(folder, language, t);
  const content = folderContentParts(folder, language, t);
  const look = folderLook(folder, online, alert);
  // A banner about the folder speaks instead of its preparation; then the bar steps back too.
  const ratio = alert === null ? preparationRatio(folder.phase) : null;
  const left = ratio === null ? null : estimateText(estimate, language, t);
  // The time left goes with the status wherever the sentence is read: the tooltip and the name.
  const statusLine = left === null ? status : `${status}, ${left}`;
  // What the folder is going to be: a pause under way offers "Fortsetzen" already.
  const paused =
    folder.changing === undefined ? folder.status.kind === "paused" : folder.changing === "pausing";
  const hints = folderHints(folder, t);
  const marked = markedCount > 0;

  const openInExplorer = () => {
    void action.run(() => backend.openFolder(folder.id));
  };

  const openHint = (kind: FolderHint["kind"]) => {
    open(kind === "freeze" ? { kind: "folderNumber", folder } : { kind: "notSynced", folder });
  };

  // Opening its place and moving it into a group need no engine (the shell reads the place from
  // the snapshot, groups live in the settings), so every folder offers them.
  const always: MenuItem[] = [
    { id: "open", label: t("folder.menu.open"), onSelect: openInExplorer },
    ...(hasGroups
      ? [
          {
            id: "move",
            label:
              markedCount > 1
                ? t("folder.menu.moveMany", { count: markedCount })
                : t("folder.menu.move"),
            onSelect: () => {
              open({
                kind: "moveToGroup",
                folderIds: selection?.actedOn(folder.id) ?? [folder.id],
                name: folder.name,
              });
            },
          },
        ]
      : []),
  ];

  const stop: MenuItem = {
    id: "stop",
    label: t("folder.menu.stop"),
    onSelect: () => {
      open({ kind: "stopFolder", folder });
    },
  };

  // A folder the engine could not open is not in the engine at all: every other command on it
  // ends in "unknown folder", and removing it would throw away the stored state a newer version
  // left (ADR 0001, amendment "suspicious local changes"). A folder held by its profile takes
  // none either (`unopened`), except a second notes folder, which this device may let go of.
  const items: MenuItem[] = unopened(folder)
    ? [...always, ...(offersStopWhileHeld(folder) ? [stop] : [])]
    : [
        ...always,
        {
          id: "changes",
          label: t("folder.menu.changes"),
          onSelect: () => {
            open({ kind: "restore", folderId: folder.id, tab: "changes" });
          },
        },
        {
          id: "versions",
          label: t("folder.menu.versions"),
          onSelect: () => {
            open({ kind: "restore", folderId: folder.id, tab: "versions" });
          },
        },
        {
          id: "trash",
          label: t("folder.menu.trash"),
          onSelect: () => {
            open({ kind: "restore", folderId: folder.id, tab: "trash" });
          },
        },
        {
          id: "pause",
          label: paused ? t("folder.menu.resume") : t("folder.menu.pause"),
          // The row shows the new state at once; a failure brings the old one back with the
          // error below the row.
          onSelect: () => {
            const choice = (lastToggle.current += 1);
            setToggleError(null);
            intents
              .run({ kind: "folder", folderId: folder.id, paused: !paused }, () =>
                paused ? backend.resumeFolder(folder.id) : backend.pauseFolder(folder.id),
              )
              .catch((error: unknown) => {
                if (lastToggle.current === choice) setToggleError(error);
              });
          },
        },
        {
          id: "number",
          label: t("folder.menu.number"),
          onSelect: () => {
            open({ kind: "folderNumber", folder });
          },
        },
        // The hint in the row is for the mouse; the keyboard reaches the same list here.
        ...(folder.notSyncedCount > 0
          ? [
              {
                id: "notSynced",
                label: t("names.notSynced", { count: folder.notSyncedCount }),
                onSelect: () => {
                  openHint("notSynced");
                },
              },
            ]
          : []),
        ...(folder.excludedCount > 0
          ? [
              {
                id: "excluded",
                label: t("folder.menu.excluded", { count: folder.excludedCount }),
                onSelect: () => {
                  open({ kind: "excluded", folder });
                },
              },
            ]
          : []),
        // The `.git` data version 0.1.0 synced: no question of the window's own, the shell asks
        // natively and names the size, as with "delete on all devices".
        ...(folder.oldGitBytes > 0
          ? [
              {
                id: "oldGit",
                label: t("folder.menu.oldGit", {
                  size: formatSize(language, folder.oldGitBytes),
                }),
                onSelect: () => {
                  setDone(null);
                  void action.run(async () => {
                    if (await backend.removeOldGit(folder.id)) {
                      setDone(t("folder.oldGitRemoved"));
                    }
                  });
                },
              },
            ]
          : []),
        ...(offersIgnoreFile(folder, notesFolderId)
          ? [
              {
                id: "ignoreFile",
                label: t("folder.menu.ignoreFile"),
                onSelect: () => {
                  setIgnoreHint(false);
                  void action.run(async () => {
                    await backend.editIgnoreFile(folder.id);
                    setIgnoreHint(true);
                  });
                },
              },
            ]
          : []),
        stop,
        {
          id: "delete",
          label: t("folder.menu.delete"),
          danger: true,
          separated: true,
          // No question of the window's own: the shell asks natively and names the folder
          // (security review L2), so a second question here would only make the person answer
          // twice.
          onSelect: () => {
            void action.run(async () => {
              const outcome = await backend.deleteFolderEverywhere(folder.id);
              if (outcome === "deleted") onDeleted(folder.name);
            });
          },
        },
      ];

  return (
    <div
      role="listitem"
      className={`row folder-row ${folderTone(look)}${marked ? " is-marked" : ""}`}
      onContextMenu={(event) => {
        // A right click opens the row menu, as in Explorer; the "…" stays faint until hover.
        event.preventDefault();
        // React lets the event bubble out of the menu's portal too; a right click inside the open
        // menu must not pull the focus back to the row.
        const target = event.target;
        if (!(target instanceof Node) || !event.currentTarget.contains(target)) return;
        // A right click on a folder that is not marked marks it alone, as in Explorer, so the
        // marks on screen always show what the menu acts on.
        if (!marked && selection !== null) selection.select(folder.id, "plain");
        main.current?.focus();
        showMenu(true);
      }}
    >
      <div className="row-line">
        <button
          ref={main}
          type="button"
          className="row-main"
          data-roving
          // The window finds the row by it when the Explorer asks to show the folder.
          data-folder-id={folder.id}
          tabIndex={tabIndex}
          aria-label={[
            folder.name,
            displayName(folder.path),
            statusLine,
            size,
            ...hints.map((hint) => hint.sentence),
            marked ? t("folder.marked") : null,
          ]
            .filter(Boolean)
            .join(", ")}
          // The name may end in an ellipsis in a narrow row or on a card, so the tooltip names
          // it whole above the path.
          title={`${folder.name}\n${displayName(folder.path)}`}
          onFocus={() => {
            onItemFocus(index);
          }}
          onPointerDown={(event) => {
            selection?.press?.(event, folder.id);
          }}
          onDoubleClick={(event) => {
            if (clickedHint(event.target) === null) openInExplorer();
          }}
          onClick={(event) => {
            // A hint inside the row opens what it is about. It cannot be a button of its own
            // inside the row's button; the row menu offers the same for the keyboard.
            const hint = clickedHint(event.target);
            if (hint !== null) {
              openHint(hint);
              return;
            }
            // A single click only marks; Enter and a double click open (Explorer habit).
            if (event.detail === 0) {
              openInExplorer();
              return;
            }
            if (selection === null || selection.consumeClick()) return;
            // The second click of a double click leaves the marks of the first as they are.
            if (event.detail === 1) selection.select(folder.id, clickKind(event));
          }}
          onKeyDown={(event) => {
            if (isMenuKey(event)) {
              event.preventDefault();
              showMenu(true);
              return;
            }
            // Space marks or unmarks the focused folder, as in Explorer; Enter opens it.
            if (event.key === " " && selection !== null) {
              event.preventDefault();
              selection.select(folder.id, "toggle");
            }
          }}
        >
          {/* The icon says what the words say; the row's name carries the words already. */}
          <span className="row-icon" data-tone={look.tone} data-sign={look.sign}>
            <FolderStateIcon sign={look.sign} size={20} />
          </span>
          <span className="row-text">
            {/* Name and path in one line of their own: a path without room drops out whole
                (styles.css), the hints after them always stay. */}
            <span className="row-title">
              {/* Break opportunities only on a card: in the one line of the list they let the
                  name wrap inside its title line, which pushed the path out of sight. */}
              {card ? (
                <FolderName name={folder.name} />
              ) : (
                <span className="row-name">{folder.name}</span>
              )}
              <PathText path={folder.path} className="row-sub" />
            </span>
            {hints.length > 0 && (
              <span className="row-hints">
                {hints.map((hint) => (
                  <span
                    key={hint.kind}
                    className={hint.warn ? "row-hint is-warn" : "row-hint"}
                    data-hint={hint.kind}
                    title={hint.sentence}
                  >
                    {/* Its own shape per hint, so the grid's badges differ by more than
                        color (UX 12). */}
                    {hint.kind === "freeze" ? <ClockIcon size={14} /> : <InfoIcon size={14} />}
                    <span className="row-hint-text">{hint.short}</span>
                  </span>
                ))}
              </span>
            )}
          </span>
          <span className="row-end">
            <span className="row-state">
              <span
                className="row-status"
                title={statusLine}
                data-hint={heldInStatus(folder) ? "notSynced" : undefined}
              >
                {shortStatus}
              </span>
            </span>
            {size !== null && (
              <span className="row-size" title={size}>
                {content.files !== null && (!card || content.size === null) && (
                  <span className="row-files">
                    {content.files}
                    {content.size !== null && <span className="row-sep"> · </span>}
                  </span>
                )}
                {content.size}
              </span>
            )}
          </span>
        </button>
        <RowMenu
          items={items}
          label={t("main.rowMenu", { name: folder.name })}
          open={menuOpen}
          onOpenChange={showMenu}
          returnFocus={main}
        />
      </div>
      {ratio !== null && (
        <PreparationBar
          percent={shownPercent(ratio)}
          label={t("folder.prepareLabel", { name: folder.name })}
          text={[preparedPercentText(folder, language), left].filter(Boolean).join(", ")}
        />
      )}
      {(action.error ?? toggleError) !== null && (
        <Feedback tone="error">{errorText(action.error ?? toggleError, t)}</Feedback>
      )}
      {done !== null && action.error === null && <Feedback>{done}</Feedback>}
      {ignoreHint && action.error === null && (
        <Feedback tone="info">{t("ignoreFile.hint")}</Feedback>
      )}
    </div>
  );
}

/**
 * The thin bar at the foot of a row or card while its folder is prepared: no overlay, the row stays
 * usable. Outside the row's button, so assistive technology reads it as a progress bar of its own.
 */
function PreparationBar({
  percent,
  label,
  text,
}: {
  readonly percent: number;
  readonly label: string;
  readonly text: string;
}) {
  return (
    <div
      className="row-progress"
      role="progressbar"
      aria-label={label}
      aria-valuemin={0}
      aria-valuemax={100}
      aria-valuenow={percent}
      aria-valuetext={text}
    >
      <span className="row-progress-fill" style={{ width: `${String(percent)}%` }} />
    </div>
  );
}
