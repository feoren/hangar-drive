// Updates for the whole window: one state (updateState.ts) that the header's hint, the update
// dialog, the Settings section and the "update required" banner share. The provider asks the
// backend whether this build can update itself, looks on its own shortly after the start and then
// every six hours (a setting, on by default, not in a development build), and installs only
// through `installUpdate`, which asks natively first.

import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useLayoutEffect,
  useMemo,
  useReducer,
  useRef,
  useState,
  type ReactNode,
} from "react";

import type { UpdateOutcome } from "../backend/types";
import { useBackend } from "../ui/backendContext";
import {
  CHECK_INTERVAL_MS,
  checksOnItsOwn,
  FIRST_CHECK_DELAY_MS,
  INITIAL_UPDATE_STATE,
  nextUpdateState,
  waitingVersion,
  type UpdateState,
} from "./updateState";

export interface Updates {
  readonly state: UpdateState;
  /** Time of the last successful check (ms), automatic or started by the person. */
  readonly checkedAt: number | null;
  /** The setting "look for updates on its own". */
  readonly auto: boolean;
  /** Saves the setting; when that fails, the switch goes back and the promise rejects. */
  readonly setAuto: (on: boolean) => Promise<void>;
  /** A check the person started; it says what it found. */
  readonly check: () => void;
  /**
   * Installs the waiting update after the native question. Null while another install runs; a
   * failure is in the state and rejects as well, for callers with feedback of their own (the
   * banner of a needed update).
   */
  readonly install: () => Promise<UpdateOutcome | null>;
  /** Closes the result of a check or a failure. */
  readonly dismiss: () => void;
}

const OFF: Updates = {
  state: { kind: "off" },
  checkedAt: null,
  auto: false,
  setAuto: () => Promise.resolve(),
  check: () => undefined,
  install: () => Promise.resolve(null),
  dismiss: () => undefined,
};

// Without a provider (views rendered on their own in tests) the window offers no updates.
const UpdatesContext = createContext<Updates>(OFF);

export function useUpdates(): Updates {
  return useContext(UpdatesContext);
}

export function UpdatesProvider({
  children,
  development = import.meta.env.DEV,
}: {
  readonly children: ReactNode;
  /** A development build looks only when asked; tests pass false to see the timers run. */
  readonly development?: boolean;
}) {
  const backend = useBackend();
  const [state, dispatch] = useReducer(nextUpdateState, INITIAL_UPDATE_STATE);
  const [checkedAt, setCheckedAt] = useState<number | null>(null);
  // Until the settings answered, the default: on.
  const [auto, setAutoState] = useState(true);
  /** Set once `getAbout` said whether updates are set up, so no timer runs before. */
  const [known, setKnown] = useState(false);
  const stateRef = useRef(state);
  useLayoutEffect(() => {
    stateRef.current = state;
  });
  const installing = useRef(false);

  useEffect(() => {
    let current = true;
    backend.getAbout().then(
      (about) => {
        if (!current) return;
        if (!about.updates) dispatch({ type: "off" });
        setKnown(true);
      },
      () => {
        // Unknown: a check that the shell refuses turns the state off by itself.
        if (current) setKnown(true);
      },
    );
    backend.getSettings().then(
      (settings) => {
        if (current) setAutoState(settings.autoUpdateCheck);
      },
      () => undefined,
    );
    return () => {
      current = false;
    };
  }, [backend]);

  const runCheck = useCallback(
    (manual: boolean) => {
      if (manual) dispatch({ type: "checkStarted" });
      backend.checkUpdate().then(
        (result) => {
          setCheckedAt(Date.now());
          dispatch({ type: "checked", result, manual });
        },
        (error: unknown) => {
          dispatch({ type: "checkFailed", error, manual });
        },
      );
    },
    [backend],
  );

  const onItsOwn = known && checksOnItsOwn(state, auto, development);
  useEffect(() => {
    if (!onItsOwn) return;
    const first = window.setTimeout(() => {
      runCheck(false);
    }, FIRST_CHECK_DELAY_MS);
    const interval = window.setInterval(() => {
      runCheck(false);
    }, CHECK_INTERVAL_MS);
    return () => {
      window.clearTimeout(first);
      window.clearInterval(interval);
    };
  }, [onItsOwn, runCheck]);

  const install = useCallback(async (): Promise<UpdateOutcome | null> => {
    const current = stateRef.current;
    // The ref also stops a second click that comes before the state rendered.
    if (installing.current || current.kind === "restarting") return null;
    installing.current = true;
    // Null from the banner without a check before: the native question names the version.
    dispatch({ type: "installStarted", version: waitingVersion(current) });
    // Listens only while this install runs: the root listens first for everything else (App.tsx),
    // and the download's events start only after the native question.
    const stop = backend.subscribe((event) => {
      if (event.type === "updateProgress") dispatch({ type: "progress", percent: event.percent });
    });
    try {
      const outcome = await backend.installUpdate();
      dispatch({ type: "installed", outcome });
      return outcome;
    } catch (error) {
      dispatch({ type: "installFailed", error });
      throw error;
    } finally {
      stop();
      installing.current = false;
    }
  }, [backend]);

  const setAuto = useCallback(
    async (on: boolean) => {
      setAutoState(on);
      try {
        await backend.setAutoUpdateCheck(on);
      } catch (error) {
        // Not saved: the switch shows what holds, and the caller says why.
        setAutoState(!on);
        throw error;
      }
    },
    [backend],
  );

  const value = useMemo<Updates>(
    () => ({
      state,
      checkedAt,
      auto,
      setAuto,
      check: () => {
        runCheck(true);
      },
      install,
      dismiss: () => {
        dispatch({ type: "dismiss" });
      },
    }),
    [state, checkedAt, auto, setAuto, runCheck, install],
  );

  return <UpdatesContext.Provider value={value}>{children}</UpdatesContext.Provider>;
}
