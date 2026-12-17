// The main window (UX 6.3): the one banner, the folders (with their search, the view switch and the
// person's groups as tabs) and the quiet lines at the bottom, below a header with the main menu
// (File, View, Help), the logo with name and version, the status and the network traffic.
// The header comes last in the tab order (UX 12), so it follows the content in the document and
// is placed on top by the layout; the status sentence still opens the content as its heading.

import { useCallback, useEffect, useId, useLayoutEffect, useMemo, useRef, useState } from "react";

import type { ExplorerArrival, FocusRequest, HeadsRequest, IncomingLink } from "../App";
import type { Folder, FolderGroup, FolderId } from "../backend/types";
import { cleanLink, linkKind } from "../domain/links";
import { shownWarnings, type ShownWarning } from "../domain/warnings";
import { formatSize } from "../format";
import { LOCALES, useLanguage, useT } from "../i18n";
import { MassDeleteDialog } from "../problems/MassDeleteDialog";
import { ConflictsDialog } from "../problems/ConflictsDialog";
import { NamesDialog } from "../problems/NamesDialog";
import { RemovedHeadsDialog } from "../problems/RemovedHeadsDialog";
import { ReanchorDialog } from "../problems/ReanchorDialog";
import { ServerCompareDialog, ServerScanDialog } from "../problems/ServerDialogs";
import { NotMeDialog, SuspectDialog } from "../problems/SuspectDialog";
import { SuspiciousDialog } from "../problems/SuspiciousDialog";
import { RestoreDialog } from "../restore/RestoreDialog";
import { DevicesDialog, RenewDialog } from "../devices/DevicesDialog";
import { HelpDialog, noticeText, SettingsDialog } from "../settings/SettingsDialog";
import { PairFlow } from "../setup/PairFlow";
import { ariaCombo, formatCombo, SHORTCUTS, shortcutFor, type ShortcutId } from "../shortcuts";
import { useBackend, useNow, useSnapshot } from "../ui/backendContext";
import { Dialog } from "../ui/Dialog";
import { Feedback } from "../ui/parts";
import { useLoad } from "../ui/useAsync";
import { AppMenu, type AppMenuGroup } from "../ui/AppMenu";
import { useUpdates } from "../update/UpdatesContext";
import { UpdateDialog, UpdateHint } from "../update/UpdateViews";
import { GroupAddIcon, PlusIcon } from "../ui/icons";
import { ActivityDialog } from "./ActivityList";
import { NotesPanel } from "../notes/NotesCard";
import { BannerArea, focusBannerArea } from "./BannerArea";
import { Brand } from "./Brand";
import { explorerStep, folderRowButton, type ShownItem } from "./explorerRequest";
import {
  AddFolderDialog,
  FolderNumberDialog,
  ExcludedDialog,
  GeneratedDialog,
  NotSyncedDialog,
  StopFolderDialog,
} from "./FolderDialogs";
import {
  DragGhost,
  FolderSearch,
  GroupNameDialog,
  GroupTabs,
  movedText,
  MoveToGroupDialog,
  tabElementId,
  useFolderGroups,
  type FolderGroups,
} from "./FolderGroups";
import {
  folderAlerts,
  FolderList,
  folderLook,
  FolderViewSwitch,
  folderCountText,
  useFolderView,
} from "./FolderList";
import {
  ColumnHeads,
  FILTER_EMPTY,
  filterElementId,
  StateFilterBar,
  useFolderSort,
} from "./FolderListControls";
import {
  addGroup,
  ALL_TAB,
  deleteGroup,
  foldersOfTab,
  moveFolders,
  newGroupId,
  renameGroup,
  visibleFolders,
} from "./groupRules";
import {
  arrangeFolders,
  FILTER_MIN_FOLDERS,
  folderSizeText,
  needsYouTone,
  nextFilter,
  type StateFilter,
} from "./listRules";
import type { OpenDialog } from "./openDialog";
import { StatusHeader, StatusHeading } from "./StatusHeader";
import { StorageDialog } from "./StorageDialog";
import { TrafficBar } from "./TrafficBar";
import { useFolderSelection } from "./useFolderSelection";

/** The storage line appears only above this share of the quota (UX 6.3). */
export const STORAGE_LINE_SHARE = 0.8;

