// Many files on this disk suddenly look encrypted (UX 9.6; ADR 0001, amendment "suspicious local
// changes"). The folder stopped before anything went out, so the server holds the state from
// before. Two numbered steps, because the order matters: cut the device off first, then take the
// server's state back. "Get the state from the server" has the focus because it loses nothing (the
// changed files go to the recycle bin); "That was me" sends the files to every device. Both ask
// once more natively, with the folder and the number; "no" there leaves the dialog as it is.
// Escape closes without deciding; the folder stays stopped.

import { useId, useState } from "react";

import type { Warning } from "../backend/types";
import { useT, type Translate } from "../i18n";
import type { Open } from "../main/openDialog";
import { useBackend } from "../ui/backendContext";
import { Dialog } from "../ui/Dialog";
import { Feedback } from "../ui/parts";
import { errorText, useAction } from "../ui/useAsync";

export type SuspiciousWarning = Extract<Warning, { kind: "suspiciousChanges" }>;

/** The dialog's heading, also the banner's title. */
export function suspiciousTitle(warning: SuspiciousWarning, t: Translate): string {
  return t("suspicious.title", { count: warning.count, folder: warning.folderName });
}

export function SuspiciousDialog({
  warning,
  open,
  onClose,
}: {
  readonly warning: SuspiciousWarning;
  readonly open: Open;
  readonly onClose: () => void;
}) {
  const t = useT();
  const backend = useBackend();
  const titleId = useId();
  const bodyId = useId();
  const action = useAction();
  const [done, setDone] = useState<{ readonly text: string; readonly reverted: boolean } | null>(
    null,
  );
  const title = suspiciousTitle(warning, t);

  if (done) {
    return (
      <Dialog labelledBy={titleId} onClose={onClose}>
        <h2 id={titleId} className="dialog-title">
          {title}
        </h2>
        <Feedback>{done.text}</Feedback>
        <div className="dialog-actions">
          {/* Once the folder syncs again, an earlier state of the whole folder is one step away,
              for damage that reached the server before (from another device, say). */}
          {done.reverted && (
            <button
              type="button"
              className="button secondary"
              onClick={() => {
                open({ kind: "restore", folderId: warning.folderId, tab: "versions" });
              }}
            >
              {t("suspicious.older")}
            </button>
          )}
          <button type="button" className="button primary" data-autofocus onClick={onClose}>
            {t("common.close")}
          </button>
        </div>
      </Dialog>
    );
  }

  return (
    <Dialog
      labelledBy={titleId}
      describedBy={bodyId}
      size="medium"
      role="alertdialog"
      closeOnOutside={false}
      onClose={onClose}
    >
      <h2 id={titleId} className="dialog-title">
        {title}
      </h2>
      <p id={bodyId} className="dialog-body">
        {t("suspicious.body")}
      </p>
      <ol className="steps">
        <li className="step">
          <p>{t("suspicious.step1")}</p>
        </li>
        <li className="step">
          <p>{t("suspicious.step2")}</p>
          <button
            type="button"
            className="button primary small"
            data-autofocus
            disabled={action.pending}
            onClick={() => {
              void action.run(async () => {
                const outcome = await backend.resolveSuspicious(warning.id, "revert");
                if (outcome.kind === "resolved") {
                  setDone({
                    text: t("suspicious.reverted", { count: outcome.count }),
                    reverted: true,
                  });
                }
              });
            }}
          >
            {t("suspicious.revert")}
          </button>
        </li>
      </ol>
      {action.error !== null && <Feedback tone="error">{errorText(action.error, t)}</Feedback>}
      <div className="dialog-actions">
        <button
          type="button"
          className="button secondary"
          disabled={action.pending}
          onClick={() => {
            void action.run(async () => {
              // "No" in the native question leaves the dialog and the stop as they are.
              const outcome = await backend.resolveSuspicious(warning.id, "continue");
              if (outcome.kind === "resolved") {
                setDone({ text: t("suspicious.meDone"), reverted: false });
              }
            });
          }}
        >
          {t("suspicious.me")}
        </button>
        <button type="button" className="button secondary" onClick={onClose}>
          {t("common.close")}
        </button>
      </div>
    </Dialog>
  );
}
