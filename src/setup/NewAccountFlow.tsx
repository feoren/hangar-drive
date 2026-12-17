// New account in three steps (UX 4.2): connect with the invite link, keep the recovery code,
// choose the folder. The invite is checked while typing, so an expired link shows up in step 1.
// The device takes the computer's name without a question; the name field appears only when the
// backend refuses that name.
//
// While the key is on screen the setup is held (`onHold`): a link the OS hands over meanwhile
// must not replace a key that may already be saved. Once the key is saved there is no way back
// to step 1, because going back makes a new account with a new key and the saved file would
// open nothing.

import { useEffect, useId, useState } from "react";

import type { FolderPlace, InviteError, LinkKind, NameError, RecoveryCode } from "../backend/types";
import { cleanLink } from "../domain/links";
import { cleanName, nameProblem } from "../domain/names";
import { useT, type Translate } from "../i18n";
import { folderRefusalText } from "../main/BannerArea";
import { useBackend } from "../ui/backendContext";
import { CheckIcon, FolderIcon } from "../ui/icons";
import { Feedback, Loading, PathText } from "../ui/parts";
import { setupErrorText, useAction, useLoad } from "../ui/useAsync";
import { DeviceNameField, StepIndicator } from "./common";
import { LinkField, otherKind } from "./LinkField";
import { RecoveryCodeStep } from "./RecoveryCodeStep";

export function inviteErrorText(error: InviteError, t: Translate): string {
  switch (error) {
    case "notALink":
      return t("error.invite.notALink");
    case "used":
      return t("error.invite.used");
    case "expired":
      return t("error.invite.expired");
    case "unreachable":
      return t("error.invite.unreachable");
    case "insecure":
      return t("error.insecure", { app: t("app.name") });
  }
}

type Check =
  | { readonly kind: "idle" }
  | { readonly kind: "checking"; readonly link: string }
  | { readonly kind: "ok"; readonly link: string; readonly host: string; readonly pinned: boolean }
  | { readonly kind: "error"; readonly link: string; readonly error: InviteError }
  /** The check itself failed (the backend threw); it can be tried again. */
  | { readonly kind: "failed"; readonly link: string; readonly error: unknown };

/** How long typing has to pause before the link is checked. */
export const CHECK_DELAY_MS = 350;

function noHold(): void {
  // Without a caller that routes links, there is nothing to hold.
}

export function NewAccountFlow({
  initialLink = "",
  initialStep = 1,
  onSwitch,
  onBack,
  onHold = noHold,
  onFinish,
}: {
  /** A link the OS handed over, filled in and checked at once. */
  readonly initialLink?: string;
  /** 3 when the account exists and only the folder is open (`setup: "folder"`). */
  readonly initialStep?: 1 | 3;
  /** A link of another kind takes the person to its own flow. */
  readonly onSwitch?: ((kind: LinkKind, link: string) => void) | undefined;
  readonly onBack: () => void;
  /** Keeps the setup as it is while the key is on screen (step 2). */
  readonly onHold?: (hold: boolean) => void;
  /** Gets the token of the chosen place; the folder is created, the caller shows "All set". */
  readonly onFinish: (token: string) => Promise<void>;
}) {
  const [step, setStep] = useState<1 | 2 | 3>(initialStep);
  const [link, setLink] = useState(initialLink);
  const [deviceName, setDeviceName] = useState<string | null>(null);
  const [code, setCode] = useState<RecoveryCode | null>(null);
  const [sentName, setSentName] = useState("");
  const [saved, setSaved] = useState(false);
  const titleId = useId();

  // The hold ends with step 2, whichever way it is left: on to the folder, back, or away.
  useEffect(() => {
    if (step !== 2) return;
    onHold(true);
    return () => {
      onHold(false);
    };
  }, [step, onHold]);

  if (step === 2 && code) {
    return (
      <RecoveryCodeStep
        code={code}
        titleId={titleId}
        deviceName={sentName}
        step={<StepIndicator step={2} total={3} />}
        secondary={
          saved ? undefined : (
            <BackButton
              onClick={() => {
                setStep(1);
              }}
            />
          )
        }
        onSaved={() => {
          setSaved(true);
        }}
        onConfirmed={() => {
          setStep(3);
        }}
      />
    );
  }
  if (step === 3) return <FolderStep titleId={titleId} onFinish={onFinish} />;
  return (
    <ConnectStep
      onSwitch={onSwitch}
      titleId={titleId}
      link={link}
      onLink={setLink}
      deviceName={deviceName}
      onDeviceName={setDeviceName}
      onBack={onBack}
      onNext={(recovery, name) => {
        setCode(recovery);
        setSentName(name);
        setSaved(false);
        setStep(2);
      }}
    />
  );
}

