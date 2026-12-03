// The line by line comparison of two texts for the side by side view of a conflict (UX 7.1).
//
// An own Myers diff (E. Myers, "An O(ND) Difference Algorithm and Its Variations", 1986) instead
// of a package: the view needs lines only, aligned in pairs, with a hard bound on the work. The
// backend sends at most 10,000 lines per side; the common start and end are taken off first,
// and the search stops after MAX_EDITS differences, so a pair of unrelated texts costs at most
// (lines of both) x MAX_EDITS steps and about MAX_EDITS^2 numbers of memory, never the square of
// the lines. Past that bound the rest counts as changed as a whole, which is what the person sees
// in two texts that different anyway.

/** The most single line differences the search looks for before it calls the rest changed. */
export const MAX_EDITS = 2_000;

export interface DiffLine {
  /** From 1. */
  readonly number: number;
  readonly text: string;
}

/** One row of the side by side view; a side without a line there is null. */
export interface DiffRow {
  readonly left: DiffLine | null;
  readonly right: DiffLine | null;
  /** Both sides hold the same line. */
  readonly same: boolean;
}

export interface LineDiff {
  readonly rows: readonly DiffRow[];
  /** The rows that differ. */
  readonly changed: number;
}

/**
 * The lines of a text. CRLF and LF end a line alike (they look the same), and a final line end
 * starts no extra empty line; an empty text has no lines.
 */
export function splitLines(text: string): string[] {
  if (text === "") return [];
  const lines = text.split(/\r?\n/);
  if (lines[lines.length - 1] === "") lines.pop();
  return lines;
}

type Op = "same" | "removed" | "added";

/**
 * The edit script from `a` to `b` (line numbers as ids), or null when it needs more than
 * `maxEdits` steps. Keeps per step only the diagonals reached so far, for the walk back.
 */
function myers(a: Int32Array, b: Int32Array, maxEdits: number): Op[] | null {
  const n = a.length;
  const m = b.length;
  const max = n + m;
  const offset = max + 1;
  const v = new Int32Array(2 * max + 3);
  // v[k] for k in -d-1..d+1 before step d, for the walk back.
  const trace: Int32Array[] = [];
  const limit = Math.min(max, maxEdits);
  for (let d = 0; d <= limit; d += 1) {
    trace.push(v.slice(offset - d - 1, offset + d + 2));
    for (let k = -d; k <= d; k += 2) {
      const down = k === -d || (k !== d && (v[offset + k - 1] ?? 0) < (v[offset + k + 1] ?? 0));
      let x = down ? (v[offset + k + 1] ?? 0) : (v[offset + k - 1] ?? 0) + 1;
      let y = x - k;
      while (x < n && y < m && a[x] === b[y]) {
        x += 1;
        y += 1;
      }
      v[offset + k] = x;
      if (x >= n && y >= m) return walkBack(trace, n, m);
    }
  }
  return null;
}

function walkBack(trace: readonly Int32Array[], n: number, m: number): Op[] {
  const ops: Op[] = [];
  let x = n;
  let y = m;
  for (let d = trace.length - 1; d >= 0; d -= 1) {
    const step = trace[d];
    if (!step) break;
    // `step` starts at diagonal -d-1.
    const at = (k: number) => step[k + d + 1] ?? 0;
    const k = x - y;
    const down = k === -d || (k !== d && at(k - 1) < at(k + 1));
    const previousK = down ? k + 1 : k - 1;
    const previousX = at(previousK);
    const previousY = previousX - previousK;
    while (x > previousX && y > previousY) {
      ops.push("same");
      x -= 1;
      y -= 1;
    }
    if (d > 0) ops.push(down ? "added" : "removed");
    x = previousX;
    y = previousY;
  }
  return ops.reverse();
}

/** Pairs the lines of one run of changes: removed and added lines side by side, row by row. */
function pairRun(rows: DiffRow[], removed: readonly DiffLine[], added: readonly DiffLine[]): void {
  const count = Math.max(removed.length, added.length);
  for (let i = 0; i < count; i += 1) {
    rows.push({ left: removed[i] ?? null, right: added[i] ?? null, same: false });
  }
}

/** The rows of the side by side view of `original` (left) and `other` (right). */
export function lineDiff(original: string, other: string, maxEdits = MAX_EDITS): LineDiff {
  const left = splitLines(original);
  const right = splitLines(other);
  let start = 0;
  while (start < left.length && start < right.length && left[start] === right[start]) start += 1;
  let endLeft = left.length;
  let endRight = right.length;
  while (endLeft > start && endRight > start && left[endLeft - 1] === right[endRight - 1]) {
    endLeft -= 1;
    endRight -= 1;
  }

  // Equal lines get equal numbers, so the search compares numbers, not strings.
  const ids = new Map<string, number>();
  const idOf = (line: string) => {
    let id = ids.get(line);
    if (id === undefined) {
      id = ids.size;
      ids.set(line, id);
    }
    return id;
  };
  const a = Int32Array.from(left.slice(start, endLeft), idOf);
  const b = Int32Array.from(right.slice(start, endRight), idOf);
  const ops: Op[] = myers(a, b, maxEdits) ?? [
    ...Array<Op>(a.length).fill("removed"),
    ...Array<Op>(b.length).fill("added"),
  ];

  const rows: DiffRow[] = [];
  const line = (lines: readonly string[], index: number): DiffLine => ({
    number: index + 1,
    text: lines[index] ?? "",
  });
  for (let i = 0; i < start; i += 1) {
    rows.push({ left: line(left, i), right: line(right, i), same: true });
  }
  let x = start;
  let y = start;
  let removed: DiffLine[] = [];
  let added: DiffLine[] = [];
  for (const op of ops) {
    if (op === "removed") {
      removed.push(line(left, x));
      x += 1;
    } else if (op === "added") {
      added.push(line(right, y));
      y += 1;
    } else {
      pairRun(rows, removed, added);
      removed = [];
      added = [];
      rows.push({ left: line(left, x), right: line(right, y), same: true });
      x += 1;
      y += 1;
    }
  }
  pairRun(rows, removed, added);
  for (let i = 0; endLeft + i < left.length; i += 1) {
    rows.push({ left: line(left, endLeft + i), right: line(right, endRight + i), same: true });
  }
  return { rows, changed: rows.filter((row) => !row.same).length };
}
