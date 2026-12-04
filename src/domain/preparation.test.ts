import { describe, expect, it } from "vitest";

import type { Folder, FolderPhase, FolderStatus } from "../backend/types";
import {
  ESTIMATE_AFTER_MS,
  ESTIMATE_EVERY_MS,
  NO_PREPARATIONS,
  folderEstimate,
  observe,
  observeAll,
  preparationRatio,
  preparingFolders,
  roundLeft,
  shownPercent,
  type Preparations,
  type Track,
} from "./preparation";

const GB = 1_000_000_000;
const MB = 1_000_000;

function preparing(done: number, total: number): FolderPhase {
  return { kind: "preparing", filesDone: 0, filesTotal: 10, bytesDone: done, bytesTotal: total };
}

function folder(
  id: string,
  phase: FolderPhase,
  status: FolderStatus = { kind: "uploading", count: 9 },
): Folder {
  return {
    id,
    name: id,
    path: `C:\\${id}`,
    status,
    phase,
    freezeDays: null,
    notSyncedCount: 0,
    heldCount: 0,
    bytes: null,
    fileCount: null,
    excludedCount: 0,
    oldGitBytes: 0,
  };
}

/** Observes a steady rate of `perSecond` bytes once a second for `seconds`, after `track`. */
function run(track: Track | null, perSecond: number, seconds: number, total: number): Track {
  let current = track;
  let at = track === null ? 0 : track.lastAt + 1000;
  let done = track === null ? 0 : track.done + perSecond;
  for (let s = 0; s < seconds; s += 1) {
    current = observe(current, done, total, at);
    at += 1000;
    done += perSecond;
  }
  if (current === null) throw new Error("no observation");
  return current;
}

describe("preparation ratio", () => {
  it("measures bytes, or files when only empty files are left", () => {
    expect(preparationRatio(preparing(38, 100))).toBeCloseTo(0.38);
    expect(
      preparationRatio({
        kind: "preparing",
        filesDone: 3,
        filesTotal: 4,
        bytesDone: 0,
        bytesTotal: 0,
      }),
    ).toBeCloseTo(0.75);
    expect(preparationRatio({ kind: "idle" })).toBeNull();
    expect(preparationRatio({ kind: "scanning" })).toBeNull();
  });

  it("never shows 100 % while the preparation runs", () => {
    expect(shownPercent(0.385)).toBe(38);
    expect(shownPercent(0.999)).toBe(99);
    expect(shownPercent(1)).toBe(99);
  });
});

describe("time left", () => {
  it("is estimated only after the first minute", () => {
    const early = run(null, 100 * MB, 50, 180 * GB);
    expect(early.shown).toEqual({ kind: "estimating" });
    const later = run(early, 100 * MB, 15, 180 * GB);
    expect(later.lastAt).toBeGreaterThanOrEqual(ESTIMATE_AFTER_MS);
    expect(later.shown.kind).toBe("left");
  });

  it("follows the moving average of the rate", () => {
    const track = run(null, 100 * MB, 70, 180 * GB);
    if (track.shown.kind !== "left") throw new Error("no estimate");
    // About 173 GB left at 100 MB/s: about 29 minutes.
    expect(track.shown.ms / 60_000).toBeGreaterThan(27);
    expect(track.shown.ms / 60_000).toBeLessThan(31);
  });

  it("is not bent by one early step that came before the first snapshot", () => {
    // The work moved two steps in the first second, then 100 MB/s for the rest of the minute.
    let track = observe(null, 0, 180 * GB, 0);
    track = observe(track, 200 * MB, 180 * GB, 1000);
    track = run(track, 100 * MB, 70, 180 * GB);
    if (track.shown.kind !== "left") throw new Error("no estimate");
    const truth = (180 * GB - track.done) / (100 * MB) / 60;
    expect(Math.abs(track.shown.ms / 60_000 - truth) / truth).toBeLessThan(0.05);
  });

  it("changes at most every 30 seconds", () => {
    let track = run(null, 100 * MB, 61, 180 * GB);
    const first = track.shown;
    const at = track.shownAt ?? 0;
    // The rate halves; the shown value holds until 30 s have passed.
    track = run(track, 50 * MB, 29, 180 * GB);
    expect(track.shown).toBe(first);
    track = run(track, 50 * MB, 2, 180 * GB);
    expect(track.shownAt).toBeGreaterThanOrEqual(at + ESTIMATE_EVERY_MS);
    expect(track.shown).not.toBe(first);
  });

  it("goes back to estimating without a steady rate", () => {
    let track = run(null, 100 * MB, 61, 180 * GB);
    expect(track.shown.kind).toBe("left");
    // Nothing is read for five minutes (a stalled disk): the rate decays toward zero, so the
    // estimate grows instead of promising the old time.
    track = run(track, 0, 300, 180 * GB);
    if (track.shown.kind !== "left") throw new Error("no estimate");
    expect(track.shown.ms).toBeGreaterThan(60 * 60_000);
  });

  it("starts anew when a new preparation begins", () => {
    const track = run(null, 100 * MB, 61, 180 * GB);
    const fresh = observe(track, 0, 2 * GB, track.lastAt + 1000);
    expect(fresh.firstAt).toBe(track.lastAt + 1000);
    expect(fresh.shown).toEqual({ kind: "estimating" });
  });

  it("rounds the way a person says it", () => {
    expect(roundLeft(30_000)).toEqual({ unit: "almostDone" });
    expect(roundLeft(4.2 * 60_000)).toEqual({ unit: "minute", value: 5 });
    expect(roundLeft(22 * 60_000)).toEqual({ unit: "minute", value: 20 });
    expect(roundLeft(23 * 60_000)).toEqual({ unit: "minute", value: 25 });
    expect(roundLeft(89 * 60_000)).toEqual({ unit: "minute", value: 90 });
    expect(roundLeft(150 * 60_000)).toEqual({ unit: "hour", value: 3 });
  });
});