function BackButton({ onClick }: { readonly onClick: () => void }) {
  const t = useT();
  return (
    <button type="button" className="button secondary" onClick={onClick}>
      {t("setup.back")}
    </button>
  );
}

function ConnectStep({
  onSwitch,
  titleId,
  link,
  onLink,
  deviceName,
  onDeviceName,
  onBack,
  onNext,
}: {
  readonly onSwitch: ((kind: LinkKind, link: string) => void) | undefined;
  readonly titleId: string;
  readonly link: string;
  readonly onLink: (link: string) => void;
  /** The name the person typed after a refusal; null while the computer's name is used. */
  readonly deviceName: string | null;
  readonly onDeviceName: (name: string) => void;
  readonly onBack: () => void;
  readonly onNext: (code: RecoveryCode, deviceName: string) => void;
}) {
  const t = useT();
  const backend = useBackend();
  const [check, setCheck] = useState<Check>({ kind: "idle" });
  // Counts the person's requests to check the same link again ("Try again", a new paste).
  const [round, setRound] = useState(0);
  const action = useAction();
  const sent = cleanLink(link);
  // A pairing or recovery link is never sent to a server as an invite.
  const foreign = otherKind(sent, "invite") !== null;

  // Checks the invite once typing pauses; a newer link makes older answers irrelevant.
  useEffect(() => {
    if (sent === "" || foreign) return;
    let current = true;
    const timer = setTimeout(() => {
      if (current) setCheck({ kind: "checking", link: sent });
      backend.checkInvite(sent).then(
        (result) => {
          if (!current) return;
          setCheck(
            result.ok
              ? { kind: "ok", link: sent, ...result.value }
              : { kind: "error", link: sent, error: result.error },
          );
        },
        (error: unknown) => {
          if (current) setCheck({ kind: "failed", link: sent, error });
        },
      );
    }, CHECK_DELAY_MS);
    return () => {
      current = false;
      clearTimeout(timer);
    };
  }, [backend, sent, foreign, round]);

  const state: Check =
    sent === "" || foreign || ("link" in check && check.link !== sent) ? { kind: "idle" } : check;
  const [refused, setRefused] = useState<NameError | null>(null);
  const nameReady = deviceName === null || nameProblem(deviceName) === null;
  const ready = state.kind === "ok" && nameReady;
  // A server that did not answer, or a check that failed, is worth another try with the same link.
  const retry =
    state.kind === "failed" || (state.kind === "error" && state.error === "unreachable");
  const again = () => {
    setRound((value) => value + 1);
  };

  return (
    <form
      className="step-form"
      onSubmit={(event) => {
        event.preventDefault();
        if (action.pending) return;
        if (retry) {
          again();
          return;
        }
        if (!ready) return;
        void action.run(async () => {
          // The computer's name goes without a question; without one the backend refuses the
          // blank name, and the field appears.
          const name = cleanName(deviceName ?? (await backend.defaultDeviceName().catch(() => "")));
          const result = await backend.beginAccount(sent, name);
          if (result.ok) onNext(result.value, name);
          else if (result.error === "blank" || result.error === "edgeWhitespace") {
            onDeviceName(name);
            setRefused(result.error);
          } else setCheck({ kind: "error", link: sent, error: result.error });
        });
      }}
    >
      <StepIndicator step={1} total={3} />
      <h1 id={titleId} className="step-title" tabIndex={-1}>
        {t("setup.connect.title")}
      </h1>
      <p className="step-body">{t("setup.connect.body")}</p>
      <LinkField
        label={t("setup.connect.label")}
        expect="invite"
        value={link}
        onChange={onLink}
        onScanned={again}
        onSwitch={onSwitch}
        autoFocus
        placeholder="https://drive.example.org/join#…"
        error={
          state.kind === "error"
            ? inviteErrorText(state.error, t)
            : state.kind === "failed"
              ? setupErrorText(state.error, t)
              : null
        }
        status={
          state.kind === "checking" ? (
            <p className="field-help">{t("setup.connect.checking")}</p>
          ) : state.kind === "ok" ? (
            <p className="field-help ok-text">
              <CheckIcon size={16} />
              {t("setup.connect.ok", { host: state.host })}
            </p>
          ) : null
        }
      />
      {state.kind === "ok" && state.pinned && (
        <div className="notice" role="note">
          <p className="notice-title">{t("setup.connect.pinnedTitle")}</p>
          <p>{t("setup.connect.pinned", { app: t("app.name") })}</p>
        </div>
      )}
      {deviceName !== null && (
        <DeviceNameField
          value={deviceName}
          refused={refused}
          autoFocus
          onChange={(value) => {
            setRefused(null);
            onDeviceName(value);
          }}
        />
      )}
      {action.pending && (
        <p className="field-help" role="status">
          {t("setup.connect.checking")}
        </p>
      )}
      {action.error !== null && <Feedback tone="error">{setupErrorText(action.error, t)}</Feedback>}
      <div className="step-actions">
        <BackButton onClick={onBack} />
        <button
          type="submit"
          className="button primary"
          aria-disabled={(!ready && !retry) || action.pending}
        >
          {retry ? t("common.tryAgain") : t("setup.next")}
        </button>
      </div>
    </form>
  );
}

