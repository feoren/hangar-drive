// What the main window does for a verb of the Explorer's context menu (Windows): "Show in Hangar
// Drive" brings the folder into view and marks it, and names the item inside it; "Earlier
// versions" opens the file's history. Pure, so the rule is tested without a DOM. The shell has
// checked the item already; a folder the window does not know (removed meanwhile) does nothing.

import type { ExplorerRequest, Folder, FolderGroup, FolderId } from "../backend/types";
import { ALL_TAB, foldersOfTab } from "./groupRules";
import type { OpenDialog } from "./openDialog";

/** The line under the folder head that names the item the Explorer asked for. */
export interface ShownItem {
  readonly folderId: FolderId;
  readonly folder: string;
  /** The item's own name, the last part of its path. */
  readonly item: string;
  readonly path: string;
  /** A file has a history to open from the line. */
  readonly file: boolean;
}

export type ExplorerStep =
  | { readonly kind: "dialog"; readonly dialog: OpenDialog }
  | {
      readonly kind: "reveal";
      readonly folderId: FolderId;
      /** The tab to switch to, or null when the current one shows the folder. */
      readonly tab: string | null;
      readonly item: ShownItem | null;
    };

/** The step for `request`, with the folders, the groups and the tab on screen; null to do nothing. */
export function explorerStep(
  request: ExplorerRequest,
  folders: readonly Folder[],
  groups: readonly FolderGroup[],
  tab: string,
): ExplorerStep | null {
  const folder = folders.find((entry) => entry.id === request.folderId);
  if (!folder) return null;
  if (request.kind === "versions") {
    return {
      kind: "dialog",
      dialog: { kind: "restore", folderId: folder.id, tab: "versions", path: request.path },
    };
  }
  const inTab = foldersOfTab(folders, groups, tab).some((entry) => entry.id === folder.id);
  const { path } = request;
  return {
    kind: "reveal",
    folderId: folder.id,
    tab: inTab ? null : ALL_TAB,
    item:
      path === null
        ? null
        : {
            folderId: folder.id,
            folder: folder.name,
            item: path.split("/").pop() ?? path,
            path,
            file: request.file,
          },
  };
}

/** The row button of a folder in the list (`data-folder-id` in FolderList.tsx). */
export function folderRowButton(folderId: FolderId): HTMLElement | null {
  for (const element of document.querySelectorAll<HTMLElement>("[data-folder-id]")) {
    if (element.dataset.folderId === folderId) return element;
  }
  return null;
}
