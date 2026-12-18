// The Hangar family in the settings (UX 11): Hangar, Hangar Note and Hangar Backup, each a row
// with its logo, its name, one line on what it is for and one button. "Open" starts the app when it is installed,
// "Learn more" opens its product page in the browser otherwise; both through the shell, which
// knows the program and the page, so the window only ever names an app. Whether an app is
// installed is asked anew when the settings open and whenever the window gets the focus back, so
// an app installed meanwhile reads "Open" without a restart. A failure shows under its row.
// Below them, once Hangar's notes folder exists, the switch that syncs it (notes/NotesSetting.tsx).

import { useEffect, useId } from "react";

import hangarBackupLogo from "../assets/family/hangar-backup.svg";
import hangarLogo from "../assets/family/hangar.svg";
import hangarNoteLogo from "../assets/family/hangar-note.svg";
import type { FamilyApp, FamilyMember } from "../backend/types";
import { useT, type MessageKey } from "../i18n";
import { NotesSetting } from "../notes/NotesSetting";
import { useBackend } from "../ui/backendContext";
import { Feedback } from "../ui/parts";
import { errorText, useAction, useLoad } from "../ui/useAsync";
import { SettingsGroup } from "./SettingRows";

interface Sister {
  readonly app: FamilyApp;
  readonly name: MessageKey;
  readonly line: MessageKey;
  readonly logo: string;
}

/** The sister apps in the order the settings list them. */
export const SISTERS: readonly Sister[] = [
  { app: "hangar", name: "family.hangar", line: "family.hangar.line", logo: hangarLogo },
  {
    app: "hangar-note",
    name: "family.hangarNote",
    line: "family.hangarNote.line",
    logo: hangarNoteLogo,
  },
  {
    app: "hangar-backup",
    name: "family.hangarBackup",
    line: "family.hangarBackup.line",
    logo: hangarBackupLogo,
  },
];

export function FamilySection() {
  const t = useT();
  const backend = useBackend();
  const [family, reload] = useLoad(() => backend.getFamily(), [backend]);

  useEffect(() => {
    window.addEventListener("focus", reload);
    return () => {
      window.removeEventListener("focus", reload);
    };
  }, [reload]);

  // Until the shell answered there is no right button to show; a shell without the command
  // leaves the group out.
  if (family.status !== "ready") return null;

  return (
    <SettingsGroup title={t("settings.family")}>
      <div className="settings-card">
        {SISTERS.map((sister) => (
          <SisterRow
            key={sister.app}
            sister={sister}
            installed={isInstalled(family.data, sister.app)}
            onFailed={reload}
          />
        ))}
        <NotesSetting />
      </div>
    </SettingsGroup>
  );
}

function isInstalled(family: readonly FamilyMember[], app: FamilyApp): boolean {
  return family.some((member) => member.app === app && member.installed);
}

function SisterRow({
  sister,
  installed,
  onFailed,
}: {
  readonly sister: Sister;
  readonly installed: boolean;
  /** Asks again, so an app uninstalled meanwhile turns to "Learn more". */
  readonly onFailed: () => void;
}) {
  const t = useT();
  const backend = useBackend();
  const action = useAction();
  const helpId = useId();
  const name = t(sister.name);
  return (
    <div className="setting-row family-row">
      <img className="family-logo" src={sister.logo} alt="" width={28} height={28} />
      <div className="setting-text">
        <span className="setting-title">{name}</span>
        <span id={helpId} className="setting-help">
          {t(sister.line)}
        </span>
      </div>
      <button
        type="button"
        className="button secondary"
        aria-label={t(installed ? "family.openApp" : "family.learnMoreApp", { name })}
        aria-describedby={helpId}
        disabled={action.pending}
        onClick={() => {
          void action
            .run(async () => {
              if (installed) await backend.openSibling(sister.app);
              else await backend.openSiblingPage(sister.app);
              return true;
            })
            .then((done) => {
              if (done !== true) onFailed();
            });
        }}
      >
        {t(installed ? "family.open" : "family.learnMore")}
      </button>
      {action.error !== null && (
        <div className="setting-feedback">
          <Feedback tone="error">{errorText(action.error, t)}</Feedback>
        </div>
      )}
    </div>
  );
}