/**
 * What a link the OS handed over means on a device that is set up: a pairing link mends a server
 * that identifies itself differently or pairs a removed device again; anything else is not needed.
 */
export function dialogForLink(text: string, warnings: readonly ShownWarning[]): OpenDialog | null {
  const kind = linkKind(text);
  if (kind === null) return null;
  const link = cleanLink(text);
  if (kind === "pair") {
    if (warnings.some((warning) => warning.kind === "serverIdentity")) {
      return { kind: "serverScan", link };
    }
    if (warnings.some((warning) => warning.kind === "removed" || warning.kind === "refused")) {
      return { kind: "repair", link };
    }
  }
  return { kind: "linkNotNeeded" };
}

export function MainWindow({
  focus,
  link = null,
  heads = null,
  explorer = null,
}: {
  readonly focus: FocusRequest;
  readonly link?: IncomingLink | null;
  readonly heads?: HeadsRequest | null;
  readonly explorer?: ExplorerArrival | null;
}) {
  const t = useT();
  const language = useLanguage();
  const snapshot = useSnapshot();
  const now = useNow();
  const [dialog, setDialog] = useState<OpenDialog | null>(null);
  /** The folder just deleted everywhere, for the line that says how to bring it back. */
  const [deleted, setDeleted] = useState<string | null>(null);
  /**
   * The group just deleted, for the line that says its folders stayed, with the groups as they
   * were: a deletion asks nothing, so the line can take it back.
   */
  const [deletedGroup, setDeletedGroup] = useState<{
    readonly group: FolderGroup;
    readonly before: readonly FolderGroup[];
  } | null>(null);
  /**
   * The folders just moved (a drop on a tab or the move dialog), for the line that says where they
   * are now, with the groups as they were, so the line can take the move back.
   */
  const [moved, setMoved] = useState<{
    readonly text: string;
    readonly before: readonly FolderGroup[];
  } | null>(null);
  const banner = useRef<HTMLDivElement>(null);
  const heading = useRef<HTMLHeadingElement>(null);
  // A dialog the window opened by itself gives the focus back to the banner, not to whatever had
  // it by chance (UX 8.1: Escape leaves the decision open, the banner stays).
  const focusBanner = useRef(false);
  /** The item the Explorer asked to show, named under the folder head. */
  const [shownItem, setShownItem] = useState<ShownItem | null>(null);
  const open = useCallback((next: OpenDialog) => {
    setDeleted(null);
    setDeletedGroup(null);
    setMoved(null);
    setShownItem(null);
    setDialog(next);
  }, []);
  const close = () => {
    if (dialog && "auto" in dialog && dialog.auto) focusBanner.current = true;
    setDialog(null);
  };
  useLayoutEffect(() => {
    if (dialog || !focusBanner.current) return;
    focusBanner.current = false;
    // A decision made in the dialog may have ended its banner: then the next one, or what is left.
    focusBannerArea(banner.current, heading.current);
  }, [dialog]);
  const warnings = shownWarnings(snapshot, now);
  const danger = warnings.some((warning) => warning.kind === "suspect");
  const alerts = folderAlerts(warnings);

  const [handledLink, setHandledLink] = useState(0);
  if (link && link.at !== handledLink) {
    setHandledLink(link.at);
    const next = dialogForLink(link.link, warnings);
    if (next) setDialog(next);
  }

  // Global shortcuts, only while no dialog is open (dialogs keep their keys to themselves).
  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (dialog || event.defaultPrevented) return;
      const id = shortcutFor(event);
      if (!id) return;
      event.preventDefault();
      setDialog({ kind: id });
    };
    window.addEventListener("keydown", onKey);
    return () => {
      window.removeEventListener("keydown", onKey);
    };
  }, [dialog]);

  const [folderView, setFolderView] = useFolderView();
  const groups = useFolderGroups(snapshot.folders);
  const [query, setQuery] = useState("");
  // The state filter is not kept: a new window always starts with every folder in sight.
  const [stateFilter, setStateFilter] = useState<StateFilter>("all");
  const [sort, setSort] = useFolderSort();
  const tabsId = useId();
  const panelId = useId();
  const filterId = useId();
  const hasGroups = groups.groups.length > 0;
  const online = snapshot.sync.connection.kind === "online";
  // The folders of the tab that match the search; the filter and the sort work on these.
  const visible = visibleFolders(snapshot.folders, groups.groups, groups.tab, query);
  const showFilter = snapshot.folders.length >= FILTER_MIN_FOLDERS;
  // A filter whose bar is gone (folders removed) must not keep hiding folders.
  const filter = showFilter ? stateFilter : "all";
  const showColumns = folderView === "list" && snapshot.folders.length > 1;
  const collator = useMemo(
    () => new Intl.Collator(LOCALES[language], { numeric: true, sensitivity: "base" }),
    [language],
  );
  // The state of a row comes from the same look as its icon and its words (FolderList.tsx).
  const toneOf = (folder: Folder) => folderLook(folder, online, alerts.get(folder.id) ?? null).tone;
  const { counts, shown } = arrangeFolders(visible, {
    filter,
    // Cards have no columns to sort by: the grid keeps the list's own order.
    sort: showColumns ? sort : null,
    toneOf,
    compare: (a, b) => collator.compare(a, b),
  });
  const searching = query.trim() !== "";
  const showAllStates = () => {
    setStateFilter("all");
    // The button goes away with the empty line: the focus lands on "All" in the filter bar.
    requestAnimationFrame(() => {
      document.getElementById(filterElementId(filterId, "all"))?.focus();
    });
  };
  /** Moves the folders and says so in a line that can take it back. */
  const moveAndTell = (ids: readonly FolderId[], groupId: string | null) => {
    const before = groups.groups;
    groups.change(moveFolders(before, ids, groupId));
    const group = before.find((entry) => entry.id === groupId) ?? null;
    const first = snapshot.folders.find((folder) => folder.id === ids[0])?.name ?? "";
    setDeletedGroup(null);
    setMoved({ text: movedText(ids.length, first, group?.name ?? null, t), before });
  };
  const marks = useFolderSelection(
    shown.map((folder) => folder.id),
    hasGroups,
    (ids, tab) => {
      moveAndTell(ids, tab === ALL_TAB ? null : tab);
    },
  );
  const tabFolders = foldersOfTab(snapshot.folders, groups.groups, groups.tab);
  const narrowed = searching || filter !== "all";
  const folderCount = folderCountText(shown.length, tabFolders.length, narrowed, language, t);
  // Beside the count and of the same folders, so it always describes the list below it.
  const sizeText = folderSizeText(shown, tabFolders, narrowed, language, t);
  // With more than one folder marked, the count says how many, so a move holds no surprise.
  const count =
    folderCount !== null && marks.selected.size > 1
      ? `${folderCount} · ${t("main.marked", { count: marks.selected.size })}`
      : folderCount;
  const dragged = marks.drag?.ids ?? [];
  const dragLabel =
    dragged.length === 1
      ? (snapshot.folders.find((folder) => folder.id === dragged[0])?.name ?? "")
      : t("main.folderCount", { count: dragged.length });
  // A verb of the Explorer's context menu, once per arrival: the file's history, or the folder
  // in view and marked, with the focus on its row once it is drawn. While a dialog is open it
  // waits: it neither replaces the dialog nor pulls the focus out from under it, and once the
  // dialog is closed the newest request is handled.
  const [handledExplorer, setHandledExplorer] = useState(0);
  const [reveal, setReveal] = useState<{ readonly folderId: FolderId; readonly at: number } | null>(
    null,
  );
  if (explorer && explorer.at !== handledExplorer && dialog === null) {
    setHandledExplorer(explorer.at);
    const step = explorerStep(explorer.request, snapshot.folders, groups.groups, groups.tab);
    if (step?.kind === "dialog") open(step.dialog);
    if (step?.kind === "reveal") {
      if (step.tab !== null) groups.setTab(step.tab);
      setQuery("");
      setStateFilter("all");
      marks.actions.select(step.folderId, "plain");
      setDeleted(null);
      setDeletedGroup(null);
      setMoved(null);
      setShownItem(step.item);
      setReveal({ folderId: step.folderId, at: explorer.at });
    }
  }
  useEffect(() => {
    if (reveal) folderRowButton(reveal.folderId)?.focus();
  }, [reveal]);
  const backend = useBackend();
  const updates = useUpdates();
  const shortcut = (id: ShortcutId) => {
    const combo = SHORTCUTS.find((entry) => entry.id === id)?.combo;
    return combo ? { text: formatCombo(combo, t), aria: ariaCombo(combo) } : undefined;
  };
  const menuGroups: AppMenuGroup[] = [
    {
      id: "file",
      label: t("menu.file"),
      items: [
        {
          type: "action",
          id: "addFolder",
          label: t("main.addFolder"),
          run: () => {
            open({ kind: "addFolder" });
          },
        },
        {
          type: "action",
          id: "devices",
          label: t("main.devices"),
          shortcut: shortcut("devices"),
          run: () => {
            open({ kind: "devices" });
          },
        },
        {
          type: "action",
          id: "settings",
          label: t("main.settings"),
          shortcut: shortcut("settings"),
          run: () => {
            open({ kind: "settings" });
          },
        },
        { type: "separator", id: "quit-separator" },
        {
          type: "action",
          id: "quit",
          label: t("menu.quit", { app: t("app.name") }),
          run: () => {
            backend.quit().catch((error: unknown) => {
              console.error("Hangar Drive: quitting failed", error);
            });
          },
        },
      ],
    },
    {
      id: "view",
      label: t("menu.view"),
      items: [
        {
          type: "radio",
          id: "list",
          label: t("main.view.list"),
          checked: folderView === "list",
          run: () => {
            setFolderView("list");
          },
        },
        {
          type: "radio",
          id: "grid",
          label: t("main.view.grid"),
          checked: folderView === "grid",
          run: () => {
            setFolderView("grid");
          },
        },
        { type: "separator", id: "activity-separator" },
        {
          type: "action",
          id: "activity",
          label: t("main.activity"),
          run: () => {
            open({ kind: "activity" });
          },
        },
        {
          type: "action",
          id: "storage",
          label: t("storage.title"),
          run: () => {
            open({ kind: "storage" });
          },
        },
      ],
    },
    {
      id: "help",
      label: t("menu.help"),
      items: [
        {
          type: "action",
          id: "help",
          label: t("help.title"),
          shortcut: shortcut("help"),
          run: () => {
            open({ kind: "help" });
          },
        },
        // A build without an updater key offers no check; Settings says why.
        ...(updates.state.kind === "off"
          ? []
          : [
              {
                type: "action" as const,
                id: "checkUpdates",
                label: t("updater.check"),
                run: () => {
                  updates.check();
                  open({ kind: "update" });
                },
              },
            ]),
      ],
    },
  ];

  const storage = snapshot.storage;
  const showStorage =
    storage !== null && storage.quota > 0 && storage.used / storage.quota >= STORAGE_LINE_SHARE;

  return (
    <div className="window">
      <main className="main">
        <div className="column">
          <StatusHeading heading={heading} />
          <NotesPanel />
          <BannerArea
            open={open}
            focus={focus}
            heads={heads}
            region={banner}
            heading={heading}
            dialogOpen={dialog !== null}
          />
          <section className="section folders-section" aria-labelledby="folders-title">
            {/* Stays on top while the folders scroll, so the search, the tabs and "Add folder"
                are always at hand in a long list. */}
            <div className="folder-head">
              <div className="section-head">
                <h2 id="folders-title" className="section-title">
                  {t("main.folders")}
                </h2>
                {count !== null && (
                  <span className="section-meta">
                    <span className="section-count" role="status">
                      {count}
                    </span>
                    {/* Not in the live region: the size changes with every scanned file, and
                        a screen reader would read it out each time. */}
                    {sizeText !== null && (
                      <span className="section-size" title={sizeText}>
                        <span className="section-separator" aria-hidden="true">
                          ·
                        </span>
                        {sizeText}
                      </span>
                    )}
                  </span>
                )}
                {snapshot.folders.length > 0 && (
                  <div className="folder-tools">
                    <FolderSearch value={query} onChange={setQuery} />
                    {!hasGroups && (
                      <button
                        type="button"
                        className="tool-button"
                        aria-label={t("groups.new")}
                        title={t("groups.new")}
                        onClick={() => {
                          open({ kind: "groupName", groupId: null });
                        }}
                      >
                        <GroupAddIcon size={18} />
                      </button>
                    )}
                    <FolderViewSwitch view={folderView} onChange={setFolderView} />
                    <button
                      type="button"
                      className="tool-button add-button"
                      title={t("main.addFolder")}
                      onClick={() => {
                        open({ kind: "addFolder" });
                      }}
                    >
                      <PlusIcon size={18} />
                      <span className="add-button-text">{t("main.addFolder")}</span>
                    </button>
                  </div>
                )}
              </div>
              {snapshot.folders.length > 0 && hasGroups && (
                <GroupTabs
                  idBase={tabsId}
                  panelId={panelId}
                  groups={groups.groups}
                  tab={groups.tab}
                  onTab={groups.setTab}
                  dropTarget={marks.drag === null ? undefined : marks.drag.target}
                  onNew={() => {
                    open({ kind: "groupName", groupId: null });
                  }}
                  onRename={(group) => {
                    open({ kind: "groupName", groupId: group.id });
                  }}
                  onDelete={(group) => {
                    const before = groups.groups;
                    groups.change(deleteGroup(before, group.id));
                    groups.setTab(ALL_TAB);
                    setMoved(null);
                    setDeletedGroup({ group, before });
                  }}
                />
              )}
              {showFilter && (
                <StateFilterBar
                  idBase={filterId}
                  filter={filter}
                  counts={counts}
                  alertTone={needsYouTone(visible, toneOf)}
                  onChange={(chosen) => {
                    setStateFilter(nextFilter(filter, chosen));
                  }}
                />
              )}
              {showColumns && <ColumnHeads sort={sort} onSort={setSort} />}
            </div>
            {deletedGroup !== null && (
              <Feedback
                action={
                  <button
                    type="button"
                    className="link-button inline"
                    onClick={() => {
                      const { group, before } = deletedGroup;
                      groups.change(before);
                      groups.setTab(group.id);
                      setDeletedGroup(null);
                      // The button goes away with the line: the focus lands on the group again.
                      requestAnimationFrame(() => {
                        document.getElementById(tabElementId(tabsId, group.id))?.focus();
                      });
                    }}
                  >
                    {t("common.undo")}
                  </button>
                }
              >
                {t("groups.deleted", { group: deletedGroup.group.name })}
              </Feedback>
            )}
            {shownItem !== null && (
              <Feedback
                action={
                  shownItem.file ? (
                    <button
                      type="button"
                      className="link-button inline"
                      onClick={() => {
                        open({
                          kind: "restore",
                          folderId: shownItem.folderId,
                          tab: "versions",
                          path: shownItem.path,
                        });
                      }}
                    >
                      {t("explorer.menu.versions")}
                    </button>
                  ) : undefined
                }
              >
                {t("explorer.shown", { item: shownItem.item, folder: shownItem.folder })}
              </Feedback>
            )}
            {moved !== null && (
              <Feedback
                action={
                  <button
                    type="button"
                    className="link-button inline"
                    onClick={() => {
                      groups.change(moved.before);
                      setMoved(null);
                    }}
                  >
                    {t("common.undo")}
                  </button>
                }
              >
                {moved.text}
              </Feedback>
            )}
            {snapshot.folders.length === 0 ? (
              <div className="empty">
                <p className="empty-title">{t("main.empty.title")}</p>
                <p className="empty-body">{t("main.empty.body")}</p>
                <button
                  type="button"
                  className="button primary with-icon"
                  onClick={() => {
                    open({ kind: "addFolder" });
                  }}
                >
                  <PlusIcon size={18} />
                  {t("main.addFolder")}
                </button>
              </div>
            ) : (
              <div
                id={panelId}
                role={hasGroups ? "tabpanel" : undefined}
                aria-labelledby={hasGroups ? tabElementId(tabsId, groups.tab) : undefined}
              >
                {visible.length === 0 && (
                  <p className="list-empty">
                    {searching ? t("search.empty", { query: query.trim() }) : t("groups.empty")}
                  </p>
                )}
                {visible.length > 0 && shown.length === 0 && filter !== "all" && (
                  <div className="list-empty">
                    <p>{t(FILTER_EMPTY[filter])}</p>
                    <button type="button" className="link-button" onClick={showAllStates}>
                      {t("filter.showAll")}
                    </button>
                  </div>
                )}
                {shown.length > 0 && (
                  <FolderList
                    folders={shown}
                    view={folderView}
                    online={snapshot.sync.connection.kind === "online"}
                    open={open}
                    onDeleted={setDeleted}
                    hasGroups={hasGroups}
                    selected={marks.selected}
                    selection={marks.actions}
                    alerts={alerts}
                  />
                )}
              </div>
            )}
            {deleted !== null && (
              <Feedback>
                {`${t("folder.deleted.done", { folder: deleted })} ${t("folder.delete.body", {
                  days: snapshot.account?.retentionDays ?? 30,
                })}`}
              </Feedback>
            )}
          </section>
          {(showStorage || snapshot.notices.length > 0) && (
            <footer className="quiet-lines">
              {showStorage && (
                <p>
                  {t("main.storage", {
                    used: formatSize(language, storage.used),
                    quota: formatSize(language, storage.quota),
                  })}{" "}
                  <button
                    type="button"
                    className="link-button inline"
                    onClick={() => {
                      open({ kind: "storage" });
                    }}
                  >
                    {t("storage.open")}
                  </button>
                </p>
              )}
              {snapshot.notices.map((notice, index) => (
                // Two devices can each reach their budget: the kind alone is not unique.
                <p key={`${notice.kind}-${String(index)}`}>{noticeText(notice, t)}</p>
              ))}
            </footer>
          )}
        </div>
      </main>
      <header className="topbar">
        <div className="topbar-start">
          <AppMenu groups={menuGroups} label={t("main.menu")} />
          <Brand />
        </div>
        <div className="topbar-actions">
          <UpdateHint
            onShowFailure={() => {
              open({ kind: "update" });
            }}
          />
          <StatusHeader danger={danger} />
          <TrafficBar />
        </div>
      </header>
      {marks.drag !== null && (
        <DragGhost point={marks.drag.point} label={dragLabel} target={marks.drag.target} />
      )}
      {dialog && (
        <DialogHost
          dialog={dialog}
          open={open}
          onClose={close}
          groups={groups}
          onMoveFolders={moveAndTell}
        />
      )}
    </div>
  );
}

