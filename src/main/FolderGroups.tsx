// The folder groups as tabs above the folders, the search next to the view switch, and their two
// small dialogs (UX 6.3). "Alle" comes first, then the person's own groups; the tab bar appears
// only once there is a group, before that a quiet button next to the search starts the first
// one. The rules (which folders a tab shows, names, moves) live in groupRules.ts.

import { useCallback, useEffect, useId, useRef, useState } from "react";
import { createPortal } from "react-dom";

import type { Folder, FolderGroup, FolderId } from "../backend/types";
import { useT, type Translate } from "../i18n";
import { useBackend } from "../ui/backendContext";
import { Dialog } from "../ui/Dialog";
import { CheckIcon, CloseIcon, FolderIcon, PlusIcon, SearchIcon } from "../ui/icons";
import { RowMenu, type MenuItem } from "../ui/Menu";
import { isMenuKey } from "../ui/roving";
import {
  ALL_TAB,
  groupNameProblem,
  MAX_GROUP_NAME,
  MAX_GROUPS,
  pruneGroups,
  sharedGroup,
  shownTab,
} from "./groupRules";

/** Where the window remembers the last tab: a convenience of this window, nothing to sync. */
const TAB_STORAGE_KEY = "hangar-drive.folderTab";

function readStoredTab(): string {
  try {
    return window.localStorage.getItem(TAB_STORAGE_KEY) ?? ALL_TAB;
  } catch {
    return ALL_TAB;
  }
}

function storeTab(tab: string): void {
  try {
    window.localStorage.setItem(TAB_STORAGE_KEY, tab);
  } catch {
    // Storage blocked: the window starts on "Alle" next time, nothing else is lost.
  }
}

export interface FolderGroups {
  readonly groups: readonly FolderGroup[];
  /** The tab shown: the chosen one while its group exists, "Alle" otherwise. */
  readonly tab: string;
  readonly setTab: (tab: string) => void;
  /** Shows the new groups at once and saves them, without folders that no longer exist. */
  readonly change: (next: readonly FolderGroup[]) => void;
}

/** The groups from the shell's settings and the tab of this window. */
export function useFolderGroups(folders: readonly Folder[]): FolderGroups {
  const backend = useBackend();
  const [groups, setGroups] = useState<readonly FolderGroup[]>([]);
  const [chosen, setChosen] = useState(readStoredTab);
  // A change before the settings arrive wins over the stored groups they bring.
  const changed = useRef(false);
  const latestFolders = useRef(folders);
  useEffect(() => {
    latestFolders.current = folders;
  });
  useEffect(() => {
    let current = true;
    backend.getSettings().then(
      (settings) => {
        if (current && !changed.current) setGroups(settings.folderGroups);
      },
      () => undefined,
    );
    return () => {
      current = false;
    };
  }, [backend]);
  const change = useCallback(
    (next: readonly FolderGroup[]) => {
      changed.current = true;
      const pruned = pruneGroups(next, latestFolders.current);
      setGroups(pruned);
      backend.setFolderGroups(pruned).catch((error: unknown) => {
        console.error("Hangar Drive: saving the folder groups failed", error);
      });
    },
    [backend],
  );
  const setTab = useCallback((tab: string) => {
    setChosen(tab);
    storeTab(tab);
  }, []);
  return { groups, tab: shownTab(groups, chosen), setTab, change };
}

/** The id of a tab's element, for the tab panel's `aria-labelledby`. */
export function tabElementId(base: string, tab: string): string {
  return `${base}-tab-${tab}`;
}

/**
 * The scroll position that brings an item of a sideways scrolling bar fully into sight, moving as
 * little as possible; the same position when it is in sight already. `left` is the item's offset
 * from the bar's content start.
 */
export function revealScroll(
  bar: { readonly scrollLeft: number; readonly width: number },
  item: { readonly left: number; readonly width: number },
): number {
  if (item.left < bar.scrollLeft) return item.left;
  const right = item.left + item.width;
  if (right > bar.scrollLeft + bar.width) return Math.min(item.left, right - bar.width);
  return bar.scrollLeft;
}

