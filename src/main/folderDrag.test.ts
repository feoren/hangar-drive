// @vitest-environment happy-dom

import { describe, expect, it } from "vitest";

import { DRAG_THRESHOLD, dragStarted, dropTabOf } from "./folderDrag";

describe("folder drag", () => {
  it("starts only once the pointer moved past the threshold", () => {
    const start = { x: 100, y: 100 };
    expect(dragStarted(start, { x: 103, y: 104 })).toBe(false);
    expect(dragStarted(start, { x: 100 + DRAG_THRESHOLD, y: 100 })).toBe(true);
    expect(dragStarted(start, { x: 96, y: 95 })).toBe(true);
  });

  it("finds the tab that takes a drop from any element inside it", () => {
    const tab = document.createElement("div");
    tab.dataset.dropTab = "g1";
    const inside = document.createElement("span");
    tab.append(inside);
    const outside = document.createElement("p");
    document.body.append(tab, outside);
    expect(dropTabOf(inside)).toBe("g1");
    expect(dropTabOf(outside)).toBeNull();
    expect(dropTabOf(null)).toBeNull();
    document.body.replaceChildren();
  });
});