function DialogHost({
  dialog,
  open,
  onClose,
  groups,
  onMoveFolders,
}: {
  readonly dialog: OpenDialog;
  readonly open: (dialog: OpenDialog) => void;
  readonly onClose: () => void;
  readonly groups: FolderGroups;
  readonly onMoveFolders: (ids: readonly FolderId[], groupId: string | null) => void;
}) {
  switch (dialog.kind) {
    case "groupName": {
      const group = groups.groups.find((entry) => entry.id === dialog.groupId) ?? null;
      return (
        <GroupNameDialog
          groups={groups.groups}
          group={group}
          onSubmit={(name) => {
            if (group) {
              groups.change(renameGroup(groups.groups, group.id, name));
              return;
            }
            const id = newGroupId();
            groups.change(addGroup(groups.groups, id, name));
            groups.setTab(id);
          }}
          onClose={onClose}
        />
      );
    }
    case "moveToGroup":
      return (
        <MoveToGroupDialog
          folderIds={dialog.folderIds}
          name={dialog.name}
          groups={groups.groups}
          onMove={(groupId) => {
            onMoveFolders(dialog.folderIds, groupId);
          }}
          onClose={onClose}
        />
      );
    case "devices":
      return <DevicesDialog onClose={onClose} />;
    case "activity":
      return <ActivityDialog open={open} onClose={onClose} />;
    case "storage":
      return <StorageDialog open={open} onClose={onClose} />;
    case "settings":
      return <SettingsDialog onClose={onClose} />;
    case "help":
      return <HelpDialog onClose={onClose} />;
    case "update":
      return <UpdateDialog onClose={onClose} />;
    case "restore":
      return (
        <RestoreDialog
          folderId={dialog.folderId}
          tab={dialog.tab}
          entryId={dialog.entryId}
          path={dialog.path}
          beforeDevice={dialog.beforeDevice}
          onClose={onClose}
        />
      );
    case "conflicts":
      return <ConflictsDialog onClose={onClose} />;
    case "names":
      return <NamesDialog onClose={onClose} />;
    case "massDelete":
      return <MassDeleteDialog warning={dialog.warning} onClose={onClose} />;
    case "removedHeads":
      return <RemovedHeadsDialog warning={dialog.warning} open={open} onClose={onClose} />;
    case "linkNotNeeded":
      return <LinkNotNeededDialog onClose={onClose} />;
    case "stopFolder":
      return <StopFolderDialog folder={dialog.folder} onClose={onClose} />;

    case "folderNumber":
      return <FolderNumberDialog folder={dialog.folder} onClose={onClose} />;
    case "notSynced":
      return <NotSyncedDialog folder={dialog.folder} onClose={onClose} />;
    case "excluded":
      return <ExcludedDialog folder={dialog.folder} onClose={onClose} />;
    case "generated":
      return <GeneratedDialog warning={dialog.warning} onClose={onClose} />;
    case "addFolder":
      return <AddFolderDialog onClose={onClose} />;
    case "serverScan":
      return <ServerScanDialog initialLink={dialog.link} onClose={onClose} />;
    case "serverCompare":
      return <ServerCompareDialog onClose={onClose} />;
    case "reanchor":
      return (
        <ReanchorDialog
          folderId={dialog.folderId}
          folderName={dialog.folderName}
          onClose={onClose}
        />
      );
    case "suspect":
      return <SuspectDialog warning={dialog.warning} open={open} onClose={onClose} />;
    case "suspicious":
      return <SuspiciousDialog warning={dialog.warning} open={open} onClose={onClose} />;
    case "notMe":
      return <NotMeDialog onClose={onClose} />;
    case "renewRecovery":
      return <RenewRecoveryDialog from={dialog.from} onClose={onClose} />;
    case "repair":
      return <RepairDialog initialLink={dialog.link} onClose={onClose} />;
  }
}