/**
 * The scroll position after a wheel turn over a sideways scrolling bar, or null when the bar
 * should leave the wheel to the page: it does not overflow, the turn is mostly sideways already
 * (a touchpad scrolls the bar by itself), or the bar is at the end the turn points to.
 */
export function wheelScroll(
  bar: { readonly scrollLeft: number; readonly width: number; readonly content: number },
  deltaX: number,
  deltaY: number,
): number | null {
  const max = bar.content - bar.width;
  if (max <= 0 || deltaY === 0 || Math.abs(deltaX) >= Math.abs(deltaY)) return null;
  const next = Math.min(max, Math.max(0, bar.scrollLeft + deltaY));
  return next === bar.scrollLeft ? null : next;
}

/**
 * The tab bar: a tablist ("Alle" and the groups; arrow keys, Home and End move and show), the
 * menu of the shown group (rename, delete; also by right click or Shift+F10 on its tab), and "+"
 * for a new group. Every tab takes dragged folders; "Alle" takes them out of their group.
 */
export function GroupTabs({
  idBase,
  panelId,
  groups,
  tab,
  onTab,
  onNew,
  onRename,
  onDelete,
  dropTarget,
}: {
  readonly idBase: string;
  readonly panelId: string;
  readonly groups: readonly FolderGroup[];
  readonly tab: string;
  readonly onTab: (tab: string) => void;
  readonly onNew: () => void;
  readonly onRename: (group: FolderGroup) => void;
  readonly onDelete: (group: FolderGroup) => void;
  /** While folders are dragged: the tab under the pointer (null for none); undefined otherwise. */
  readonly dropTarget?: string | null | undefined;
}) {
  const t = useT();
  const list = useRef<HTMLDivElement>(null);
  const [menuOpen, setMenuOpen] = useState(false);
  const tabs = [{ id: ALL_TAB, name: t("groups.all") }, ...groups];
  const active = groups.find((group) => group.id === tab) ?? null;

  // The shown tab is always in sight: after a click, an arrow key, a new group and a restart on
  // a tab far to the right. Instant, never animated (prefers-reduced-motion needs nothing more).
  useEffect(() => {
    const bar = list.current;
    const shown = bar?.querySelector<HTMLElement>('[role="tab"][aria-selected="true"]');
    if (!bar || !shown) return;
    bar.scrollLeft = revealScroll(
      { scrollLeft: bar.scrollLeft, width: bar.clientWidth },
      { left: shown.offsetLeft, width: shown.offsetWidth },
    );
  }, [tab, groups.length]);

  // A tab bar wider than the window scrolls sideways with the mouse wheel too, not only with a
  // touchpad or Shift+wheel. At either end the wheel scrolls the page as usual.
  useEffect(() => {
    const bar = list.current;
    if (!bar) return;
    const onWheel = (event: WheelEvent) => {
      const next = wheelScroll(
        { scrollLeft: bar.scrollLeft, width: bar.clientWidth, content: bar.scrollWidth },
        event.deltaX,
        event.deltaY,
      );
      if (next === null) return;
      event.preventDefault();
      bar.scrollLeft = next;
    };
    bar.addEventListener("wheel", onWheel, { passive: false });
    return () => {
      bar.removeEventListener("wheel", onWheel);
    };
  }, []);

  const focusTab = (index: number) => {
    const target = tabs[(index + tabs.length) % tabs.length];
    if (!target) return;
    onTab(target.id);
    const elements = list.current?.querySelectorAll<HTMLElement>('[role="tab"]');
    elements?.[(index + tabs.length) % tabs.length]?.focus();
  };

  const onKeyDown = (event: React.KeyboardEvent) => {
    const index = tabs.findIndex((entry) => entry.id === tab);
    const moves: Record<string, number> = {
      ArrowRight: index + 1,
      ArrowLeft: index - 1,
      Home: 0,
      End: tabs.length - 1,
    };
    const to = moves[event.key];
    if (to === undefined) return;
    event.preventDefault();
    focusTab(to);
  };

  const items: MenuItem[] = active
    ? [
        {
          id: "rename",
          label: t("groups.rename"),
          onSelect: () => {
            onRename(active);
          },
        },
        {
          id: "delete",
          label: t("groups.delete"),
          danger: true,
          separated: true,
          onSelect: () => {
            onDelete(active);
          },
        },
      ]
    : [];

  return (
    <div className={dropTarget === undefined ? "group-bar" : "group-bar is-dragging"}>
      <div
        ref={list}
        className="group-tabs"
        role="tablist"
        aria-label={t("groups.label")}
        onKeyDown={onKeyDown}
      >
        {tabs.map((entry) => {
          const selected = entry.id === tab;
          const own = entry.id !== ALL_TAB;
          return (
            <button
              key={entry.id}
              id={tabElementId(idBase, entry.id)}
              type="button"
              role="tab"
              className={entry.id === dropTarget ? "group-tab is-drop-target" : "group-tab"}
              data-drop-tab={entry.id}
              aria-selected={selected}
              aria-controls={panelId}
              tabIndex={selected ? 0 : -1}
              title={entry.name}
              onClick={() => {
                onTab(entry.id);
              }}
              onContextMenu={(event) => {
                if (!own) return;
                event.preventDefault();
                onTab(entry.id);
                setMenuOpen(true);
              }}
              onKeyDown={(event) => {
                if (own && selected && isMenuKey(event)) {
                  event.preventDefault();
                  setMenuOpen(true);
                }
              }}
            >
              <span className="group-tab-name">{entry.name}</span>
            </button>
          );
        })}
      </div>
      {active && (
        <RowMenu
          items={items}
          label={t("main.rowMenu", { name: active.name })}
          open={menuOpen}
          onOpenChange={setMenuOpen}
          tabbable
        />
      )}
      {groups.length < MAX_GROUPS && (
        <button
          type="button"
          className="icon-button group-add"
          aria-label={t("groups.new")}
          title={t("groups.new")}
          onClick={onNew}
        >
          <PlusIcon size={18} />
        </button>
      )}
    </div>
  );
}

