import { describe, expect, it } from "vitest";

import {
  actedOn,
  clickKind,
  clickSelection,
  EMPTY_SELECTION,
  keepShown,
  type Selection,
} from "./selection";

const order = ["a", "b", "c", "d", "e"];
const marked = (selection: Selection) => [...selection.ids].sort();

describe("folder selection", () => {
  it("tells the click kinds apart, Shift before Ctrl", () => {
    expect(clickKind({ ctrlKey: false, metaKey: false, shiftKey: false })).toBe("plain");
    expect(clickKind({ ctrlKey: true, metaKey: false, shiftKey: false })).toBe("toggle");
    expect(clickKind({ ctrlKey: false, metaKey: true, shiftKey: false })).toBe("toggle");
    expect(clickKind({ ctrlKey: true, metaKey: false, shiftKey: true })).toBe("range");
  });

  it("marks only the clicked folder on a plain click", () => {
    const one = clickSelection(EMPTY_SELECTION, order, "b", "toggle");
    const plain = clickSelection(one, order, "d", "plain");
    expect(marked(plain)).toEqual(["d"]);
    expect(plain.anchor).toBe("d");
  });

  it("adds and removes folders with Ctrl+click", () => {
    let selection = clickSelection(EMPTY_SELECTION, order, "a", "plain");
    selection = clickSelection(selection, order, "c", "toggle");
    expect(marked(selection)).toEqual(["a", "c"]);
    selection = clickSelection(selection, order, "a", "toggle");
    expect(marked(selection)).toEqual(["c"]);
  });

  it("marks the run from the anchor with Shift+click, in both directions", () => {
    const start = clickSelection(EMPTY_SELECTION, order, "b", "plain");
    expect(marked(clickSelection(start, order, "d", "range"))).toEqual(["b", "c", "d"]);
    const back = clickSelection(start, order, "a", "range");
    expect(marked(back)).toEqual(["a", "b"]);
    // The anchor stays, so a second Shift+click moves the run's far end.
    expect(marked(clickSelection(back, order, "c", "range"))).toEqual(["b", "c"]);
  });

  it("treats Shift+click without an anchor in sight as a plain click", () => {
    expect(marked(clickSelection(EMPTY_SELECTION, order, "c", "range"))).toEqual(["c"]);
    const gone = { ids: new Set(["x"]), anchor: "x" };
    expect(marked(clickSelection(gone, order, "c", "range"))).toEqual(["c"]);
  });

  it("drops marks of folders out of sight and keeps the object when nothing changed", () => {
    const selection = { ids: new Set(["a", "c"]), anchor: "c" };
    expect(keepShown(selection, order)).toBe(selection);
    const kept = keepShown(selection, ["a", "b"]);
    expect(marked(kept)).toEqual(["a"]);
    expect(kept.anchor).toBeNull();
  });

  it("acts on every marked folder when the row is marked, else on the row alone", () => {
    const selection = { ids: new Set(["d", "b"]), anchor: "b" };
    expect(actedOn(selection, order, "d")).toEqual(["b", "d"]);
    expect(actedOn(selection, order, "a")).toEqual(["a"]);
  });
});
