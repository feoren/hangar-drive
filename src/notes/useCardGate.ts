// The input rules of the notes card over time (notesModel.ts): the card counts from the moment it
// is on screen, the window's focus starts and stops the second of looking, and a timer wakes the
// buttons when it is over. State changes only in timer and event callbacks, never while drawing.

import { useCallback, useEffect, useRef, useState } from "react";

import {
  acceptsInput,
  activeFrom,
  gateBlurred,
  gateFocused,
  gateShown,
  type CardGate,
} from "./notesModel";

export interface CardInput {
  /** The buttons look and act active. */
  readonly active: boolean;
  /** Whether a press now counts (`acceptsInput`). */
  readonly accepts: () => boolean;
}

export function useCardGate(): CardInput {
  const [gate, setGate] = useState<CardGate | null>(null);
  const [active, setActive] = useState(false);
  const current = useRef<CardGate | null>(null);

  // The card is on screen from its first frame; until then nothing counts.
  useEffect(() => {
    const id = setTimeout(() => {
      setGate(gateShown(Date.now(), document.hasFocus()));
    }, 0);
    const onFocus = () => {
      setGate((before) => (before === null ? before : gateFocused(before, Date.now())));
    };
    const onBlur = () => {
      setActive(false);
      setGate((before) => (before === null ? before : gateBlurred(before)));
    };
    window.addEventListener("focus", onFocus);
    window.addEventListener("blur", onBlur);
    return () => {
      clearTimeout(id);
      window.removeEventListener("focus", onFocus);
      window.removeEventListener("blur", onBlur);
    };
  }, []);

  useEffect(() => {
    current.current = gate;
    const from = gate === null ? null : activeFrom(gate);
    if (from === null) return undefined;
    const id = setTimeout(
      () => {
        setActive(true);
      },
      Math.max(0, from - Date.now()),
    );
    return () => {
      clearTimeout(id);
    };
  }, [gate]);

  const accepts = useCallback(() => {
    const now = current.current;
    return now !== null && acceptsInput(now, Date.now());
  }, []);

  return { active, accepts };
}
