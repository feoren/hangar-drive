// The licenses of the third-party components (THIRD_PARTY_NOTICES.md), reached from the Updates
// group of Settings, which shows the version and so is the app's "About": the one place people
// look for them, and out of the way of everything else. The shell reads the file the app ships
// only when the dialog opens, so the text is neither in the window's code nor loaded before.

import { useId, useState } from "react";

import { useT } from "../i18n";
import { useBackend } from "../ui/backendContext";
import { Dialog } from "../ui/Dialog";
import { Feedback, Loading } from "../ui/parts";
import { errorText, useLoad } from "../ui/useAsync";

/** The row "Licenses" with its button; the dialog opens over Settings. */
export function LicensesRow() {
  const t = useT();
  const helpId = useId();
  const [open, setOpen] = useState(false);
  return (
    <div className="setting-row">
      <div className="setting-text">
        <span className="setting-title">{t("licenses.title")}</span>
        <span id={helpId} className="setting-help">
          {t("licenses.help", { app: t("app.name") })}
        </span>
      </div>
      <button
        type="button"
        className="button secondary"
        aria-describedby={helpId}
        onClick={() => {
          setOpen(true);
        }}
      >
        {t("licenses.show")}
      </button>
      {open && (
        <LicensesDialog
          onClose={() => {
            setOpen(false);
          }}
        />
      )}
    </div>
  );
}

export function LicensesDialog({ onClose }: { readonly onClose: () => void }) {
  const t = useT();
  const backend = useBackend();
  const titleId = useId();
  const introId = useId();
  const [notices] = useLoad(() => backend.getLicenses(), [backend]);
  return (
    <Dialog labelledBy={titleId} describedBy={introId} size="large" onClose={onClose}>
      <h2 id={titleId} className="dialog-title">
        {t("licenses.title")}
      </h2>
      <p id={introId} className="dialog-body">
        {t("licenses.intro", { app: t("app.name") })}
      </p>
      {notices.status === "loading" && <Loading />}
      {notices.status === "failed" && (
        <Feedback tone="error">{errorText(notices.error, t)}</Feedback>
      )}
      {notices.status === "ready" && (
        // Focusable, so the keys scroll it; English legal text, marked as such for screen readers.
        <pre
          className="report-preview licenses-text"
          tabIndex={0}
          lang="en"
          aria-labelledby={titleId}
        >
          {notices.data}
        </pre>
      )}
      <div className="dialog-actions">
        <button type="button" className="button primary" data-autofocus onClick={onClose}>
          {t("common.close")}
        </button>
      </div>
    </Dialog>
  );
}