/**
 * A new recovery code from a banner: the same steps as "Create new" in Devices. An account
 * without a valid code (banner `noRecoveryCode`) gets an intro that says why; the banner
 * `renewKey` and the reminder of the recovery sheet keep the one of Devices, since the new code
 * replaces another one.
 */
function RenewRecoveryDialog({
  from,
  onClose,
}: {
  readonly from: Extract<OpenDialog, { kind: "renewRecovery" }>["from"];
  readonly onClose: () => void;
}) {
  const t = useT();
  const backend = useBackend();
  const [list] = useLoad(() => backend.listDevices(), [backend]);
  return (
    <RenewDialog
      intro={from === "noRecoveryCode" ? t("noRecoveryCode.intro") : undefined}
      deviceName={
        list.status === "ready"
          ? list.data.devices.find((device) => device.isThis)?.name
          : undefined
      }
      onDone={() => undefined}
      onClose={onClose}
    />
  );
}

/** "Pair again" after this device was removed or refused (UX 8.8): the pairing of 4.3. */
function RepairDialog({
  initialLink,
  onClose,
}: {
  readonly initialLink: string | undefined;
  readonly onClose: () => void;
}) {
  return (
    <Dialog labelledBy="repair-title" size="large" onClose={onClose} closeOnOutside={false}>
      <PairFlow
        titleId="repair-title"
        initialLink={initialLink ?? ""}
        onBack={onClose}
        // The new state arrives as a snapshot event; the answer of a request here was dropped.
        onDone={onClose}
      />
    </Dialog>
  );
}

/** A link opened on a device that is already set up: say so, nothing happens (UX 4). */
function LinkNotNeededDialog({ onClose }: { readonly onClose: () => void }) {
  const t = useT();
  const titleId = useId();
  return (
    <Dialog labelledBy={titleId} onClose={onClose}>
      <h2 id={titleId} className="dialog-title">
        {t("link.notNeeded.title")}
      </h2>
      <p className="dialog-body">{t("link.notNeeded.body")}</p>
      <div className="dialog-actions">
        <button type="button" className="button primary" data-autofocus onClick={onClose}>
          {t("common.close")}
        </button>
      </div>
    </Dialog>
  );
}
