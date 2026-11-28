// The folder rows (UX 6.3): name, full path truncated in the middle, status in a few words with
// the number of files and the size on this disk below it (two lines, never more), row menu. A
// folder's hints (entries left out, no news from the other devices) sit in the row itself, after
// the path, so they never float between rows. As a grid, the same rows are cards (the path is the
// tooltip, the hints a badge), and "Add folder" is a dashed card; the choice is kept in the
// shell's settings.
// One tab stop for the list; arrow keys move, Enter opens the folder, Shift+F10 the menu.

import { memo, useEffect, useRef, useState } from "react";

import type { Folder, FolderView, StopReason } from "../backend/types";
import { formatSize } from "../format";
import {
  displayName,
  useLanguage,
  useT,
  type Language,
  type MessageKey,
  type Translate,
} from "../i18n";
import { useBackend } from "../ui/backendContext";
import {
  ClockIcon,
  FolderAlertIcon,
  FolderIcon,
  GridIcon,
  InfoIcon,
  ListIcon,
  PlusIcon,
} from "../ui/icons";
import { RowMenu, type MenuItem } from "../ui/Menu";
import { Feedback, PathText } from "../ui/parts";
import { isMenuKey, useRoving } from "../ui/roving";
import { errorText, useAction } from "../ui/useAsync";
import type { Open } from "./openDialog";

/** Why a folder stopped, in words. */
const STOP_REASON_TEXT: Readonly<Record<StopReason, MessageKey>> = {
  missing: "folder.reason.missing",
  olderState: "folder.reason.olderState",
  removedHeads: "folder.reason.removedHeads",
  treeLimit: "folder.reason.treeLimit",
  tooLarge: "folder.reason.tooLarge",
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
};

export function folderStatusText(folder: Folder, t: Translate): string {
  const status = folder.status;
  switch (status.kind) {
    case "upToDate":
      return t("folder.status.upToDate");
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
  const parts: string[] = [];
  if (folder.fileCount !== null) parts.push(t("folder.files", { count: folder.fileCount }));
  if (folder.bytes !== null) parts.push(formatSize(language, folder.bytes));
  return parts.length === 0 ? null : parts.join(" · ");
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
  if (folder.notSyncedCount > 0) {
    hints.push({
      kind: "notSynced",
      short: t("names.notSynced.short", { count: folder.notSyncedCount }),
      sentence: t("names.notSynced", { count: folder.notSyncedCount }),
      warn: false,
    });
  }
  return hints;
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

export function FolderList({
  folders,
  view = "list",
  online,
  open,
  onDeleted,
  showAdd = true,
  hasGroups = false,
}: {
  readonly folders: readonly Folder[];
  readonly view?: FolderView;
  /** The server answers; without it no folder is shown as done. */
  readonly online: boolean;
  readonly open: Open;
  /** A folder was deleted everywhere (the person said yes in the native question). */
  readonly onDeleted: (name: string) => void;
  /** "Add folder" at the end; left out in a group's tab and while searching. */
  readonly showAdd?: boolean;
  /** The person has groups, so the row menu offers "In Gruppe verschieben". */
  readonly hasGroups?: boolean;
}) {
  const t = useT();
  const roving = useRoving(folders.length + (showAdd ? 1 : 0));
  return (
    <div
      className={view === "grid" ? "folder-list is-grid" : "list folder-list"}
      role="list"
      onKeyDown={roving.onKeyDown}
    >
      {folders.map((folder, index) => (
        <FolderRow
          key={folder.id}
          folder={folder}
          online={online}
          open={open}
          onDeleted={onDeleted}
          hasGroups={hasGroups}
          index={index}
          tabIndex={roving.tabIndex(index)}
          onItemFocus={roving.onItemFocus}
        />
      ))}
      {showAdd && (
        <div role="listitem" className="row add-row">
          <button
            type="button"
            className="row-main add-folder"
            data-roving
            tabIndex={roving.tabIndex(folders.length)}
            onFocus={() => {
              roving.onItemFocus(folders.length);
            }}
            onClick={() => {
              open({ kind: "addFolder" });
            }}
          >
            <span className="row-icon">
              <PlusIcon />
            </span>
            <span className="row-name">{t("main.addFolder")}</span>
          </button>
        </div>
      )}
    </div>
  );
}

interface FolderRowProps {
  readonly folder: Folder;
  readonly online: boolean;
  readonly open: Open;
  readonly onDeleted: (name: string) => void;
  readonly hasGroups: boolean;
  readonly index: number;
  readonly tabIndex: 0 | -1;
  /** Stable (the roving list's state setter), so a row's props compare equal. */
  readonly onItemFocus: (index: number) => void;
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
    a.index === b.index &&
    a.tabIndex === b.tabIndex &&
    a.onItemFocus === b.onItemFocus &&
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
  index,
  tabIndex,
  onItemFocus,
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
  const paused = folder.status.kind === "paused";
  const hints = folderHints(folder, t);

  const openInExplorer = () => {
    void action.run(() => backend.openFolder(folder.id));
  };

  const openHint = (kind: FolderHint["kind"]) => {
    open(kind === "freeze" ? { kind: "folderNumber", folder } : { kind: "notSynced", folder });
  };

  const items: MenuItem[] = [
    { id: "open", label: t("folder.menu.open"), onSelect: openInExplorer },
    ...(hasGroups
      ? [
          {
            id: "move",
            label: t("folder.menu.move"),
            onSelect: () => {
              open({ kind: "moveToGroup", folder });
            },
          },
        ]
      : []),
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
      // No question of the window's own: the shell asks natively and names the folder (security
      // review L2), so a second question here would only make the person answer twice.
      onSelect: () => {
        void action.run(async () => {
          const outcome = await backend.deleteFolderEverywhere(folder.id);
          if (outcome === "deleted") onDeleted(folder.name);
        });
      },
    },
  ];

  return (
    <div role="listitem" className={`row folder-row ${folderTone(folder, online)}`}>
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
          ]
            .filter(Boolean)
            .join(", ")}
          title={displayName(folder.path)}
          onFocus={() => {
            onItemFocus(index);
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
            // A single click only selects; Enter and a double click open (Explorer habit).
            if (event.detail === 0) openInExplorer();
          }}
          onKeyDown={(event) => {
            if (isMenuKey(event)) {
              event.preventDefault();
              setMenuOpen(true);
            }
          }}
        >
          <span className="row-icon">
            {folder.status.kind === "stopped" ? <FolderAlertIcon /> : <FolderIcon />}
          </span>
          <span className="row-text">
            <span className="row-name">{folder.name}</span>
            <span className="row-subline">
              <PathText path={folder.path} className="row-sub" />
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
          </span>
          <span className="row-end">
            <span className="row-status" title={status}>
              {shortStatus}
            </span>
            {size !== null && <span className="row-size">{size}</span>}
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