/** The search left of the view switch: name and path, ✕ and Escape clear it. */
export function FolderSearch({
  value,
  onChange,
}: {
  readonly value: string;
  readonly onChange: (value: string) => void;
}) {
  const t = useT();
  const input = useRef<HTMLInputElement>(null);
  return (
    <div className="search" role="search">
      <SearchIcon size={16} className="search-icon" />
      <input
        ref={input}
        type="search"
        className="search-input"
        value={value}
        placeholder={t("search.placeholder")}
        aria-label={t("search.placeholder")}
        spellCheck={false}
        autoComplete="off"
        onChange={(event) => {
          onChange(event.target.value);
        }}
        onKeyDown={(event) => {
          if (event.key === "Escape" && value !== "") {
            event.preventDefault();
            event.stopPropagation();
            onChange("");
          }
        }}
      />
      {value !== "" && (
        <button
          type="button"
          className="search-clear"
          aria-label={t("search.clear")}
          title={t("search.clear")}
          onClick={() => {
            onChange("");
            input.current?.focus();
          }}
        >
          <CloseIcon size={14} />
        </button>
      )}
    </div>
  );
}

/** "Neue Gruppe" and "Gruppe umbenennen": one name field. */
export function GroupNameDialog({
  groups,
  group = null,
  onSubmit,
  onClose,
}: {
  readonly groups: readonly FolderGroup[];
  /** The group to rename; a new one without it. */
  readonly group?: FolderGroup | null;
  readonly onSubmit: (name: string) => void;
  readonly onClose: () => void;
}) {
  const t = useT();
  const titleId = useId();
  const inputId = useId();
  const helpId = useId();
  const [name, setName] = useState(group?.name ?? "");
  const [tried, setTried] = useState(false);
  const problem = groupNameProblem(groups, name, group?.id ?? null);
  // "Taken" shows while typing; "empty" only after a try, so the field does not open in red.
  const shown = problem === "taken" || (tried && problem !== null) ? problem : null;
  return (
    <Dialog labelledBy={titleId} onClose={onClose} closeOnOutside={false}>
      <form
        onSubmit={(event) => {
          event.preventDefault();
          setTried(true);
          if (problem !== null) return;
          onSubmit(name);
          onClose();
        }}
      >
        <h2 id={titleId} className="dialog-title">
          {group ? t("groups.renameTitle") : t("groups.new")}
        </h2>
        <div className="field">
          <label htmlFor={inputId} className="field-label">
            {t("groups.name")}
          </label>
          <input
            id={inputId}
            className="input"
            value={name}
            maxLength={MAX_GROUP_NAME}
            autoComplete="off"
            data-autofocus
            aria-invalid={shown ? true : undefined}
            aria-describedby={shown ? helpId : undefined}
            onChange={(event) => {
              setName(event.target.value);
            }}
            onFocus={(event) => {
              event.currentTarget.select();
            }}
          />
          {shown && (
            <p id={helpId} className="field-help error-text">
              {shown === "empty" ? t("groups.nameEmpty") : t("groups.nameTaken")}
            </p>
          )}
        </div>
        <div className="dialog-actions">
          <button type="button" className="button secondary" onClick={onClose}>
            {t("common.cancel")}
          </button>
          <button type="submit" className="button primary">
            {group ? t("common.save") : t("groups.create")}
          </button>
        </div>
      </form>
    </Dialog>
  );
}

