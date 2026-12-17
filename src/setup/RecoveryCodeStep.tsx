// The recovery code (UX 4.2 step 2), also used after a recovery (4.4) and for a new code (10.3):
// show it and keep it. Saving it as a file is the one click of this step: the check group is
// confirmed by itself and the step is done. Printed instead, the person types one group back. A
// key that was only copied is not kept yet (the clipboard is cleared), so it leads nowhere, and
// the step cannot be skipped.
// The step shows the key, one sentence and one button. Printing, copying and what else the sheet
// carries (server, account, the link to paste during a recovery) sit folded under "Other ways",
// because only saving needs attention here.

import { useId, useState, type ReactNode } from "react";

import type { RecoveryCode } from "../backend/types";
import { normalizeCode } from "../domain/codes";
import { groupHex } from "../domain/links";
import { useLanguage, useT } from "../i18n";
import { useBackend } from "../ui/backendContext";
import { CodeGroups, Feedback } from "../ui/parts";
import { setupErrorText, useAction } from "../ui/useAsync";
import { recoverySheetDocument } from "./recoverySheet";

/** Characters in one group of the recovery code. */
const GROUP_LENGTH = 4;

interface Props {
  readonly code: RecoveryCode;
  /** The title element id, so the surrounding dialog or page can point at it. */
  readonly titleId: string;
  /** "Step 2 of 3" above the title, or nothing. */
  readonly step?: ReactNode;
  /** A sentence before the code ("The old code is used up now ..."). */
  readonly intro?: string;
  readonly onConfirmed: () => void;
  /** Extra buttons on the left of the action row (Back, Cancel). */
  readonly secondary?: ReactNode;
  /** The device that made the code, printed on the sheet. */
  readonly deviceName?: string | undefined;
  /** The file is saved; the caller may take away what would make the file worthless (Back). */
  readonly onSaved?: () => void;
}

