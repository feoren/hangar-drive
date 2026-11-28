// Keeps a floating panel (row menu, main menu and its submenus, status panel) inside the window.
// A web view cannot draw past its own window, so a panel that would reach over the edge is moved
// back in instead of being cut off. A submenu that has no room on the right opens to the left of
// its parent instead, so it does not cover the entries it came from.

import { useLayoutEffect, type RefObject } from "react";

export interface Box {
  readonly left: number;
  readonly top: number;
  readonly width: number;
  readonly height: number;
}

export interface Shift {
  readonly dx: number;
  readonly dy: number;
}

/** Room left free between a panel and the window's edge. */
export const WINDOW_MARGIN = 8;

/** Moves one axis into [margin, size - margin]; the start wins when the panel is larger. */
function fitAxis(start: number, length: number, size: number, margin: number): number {
  const end = start + length;
  if (end > size - margin) {
    return Math.max(margin, size - margin - length) - start;
  }
  if (start < margin) return margin - start;
  return 0;
}

/**
 * The shift that brings `box` into a window of `width` x `height`. `flip` is the distance to the
 * mirrored place on the other side of the parent (a submenu): taken when the panel overflows on
 * the right and fits there.
 */
export function fitIntoWindow(
  box: Box,
  width: number,
  height: number,
  flip = 0,
  margin = WINDOW_MARGIN,
): Shift {
  let left = box.left;
  if (flip > 0 && left + box.width > width - margin && left - flip >= margin) {
    left -= flip;
  }
  const dx = left - box.left + fitAxis(left, box.width, width, margin);
  const dy = fitAxis(box.top, box.height, height, margin);
  return { dx, dy };
}

/**
 * Moves the element in `ref` into the window after each layout while `active`, through the CSS
 * `translate` property, which leaves `transform` to the opening animation. `flipFrom` is the
 * parent panel of a submenu.
 */
export function useFitWindow(
  ref: RefObject<HTMLElement | null>,
  active: boolean,
  flipFrom?: RefObject<HTMLElement | null>,
): void {
  useLayoutEffect(() => {
    const element = ref.current;
    if (!active || !element) return;
    element.style.translate = "";
    const rect = element.getBoundingClientRect();
    const parent = flipFrom?.current?.getBoundingClientRect();
    // The mirrored place starts the same 2 px gap left of the parent as it now sits right of it.
    const flip = parent ? rect.left - parent.left + rect.width + 2 : 0;
    const { dx, dy } = fitIntoWindow(
      { left: rect.left, top: rect.top, width: rect.width, height: rect.height },
      window.innerWidth,
      window.innerHeight,
      flip,
    );
    if (dx !== 0 || dy !== 0) element.style.translate = `${String(dx)}px ${String(dy)}px`;
  });
}
