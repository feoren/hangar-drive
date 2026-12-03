// The three places updates show up: a quiet hint in the header while an update waits (one click
// installs it after the native question), the dialog of "Check for updates" in the main menu, and
// the Updates group in Settings: the version with its status line and one button, and the "on its
// own" switch. The group is the app's "About" as well, so it ends with the licenses.

import { useId } from "react";

import { useLanguage, useT } from "../i18n";
import { LicensesRow } from "../settings/LicensesDialog";
import { SettingsGroup, SwitchRow } from "../settings/SettingRows";
import { Dialog } from "../ui/Dialog";
import { UpdateIcon } from "../ui/icons";
import { Feedback, Loading } from "../ui/parts";
import { errorText, useAction } from "../ui/useAsync";
import { formatVersion } from "../version";
import { useUpdates, type Updates } from "./UpdatesContext";
import {
  failureText,
  hintLabel,
  hintTitle,
  shownPercent,
  updateHint,
  updateStatusLine,
} from "./updateState";

/** Installs from one of these views, whose failure the shared state already shows. */
function installHere(updates: Updates): void {
  updates.install().catch(() => undefined);
}

/**
 * The header's hint, next to the status. Nothing while no update waits. A click installs the
 * waiting update (the shell asks natively first); after a failed install it opens the dialog,
 * which says what went wrong.
 */
export function UpdateHint({ onShowFailure }: { readonly onShowFailure: () => void }) {
  const t = useT();
  const updates = useUpdates();
  const hint = updateHint(updates.state);
  if (hint === null) return null;
  const label = hintLabel(hint, t);
  const title = hintTitle(hint, t);
  const busy = hint.kind === "installing" || hint.kind === "restarting";
  const fill = hint.kind === "installing" ? hint.percent : null;
  return (
    <button
      type="button"
      className={`update-hint${hint.kind === "failed" ? " is-failed" : ""}`}
      title={title}
      // The name starts with the visible word, so voice control finds it by what it shows.
      aria-label={label === title ? label : `${label}: ${title}`}
      aria-disabled={busy || undefined}
      onClick={() => {
        if (busy) return;
        if (hint.kind === "failed") {
          onShowFailure();
          return;
        }
        installHere(updates);
      }}
    >
      {fill !== null && (
        <span
          className="update-hint-fill"
          style={{ width: `${String(fill)}%` }}
          aria-hidden="true"
        />
      )}
      <UpdateIcon size={16} />
      <span className="update-hint-label">{label}</span>
    </button>
  );
}

/** The download as a bar; without a size it runs as an indeterminate bar. */
function UpdateProgress({ percent }: { readonly percent: number | null }) {
  const t = useT();
  const shown = shownPercent(percent);
  return (
    <progress
      className="update-progress"
      max={100}
      value={shown ?? undefined}
      aria-label={
        shown === null
          ? t("updater.installing")
          : t("updater.installingPercent", { percent: shown })
      }
    />
  );
}