describe("all preparations", () => {
  function observeFor(
    seconds: number,
    folders: (s: number) => Folder[],
    from: Preparations = NO_PREPARATIONS,
  ): Preparations {
    let state = from;
    for (let s = 0; s <= seconds; s += 1) state = observeAll(state, folders(s), s * 1000);
    return state;
  }

  it("sums what is left at the rate of all folders together", () => {
    // Two folders, each read at 50 MB/s, each with 60 GB to go after the first minute.
    const state = observeFor(70, (s) => [
      folder("a", preparing(s * 50 * MB, 63.5 * GB)),
      folder("b", preparing(s * 50 * MB, 63.5 * GB)),
      folder("c", { kind: "idle" }, { kind: "upToDate" }),
    ]);
    expect(state.tracks.size).toBe(2);
    if (state.all.kind !== "left") throw new Error("no estimate");
    // 120 GB at 100 MB/s: 20 minutes.
    expect(state.all.ms / 60_000).toBeGreaterThan(19);
    expect(state.all.ms / 60_000).toBeLessThan(21);
    expect(folderEstimate(state, "a").kind).toBe("left");
    expect(folderEstimate(state, "c")).toEqual({ kind: "estimating" });
  });

  it("estimates anew at once when a folder joins", () => {
    const steady = observeFor(70, (s) => [folder("a", preparing(s * 50 * MB, 60 * GB))]);
    expect(steady.all.kind).toBe("left");
    const joined = observeAll(
      steady,
      [folder("a", preparing(71 * 50 * MB, 60 * GB)), folder("b", preparing(0, 10 * GB))],
      71_000,
    );
    expect(joined.all).toEqual({ kind: "estimating" });
    expect(observeAll(joined, [], 72_000)).toBe(NO_PREPARATIONS);
  });

  it("promises no sum while a folder is still in its first walk", () => {
    const steady = observeFor(70, (s) => [folder("a", preparing(s * 50 * MB, 60 * GB))]);
    expect(steady.all.kind).toBe("left");
    // Within 30 s of the last estimate, a folder that starts its walk still counts at once.
    const walking = observeAll(
      steady,
      [folder("a", preparing(71 * 50 * MB, 60 * GB)), folder("b", { kind: "scanning" })],
      71_000,
    );
    expect(walking.all).toEqual({ kind: "estimating" });
    expect(folderEstimate(walking, "a").kind).toBe("left");
  });
});

describe("header summary", () => {
  it("counts the preparing folders while nothing is transferred", () => {
    expect(
      preparingFolders([
        folder("a", preparing(1, 2)),
        folder("b", { kind: "scanning" }, { kind: "upToDate" }),
        folder("c", { kind: "idle" }, { kind: "upToDate" }),
        folder("d", { kind: "idle" }, { kind: "paused" }),
      ]),
    ).toBe(2);
  });

  it("leaves the header to the transfers as soon as one runs", () => {
    expect(
      preparingFolders([
        folder("a", preparing(1, 2)),
        folder("b", { kind: "idle" }, { kind: "downloading", count: 3 }),
      ]),
    ).toBeNull();
    expect(preparingFolders([folder("c", { kind: "idle" }, { kind: "upToDate" })])).toBeNull();
  });
});
