// The backend and its latest snapshot for every view. Views call backend methods through
// `useBackend()` and read the state through `useSnapshot()`; nothing else holds app state. The
// snapshot already shows what the person just asked for (`useIntents()`, ui/intents.ts).

import { createContext, useContext, useEffect, useState } from "react";

import type { Backend, Snapshot } from "../backend/types";
import type { Intents } from "./intents";

export const BackendContext = createContext<Backend | null>(null);
export const SnapshotContext = createContext<Snapshot | null>(null);

/** Without the app's layer (a view tested on its own) a command simply runs. */
export const IntentsContext = createContext<Intents>({ run: (_intent, call) => call() });

/** Runs a command whose effect the views show at once (ui/intents.ts). */
export function useIntents(): Intents {
  return useContext(IntentsContext);
}

export function useBackend(): Backend {
  const backend = useContext(BackendContext);
  if (!backend) throw new Error("useBackend outside of BackendContext");
  return backend;
}

export function useSnapshot(): Snapshot {
  const snapshot = useContext(SnapshotContext);
  if (!snapshot) throw new Error("useSnapshot before the first snapshot");
  return snapshot;
}

/** Current time, refreshed every `everyMs`, for relative times ("2 min ago"). */
export function useNow(everyMs = 30_000): number {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    const timer = setInterval(() => {
      setNow(Date.now());
    }, everyMs);
    return () => {
      clearInterval(timer);
    };
  }, [everyMs]);
  return now;
}
