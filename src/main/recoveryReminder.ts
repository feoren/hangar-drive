// The recovery sheet reminder (UX 10.3) as the banner area sees it. The engine decides whether it
// is due; the window only asks. It asks when the window starts, again whenever a dialog closes
// (a new code made in Devices or through the banner's "Neu drucken" ends the reminder, and so
// does a confirmation on another path), and once a day, because the app runs in the tray for
// weeks without the window starting again.

import { useCallback, useEffect, useRef, useState } from "react";

import type { RecoveryReminder } from "../backend/types";
import { useBackend, useNow } from "../ui/backendContext";

const DAY = 24 * 60 * 60 * 1000;

export interface RecoveryReminderState {
  /** The last answer; null until the first one arrived. */
  readonly reminder: RecoveryReminder | null;
  /** "Ich habe es noch": tells the engine, then hides the reminder. */
  readonly confirm: () => Promise<void>;
}

export function useRecoveryReminder(dialogOpen: boolean): RecoveryReminderState {
  const backend = useBackend();
  const day = Math.floor(useNow() / DAY);
  const [reminder, setReminder] = useState<RecoveryReminder | null>(null);
  // Counts the confirmations: an answer asked for before one must not bring the reminder back.
  const confirmations = useRef(0);

  useEffect(() => {
    // Under an open dialog nothing would show it; the answer after closing is the one that counts.
    if (dialogOpen) return;
    let current = true;
    const asked = confirmations.current;
    void backend.getRecoveryReminder().then(
      (answer) => {
        if (current && asked === confirmations.current) setReminder(answer);
      },
      // A reminder is never worth an error line: a failed read keeps the last answer.
      () => undefined,
    );
    return () => {
      current = false;
    };
  }, [backend, dialogOpen, day]);

  const confirm = useCallback(async () => {
    confirmations.current += 1;
    await backend.confirmRecoveryReminder();
    setReminder({ due: false, reason: null });
  }, [backend]);

  return { reminder, confirm };
}
