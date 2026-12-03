// "Place for new folders" (UX 11): where the folders the person brings from the account to this
// device are created. The row shows the place, "Change …" opens the native folder dialog of the
// shell (the window never sends a path), and "Reset" goes back to the default. Folders that already
// sync stay where they are. A chosen place that is gone (a drive that is not attached) or that the
// shell's checks refuse now (it lies in a folder that syncs since) stays chosen, and the row says
// where new folders go meanwhile.

import { useId, useState } from "react";

import type { FolderLocation, FolderLocationChoice } from "../backend/types";
import { useT } from "../i18n";
import { folderRefusalText } from "../main/BannerArea";
import { useBackend } from "../ui/backendContext";
import { Feedback, Loading, PathText } from "../ui/parts";
import { errorText, useAction, useLoad } from "../ui/useAsync";

type Refused = Extract<FolderLocationChoice, { kind: "refused" }>;

export function FolderLocationRow() {
  const t = useT();
  const backend = useBackend();
  const titleId = useId();
  const helpId = useId();
  const [loaded] = useLoad(() => backend.getFolderLocation(), [backend]);
  // The answer of the last change or reset replaces what was loaded.
  const [changed, setChanged] = useState<FolderLocation | null>(null);
  const [refused, setRefused] = useState<Refused | null>(null);
  const action = useAction();
  const app = t("app.name");
  const location = changed ?? (loaded.status === "ready" ? loaded.data : null);

  const change = () => {
    void action.run(async () => {
      const choice = await backend.chooseFolderLocation();
      if (choice.kind === "chosen") {
        setChanged(choice.location);
        setRefused(null);
      } else if (choice.kind === "refused") {
        setRefused(choice);
      }
    });
  };
  const reset = () => {
    void action.run(async () => {
      setChanged(await backend.resetFolderLocation());
      setRefused(null);
    });
  };

  return (
    <div className="setting-row location-row" role="group" aria-labelledby={titleId}>
      <div className="setting-text">
        <span id={titleId} className="setting-title">
          {t("settings.location")}
        </span>
        <span id={helpId} className="setting-help">
          {t("settings.locationHelp", { app })}
        </span>
        {location !== null && <PathText path={location.path} className="location-path" />}
      </div>
      {loaded.status === "loading" && changed === null && <Loading />}
      {location !== null && (
        <div className="location-actions">
          {location.kind !== "standard" && (
            <button
              type="button"
              className="button secondary"
              aria-describedby={titleId}
              disabled={action.pending}
              onClick={reset}
            >
              {t("settings.locationReset")}
            </button>
          )}
          <button
            type="button"
            className="button secondary"
            aria-describedby={`${titleId} ${helpId}`}
            disabled={action.pending}
            onClick={change}
          >
            {t("settings.locationChange")}
          </button>
        </div>
      )}
      {(location?.kind === "unreachable" ||
        location?.kind === "refused" ||
        refused !== null ||
        action.error !== null ||
        loaded.status === "failed") && (
        <div className="setting-feedback">
          {(location?.kind === "unreachable" || location?.kind === "refused") && (
            <Feedback tone="info">
              {t(
                location.kind === "unreachable"
                  ? "settings.locationUnreachable"
                  : "settings.locationRefused",
                { path: location.path, fallback: location.fallback, app },
              )}
            </Feedback>
          )}
          {refused !== null && <Feedback tone="error">{refusalText(refused, t)}</Feedback>}
          {action.error !== null && <Feedback tone="error">{errorText(action.error, t)}</Feedback>}
          {loaded.status === "failed" && changed === null && (
            <Feedback tone="error">{errorText(loaded.error, t)}</Feedback>
          )}
        </div>
      )}
    </div>
  );
}

/** A place inside a synced folder has its own sentence; the other reasons read as for a folder. */
function refusalText(refused: Refused, t: ReturnType<typeof useT>): string {
  return refused.reason === "nested"
    ? t("settings.locationNested", { folder: refused.folder ?? "" })
    : folderRefusalText(refused.reason, refused.folder, t);
}
