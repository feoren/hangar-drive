// The preparation of a folder in the window (ADR 0001, amendment "preparation progress and folder
// status icon"): how far it is, and a calm estimate of the time left. Pure functions over the
// snapshots' counters, so the rows and the header only render what comes out.
//
// The estimate follows a moving average of the byte rate (time constant one minute), is shown
// only after the first minute of a preparation and with a rate above zero, and changes at most
// every 30 seconds, rounded, so it never counts down second by second.

import type { Folder, FolderId, FolderPhase, Millis } from "../backend/types";

/** How long a preparation runs before its time left is estimated at all. */
export const ESTIMATE_AFTER_MS = 60_000;
/** The least time between two shown estimates. */
export const ESTIMATE_EVERY_MS = 30_000;
/** The time constant of the moving average of the rate. */
const RATE_WINDOW_MS = 60_000;

/** The share done of a preparation, 0 to 1; null for any other phase. */
export function preparationRatio(phase: FolderPhase): number | null {
  if (phase.kind !== "preparing") return null;
  // Only empty files left: their count is the only measure.
  if (phase.bytesTotal <= 0) {
    return phase.filesTotal <= 0 ? 0 : Math.min(1, phase.filesDone / phase.filesTotal);
  }
  return Math.min(1, Math.max(0, phase.bytesDone / phase.bytesTotal));
}

/**
 * The whole percent shown, rounded down, and never 100 while the preparation still runs: "100 %"
 * next to "Preparing" would read as stuck.
 */
export function shownPercent(ratio: number): number {
  return Math.min(99, Math.floor(ratio * 100));
}

/** What the window says about the time left. */
export type Estimate =
  { readonly kind: "estimating" } | { readonly kind: "left"; readonly ms: number };

const ESTIMATING: Estimate = { kind: "estimating" };

/** One folder's preparation as observed so far. */
export interface Track {
  readonly firstAt: Millis;
  /** What was done at the first observation, for the average over the first minute. */
  readonly firstDone: number;
  readonly lastAt: Millis;
  readonly done: number;
  readonly total: number;
  /**
   * Bytes per millisecond: in the first minute the average since the first observation, then the
   * moving average seeded with it; null before the second observation.
   */
  readonly rate: number | null;
  readonly shown: Estimate;
  readonly shownAt: Millis | null;
}

/** The estimates of all folders and of their sum for the header. */
export interface Preparations {
  readonly tracks: ReadonlyMap<FolderId, Track>;
  /** The header's estimate over every preparing folder; refreshed like a folder's. */
  readonly all: Estimate;
  readonly allAt: Millis | null;
  /**
   * How many folders the header's estimate was made for, those in their first walk included: a
   * change makes a new one at once.
   */
  readonly allCount: number;
}

export const NO_PREPARATIONS: Preparations = {
  tracks: new Map(),
  all: ESTIMATING,
  allAt: null,
  allCount: 0,
};

/** Whether an estimate may be made now: after the first minute and with a rate above zero. */
function stable(track: Track, now: Millis): boolean {
  return now - track.firstAt >= ESTIMATE_AFTER_MS && track.rate !== null && track.rate > 0;
}

/** Whether a shown estimate is due for a new value. */
function due(shownAt: Millis | null, now: Millis): boolean {
  return shownAt === null || now - shownAt >= ESTIMATE_EVERY_MS;
}

/**
 * The track after an observation of `done` of `total` bytes at `now`. A preparation that went
 * backwards (a new one began) starts a new track.
 */
export function observe(track: Track | null, done: number, total: number, now: Millis): Track {
  if (track === null || done < track.done || now < track.lastAt) {
    return {
      firstAt: now,
      firstDone: done,
      lastAt: now,
      done,
      total,
      rate: null,
      shown: ESTIMATING,
      shownAt: null,
    };
  }
  const elapsed = now - track.lastAt;
  let rate = track.rate;
  if (elapsed > 0) {
    // A single short interval says little (the first snapshot may lag the work by a step), so the
    // first minute averages over all of it; the moving average takes over from there.
    if (now - track.firstAt <= RATE_WINDOW_MS || rate === null) {
      rate = (done - track.firstDone) / (now - track.firstAt);
    } else {
      const current = (done - track.done) / elapsed;
      const weight = 1 - Math.exp(-elapsed / RATE_WINDOW_MS);
      rate = rate + weight * (current - rate);
    }
  }
  const next: Track = {
    ...track,
    lastAt: elapsed > 0 ? now : track.lastAt,
    done,
    total,
    rate,
  };
  if (!due(track.shownAt, now)) return next;
  return stable(next, now)
    ? {
        ...next,
        shown: { kind: "left", ms: Math.max(0, total - done) / (rate ?? 1) },
        shownAt: now,
      }
    : { ...next, shown: ESTIMATING, shownAt: null };
}

