// The feedback line next to the button that started a restore (UX 9.1, 9.2), shared by the tabs
// of the restore view: the outcome in words, with "Undo" after a restore and "Cancel" while one
// waits for the daily budget.

import { useState } from "react";

import type { RestoreOutcome } from "../backend/types";
import { useT } from "../i18n";
import { useBackend } from "../ui/backendContext";
import { Feedback } from "../ui/parts";
import { useAction } from "../ui/useAsync";
import { outcomeView, type OutcomeView } from "./restoreText";

function OutcomeLine({
  view,
  onUndo,
  onCancelJob,
}: {
  readonly view: OutcomeView;
  readonly onUndo: (token: string) => void;
  readonly onCancelJob: (jobId: string) => void;
}) {
  const t = useT();
  const { undoToken, jobId } = view;
  return (
    <Feedback
      tone={view.tone}
      action={
        undoToken ? (
          <button
            type="button"
            className="link-button inline"
            onClick={() => {
              onUndo(undoToken);
            }}
          >
            {t("common.undo")}
          </button>
        ) : jobId ? (
          <button
            type="button"
            className="link-button inline"
            onClick={() => {
              onCancelJob(jobId);
            }}
          >
            {t("common.cancel")}
          </button>
        ) : undefined
      }
    >
      {view.text}
    </Feedback>
  );
}

export function useOutcome() {
  const backend = useBackend();
  const t = useT();
  const [view, setView] = useState<OutcomeView | null>(null);
  const action = useAction();
  const show = (outcome: RestoreOutcome, doneText: (count: number) => string) => {
    setView(outcomeView(outcome, t, doneText));
  };
  const line = view && (
    <OutcomeLine
      view={view}
      onUndo={(token) => {
        void action.run(async () => {
          await backend.undo(token);
          setView({ tone: "ok", text: t("common.undone"), undoToken: null, jobId: null });
        });
      }}
      onCancelJob={(jobId) => {
        void action.run(async () => {
          await backend.cancelRestore(jobId);
          setView(null);
        });
      }}
    />
  );
  return {
    show,
    line,
    clear: () => {
      setView(null);
    },
    action,
  };
}
