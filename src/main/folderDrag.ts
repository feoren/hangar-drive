// Dragging folders onto a group tab with the mouse. Built on pointer events rather than HTML drag
// and drop: the web view's own file drop handling can take over HTML drag events on Windows, and
// pointer events give the same feel without depending on it. A drag starts once the pointer moved
// a few pixels with the button held, so a click stays a click; Escape cancels it. A tab takes a
// drop through its `data-drop-tab` attribute ("all" means out of every group).

import { useCallback, useEffect, useRef, useState } from "react";

import type { FolderId } from "../backend/types";

/** Pixels the pointer moves with the button held before a press becomes a drag. */
export const DRAG_THRESHOLD = 6;

export interface Point {
  readonly x: number;
  readonly y: number;
}

/** Whether the pointer moved far enough from where it was pressed to start a drag. */
export function dragStarted(start: Point, now: Point, threshold = DRAG_THRESHOLD): boolean {
  return Math.hypot(now.x - start.x, now.y - start.y) >= threshold;
}

/** The tab under an element that takes a drop, or null. */
export function dropTabOf(element: Element | null): string | null {
  return element?.closest<HTMLElement>("[data-drop-tab]")?.dataset.dropTab ?? null;
}

export interface FolderDragState {
  readonly ids: readonly FolderId[];
  readonly point: Point;
  /** The tab under the pointer that would take the drop, or null. */
  readonly target: string | null;
}

export interface FolderDrag {
  /** The drag in progress, for the ghost and the highlighted tab; null otherwise. */
  readonly drag: FolderDragState | null;
  /** A row was pressed: `ids` are the folders a drag from it would carry. */
  readonly press: (event: React.PointerEvent, ids: () => readonly FolderId[]) => void;
  /** True once after a drag ended, so the click that follows the release is ignored. */
  readonly consumeClick: () => boolean;
}

export function useFolderDrag(onDrop: (ids: readonly FolderId[], tab: string) => void): FolderDrag {
  const [drag, setDrag] = useState<FolderDragState | null>(null);
  const dropped = useRef(false);
  const stop = useRef<(() => void) | null>(null);
  const latestDrop = useRef(onDrop);
  useEffect(() => {
    latestDrop.current = onDrop;
  });
  useEffect(
    () => () => {
      stop.current?.();
    },
    [],
  );

  const press = useCallback((event: React.PointerEvent, ids: () => readonly FolderId[]) => {
    // The main button of a mouse or pen only; a finger scrolls the list.
    if (event.button !== 0 || event.pointerType === "touch") return;
    stop.current?.();
    dropped.current = false;
    const start = { x: event.clientX, y: event.clientY };
    let carried: readonly FolderId[] | null = null;
    let target: string | null = null;

    const end = () => {
      window.removeEventListener("pointermove", onMove);
      window.removeEventListener("pointerup", onUp);
      window.removeEventListener("pointercancel", end);
      window.removeEventListener("keydown", onKey, true);
      window.removeEventListener("blur", end);
      stop.current = null;
      if (carried !== null) dropped.current = true;
      setDrag(null);
    };
    const onMove = (move: PointerEvent) => {
      const point = { x: move.clientX, y: move.clientY };
      if (carried === null) {
        if (!dragStarted(start, point)) return;
        carried = ids();
      }
      target = dropTabOf(document.elementFromPoint(point.x, point.y));
      setDrag({ ids: carried, point, target });
    };
    const onUp = () => {
      const ids = carried;
      const tab = target;
      end();
      if (ids !== null && tab !== null) latestDrop.current(ids, tab);
    };
    const onKey = (key: KeyboardEvent) => {
      if (key.key !== "Escape" || carried === null) return;
      key.preventDefault();
      key.stopPropagation();
      end();
    };
    window.addEventListener("pointermove", onMove);
    window.addEventListener("pointerup", onUp);
    window.addEventListener("pointercancel", end);
    window.addEventListener("keydown", onKey, true);
    window.addEventListener("blur", end);
    stop.current = end;
  }, []);

  const consumeClick = useCallback(() => {
    const was = dropped.current;
    dropped.current = false;
    return was;
  }, []);

  return { drag, press, consumeClick };
}