export function RecoveryCodeStep({
  code,
  titleId,
  step,
  intro,
  onConfirmed,
  secondary,
  deviceName,
  onSaved,
}: Props) {
  const t = useT();
  const language = useLanguage();
  const backend = useBackend();
  const sheetDocument = () => recoverySheetDocument(code, t, language, Date.now(), deviceName);
  const [phase, setPhase] = useState<"show" | "check">("show");
  const [saved, setSaved] = useState(false);
  /** The saved key is being confirmed; for a new account this creates it on the server. */
  const [confirming, setConfirming] = useState(false);
  const [printed, setPrinted] = useState(false);
  /** `again`: the place was refused, offer to choose another one right at the message. */
  const [feedback, setFeedback] = useState<{
    tone: "ok" | "error";
    text: string;
    again?: boolean;
  } | null>(null);
  const [typed, setTyped] = useState("");
  const [wrong, setWrong] = useState(false);
  const action = useAction();
  const inputId = useId();
  const messageId = useId();

  const check = async (value: string) => {
    const result = await backend.confirmRecoveryGroup(normalizeCode(value));
    // "declined": the person kept the old code in the native question; nothing to say.
    if (result === "confirmed") onConfirmed();
    else if (result === "wrong") {
      setWrong(true);
      setPhase("check");
    }
  };
  const confirm = (value: string) => {
    if (value.trim() === "") return;
    void action.run(() => check(value));
  };
  /** The group the app asks for: a saved file holds it, so nobody has to type it. */
  const askedGroup = code.groups[code.checkGroup - 1] ?? "";

  if (phase === "check") {
    return (
      <form
        className="step-form"
        onSubmit={(event) => {
          event.preventDefault();
          confirm(typed);
        }}
      >
        {step}
        <h1 id={titleId} className="step-title" tabIndex={-1}>
          {t("recovery.check.title")}
        </h1>
        <p className="step-body">{t("recovery.check.body", { group: code.checkGroup })}</p>
        <div className="field">
          <label htmlFor={inputId} className="field-label">
            {t("recovery.check.label", { group: code.checkGroup })}
          </label>
          <input
            id={inputId}
            className="input code-input"
            value={typed}
            maxLength={8}
            autoComplete="off"
            autoCapitalize="characters"
            spellCheck={false}
            data-autofocus
            autoFocus
            aria-invalid={wrong ? true : undefined}
            aria-describedby={messageId}
            onChange={(event) => {
              const value = event.target.value;
              setTyped(value);
              setWrong(false);
              // A whole group is checked at once, so the person does not need the button.
              if (normalizeCode(value).length === GROUP_LENGTH) confirm(value);
            }}
          />
          <div id={messageId} className="field-message" aria-live="polite">
            {wrong && <p className="field-help error-text">{t("recovery.check.wrong")}</p>}
          </div>
        </div>
        {action.error !== null && (
          <Feedback tone="error">{setupErrorText(action.error, t)}</Feedback>
        )}
        <div className="step-actions">
          <button
            type="button"
            className="link-button"
            onClick={() => {
              setPhase("show");
              setTyped("");
              setWrong(false);
            }}
          >
            {t("recovery.check.showAgain")}
          </button>
          <button
            type="submit"
            className="button primary"
            aria-disabled={typed.trim() === "" || action.pending}
          >
            {t("recovery.check.confirm")}
          </button>
        </div>
      </form>
    );
  }

  /**
   * "Save key" saves and goes on at once. A place in a synced or cloud folder is refused, with a
   * way to try again; when only the step after the saving fails, "Next" tries that one again.
   */
  const save = () => {
    setFeedback(null);
    void action.run(async () => {
      const result = await backend.saveRecoveryFile(sheetDocument());
      if (result.kind === "saved") {
        setSaved(true);
        onSaved?.();
        setFeedback({ tone: "ok", text: t("recovery.saved", { path: result.path }) });
        await confirmSaved();
      }
      if (result.kind === "inSyncFolder")
        setFeedback({ tone: "error", text: t("error.recovery.savedInSync"), again: true });
      if (result.kind === "inCloudFolder")
        setFeedback({ tone: "error", text: t("error.recovery.savedInCloud"), again: true });
    });
  };

  /** Confirms the group the saved file holds, saying meanwhile that something happens. */
  const confirmSaved = async () => {
    setConfirming(true);
    try {
      await check(askedGroup);
    } finally {
      setConfirming(false);
    }
  };

  const keep = (run: () => Promise<string | null>) => {
    setFeedback(null);
    void action.run(async () => {
      const text = await run();
      if (text) setFeedback({ tone: "ok", text });
    });
  };

  return (
    <div className="step-form">
      {step}
      <h1 id={titleId} className="step-title" tabIndex={-1}>
        {t("recovery.title")}
      </h1>
      {intro && <p className="step-body">{intro}</p>}
      <p className="step-body">{t("recovery.body")}</p>
      <CodeGroups groups={code.groups} label={t("recovery.codeLabel")} />
      {feedback && (
        <Feedback
          tone={feedback.tone}
          action={
            feedback.again ? (
              <button
                type="button"
                className="button secondary small"
                disabled={action.pending}
                onClick={save}
              >
                {t("recovery.saveElsewhere")}
              </button>
            ) : undefined
          }
        >
          {feedback.text}
        </Feedback>
      )}
      {confirming && (
        <p className="field-help" role="status">
          {t("setup.working")}
        </p>
      )}
      {action.error !== null && <Feedback tone="error">{setupErrorText(action.error, t)}</Feedback>}
      {/* Everything but saving waits here, folded: the one button below is the way on. */}
      <details className="disclosure">
        <summary>{t("recovery.otherWays")}</summary>
        <div className="keep-actions">
          <button
            type="button"
            className="button secondary"
            disabled={action.pending}
            onClick={() => {
              keep(async () => {
                await backend.printRecoverySheet(sheetDocument());
                setPrinted(true);
                return null;
              });
            }}
          >
            {t("recovery.print")}
          </button>
          <button
            type="button"
            className="button secondary"
            disabled={action.pending}
            onClick={() => {
              keep(async () => {
                await backend.copyRecoveryCode();
                return t("recovery.copied");
              });
            }}
          >
            {t("recovery.copy")}
          </button>
        </div>
        <p className="step-note">{t("recovery.keepSafe")}</p>
        <dl className="facts">
          <dt>{t("pair.check.server")}</dt>
          <dd>{code.sheet.serverUrl}</dd>
          <dt>{t("sheet.accountId")}</dt>
          <dd>{groupHex(code.sheet.accountId)}</dd>
          <dt>{t("sheet.link")}</dt>
          <dd>{code.sheet.link}</dd>
        </dl>
      </details>
      <div className="step-actions">
        {secondary ?? <span />}
        <span className="step-forward">
          {printed && !saved && (
            <button
              type="button"
              className="link-button"
              onClick={() => {
                setPhase("check");
              }}
            >
              {t("recovery.printed")}
            </button>
          )}
          <button
            type="button"
            className="button primary"
            aria-disabled={action.pending}
            onClick={() => {
              if (action.pending) return;
              if (saved) void action.run(confirmSaved);
              else save();
            }}
          >
            {saved ? t("setup.next") : t("recovery.save")}
          </button>
        </span>
      </div>
    </div>
  );
}
