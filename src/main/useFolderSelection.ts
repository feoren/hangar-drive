// The marks of the folder list and the drag onto a group tab, as one hook for the main window. The
// rules live in selection.ts and folderDrag.ts; this keeps the state and hands the rows actions
// that stay the same object for the window's life, so a mark redraws only the rows it changes.

import { useEffect, useMemo, useRef, useState } from "react";

import type { FolderId } from "../backend/types";
import { useFolderDrag, type FolderDragState } from "./folderDrag";
import type { SelectionActions } from "./FolderList";
import { actedOn, clickSelection, EMPTY_SELECTION, keepShown } from "./selection";

export interface FolderSelection {
  /** The marked folders among those shown. */
  readonly selected: ReadonlySet<FolderId>;
  readonly actions: SelectionActions;
  readonly drag: FolderDragState | null;
}

/**
 * `shown` are the folders the list shows, in its order; `onDrop` moves dragged folders to a tab.
 * Without `dragging` (no groups yet, so no tab to drop on) a press never starts a drag.
 */
export function useFolderSelection(
  shown: readonly FolderId[],
  dragging: boolean,
  onDrop: (ids: readonly FolderId[], tab: string) => void,
): FolderSelection {
  const [raw, setRaw] = useState(EMPTY_SELECTION);
  // Marks of folders out of sight (another tab, a search) drop out for good, so no action takes
  // them along and they do not come back marked when the search is cleared or the tab returns.
  const selection = keepShown(raw, shown);
  if (selection !== raw) setRaw(selection);
  const latest = useRef({ selection, shown });
  useEffect(() => {
    latest.current = { selection, shown };
  });
  const { drag, press, consumeClick } = useFolderDrag((ids, tab) => {
    onDrop(ids, tab);
    setRaw(EMPTY_SELECTION);
  });

  const withDrag = useMemo<SelectionActions["press"]>(
    () =>
      dragging
        ? (event, id) => {
            press(event, () => {
              const { selection: now, shown: order } = latest.current;
              // Dragging a folder that is not marked carries it alone and marks it, as in Explorer.
              if (!now.ids.has(id)) setRaw(clickSelection(now, order, id, "plain"));
              return actedOn(now, order, id);
            });
          }
        : null,
    [dragging, press],
  );

  const actions = useMemo<SelectionActions>(
    () => ({
      select: (id, kind) => {
        const { selection: now, shown: order } = latest.current;
        setRaw(clickSelection(now, order, id, kind));
      },
      clear: () => {
        setRaw(EMPTY_SELECTION);
      },
      actedOn: (id) => {
        const { selection: now, shown: order } = latest.current;
        return actedOn(now, order, id);
      },
      press: withDrag,
      consumeClick,
    }),
    [withDrag, consumeClick],
  );

  return { selected: selection.ids, actions, drag };
}
