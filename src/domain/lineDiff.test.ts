import { describe, expect, it } from "vitest";

import { lineDiff, splitLines, type DiffRow } from "./lineDiff";

/** The rows as "left | right" with "!" for a row that differs and "·" for a missing side. */
function shown(rows: readonly DiffRow[]): string[] {
  return rows.map(
    (row) => `${row.same ? " " : "!"}${row.left?.text ?? "·"} | ${row.right?.text ?? "·"}`,
  );
}

describe("splitLines", () => {
  it("splits on LF and CRLF without an extra line at the end", () => {
    expect(splitLines("")).toEqual([]);
    expect(splitLines("one")).toEqual(["one"]);
    expect(splitLines("one\ntwo\n")).toEqual(["one", "two"]);
    expect(splitLines("one\r\ntwo\r\n")).toEqual(["one", "two"]);
    expect(splitLines("one\n\n")).toEqual(["one", ""]);
    expect(splitLines("\n")).toEqual([""]);
  });
});

describe("lineDiff", () => {
  it("finds no difference in equal texts, also across line endings", () => {
    const diff = lineDiff("a\nb\n", "a\r\nb\r\n");
    expect(diff.changed).toBe(0);
    expect(shown(diff.rows)).toEqual([" a | a", " b | b"]);
    expect(lineDiff("", "").rows).toEqual([]);
  });

  it("pairs a changed line with its counterpart", () => {
    const diff = lineDiff("a\nb\nc\n", "a\nB\nc\n");
    expect(shown(diff.rows)).toEqual([" a | a", "!b | B", " c | c"]);
    expect(diff.changed).toBe(1);
  });

  it("shows a line only one side has against a gap", () => {
    expect(shown(lineDiff("a\nc\n", "a\nb\nc\n").rows)).toEqual([" a | a", "!· | b", " c | c"]);
    expect(shown(lineDiff("a\nb\nc\n", "a\nc\n").rows)).toEqual([" a | a", "!b | ·", " c | c"]);
    expect(shown(lineDiff("", "new\n").rows)).toEqual(["!· | new"]);
  });

  it("keeps the line numbers of each side", () => {
    const rows = lineDiff("x\na\n", "a\ny\nz\n").rows;
    expect(rows.map((row) => [row.left?.number ?? null, row.right?.number ?? null])).toEqual([
      [1, null],
      [2, 1],
      [null, 2],
      [null, 3],
    ]);
  });

  it("finds the shortest script between two edited texts", () => {
    const original = "Freitag\n- Flug\n- Hotel 14 Uhr\nSamstag\n- Tram\n- Markt\n- Aussicht\n";
    const other = "Freitag\n- Flug\n- Hotel 15 Uhr\nSamstag\n- Tram\n- Aussicht\n- Essen\n";
    const diff = lineDiff(original, other);
    expect(shown(diff.rows)).toEqual([
      " Freitag | Freitag",
      " - Flug | - Flug",
      "!- Hotel 14 Uhr | - Hotel 15 Uhr",
      " Samstag | Samstag",
      " - Tram | - Tram",
      "!- Markt | ·",
      " - Aussicht | - Aussicht",
      "!· | - Essen",
    ]);
    expect(diff.changed).toBe(3);
  });

  it("calls the rest changed once the bound of differences is passed", () => {
    const left = ["same", "a", "b", "c", "end"].join("\n");
    const right = ["same", "x", "y", "end"].join("\n");
    // Five single line edits are needed; a bound of two gives up and pairs the middle.
    expect(shown(lineDiff(left, right, 2).rows)).toEqual([
      " same | same",
      "!a | x",
      "!b | y",
      "!c | ·",
      " end | end",
    ]);
    expect(lineDiff(left, right).changed).toBe(3);
  });

  it("stays fast for the largest texts the backend sends", () => {
    const lines = Array.from({ length: 10_000 }, (_, index) => `line ${String(index)}`);
    const edited = [...lines];
    for (let index = 0; index < 10_000; index += 500) edited[index] = `changed ${String(index)}`;
    const started = performance.now();
    const diff = lineDiff(lines.join("\n"), edited.join("\n"));
    expect(diff.changed).toBe(20);
    // Two unrelated texts of that size end at the bound instead of the square of the lines.
    const unrelated = lineDiff(lines.join("\n"), lines.map((line) => `${line}!`).join("\n"));
    expect(unrelated.changed).toBe(10_000);
    expect(performance.now() - started).toBeLessThan(5_000);
  });
});
