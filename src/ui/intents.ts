// What the person just asked for, shown before the engine has answered. Every command runs on the
// engine's one thread, which answers only between slices of its work, so a pause or a dismissed
// banner could take seconds to show. An intent lays the asked-for state over the snapshot at once,
// for every view alike (header, folder rows, banners, tray). The command's answer and the snapshot
// that shows its effect come on separate ways in no fixed order, and live progress snapshots can
// still show the state from before the command ran: an intent therefore stays until the command
// answered and a snapshot shows its target, or at most `SETTLE_MS` after the answer. A failed
// command takes it back at once.
//
// A pause claims a protection, so it shows as what it is until the engine confirmed it: "Wird
// angehalten …" (`Changing`), while the engine may still send a commit, and "Angehalten" only once
// the command answered or a snapshot shows it. A resume shows "Wird fortgesetzt …" until a snapshot
// says what the folder does, never "up to date" on the window's own word.

import { useEffect, useMemo, useRef, useState } from "react";

import type { FolderId, Millis, Snapshot } from "../backend/types";

export type Intent =
  /** Syncing paused, until `until` (null: until resumed). */
  | { readonly kind: "pause"; readonly until: Millis | null }
  | { readonly kind: "resume" }
  | { readonly kind: "folder"; readonly folderId: FolderId; readonly paused: boolean }
  /** A banner answered or hidden. */
  | { readonly kind: "warningGone"; readonly warningId: string };

/** How long an answered intent may still stand in for a snapshot that does not show it yet. */
export const SETTLE_MS = 2_000;

export interface PendingIntent {
  readonly id: number;
  readonly intent: Intent;
  readonly answered: boolean;
}

/** Intents with the same key ask about the same thing; a newer one replaces an older one. */
export function intentKey(intent: Intent): string {
  switch (intent.kind) {
    case "pause":
    case "resume":
      return "sync";
    case "folder":
      return `folder:${intent.folderId}`;
    case "warningGone":
      return `warning:${intent.warningId}`;
  }
}

/** Whether `snapshot` already shows what `intent` asks for. */
export function reached(snapshot: Snapshot, intent: Intent): boolean {
  switch (intent.kind) {
    case "pause":
      return snapshot.sync.pause !== null;
    case "resume":
      return snapshot.sync.pause === null;
    case "folder": {
      const status = snapshot.folders.find((folder) => folder.id === intent.folderId)?.status;
      // A folder that is gone or stopped meanwhile takes no pause: nothing left to show.
      if (status === undefined || status.kind === "stopped") return true;
      return (status.kind === "paused") === intent.paused;
    }
    case "warningGone":
      return !snapshot.warnings.some((warning) => warning.id === intent.warningId);
  }
}

/**
 * `snapshot` as it looks with `intent`; the same object where nothing changes. Before the command
 * `answered`, a pause or resume shows as under way (`changing`); once it answered, a pause shows as
 * paused and a resume of all syncing as resumed, while a folder's resume stays under way until a
 * snapshot says what the folder does.
 */
export function applyIntent(snapshot: Snapshot, intent: Intent, answered: boolean): Snapshot {
  if (reached(snapshot, intent)) return snapshot;
  switch (intent.kind) {
    case "pause":
      return answered
        ? { ...snapshot, sync: { ...snapshot.sync, pause: { until: intent.until } } }
        : { ...snapshot, sync: { ...snapshot.sync, changing: "pausing" } };
    case "resume":
      return answered
        ? { ...snapshot, sync: { ...snapshot.sync, pause: null } }
        : { ...snapshot, sync: { ...snapshot.sync, changing: "resuming" } };
    case "folder":
      return {
        ...snapshot,
        folders: snapshot.folders.map((folder) => {
          if (folder.id !== intent.folderId) return folder;
          if (!intent.paused) return { ...folder, changing: "resuming" };
          return answered
            ? { ...folder, status: { kind: "paused" } }
            : { ...folder, changing: "pausing" };
        }),
      };
    case "warningGone":
      return {
        ...snapshot,
        warnings: snapshot.warnings.filter((warning) => warning.id !== intent.warningId),
      };
  }
}

/**
 * The snapshot the views show: `snapshot` with every intent laid over it, except answered ones
 * the snapshot already shows. A live snapshot from before the command still gets the intent.
 */
export function withIntents(snapshot: Snapshot, pending: readonly PendingIntent[]): Snapshot {
  return pending.reduce(
    (shown, item) =>
      item.answered && reached(snapshot, item.intent)
        ? shown
        : applyIntent(shown, item.intent, item.answered),
    snapshot,
  );
}

export interface Intents {
  /**
   * Shows `intent` at once and runs `call` once every earlier call about the same thing (the same
   * `intentKey`) has answered, so the engine takes them in the order chosen: the backend hands each
   * command to the engine from a thread of its own, so two sent at once may reach it in either
   * order, and a pause for an hour that arrived after "until I resume" would win. A failed call takes the intent back and rethrows; a result that `took` says changed
   * nothing takes it back too and is returned as it is.
   */
  run: <T>(intent: Intent, call: () => Promise<T>, took?: (result: T) => boolean) => Promise<T>;
}

/** Keeps the intents of the window and lays them over `raw`. */
export function useIntentLayer(raw: Snapshot | null): {
  readonly snapshot: Snapshot | null;
  readonly intents: Intents;
} {
  const [pending, setPending] = useState<readonly PendingIntent[]>([]);
  const counter = useRef(0);
  const timers = useRef(new Set<ReturnType<typeof setTimeout>>());
  // The last call sent per intent key; the next one about the same thing waits for its answer.
  const chains = useRef(new Map<string, Promise<unknown>>());

  useEffect(() => {
    const running = timers.current;
    return () => {
      for (const timer of running) clearTimeout(timer);
      running.clear();
    };
  }, []);

  const intents = useMemo<Intents>(
    () => ({
      run: async <T>(
        intent: Intent,
        call: () => Promise<T>,
        took?: (result: T) => boolean,
      ): Promise<T> => {
        counter.current += 1;
        const id = counter.current;
        const key = intentKey(intent);
        const drop = () => {
          setPending((list) => list.filter((item) => item.id !== id));
        };
        setPending((list) => [
          ...list.filter((item) => intentKey(item.intent) !== key),
          { id, intent, answered: false },
        ]);
        const sent = (chains.current.get(key) ?? Promise.resolve())
          .catch(() => undefined)
          .then(call);
        chains.current.set(key, sent);
        const settled = () => {
          if (chains.current.get(key) === sent) chains.current.delete(key);
        };
        void sent.then(settled, settled);
        let result: T;
        try {
          result = await sent;
        } catch (error) {
          drop();
          throw error;
        }
        if (took && !took(result)) {
          drop();
          return result;
        }
        setPending((list) =>
          list.map((item) => (item.id === id ? { ...item, answered: true } : item)),
        );
        const timer = setTimeout(() => {
          timers.current.delete(timer);
          drop();
        }, SETTLE_MS);
        timers.current.add(timer);
        return result;
      },
    }),
    [],
  );

  const snapshot = useMemo(() => (raw ? withIntents(raw, pending) : null), [raw, pending]);
  return { snapshot, intents };
}