/** "Check for updates": what the check the person started found, and what to do with it. */
export function UpdateDialog({ onClose }: { readonly onClose: () => void }) {
  const t = useT();
  const updates = useUpdates();
  const titleId = useId();
  const { state } = updates;
  const app = t("app.name");
  const close = () => {
    updates.dismiss();
    onClose();
  };

  let body;
  let actions;
  const closeButton = (primary: boolean) => (
    <button
      type="button"
      className={`button ${primary ? "primary" : "secondary"}`}
      data-autofocus={primary || undefined}
      onClick={close}
    >
      {t("common.close")}
    </button>
  );
  switch (state.kind) {
    case "off":
      body = <p className="dialog-body">{t("updater.off", { app })}</p>;
      actions = closeButton(true);
      break;
    case "idle":
    case "checking":
      body = <Loading />;
      actions = closeButton(false);
      break;
    case "current":
      body = <Feedback>{t("updater.current", { app })}</Feedback>;
      actions = closeButton(true);
      break;
    case "available":
      body = (
        <>
          <p className="dialog-body">
            {t("updater.available", { version: formatVersion(state.version) })}
          </p>
          <p className="dialog-body muted">{t("updater.availableBody", { app })}</p>
        </>
      );
      actions = (
        <>
          <button type="button" className="button secondary" onClick={close}>
            {t("updater.later")}
          </button>
          <button
            type="button"
            className="button primary"
            data-autofocus
            onClick={() => {
              installHere(updates);
            }}
          >
            {t("update.now")}
          </button>
        </>
      );
      break;
    case "installing":
      body = (
        <>
          <p className="dialog-body" role="status">
            {t("updater.installing")}
          </p>
          <UpdateProgress percent={state.percent} />
        </>
      );
      actions = null;
      break;
    case "restarting":
      body = (
        <p className="dialog-body" role="status">
          {t("updater.restarting", { version: formatVersion(state.version), app })}
        </p>
      );
      actions = null;
      break;
    case "failed":
      body = <Feedback tone="error">{failureText(state, t)}</Feedback>;
      actions = (
        <>
          {closeButton(false)}
          <button
            type="button"
            className="button primary"
            data-autofocus
            onClick={() => {
              if (state.during === "check") updates.check();
              else installHere(updates);
            }}
          >
            {t("updater.retry")}
          </button>
        </>
      );
      break;
  }

  return (
    <Dialog labelledBy={titleId} onClose={close} focusKey={state.kind}>
      <h2 id={titleId} className="dialog-title">
        {t("updater.title")}
      </h2>
      {body}
      {actions !== null && <div className="dialog-actions">{actions}</div>}
    </Dialog>
  );
}

/**
 * The Updates group of Settings: the version this is, with the update status below it and the one
 * button next to it, then the switch for checks on its own. A build without in-app updates shows
 * the version and says where new versions come from.
 */
export function UpdatesSection({ version }: { readonly version: string | null }) {
  const t = useT();
  const language = useLanguage();
  const updates = useUpdates();
  const lineId = useId();
  const saving = useAction();
  const { state } = updates;
  const app = t("app.name");
  const line = updateStatusLine(state, updates.checkedAt, language, t);
  const busy =
    state.kind === "checking" || state.kind === "installing" || state.kind === "restarting";
  const install = state.kind === "available";
  const title = version === null ? app : t("settings.version", { version });

  return (
    <SettingsGroup title={t("updater.title")}>
      <div className="settings-card">
        <div className="setting-row">
          <div className="setting-text">
            <span className="setting-title">{title}</span>
            {/* Always there, so a screen reader hears every change of the status. */}
            <span
              id={lineId}
              className={`setting-help${state.kind === "failed" ? " is-error" : ""}`}
              role="status"
            >
              {line}
            </span>
          </div>
          {state.kind !== "off" && (
            <button
              type="button"
              className={`button ${install ? "primary" : "secondary"}`}
              aria-describedby={lineId}
              disabled={busy}
              onClick={() => {
                if (install) installHere(updates);
                else updates.check();
              }}
            >
              {install ? t("update.now") : t("updater.check")}
            </button>
          )}
          {state.kind === "installing" && (
            <div className="setting-feedback">
              <UpdateProgress percent={state.percent} />
            </div>
          )}
        </div>
        {state.kind !== "off" && (
          <SwitchRow
            label={t("updater.auto")}
            help={t("updater.autoHelp", { app })}
            checked={updates.auto}
            disabled={saving.pending}
            onChange={(on) => {
              void saving.run(() => updates.setAuto(on));
            }}
          >
            {saving.error !== null && (
              <Feedback tone="error">{errorText(saving.error, t)}</Feedback>
            )}
          </SwitchRow>
        )}
        <LicensesRow />
      </div>
    </SettingsGroup>
  );
}
