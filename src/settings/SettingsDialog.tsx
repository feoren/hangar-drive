// Settings (UX 11), as cards of rows in five groups: what people change most on top, what
// starts over at the bottom and set apart.
//   General: "Start at sign-in", the network tiles in the header, "exclude generated folders
//            automatically", the ignore list for all folders (IgnoreListRow.tsx), the language,
//            the place for new folders (FolderLocationRow.tsx).
//   Updates: the version with the update status and its one button, then the "on its own" switch
//            (update/UpdateViews.tsx).
//   Account: server, storage and how long earlier versions are kept, the account's notices and
//            the two honest notes about encryption.
//   Hangar family: the sister apps Hangar and Hangar Note, each with "Open" or "Learn more"
//                  (FamilySection.tsx). Not a setting, so below the app's own groups.
//   Troubleshooting: "Save error report", and "Reset this device" in a card of its own.
// Every control saves at once; its state is the feedback, an error shows right below it. The
// title and "Close" stay in place while the groups scroll between them.

import { useId, useState } from "react";

import { HANGAR_DRIVE_BUILD } from "../buildInfo";
import { formatSize } from "../format";
import { isLanguage, LANGUAGE_NAMES, LANGUAGES, useLanguage, useT } from "../i18n";
import { formatCombo, FIXED_KEYS, SHORTCUTS } from "../shortcuts";
import { useLanguageSetting, useTrafficSetting } from "../ui/appContext";
import { useBackend, useSnapshot } from "../ui/backendContext";
import { Dialog } from "../ui/Dialog";
import { Feedback, Loading } from "../ui/parts";
import { errorText, useAction, useLoad } from "../ui/useAsync";
import { formatVersion, withBuild } from "../version";
import { PendingResetWarning } from "../setup/PendingReset";
import { UpdatesSection } from "../update/UpdateViews";
import { FamilySection } from "./FamilySection";
import { FolderLocationRow } from "./FolderLocationRow";
import { IgnoreListRow } from "./IgnoreListRow";
import { SettingsGroup, SwitchRow } from "./SettingRows";

export function SettingsDialog({ onClose }: { readonly onClose: () => void }) {
  const t = useT();
  const backend = useBackend();
  const titleId = useId();
  const [about] = useLoad(() => backend.getAbout(), [backend]);
  // A release build carries its build number in the version (X.Y.Z+B); a development build only
  // gets it from vite.config.ts. Shown as X.Y.Z-B (ADR 0002).
  const version =
    about.status === "ready"
      ? formatVersion(withBuild(about.data.version, about.data.build ?? HANGAR_DRIVE_BUILD))
      : null;

  return (
    <Dialog labelledBy={titleId} size="medium" className="settings-dialog" onClose={onClose}>
      {/* Focus starts at the top, so the window does not scroll to a control further down. */}
      <h2 id={titleId} className="dialog-title" tabIndex={-1} data-autofocus>
        {t("settings.title")}
      </h2>
      <div className="settings">
        <GeneralSection />
        <UpdatesSection version={version} />
        <AccountSection />
        <FamilySection />
        <ProblemsSection />
      </div>
      <div className="dialog-actions">
        <button type="button" className="button secondary" onClick={onClose}>
          {t("common.close")}
        </button>
      </div>
    </Dialog>
  );
}

