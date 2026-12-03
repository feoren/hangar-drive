// What the side by side view of two texts says about them (UX 7.1, security review N2): "the
// same text" only for the same bytes; a difference the lines do not show (line ends, a byte order
// mark) named as such; and whether invisible characters are in play.

import { BOM, hasInvisible, withoutBom } from "./invisible";
import { lineDiff, type LineDiff } from "./lineDiff";

export interface TextComparison {
  /** The lines of both texts, each without a leading byte order mark. */
  readonly diff: LineDiff;
  /** Both texts are the same bytes. */
  readonly same: boolean;
  /** Only one of them starts with a byte order mark. */
  readonly bomDiffers: boolean;
  /** Every line is the same, yet the texts differ in their line ends (CRLF, LF, a final one). */
  readonly lineEndsDiffer: boolean;
  /** A line on either side holds an invisible character, shown as its code. */
  readonly invisible: boolean;
  /**
   * The one sentence the view says about them: the same bytes, lines that differ, or a
   * difference the lines do not show (a byte order mark, line ends, or both at once).
   */
  readonly difference: "none" | "lines" | "bom" | "lineEnds" | "bomAndLineEnds";
}

export function compareTexts(original: string, other: string): TextComparison {
  const [left, right] = [withoutBom(original), withoutBom(other)];
  const diff = lineDiff(left, right);
  // The backend sends the text exactly as on the disk, so equal strings are equal bytes.
  const same = original === other;
  const bomDiffers = original.startsWith(BOM) !== other.startsWith(BOM);
  const lineEndsDiffer = diff.changed === 0 && left !== right;
  return {
    diff,
    same,
    bomDiffers,
    lineEndsDiffer,
    invisible: diff.rows.some(
      (row) =>
        (row.left !== null && hasInvisible(row.left.text)) ||
        (row.right !== null && hasInvisible(row.right.text)),
    ),
    difference: same
      ? "none"
      : diff.changed > 0
        ? "lines"
        : bomDiffers && lineEndsDiffer
          ? "bomAndLineEnds"
          : bomDiffers
            ? "bom"
            : "lineEnds",
  };
}
