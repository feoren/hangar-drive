import { describe, expect, it } from "vitest";

import type { GeneratedEntry } from "../backend/types";
import { filesLine, openRows, withAnswered, withoutAnswered } from "./generatedList";

const entries: readonly GeneratedEntry[] = [
  { id: "g-1", path: "web/node_modules", kind: "nodeModules", files: null },
  { id: "g-2", path: "target", kind: "cacheTag", files: null },
  { id: "g-3", path: "tools/.venv", kind: "pythonEnv", files: null },
];

describe("the list of generated directories", () => {
  it("shows every open entry until it is answered here", () => {
    expect(openRows(entries, new Set())).toEqual(entries);
    const answered = withAnswered(new Set(), ["g-2"]);
    expect(openRows(entries, answered).map((entry) => entry.id)).toEqual(["g-1", "g-3"]);
  });

  it("brings the rows of a failed answer back and keeps the others answered", () => {
    const answered = withAnswered(withAnswered(new Set(), ["g-1"]), ["g-2", "g-3"]);
    expect(openRows(entries, answered)).toEqual([]);
    const back = withoutAnswered(answered, ["g-2", "g-3"]);
    expect(openRows(entries, back).map((entry) => entry.id)).toEqual(["g-2", "g-3"]);
    // The sets are never changed in place, so React sees every change.
    expect(answered.size).toBe(3);
  });

  it("says the files are being counted until the count is there", () => {
    expect(filesLine({ status: "loading" }, "g-1")).toEqual({ kind: "counting" });
    const counts = {
      status: "ready",
      data: [
        { id: "g-1", files: 1_351 },
        { id: "g-2", files: null },
      ],
    } as const;
    expect(filesLine(counts, "g-1")).toEqual({ kind: "counted", files: 1_351 });
    // Not reached by the count's budget, or found after the dialog opened: no number.
    expect(filesLine(counts, "g-2")).toEqual({ kind: "none" });
    expect(filesLine(counts, "g-9")).toEqual({ kind: "none" });
    // A failed count leaves the row as it is, without a number.
    expect(filesLine({ status: "failed", error: new Error("x") }, "g-1")).toEqual({
      kind: "none",
    });
  });
});