function FolderStep({
  titleId,
  onFinish,
}: {
  readonly titleId: string;
  readonly onFinish: (token: string) => Promise<void>;
}) {
  const t = useT();
  const backend = useBackend();
  const [place, reloadPlace] = useLoad(() => backend.defaultFolderPlace(), [backend]);
  const [picked, setPicked] = useState<FolderPlace | null>(null);
  const [message, setMessage] = useState<string | null>(null);
  const action = useAction();
  const current = picked ?? (place.status === "ready" ? place.data : null);
  const [existing] = useLoad(
    () => (current ? backend.countLocalFiles(current.token) : Promise.resolve(0)),
    [backend, current?.token],
  );
  const pick = () => {
    setMessage(null);
    void action.run(async () => {
      const result = await backend.pickFolder({ kind: "setup" });
      if (result.kind === "picked") setPicked(result);
      if (result.kind === "refused") setMessage(folderRefusalText(result.reason, result.folder, t));
    });
  };

  return (
    <div className="step-form">
      <StepIndicator step={3} total={3} />
      <h1 id={titleId} className="step-title" tabIndex={-1}>
        {t("folder.setup.title")}
      </h1>
      {!current && place.status === "failed" ? (
        // The proposed place could not be read: try again, or choose a place right away.
        <Feedback
          tone="error"
          action={
            <>
              <button
                type="button"
                className="button secondary small"
                disabled={action.pending}
                onClick={reloadPlace}
              >
                {t("common.tryAgain")}
              </button>
              <button
                type="button"
                className="button secondary small"
                disabled={action.pending}
                onClick={pick}
              >
                {t("folder.setup.change")}
              </button>
            </>
          }
        >
          {setupErrorText(place.error, t)}
        </Feedback>
      ) : !current ? (
        <Loading />
      ) : (
        <div className="place-card">
          <span className="place-icon">
            <FolderIcon size={28} />
          </span>
          <span className="place-text">
            <span className="place-name">{current.name}</span>
            <PathText path={current.path} className="place-path" />
          </span>
          <button
            type="button"
            className="button secondary"
            disabled={action.pending}
            onClick={pick}
          >
            {t("folder.setup.change")}
          </button>
        </div>
      )}
      {message && <Feedback tone="error">{message}</Feedback>}
      <p className="step-body">
        {existing.status === "ready" && existing.data > 0
          ? t("folder.setup.existing", { count: existing.data })
          : t("folder.setup.body")}
      </p>
      {action.error !== null && <Feedback tone="error">{setupErrorText(action.error, t)}</Feedback>}
      <div className="step-actions">
        <span />
        <button
          type="button"
          className="button primary"
          data-autofocus
          aria-disabled={!current || action.pending}
          onClick={() => {
            if (!current) return;
            void action.run(() => onFinish(current.token));
          }}
        >
          {t("setup.done")}
        </button>
      </div>
    </div>
  );
}
