// App-wide state that is not backend data: the chosen language, whether the header shows the
// network tiles, and the tray state with its hysteresis, shared so the tray and the status
// heading never disagree.

import { createContext, useContext, useEffect, useLayoutEffect, useRef, useState } from "react";

import type { BackendEvent, Snapshot } from "../backend/types";
import { NO_PREPARATIONS, observeAll, type Preparations } from "../domain/preparation";
import type { Language } from "../i18n";
import { SyncHysteresis, trayState, type TrayState } from "../tray/trayModel";
import { useBackend } from "./backendContext";

export interface LanguageSetting {
  readonly choice: Language | "system";
  readonly change: (choice: Language | "system") => void;
}

export const LanguageSettingContext = createContext<LanguageSetting>({
  choice: "system",
  change: () => undefined,
});

export function useLanguageSetting(): LanguageSetting {
  return useContext(LanguageSettingContext);
}

/** Whether the header shows the network tiles; a change shows at once and is saved. */
export interface TrafficSetting {
  readonly shown: boolean;
  readonly change: (shown: boolean) => void;
}

export const TrafficSettingContext = createContext<TrafficSetting>({
  shown: true,
  change: () => undefined,
});

export function useTrafficSetting(): TrafficSetting {
  return useContext(TrafficSettingContext);
}

export const TrayStateContext = createContext<TrayState>({ kind: "upToDate", waiting: false });

export function useTrayState(): TrayState {
  return useContext(TrayStateContext);
}

/** The tray state for a snapshot, with the 2 s / 3 s hysteresis for "syncing" (UX 6.1). */
export function useComputedTrayState(snapshot: Snapshot): TrayState {
  const [hysteresis] = useState(() => new SyncHysteresis());
  const [tick, setTick] = useState(0);
  const hasWork = snapshot.sync.pendingFiles > 0;
  const [view, setView] = useState(() => ({
    shown: hysteresis.update(hasWork, Date.now()),
    now: Date.now(),
  }));

  useEffect(() => {
    const now = Date.now();
    const shown = hysteresis.update(hasWork, now);
    const wait = hysteresis.pending(now);
    let timer: ReturnType<typeof setTimeout> | null = null;
    if (wait !== null) {
      timer = setTimeout(() => {
        setTick((value) => value + 1);
      }, wait + 10);
    }
    // Timer-driven: the hysteresis decides when the shown value may flip.
    // eslint-disable-next-line react-hooks/set-state-in-effect
    setView({ shown, now });
    return () => {
      if (timer) clearTimeout(timer);
    };
  }, [hasWork, tick, hysteresis, snapshot]);

  // The same state keeps the same object, so the context's consumers and the tray effect do
  // not run again for every snapshot that changes nothing they show.
  const next = trayState(snapshot, view.now, view.shown);
  const [stable, setStable] = useState(next);
  if (!sameTrayState(stable, next)) {
    setStable(next);
    return next;
  }
  return stable;
}

/** Whether two tray states say the same (every state is a flat record of primitives). */
export function sameTrayState(a: TrayState, b: TrayState): boolean {
  if (a === b) return true;
  const keysA = Object.keys(a);
  const keysB = Object.keys(b);
  return (
    keysA.length === keysB.length &&
    keysA.every((key) => Object.is(Reflect.get(a, key), Reflect.get(b, key)))
  );
}

/** Subscribes to backend events for the lifetime of the component. */
export function useBackendEvent(handler: (event: BackendEvent) => void): void {
  const backend = useBackend();
  const ref = useRef(handler);
  useLayoutEffect(() => {
    ref.current = handler;
  });
  useEffect(
    () =>
      backend.subscribe((event) => {
        ref.current(event);
      }),
    [backend, ref],
  );
}

export const PreparationsContext = createContext<Preparations>(NO_PREPARATIONS);

/** The estimates of the folders' preparations, for the rows and the header. */
export function usePreparations(): Preparations {
  return useContext(PreparationsContext);
}

/**
 * The estimates after every snapshot (domain/preparation.ts): each snapshot is one observation of
 * the counters at the time it arrived; the rate and the time left come from them alone.
 */
export function useComputedPreparations(snapshot: Snapshot): Preparations {
  const [preparations, setPreparations] = useState<Preparations>(NO_PREPARATIONS);
  useEffect(() => {
    // An observation needs the time it arrived at, so it is taken here and not during render.
    // eslint-disable-next-line react-hooks/set-state-in-effect
    setPreparations((before) => observeAll(before, snapshot.folders, Date.now()));
  }, [snapshot.folders]);
  return preparations;
}