function GeneralSection() {
  const t = useT();
  const backend = useBackend();
  const setting = useLanguageSetting();
  const traffic = useTrafficSetting();
  const languageId = useId();
  const [settings, reload] = useLoad(() => backend.getSettings(), [backend]);
  const action = useAction();
  const generated = useAction();

  return (
    <SettingsGroup title={t("settings.general")}>
      <div className="settings-card">
        {settings.status === "loading" && (
          <div className="setting-row">
            <Loading />
          </div>
        )}
        {settings.status === "failed" && (
          <div className="setting-row">
            <Feedback tone="error">{errorText(settings.error, t)}</Feedback>
          </div>
        )}
        {settings.status === "ready" && (
          <SwitchRow
            label={t("settings.autostart")}
            help={t("settings.autostartHelp")}
            checked={settings.data.autostart}
            disabled={action.pending}
            onChange={(on) => {
              void action.run(async () => {
                await backend.setAutostart(on);
                reload();
              });
            }}
          >
            {action.error !== null && (
              <Feedback tone="error">{errorText(action.error, t)}</Feedback>
            )}
          </SwitchRow>
        )}
        <SwitchRow
          label={t("settings.showTraffic")}
          checked={traffic.shown}
          onChange={(on) => {
            traffic.change(on);
          }}
        />
        {/* Off asks about every generated folder again; nothing is deleted either way. */}
        {settings.status === "ready" && (
          <SwitchRow
            label={t("settings.autoExcludeGenerated")}
            help={t("settings.autoExcludeGeneratedHelp")}
            checked={settings.data.autoExcludeGenerated}
            disabled={generated.pending}
            onChange={(on) => {
              void generated.run(async () => {
                await backend.setAutoExcludeGenerated(on);
                reload();
              });
            }}
          >
            {generated.error !== null && (
              <Feedback tone="error">{errorText(generated.error, t)}</Feedback>
            )}
          </SwitchRow>
        )}
        <IgnoreListRow />
        <div className="setting-row">
          <label className="setting-text" htmlFor={languageId}>
            <span className="setting-title">{t("settings.language")}</span>
          </label>
          <select
            id={languageId}
            className="select"
            value={setting.choice}
            onChange={(event) => {
              const value = event.target.value;
              if (value === "system" || isLanguage(value)) setting.change(value);
            }}
          >
            <option value="system">{t("settings.languageSystem")}</option>
            {LANGUAGES.map((code) => (
              <option key={code} value={code} lang={code}>
                {LANGUAGE_NAMES[code]}
              </option>
            ))}
          </select>
        </div>
        <FolderLocationRow />
      </div>
    </SettingsGroup>
  );
}

/** What the account is, as label and value pairs, then its notices and the encryption notes. */
function AccountSection() {
  const t = useT();
  const language = useLanguage();
  const snapshot = useSnapshot();
  const { account, storage } = snapshot;
  const share =
    storage && storage.quota > 0 ? Math.min(100, (storage.used / storage.quota) * 100) : null;
  return (
    <SettingsGroup title={t("settings.account")}>
      {account && (
        <dl className="settings-card">
          <div className="setting-row">
            <dt className="setting-title">{t("settings.serverLabel")}</dt>
            <dd className="setting-value">{account.host}</dd>
          </div>
          {storage && (
            <div className="setting-row">
              <dt className="setting-title">{t("settings.storageLabel")}</dt>
              <dd className="setting-value">
                {t("settings.storageValue", {
                  used: formatSize(language, storage.used),
                  quota: formatSize(language, storage.quota),
                })}
                {share !== null && (
                  <span className="storage-meter" aria-hidden="true">
                    <span style={{ width: `${String(share)}%` }} />
                  </span>
                )}
              </dd>
            </div>
          )}
          <div className="setting-row">
            <dt className="setting-title">{t("folder.menu.versions")}</dt>
            <dd className="setting-value">
              {t("settings.keptFor", { days: account.retentionDays })}
            </dd>
          </div>
        </dl>
      )}
      <div className="settings-notes">
        {snapshot.notices.map((notice, index) => (
          // Two devices can each reach their budget: the kind alone is not unique.
          <p key={`${notice.kind}-${String(index)}`} className="settings-note is-notice">
            {noticeText(notice, t)}
          </p>
        ))}
        <p className="settings-note">{t("settings.serverNote")}</p>
        <p className="settings-note">{t("settings.localNote")}</p>
      </div>
    </SettingsGroup>
  );
}

/** The error report, then "Reset this device" in a card of its own, the last thing here. */
function ProblemsSection() {
  const t = useT();
  return (
    <SettingsGroup title={t("settings.problems")}>
      <div className="settings-card">
        <ErrorReport />
      </div>
      <div className="settings-card is-danger">
        <ResetDevice />
      </div>
    </SettingsGroup>
  );
}

export function noticeText(
  notice: ReturnType<typeof useSnapshot>["notices"][number],
  t: ReturnType<typeof useT>,
): string {
  switch (notice.kind) {
    case "quota":
      return t("notice.quota");
    case "retained":
      return t("notice.retained");
    case "budgetDevice":
      return t("notice.budgetDevice", { device: notice.device });
    case "budgetAccount":
      return t("notice.budgetAccount");
    case "serverDisk":
      return t("notice.serverDisk");
    case "minCount":
      return t("notice.minCount", { days: notice.days });
    case "olderAccountState":
      return t("notice.olderAccountState", { app: t("app.name") });
  }
}

