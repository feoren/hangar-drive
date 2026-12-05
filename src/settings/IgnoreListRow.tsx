// "Ignore list for all folders" (UX 11): the app's own list of names that no folder of this device
// syncs, made with the common ones on the first start. The button opens it in the person's text
// editor, the way "Edit ignore list" does for one folder; the window names no path, the shell
// knows the one file. Once it is open, a line says that saving applies it.

import { useId, useState } from "react";

import { useT } from "../i18n";
import { useBackend } from "../ui/backendContext";
import { Feedback } from "../ui/parts";
import { errorText, useAction } from "../ui/useAsync";

export function IgnoreListRow() {
  const t = useT();
  const backend = useBackend();
  const titleId = useId();
  const helpId = useId();
  const action = useAction();
  const [opened, setOpened] = useState(false);

  return (
    <div className="setting-row" role="group" aria-labelledby={titleId}>
      <div className="setting-text">
        <span id={titleId} className="setting-title">
          {t("settings.ignoreList")}
        </span>
        <span id={helpId} className="setting-help">
          {t("settings.ignoreListHelp")}
        </span>
      </div>
      <button
        type="button"
        className="button secondary"
        aria-describedby={`${titleId} ${helpId}`}
        disabled={action.pending}
        onClick={() => {
          setOpened(false);
          void action.run(async () => {
            await backend.editGlobalIgnoreFile();
            setOpened(true);
          });
        }}
      >
        {t("settings.ignoreListOpen")}
      </button>
      {(opened || action.error !== null) && (
        <div className="setting-feedback">
          {opened && action.error === null && (
            <Feedback tone="info">{t("settings.ignoreListHint")}</Feedback>
          )}
          {action.error !== null && <Feedback tone="error">{errorText(action.error, t)}</Feedback>}
        </div>
      )}
    </div>
  );
}
