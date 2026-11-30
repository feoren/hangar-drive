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
import { formatSize } from "../format";
import {
  displayName,
  LOCALES,
  useLanguage,
  useT,
  type Language,
  type MessageKey,
  type Translate,
} from "../i18n";
import { useBackend } from "../ui/backendContext";
import { ClockIcon, FolderAlertIcon, FolderIcon, GridIcon, InfoIcon, ListIcon } from "../ui/icons";
import { RowMenu, type MenuItem } from "../ui/Menu";
import { Feedback, PathText } from "../ui/parts";
import { isMenuKey, useRoving } from "../ui/roving";
import { errorText, useAction } from "../ui/useAsync";
import type { Open } from "./openDialog";
import { clickKind, type ClickKind } from "./selection";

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
};

export function folderStatusText(folder: Folder, t: Translate): string {
  const status = folder.status;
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
export function folderShortStatusText(folder: Folder, t: Translate): string {
  const status = folder.status;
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
        : folderStatusText(folder, t);
    default:
      return folderStatusText(folder, t);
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
 * The small mark before the status words, one shape per state so color is never the only signal
 * (UX 12): a dot for done (filled and green only while the server answers, a ring offline), an
 * arrow for the work, two bars for paused, an exclamation mark for a folder that needs the person.
 */
export type FolderMark = "ok" | "quiet" | "up" | "down" | "paused" | "stopped";

export function folderMark(folder: Folder, online: boolean): FolderMark {
  switch (folder.status.kind) {
    case "upToDate":
      return online ? "ok" : "quiet";
    case "uploading":
      return "up";
    case "downloading":
      return "down";
    case "paused":
      return "paused";
    case "stopped":
      return "stopped";
  }
}

/**
 * The quiet count next to the "Folders" heading: the folders of the shown tab, and while
 * searching the hits out of those ("3 von 40"); null without folders.
 */
export function folderCountText(
  shown: number,
  total: number,
  searching: boolean,
  language: Language,
  t: Translate,
): string | null {
  if (total === 0) return null;
  if (!searching) return new Intl.NumberFormat(LOCALES[language]).format(total);
  return t("main.folders.count", { shown, total });
}

/**
 * The row's color class: green ("is-ok") only for a folder that is done while the server is
 * reachable, since offline nothing can be confirmed; red ("is-stopped") for every state that
 * needs the person; neutral otherwise.
 */
export function folderTone(folder: Folder, online: boolean): string {
  switch (folder.status.kind) {
    case "upToDate":
      return online ? "is-ok" : "is-quiet";
    case "uploading":
    case "downloading":
      return "is-active";
    case "stopped":
      return "is-stopped";
    case "paused":
      return "is-quiet";
  }
}

/** A hint in a folder's row: what it says in short, the sentence behind it, what it opens. */
export interface FolderHint {
  readonly kind: "freeze" | "notSynced";
  readonly short: string;
  readonly sentence: string;
  /** The warning tone: no news from the other devices may mean a frozen server (UX 8.7). */
  readonly warn: boolean;
}

/**
 * Whether the engine could not open the folder at all (a newer version stopped it, or its stored
 * state does not read): it takes no command, so its menu offers none that would change it.
 */
export function unopened(folder: Folder): boolean {
  return (
    folder.status.kind === "stopped" &&
    (folder.status.reason === "unknown" || folder.status.reason === "unreadable")
  );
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

export function FolderList({
  folders,
  view = "list",
  online,
  open,
  onDeleted,
  hasGroups = false,
  selected = NO_SELECTION,
  selection = null,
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
}) {
  const roving = useRoving(folders.length);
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
}: FolderRowProps) {
  const t = useT();
  const language = useLanguage();
  const backend = useBackend();
  const action = useAction();
  const [menuOpen, setMenuOpen] = useState(false);
  const main = useRef<HTMLButtonElement>(null);
  const status = folderStatusText(folder, t);
  const shortStatus = folderShortStatusText(folder, t);
  const size = folderContentText(folder, language, t);
  const content = folderContentParts(folder, language, t);
  const mark = folderMark(folder, online);
  const paused = folder.status.kind === "paused";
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

  // A folder the engine could not open is not in the engine at all: every other command on it
  // ends in "unknown folder", and removing it would throw away the stored state a newer version
  // left (ADR 0001, amendment "suspicious local changes").
  const items: MenuItem[] = unopened(folder)
    ? always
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
          onSelect: () => {
            void action.run(() =>
              paused ? backend.resumeFolder(folder.id) : backend.pauseFolder(folder.id),
            );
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
        {
          id: "stop",
          label: t("folder.menu.stop"),
          onSelect: () => {
            open({ kind: "stopFolder", folder });
          },
        },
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
      className={`row folder-row ${folderTone(folder, online)}${marked ? " is-marked" : ""}`}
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
        setMenuOpen(true);
      }}
    >
      <div className="row-line">
        <button
          ref={main}
          type="button"
          className="row-main"
          data-roving
          tabIndex={tabIndex}
          aria-label={[
            folder.name,
            displayName(folder.path),
            status,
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
              setMenuOpen(true);
              return;
            }
            // Space marks or unmarks the focused folder, as in Explorer; Enter opens it.
            if (event.key === " " && selection !== null) {
              event.preventDefault();
              selection.select(folder.id, "toggle");
            }
          }}
        >
          <span className="row-icon">
            {folder.status.kind === "stopped" ? (
              <FolderAlertIcon size={18} />
            ) : (
              <FolderIcon size={18} />
            )}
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
              <span className="row-mark" data-mark={mark} aria-hidden="true">
                {mark === "up" ? "↑" : mark === "down" ? "↓" : null}
              </span>
              <span
                className="row-status"
                title={status}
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
          onOpenChange={setMenuOpen}
          returnFocus={main}
        />
      </div>
      {action.error !== null && <Feedback tone="error">{errorText(action.error, t)}</Feedback>}
    </div>
  );
}