/** "Save error report": shown before saving, so nobody wonders what leaves the computer. */
function ErrorReport() {
  const t = useT();
  const backend = useBackend();
  const action = useAction();
  const helpId = useId();
  const previewId = useId();
  const [preview, setPreview] = useState<string | null>(null);
  const [saved, setSaved] = useState<string | null>(null);
  return (
    <div className="setting-row">
      <div className="setting-text">
        <span className="setting-title">{t("settings.report")}</span>
        <span id={helpId} className="setting-help">
          {t("settings.reportHelp")}
        </span>
      </div>
      {preview === null && (
        // Short on screen beside its title; the full action is its name for screen readers.
        <button
          type="button"
          className="button secondary"
          aria-label={t("settings.saveReport")}
          aria-describedby={helpId}
          disabled={action.pending}
          onClick={() => {
            void action.run(async () => {
              const text = await backend.previewErrorReport();
              setSaved(null);
              setPreview(text);
            });
          }}
        >
          {t("settings.reportButton")}
        </button>
      )}
      {preview !== null && (
        <div className="setting-feedback">
          <p id={previewId} className="setting-title">
            {t("settings.reportPreview")}
          </p>
          <pre className="report-preview" tabIndex={0} aria-labelledby={previewId}>
            {preview}
          </pre>
          <div className="group-actions">
            <button
              type="button"
              className="button secondary"
              onClick={() => {
                setPreview(null);
                setSaved(null);
              }}
            >
              {t("common.cancel")}
            </button>
            <button
              type="button"
              className="button primary"
              disabled={action.pending}
              onClick={() => {
                void action.run(async () => {
                  const result = await backend.saveErrorReport();
                  if (result.kind === "saved") {
                    setSaved(result.path);
                    setPreview(null);
                  }
                });
              }}
            >
              {t("common.save")}
            </button>
          </div>
        </div>
      )}
      {(saved !== null || action.error !== null) && (
        <div className="setting-feedback">
          {saved !== null && <Feedback>{t("common.saved", { path: saved })}</Feedback>}
          {action.error !== null && <Feedback tone="error">{errorText(action.error, t)}</Feedback>}
        </div>
      )}
    </div>
  );
}

/**
 * "Reset this device": forgets the account here, the files stay. The shell asks natively before
 * it acts (security review M4), so the window asks nothing itself; afterwards the snapshot says
 * the setup is needed and the window shows the welcome. "No" there changes nothing.
 */
function ResetDevice() {
  const t = useT();
  const backend = useBackend();
  const action = useAction();
  const helpId = useId();
  const app = t("app.name");
  // A recovery that is not finished: the shell asked nothing; the window explains first.
  const [pending, setPending] = useState(false);
  if (pending) {
    return (
      <div className="setting-row">
        <div className="setting-feedback">
          <PendingResetWarning
            onCancel={() => {
              setPending(false);
            }}
          />
        </div>
      </div>
    );
  }
  return (
    <div className="setting-row">
      <div className="setting-text">
        <span className="setting-title">{t("reset.action")}</span>
        <span id={helpId} className="setting-help">
          {t("reset.help", { app })}
        </span>
      </div>
      <button
        type="button"
        className="button secondary is-danger"
        aria-label={t("reset.action")}
        aria-describedby={helpId}
        disabled={action.pending}
        onClick={() => {
          void action.run(async () => {
            const outcome = await backend.resetDevice();
            if (outcome === "recoveryPending") setPending(true);
          });
        }}
      >
        {t("reset.button")}
      </button>
      {action.error !== null && (
        <div className="setting-feedback">
          <Feedback tone="error">{errorText(action.error, t)}</Feedback>
        </div>
      )}
    </div>
  );
}

export function HelpDialog({ onClose }: { readonly onClose: () => void }) {
  const t = useT();
  const titleId = useId();
  const keys = [
    ...SHORTCUTS.map((shortcut) => ({ combo: shortcut.combo, label: shortcut.label })),
    ...FIXED_KEYS,
  ];
  return (
    <Dialog labelledBy={titleId} onClose={onClose}>
      <h2 id={titleId} className="dialog-title">
        {t("help.title")}
      </h2>
      <p className="dialog-body">{t("help.body", { app: t("app.name") })}</p>
      <h3 className="section-label">{t("help.keys")}</h3>
      <dl className="keys">
        {keys.map((entry) => (
          <div key={entry.label} className="key-row">
            <dt>
              <kbd>{formatCombo(entry.combo, t)}</kbd>
            </dt>
            <dd>{t(entry.label)}</dd>
          </div>
        ))}
      </dl>
      <div className="dialog-actions">
        <button type="button" className="button primary" data-autofocus onClick={onClose}>
          {t("common.close")}
        </button>
      </div>
    </Dialog>
  );
}
