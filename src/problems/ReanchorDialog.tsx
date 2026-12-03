// Continuing with the server's state after it showed an older one (UX 8.6): one decision per
// screen. Compare the folder number with another device; the same numbers lead straight to the
// shell's native question, which names the folder and what is lost (security review M4), so the
// window does not ask that again. Without another device, continue without comparing, after a
// sentence that says what that costs. Different numbers end the flow. Every confirm button holds
// back clicks for a second.

import { useId, useState } from "react";

import { useT } from "../i18n";
import { useBackend, useSnapshot } from "../ui/backendContext";
import { Dialog } from "../ui/Dialog";
import { ArmedButton, Feedback, Loading, NumberRows } from "../ui/parts";
import { errorText, useAction, useLoad } from "../ui/useAsync";

// "held": the person confirmed, and the folder stopped before anything went out because many
// files on this disk look encrypted; it is not running again (security review S1 of the
// re-anchor).
type Screen = "compare" | "blind" | "mismatch" | "done" | "held";

export function ReanchorDialog({
  folderId,
  folderName,
  onClose,
}: {
  readonly folderId: string;
  readonly folderName: string;
  readonly onClose: () => void;
}) {
  const t = useT();
  const backend = useBackend();
  const snapshot = useSnapshot();
  const hasOthers = snapshot.account?.hasOtherDevices ?? false;
  const [screen, setScreen] = useState<Screen>(hasOthers ? "compare" : "blind");
  const titleId = useId();
  const action = useAction();
  const app = t("app.name");

  // The shell asks natively with the folder and what is lost (security review M4), so the
  // window asks nothing more after the comparison; "no" there keeps the screen as it is.
  const go = (compared: boolean) => {
    void action.run(async () => {
      const outcome = await backend.reanchor(folderId, compared);
      if (outcome === "confirmed") setScreen("done");
      if (outcome === "held") setScreen("held");
    });
  };

  const title = {
    compare: t("older.compare.title"),
    blind: t("older.blind.title"),
    mismatch: t("older.mismatch.title"),
    done: t("older.done", { folder: folderName }),
    held: t("older.held.title", { folder: folderName }),
  }[screen];

  return (
    <Dialog
      key={screen}
      labelledBy={titleId}
      onClose={onClose}
      closeOnOutside={false}
      role="alertdialog"
    >
      <h2 id={titleId} className="dialog-title">
        {title}
      </h2>
      {screen === "compare" && (
        <CompareScreen
          folderId={folderId}
          folderName={folderName}
          onSame={() => {
            go(true);
          }}
          onDifferent={() => {
            setScreen("mismatch");
          }}
          onNoDevice={() => {
            setScreen("blind");
          }}
        />
      )}
      {screen === "compare" && action.error !== null && (
        <Feedback tone="error">{errorText(action.error, t)}</Feedback>
      )}
      {screen === "blind" && (
        <>
          <div className="dialog-body">
            <p>{t("older.blind.body", { app })}</p>
          </div>
          {action.error !== null && <Feedback tone="error">{errorText(action.error, t)}</Feedback>}
          <div className="dialog-actions">
            <button type="button" className="button secondary" data-autofocus onClick={onClose}>
              {t("common.cancel")}
            </button>
            <ArmedButton
              armKey={screen}
              onClick={() => {
                go(false);
              }}
            >
              {t("older.blind.go")}
            </ArmedButton>
          </div>
        </>
      )}
      {screen === "mismatch" && <MismatchScreen onClose={onClose} />}
      {screen === "held" && (
        <>
          <p className="dialog-body">{t("older.held.body")}</p>
          <div className="dialog-actions">
            <button type="button" className="button primary" data-autofocus onClick={onClose}>
              {t("common.close")}
            </button>
          </div>
        </>
      )}
      {screen === "done" && (
        <>
          {hasOthers && <p className="dialog-body">{t("older.donePerDevice")}</p>}
          <div className="dialog-actions">
            <button type="button" className="button primary" data-autofocus onClick={onClose}>
              {t("common.close")}
            </button>
          </div>
        </>
      )}
    </Dialog>
  );
}

function CompareScreen({
  folderId,
  folderName,
  onSame,
  onDifferent,
  onNoDevice,
}: {
  readonly folderId: string;
  readonly folderName: string;
  readonly onSame: () => void;
  readonly onDifferent: () => void;
  readonly onNoDevice: () => void;
}) {
  const t = useT();
  const backend = useBackend();
  const [loaded] = useLoad(() => backend.getFolderNumber(folderId), [backend, folderId]);
  return (
    <>
      <p className="dialog-body">
        {t("older.compare.body", { app: t("app.name"), folder: folderName })}
      </p>
      {loaded.status === "loading" && <Loading />}
      {loaded.status === "failed" && <Feedback tone="error">{errorText(loaded.error, t)}</Feedback>}
      {loaded.status === "ready" &&
        (loaded.data.kind === "offline" ? (
          <Feedback tone="info">{t("folder.number.offline", { app: t("app.name") })}</Feedback>
        ) : (
          <NumberRows rows={loaded.data.number} label={t("folder.menu.number")} />
        ))}
      <div className="dialog-actions">
        <button type="button" className="button secondary" data-autofocus onClick={onDifferent}>
          {t("older.compare.no")}
        </button>
        {loaded.status === "ready" && loaded.data.kind === "number" && (
          <ArmedButton armKey={loaded.data.number.groups.join("")} onClick={onSame}>
            {t("older.compare.yes")}
          </ArmedButton>
        )}
      </div>
      <p className="dialog-foot">
        <button type="button" className="link-button" onClick={onNoDevice}>
          {t("older.noDevice")}
        </button>
      </p>
    </>
  );
}

function MismatchScreen({ onClose }: { readonly onClose: () => void }) {
  const t = useT();
  const backend = useBackend();
  const action = useAction();
  const [copied, setCopied] = useState(false);
  return (
    <>
      <p className="dialog-body">{t("older.mismatch.body")}</p>
      {copied && <Feedback>{t("common.reportCopied")}</Feedback>}
      {action.error !== null && <Feedback tone="error">{errorText(action.error, t)}</Feedback>}
      <div className="dialog-actions">
        <button
          type="button"
          className="button secondary"
          onClick={() => {
            void action.run(async () => {
              await backend.copyErrorReport();
              setCopied(true);
            });
          }}
        >
          {t("common.copyReport")}
        </button>
        <button type="button" className="button primary" data-autofocus onClick={onClose}>
          {t("common.close")}
        </button>
      </div>
    </>
  );
}
