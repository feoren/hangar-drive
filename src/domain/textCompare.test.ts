// Security review N2 of the comparison: invisible characters become visible codes, and "the same
// text" is said only for the same bytes.

import { describe, expect, it } from "vitest";

import { codeOf, hasInvisible, isInvisible, pieces, withoutBom } from "./invisible";
import { compareTexts } from "./textCompare";

describe("invisible characters", () => {
  it("are the controls, zero-width and directional characters, and a BOM inside", () => {
    for (const code of [
      0x00, 0x08, 0x0a, 0x0d, 0x1b, 0x1f, 0x7f, 0x85, 0x9f, 0x200b, 0x200d, 0x200f, 0x202a, 0x202e,
      0x2060, 0x2066, 0x2069, 0xfeff, 0xad, 0x34f, 0x61c, 0x180e, 0x2028, 0x2029, 0xfff9, 0xfffa,
      0xfffb, 0xe0000, 0xe0001, 0xe0041, 0xe007f,
    ]) {
      expect(isInvisible(code), codeOf(code)).toBe(true);
    }
    for (const code of [
      0x09, 0x20, 0x41, 0xa0, 0xac, 0xae, 0xe9, 0x34e, 0x350, 0x61b, 0x61d, 0x180d, 0x180f, 0x200a,
      0x2010, 0x2027, 0x202f, 0x206a, 0xfff8, 0xfffc, 0xfffd, 0xdffff, 0xe0080, 0xe0100, 0x1f600,
    ]) {
      expect(isInvisible(code), codeOf(code)).toBe(false);
    }
  });

  it("show a tag character (two UTF-16 units) as one code", () => {
    // "A" and "B" hidden as tag characters, as text that a reader never sees.
    const hidden = String.fromCodePoint(0x41, 0xe0041, 0xe0042, 0x42);
    expect(hidden.length).toBe(6);
    expect(pieces(hidden)).toEqual([
      { kind: "text", text: "A" },
      { kind: "invisible", code: "U+E0041" },
      { kind: "invisible", code: "U+E0042" },
      { kind: "text", text: "B" },
    ]);
    expect(hasInvisible(String.fromCodePoint(0x78, 0xad, 0x79))).toBe(true);
    expect(hasInvisible(String.fromCodePoint(0x1f600))).toBe(false);
  });

  it("are cut out of a line as their codes", () => {
    expect(pieces("price \u202E021")).toEqual([
      { kind: "text", text: "price " },
      { kind: "invisible", code: "U+202E" },
      { kind: "text", text: "021" },
    ]);
    expect(pieces("a\u0000\u200Bb")).toEqual([
      { kind: "text", text: "a" },
      { kind: "invisible", code: "U+0000" },
      { kind: "invisible", code: "U+200B" },
      { kind: "text", text: "b" },
    ]);
    expect(pieces("tab\tstays 😀")).toEqual([{ kind: "text", text: "tab\tstays 😀" }]);
    expect(pieces("")).toEqual([]);
    expect(hasInvisible("plain")).toBe(false);
    expect(hasInvisible("lone\rreturn")).toBe(true);
    expect(withoutBom("\u{feff}x\u{feff}")).toBe("x\u{feff}");
  });
});

describe("what the comparison says about two texts", () => {
  it("calls texts the same only when they are the same bytes", () => {
    const same = compareTexts("a\r\nb\r\n", "a\r\nb\r\n");
    expect(same).toMatchObject({
      same: true,
      bomDiffers: false,
      lineEndsDiffer: false,
      difference: "none",
    });
    expect(same.diff.changed).toBe(0);
    expect(compareTexts("a\n", "b\n").difference).toBe("lines");
  });

  it("names a difference only in line ends", () => {
    expect(compareTexts("a\nb\n", "a\r\nb\r\n")).toMatchObject({
      same: false,
      bomDiffers: false,
      lineEndsDiffer: true,
      difference: "lineEnds",
    });
    // A missing final line end is one too.
    expect(compareTexts("a\nb\n", "a\nb")).toMatchObject({
      same: false,
      lineEndsDiffer: true,
      difference: "lineEnds",
    });
  });

  it("names a difference only in the byte order mark", () => {
    const bom = compareTexts("\u{feff}a\nb\n", "a\nb\n");
    expect(bom).toMatchObject({
      same: false,
      bomDiffers: true,
      lineEndsDiffer: false,
      difference: "bom",
    });
    expect(bom.diff.changed).toBe(0);
    expect(bom.diff.rows[0]?.left?.text).toBe("a");
    // Both at once are one difference, not two that each claim to be the only one.
    expect(compareTexts("\u{feff}a\n", "a\r\n")).toMatchObject({
      bomDiffers: true,
      lineEndsDiffer: true,
      difference: "bomAndLineEnds",
    });
    // Lines that differ come first, whatever else differs too.
    expect(compareTexts("\u{feff}a\r\n", "b\n").difference).toBe("lines");
  });

  it("counts a line that differs only in an invisible character, and says so", () => {
    const hidden = compareTexts("total 120\n", "total \u202E021\n");
    expect(hidden.diff.changed).toBe(1);
    expect(hidden.invisible).toBe(true);
    expect(hidden.lineEndsDiffer).toBe(false);
    expect(compareTexts("a\n", "b\n").invisible).toBe(false);
  });
});
