// The state of Hangar's notes folder for the main window and the settings (ADR 0003, section 4).
// Nothing tells the window that Hangar Note asked or that the folder changed, so the view is read
// again when a snapshot comes (at most every few seconds), when the window gets the focus and when
// it is shown again; the person's own actions answer with the view after them.

import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useRef,
  useState,
  type ReactNode,
} from "react";

import type { Backend, NotesProblem, NotesView } from "../backend/types";
import { useBackend, useSnapshot } from "../ui/backendContext";
import { shownProblem } from "./notesModel";

/** The view is read again at most this often while snapshots come. */
export const NOTES_REFRESH_MS = 3000;

export interface Notes {
  /** Null until the first answer. */
  readonly view: NotesView | null;
  /** Why the last action did not apply, until the next one. */
  readonly problem: NotesProblem | null;
  /** Hides the problem line. */
  readonly clearProblem: () => void;
  /** The person closed the card with Escape; it comes back when the window is shown again. */
  readonly dismissed: boolean;
  readonly dismiss: () => void;
  /** An action is under way; a second one is not started. */
  readonly pending: boolean;
  /** The error of the last action that failed outright (the backend did not answer). */
  readonly error: unknown;
  /** Runs one of the four actions and takes the view it answers. */
  readonly run: (action: (backend: Backend) => Promise<NotesView>) => Promise<void>;
}

const NotesContext = createContext<Notes | null>(null);

/** The notes state, or null outside the main window (the setup has none). */
export function useNotes(): Notes | null {
  return useContext(NotesContext);
}

export function NotesProvider({ children }: { readonly children: ReactNode }) {
  const backend = useBackend();
  const snapshot = useSnapshot();
  const [view, setView] = useState<NotesView | null>(null);
  const [problem, setProblem] = useState<NotesProblem | null>(null);
  const [dismissed, setDismissed] = useState(false);
  const [pending, setPending] = useState(false);
  const [error, setError] = useState<unknown>(null);
  const busy = useRef(false);
  const mounted = useRef(true);
  /** Each read gets a number; only the newest one's answer is taken. */
  const reads = useRef(0);
  const lastRead = useRef(0);
  const timer = useRef<ReturnType<typeof setTimeout> | null>(null);

  const read = useCallback(() => {
    if (timer.current !== null) {
      clearTimeout(timer.current);
      timer.current = null;
    }
    // An action answers with the view after it; a read started meanwhile could be older.
    if (busy.current) return;
    const number = (reads.current += 1);
    lastRead.current = Date.now();
    backend.getNotes().then(
      (next) => {
        if (mounted.current && number === reads.current && !busy.current) setView(next);
      },
      (caught: unknown) => {
        console.error("Hangar Drive: reading the notes folder failed", caught);
      },
    );
  }, [backend]);

  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
      if (timer.current !== null) clearTimeout(timer.current);
    };
  }, []);

  // A snapshot: read now, or once the last read is old enough.
  useEffect(() => {
    const wait = lastRead.current + NOTES_REFRESH_MS - Date.now();
    if (lastRead.current === 0 || wait <= 0) {
      read();
    } else {
      timer.current ??= setTimeout(read, wait);
    }
  }, [snapshot, read]);

  useEffect(() => {
    const onFocus = () => {
      read();
    };
    // The window shown again (from the tray): a card closed with Escape comes back.
    const onVisible = () => {
      if (document.visibilityState !== "visible") return;
      setDismissed(false);
      read();
    };
    window.addEventListener("focus", onFocus);
    document.addEventListener("visibilitychange", onVisible);
    return () => {
      window.removeEventListener("focus", onFocus);
      document.removeEventListener("visibilitychange", onVisible);
    };
  }, [read]);

  const run = useCallback(
    async (action: (backend: Backend) => Promise<NotesView>) => {
      if (busy.current) return;
      busy.current = true;
      // A read on its way is older than the answer of this action.
      reads.current += 1;
      setPending(true);
      setError(null);
      try {
        const next = await action(backend);
        if (!mounted.current) return;
        setView(next);
        // A second "Synchronisieren" of a double click keeps the problem line as it was.
        if (next.problem !== "inProgress") setProblem(shownProblem(next.problem));
      } catch (caught) {
        if (mounted.current) setError(caught);
      } finally {
        busy.current = false;
        if (mounted.current) setPending(false);
      }
    },
    [backend],
  );

  const dismiss = useCallback(() => {
    setDismissed(true);
  }, []);

  const clearProblem = useCallback(() => {
    setProblem(null);
  }, []);

  const value = useMemo<Notes>(
    () => ({ view, problem, clearProblem, dismissed, dismiss, pending, error, run }),
    [view, problem, clearProblem, dismissed, dismiss, pending, error, run],
  );
  return <NotesContext.Provider value={value}>{children}</NotesContext.Provider>;
}
