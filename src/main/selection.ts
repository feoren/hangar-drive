// The marked folders of the main window, as in Explorer: a click marks one, Ctrl+click adds or
// removes one, Shift+click marks the run from the last plain click, Space toggles the focused row
// and Escape clears. Pure, so the rules are tested without a DOM; the list only calls these. The
// marks belong to this window and are never saved.

import type { FolderId } from "../backend/types";

export interface Selection {
  readonly ids: ReadonlySet<FolderId>;
  /** Where a Shift+click run starts: the last folder clicked without Shift. */
  readonly anchor: FolderId | null;
}

export const EMPTY_SELECTION: Selection = { ids: new Set(), anchor: null };

/** How a row was clicked: plain, with Ctrl (or Cmd) or with Shift. */
export type ClickKind = "plain" | "toggle" | "range";

export function clickKind(event: {
  readonly ctrlKey: boolean;
  readonly metaKey: boolean;
  readonly shiftKey: boolean;
}): ClickKind {
  if (event.shiftKey) return "range";
  if (event.ctrlKey || event.metaKey) return "toggle";
  return "plain";
}

/** The marks after a click on `id`; `order` is the list as shown. */
export function clickSelection(
  selection: Selection,
  order: readonly FolderId[],
  id: FolderId,
  kind: ClickKind,
): Selection {
  switch (kind) {
    case "plain":
      return { ids: new Set([id]), anchor: id };
    case "toggle": {
      const ids = new Set(selection.ids);
      if (ids.has(id)) ids.delete(id);
      else ids.add(id);
      return { ids, anchor: id };
    }
    case "range": {
      const from = selection.anchor === null ? -1 : order.indexOf(selection.anchor);
      const to = order.indexOf(id);
      if (from === -1 || to === -1) return { ids: new Set([id]), anchor: id };
      const [start, end] = from <= to ? [from, to] : [to, from];
      return { ids: new Set(order.slice(start, end + 1)), anchor: selection.anchor };
    }
  }
}

/**
 * The marks without folders the list no longer shows (another tab, a search, a deleted folder):
 * a move never takes along a folder out of sight. The same object when nothing changed.
 */
export function keepShown(selection: Selection, shown: readonly FolderId[]): Selection {
  const visible = new Set(shown);
  const gone = [...selection.ids].some((id) => !visible.has(id));
  const anchorGone = selection.anchor !== null && !visible.has(selection.anchor);
  if (!gone && !anchorGone) return selection;
  return {
    ids: new Set([...selection.ids].filter((id) => visible.has(id))),
    anchor: anchorGone ? null : selection.anchor,
  };
}

/**
 * The folders an action on `id` applies to: all marked folders when `id` is one of them, else only
 * `id`, as a drag or a row menu in Explorer does. In the order of the list.
 */
export function actedOn(
  selection: Selection,
  order: readonly FolderId[],
  id: FolderId,
): readonly FolderId[] {
  if (!selection.ids.has(id)) return [id];
  return order.filter((entry) => selection.ids.has(entry));
}
