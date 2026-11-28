import { describe, expect, it } from "vitest";

import { fitIntoWindow } from "./fitWindow";

const box = (left: number, top: number, width = 200, height = 100) => ({
  left,
  top,
  width,
  height,
});

describe("fitIntoWindow", () => {
  it("leaves a panel that fits where it is", () => {
    expect(fitIntoWindow(box(100, 100), 800, 600)).toEqual({ dx: 0, dy: 0 });
  });

  it("moves a panel over the right and the bottom edge back in", () => {
    expect(fitIntoWindow(box(700, 550), 800, 600)).toEqual({ dx: -108, dy: -58 });
  });

  it("moves a panel over the left and the top edge back in", () => {
    expect(fitIntoWindow(box(-50, -20), 800, 600)).toEqual({ dx: 58, dy: 28 });
  });

  it("keeps the start in sight when the panel is larger than the window", () => {
    expect(fitIntoWindow(box(100, 0, 900, 700), 800, 600)).toEqual({ dx: -92, dy: 8 });
  });

  it("opens a submenu to the left of its parent when the right has no room", () => {
    // Parent from 400 to 612, submenu at 614 with 200 px: mirrored it starts at 400 - 202 = 198.
    expect(fitIntoWindow(box(614, 50), 800, 600, 416)).toEqual({ dx: -416, dy: 0 });
  });

  it("only shifts a submenu when the left has no room either", () => {
    expect(fitIntoWindow(box(614, 50), 800, 600, 700)).toEqual({ dx: -22, dy: 0 });
  });
});