/** The bytes a folder's preparation counts, or null when it does not prepare. */
function counters(phase: FolderPhase): { done: number; total: number } | null {
  if (phase.kind !== "preparing") return null;
  // Only empty files: count files, so the rate still moves.
  return phase.bytesTotal > 0
    ? { done: phase.bytesDone, total: phase.bytesTotal }
    : { done: phase.filesDone, total: phase.filesTotal };
}

/** The estimates after a snapshot with `folders` arrived at `now`. */
export function observeAll(
  before: Preparations,
  folders: readonly Folder[],
  now: Millis,
): Preparations {
  const tracks = new Map<FolderId, Track>();
  for (const folder of folders) {
    const counted = counters(folder.phase);
    if (counted === null) continue;
    tracks.set(
      folder.id,
      observe(before.tracks.get(folder.id) ?? null, counted.done, counted.total, now),
    );
  }
  const list = [...tracks.values()];
  if (list.length === 0) return NO_PREPARATIONS;
  // A folder still in its first walk has no total yet: no sum can be promised while one is, and
  // one that starts or ends its walk changes the count, so the header estimates anew at once.
  const walking = folders.filter((folder) => folder.phase.kind === "scanning").length;
  const count = list.length + walking;
  if (count === before.allCount && !due(before.allAt, now)) {
    return { ...before, tracks };
  }
  // The folders are prepared one after the other by one engine: the time left of all of them is
  // what all have left at the rate of all together.
  if (walking > 0 || !list.every((track) => stable(track, now))) {
    return { tracks, all: ESTIMATING, allAt: null, allCount: count };
  }
  const left = list.reduce((sum, track) => sum + Math.max(0, track.total - track.done), 0);
  const rate = list.reduce((sum, track) => sum + (track.rate ?? 0), 0);
  return { tracks, all: { kind: "left", ms: left / rate }, allAt: now, allCount: count };
}

/** A folder's estimate; "estimating" for one that does not prepare. */
export function folderEstimate(preparations: Preparations, id: FolderId): Estimate {
  return preparations.tracks.get(id)?.shown ?? ESTIMATING;
}

/** The time left, rounded for reading: under a minute, minutes, or hours. */
export type RoundedLeft =
  | { readonly unit: "almostDone" }
  | { readonly unit: "minute"; readonly value: number }
  | { readonly unit: "hour"; readonly value: number };

/**
 * Rounds the time left the way a person says it: under a minute is "almost done", up to ten
 * minutes in whole minutes (rounded up, so it never promises too little), up to 90 minutes in
 * steps of five, beyond that in whole hours.
 */
export function roundLeft(ms: number): RoundedLeft {
  const minutes = ms / 60_000;
  if (minutes < 1) return { unit: "almostDone" };
  if (minutes <= 10) return { unit: "minute", value: Math.ceil(minutes) };
  if (minutes < 90) return { unit: "minute", value: Math.max(10, Math.round(minutes / 5) * 5) };
  return { unit: "hour", value: Math.round(minutes / 60) };
}

/**
 * The header's summary: how many folders prepare, while every folder with work only prepares
 * and nothing is transferred; null otherwise (then the header names the files as before).
 */
export function preparingFolders(folders: readonly Folder[]): number | null {
  let preparing = 0;
  for (const folder of folders) {
    const phase = folder.phase.kind;
    if (phase === "preparing" || phase === "scanning") {
      preparing += 1;
    } else if (folder.status.kind === "uploading" || folder.status.kind === "downloading") {
      return null;
    }
  }
  return preparing > 0 ? preparing : null;
}