/**
 * The line after a move: where the folder (or how many) is now, or that it is in no group any
 * more. `name` is the first folder's name, used when it is one.
 */
export function movedText(count: number, name: string, group: string | null, t: Translate): string {
  if (group === null) {
    return count === 1
      ? t("groups.ungroupedOne", { folder: name })
      : t("groups.ungroupedMany", { count });
  }
  return count === 1
    ? t("groups.movedOne", { folder: name, group })
    : t("groups.movedMany", { count, group });
}

/**
 * The card that follows the pointer while folders are dragged: the folder's name or "3 Ordner",
 * and a plus once a tab would take them. Never in the way of the pointer (styles.css).
 */
export function DragGhost({
  point,
  label,
  target,
}: {
  readonly point: { readonly x: number; readonly y: number };
  readonly label: string;
  readonly target: string | null;
}) {
  return createPortal(
    <div
      className={target === null ? "drag-ghost" : "drag-ghost is-over"}
      style={{ left: point.x + 14, top: point.y + 10 }}
      aria-hidden="true"
    >
      <FolderIcon size={16} />
      <span className="drag-ghost-name">{label}</span>
    </div>,
    document.body,
  );
}

/**
 * "In Gruppe verschieben": the groups and "Keine Gruppe"; a click moves and closes. For several
 * folders the current group is marked only when they all share it.
 */
export function MoveToGroupDialog({
  folderIds,
  name,
  groups,
  onMove,
  onClose,
}: {
  readonly folderIds: readonly FolderId[];
  /** The folder's name, for the title when it is one. */
  readonly name: string;
  readonly groups: readonly FolderGroup[];
  readonly onMove: (groupId: string | null) => void;
  readonly onClose: () => void;
}) {
  const t = useT();
  const titleId = useId();
  const current = sharedGroup(groups, folderIds);
  const options = [{ id: null, name: t("groups.none") }, ...groups];
  return (
    <Dialog labelledBy={titleId} onClose={onClose}>
      <h2 id={titleId} className="dialog-title">
        {folderIds.length === 1
          ? t("groups.moveTitle", { folder: name })
          : t("groups.moveManyTitle", { count: folderIds.length })}
      </h2>
      <div className="group-choices" role="group" aria-labelledby={titleId}>
        {options.map((option) => {
          const selected = option.id === current;
          return (
            <button
              key={option.id ?? ""}
              type="button"
              className="group-choice"
              aria-pressed={selected}
              data-autofocus={selected ? true : undefined}
              onClick={() => {
                if (!selected) onMove(option.id);
                onClose();
              }}
            >
              <span className="group-choice-name">{option.name}</span>
              {selected && <CheckIcon size={18} className="group-choice-mark" />}
            </button>
          );
        })}
      </div>
      <div className="dialog-actions">
        <button type="button" className="button secondary" onClick={onClose}>
          {t("common.cancel")}
        </button>
      </div>
    </Dialog>
  );
}
