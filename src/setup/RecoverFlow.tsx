// Getting the files back (UX 4.4): the server address and the key, then one native question, then
// the new key and the folders. The saved file, or a text with the sheet's link in it, fills the
// fields by itself; its link is preferred, because only the link carries the pin of a server with a
// certificate of its own. All old devices are removed unless the person says no to the native
// question; only then the list appears.
// Nothing changes in the account before that last call: it adds this device and removes the chosen
// devices and the used key in one step (ADR 0001, "the engine on the recovery in one piece").

import { useEffect, useId, useLayoutEffect, useRef, useState } from "react";

import type {
  Device,
  DeviceId,
  LinkKind,
  NameError,
  RecoverError,
  RecoveryCode,
  RecoveryEnded,
} from "../backend/types";
import { cleanName, nameProblem } from "../domain/names";
import { normalizeCode, splitGroups } from "../domain/codes";
import { KEY_FILE_LIMIT, readKeyText, shortAddress } from "../domain/keyFile";
import { cleanLink, linkKind } from "../domain/links";
import { formatLongDate, formatLongDateTime } from "../format";
import { lastSeenText } from "../devices/lastSeen";
import { useLanguage, useT, type Language, type Translate } from "../i18n";
import { useBackend, useNow, useSnapshot } from "../ui/backendContext";
import { DesktopIcon, LaptopIcon } from "../ui/icons";
import { Feedback, Loading } from "../ui/parts";
import { setupErrorText, useAction, useLoad } from "../ui/useAsync";
import { DeviceNameField, FolderChoiceStep, StepIndicator } from "./common";
import { OtherLinkHint, otherKind } from "./LinkField";
import { linkErrorText } from "./PairFlow";
import { RecoveryCodeStep } from "./RecoveryCodeStep";
import { CHECK_DELAY_MS } from "./NewAccountFlow";

const TOTAL = 3;

export function recoverErrorText(error: RecoverError, t: Translate): string {
  const app = t("app.name");
  switch (error) {
    case "typo":
      return t("error.recovery.typo");
    case "unknown":
      return t("error.recovery.unknown");
    case "used":
      return t("error.recovery.used");
    case "otherApp":
      return t("error.recovery.otherApp", { app });
    case "wrongSheet":
      return t("error.recovery.wrongSheet");
    case "unreachable":
      return t("error.server.unreachable");
    case "insecure":
      return t("error.insecure", { app });
    case "badAddress":
      return t("error.recovery.badAddress");
    case "serverTooOld":
      return t("error.recovery.serverTooOld");
    case "needsFile":
      return t("error.recovery.needsFile");
  }
}

/** Why the recovery ended in its last step, and that it starts again. */
export function recoveryEndedText(reason: RecoveryEnded, t: Translate): string {
  return `${t("recover.ended")} ${recoverErrorText(reason, t)}`;
}

/**
 * How the list of old devices names a device: its name, else (before this device joined, when
 * the names are sealed) the day it was added, with the time when two share that day.
 */
export function recoveryDeviceLabel(
  device: Device,
  all: readonly Device[],
  language: Language,
  t: Translate,
): string {
  if (device.name.trim() !== "") return device.name;
  const day = formatLongDate(language, device.added);
  const shared = all.some(
    (other) =>
      other.id !== device.id &&
      other.name.trim() === "" &&
      formatLongDate(language, other.added) === day,
  );
  return t("recover.cleanup.device", {
    date: shared ? formatLongDateTime(language, device.added) : day,
  });
}

export function RecoverFlow({
  initialLink = "",
  onSwitch,
  onBack,
  onHold,
  onDone,
}: {
  /** The sheet's link, when the OS handed it over. */
  readonly initialLink?: string;
  readonly onSwitch?: ((kind: LinkKind, link: string) => void) | undefined;
  readonly onBack: () => void;
  /** Keeps the setup on screen once the account exists, for the new code and the folders. */
  readonly onHold: (hold: boolean) => void;
  readonly onDone: () => void;
}) {
  const t = useT();
  const [step, setStep] = useState<"enter" | "finish" | "key" | "folders">("enter");
  const [code, setCode] = useState<RecoveryCode | null>(null);
  const [deviceName, setDeviceName] = useState("");
  // Starting again keeps the address and the link; the key is typed again.
  const [entry, setEntry] = useState<Entry | null>(null);
  const titleId = useId();

  switch (step) {
    case "enter":
      return (
        <KeyStep
          titleId={titleId}
          step={<StepIndicator step={1} total={TOTAL} />}
          initialLink={entry === null ? initialLink : ""}
          initial={entry ?? { address: "", sheet: null }}
          onSwitch={onSwitch}
          onHold={onHold}
          onBack={onBack}
          onNext={(name, next) => {
            setDeviceName(name);
            setEntry(next);
            setStep("finish");
          }}
        />
      );
    case "finish":
      return (
        <CleanupStep
          titleId={titleId}
          step={<StepIndicator step={1} total={TOTAL} />}
          onHold={onHold}
          onBack={() => {
            onHold(false);
            onBack();
          }}
          onRestart={() => {
            onHold(false);
            setStep("enter");
          }}
          onNext={(next) => {
            setCode(next);
            setStep("key");
          }}
        />
      );
    case "key":
      return code ? (
        <RecoveryCodeStep
          code={code}
          titleId={titleId}
          step={<StepIndicator step={2} total={TOTAL} />}
          intro={t("recover.newCode")}
          deviceName={deviceName}
          onConfirmed={() => {
            setStep("folders");
          }}
        />
      ) : null;
    case "folders":
      return (
        <FolderChoiceStep
          titleId={titleId}
          step={<StepIndicator step={3} total={TOTAL} />}
          onDone={onDone}
        />
      );
  }
}

/** What the first screen holds; kept by the flow, so starting again does not ask twice. */
interface Entry {
  readonly address: string;
  /**
   * The sheet's link and the address it stands for. Only the link carries the pin of a server
   * with a certificate of its own, so it is preferred while the address is still that one.
   */
  readonly sheet: { readonly link: string; readonly address: string } | null;
}

/** Which field a refusal is about, to mark it. */
function refusedField(error: RecoverError): "address" | "key" | "both" | null {
  switch (error) {
    case "badAddress":
    case "unreachable":
    case "insecure":
    case "serverTooOld":
      return "address";
    case "typo":
    case "used":
    case "otherApp":
      return "key";
    case "unknown":
      return "both";
    case "wrongSheet":
    case "needsFile":
      return null;
  }
}

function KeyStep({
  titleId,
  step,
  initialLink,
  initial,
  onSwitch,
  onHold,
  onBack,
  onNext,
}: {
  readonly titleId: string;
  readonly step: React.ReactNode;
  readonly initialLink: string;
  readonly initial: Entry;
  readonly onSwitch: ((kind: LinkKind, link: string) => void) | undefined;
  readonly onHold: (hold: boolean) => void;
  readonly onBack: () => void;
  readonly onNext: (deviceName: string, entry: Entry) => void;
}) {
  const t = useT();
  const backend = useBackend();
  const [address, setAddress] = useState(initial.address);
  const [sheet, setSheet] = useState(initial.sheet);
  const [key, setKey] = useState("");
  /** Set after a file or a paste filled the fields, until the person changes one. */
  const [filled, setFilled] = useState(false);
  const [error, setError] = useState<{
    readonly text: string;
    readonly field: "address" | "key" | "both" | null;
  } | null>(null);
  // The computer's name goes without a question; the field shows only when it is refused.
  const [name, setName] = useState<string | null>(null);
  const [refused, setRefused] = useState<NameError | null>(null);
  /**
   * What was sent, while the question about the address is open: the field can be edited while
   * the answer is on its way, and the question must name the server that answered.
   */
  const [asking, setAsking] = useState<{
    readonly name: string;
    readonly address: string;
  } | null>(null);
  const action = useAction();
  const camera = useSnapshot().env.camera;
  const addressInput = useRef<HTMLInputElement>(null);
  const keyInput = useRef<HTMLInputElement>(null);
  const fileInput = useRef<HTMLInputElement>(null);
  /** Counts what was read, so a late answer for an earlier text changes nothing. */
  const round = useRef(0);
  const addressId = useId();
  const addressMessageId = useId();
  const keyId = useId();
  const helpId = useId();

  /** Fills the fields from a file, a pasted text or a link; `file`: say when nothing is in it. */
  const take = async (text: string, file = false) => {
    round.current += 1;
    const mine = round.current;
    setError(null);
    setFilled(false);
    const found = readKeyText(text);
    let link: Entry["sheet"] = null;
    let problem: string | null = null;
    if (found.link !== null) {
      try {
        const result = await backend.inspectLink(found.link);
        if (mine !== round.current) return;
        if (result.ok && result.value.kind === "recover") {
          link = { link: found.link, address: result.value.host };
        } else {
          problem = result.ok
            ? t("error.recover.notALink")
            : linkErrorText(result.error, t("error.recover.notALink"), t);
        }
      } catch (failure) {
        if (mine !== round.current) return;
        problem = setupErrorText(failure, t);
      }
    }
    // The address shown is the one of the link, not the one written next to it: the link is
    // what would be used. A link that cannot be read still leaves the address and the key.
    const server = link?.address ?? (found.address !== null ? shortAddress(found.address) : null);
    if (server !== null) {
      setAddress(server);
      setSheet(link);
    }
    if (found.key !== null) setKey(found.key);
    if (server === null && problem !== null) setError({ text: problem, field: "address" });
    else if (server !== null || found.key !== null) {
      setFilled(true);
      if (server !== null && found.key === null && key.trim() === "") keyInput.current?.focus();
      if (server === null && address.trim() === "") addressInput.current?.focus();
    } else if (file) setError({ text: t("error.recover.noKey"), field: null });
  };
  const takeLatest = useRef(take);
  useLayoutEffect(() => {
    takeLatest.current = take;
  });

  const takeFile = async (file: File) => {
    if (action.pending || asking !== null) return;
    let text = "";
    try {
      if (file.size <= KEY_FILE_LIMIT) text = await file.text();
    } catch (failure) {
      setFilled(false);
      setError({ text: setupErrorText(failure, t), field: null });
      return;
    }
    await takeLatest.current(text, true);
  };
  const takeFileLatest = useRef(takeFile);
  useLayoutEffect(() => {
    takeFileLatest.current = takeFile;
  });

  // The link the OS handed over.
  useEffect(() => {
    if (initialLink !== "") void takeLatest.current(initialLink);
  }, [initialLink]);

  // A link typed or dropped into a field is read once typing pauses.
  const typedLink = [address, key].find((text) => linkKind(text) === "recover") ?? null;
  useEffect(() => {
    if (typedLink === null) return;
    const timer = setTimeout(() => {
      void takeLatest.current(cleanLink(typedLink));
    }, CHECK_DELAY_MS);
    return () => {
      clearTimeout(timer);
    };
  }, [typedLink]);

  // A file may land anywhere in the window. Every file drag is answered here, so the window
  // never opens the dropped file in place of the app.
  useEffect(() => {
    const over = (event: DragEvent) => {
      if (!event.dataTransfer?.types.includes("Files")) return;
      event.preventDefault();
      event.dataTransfer.dropEffect = "copy";
    };
    const drop = (event: DragEvent) => {
      if (!event.dataTransfer?.types.includes("Files")) return;
      event.preventDefault();
      const file = event.dataTransfer.files[0];
      if (file) void takeFileLatest.current(file);
    };
    window.addEventListener("dragover", over);
    window.addEventListener("drop", drop);
    return () => {
      window.removeEventListener("dragover", over);
      window.removeEventListener("drop", drop);
    };
  }, []);

  /** A paste that holds more than this one field fills both; the plain value stays a paste. */
  const paste = (field: "address" | "key") => (event: React.ClipboardEvent) => {
    const text = event.clipboardData.getData("text/plain");
    const found = readKeyText(text);
    if (found.link === null && found.key === null && found.address === null) return;
    const plain =
      found.link === null &&
      !/[\r\n]/.test(text.trim()) &&
      (field === "key" ? found.address === null : found.key === null);
    if (plain) return;
    event.preventDefault();
    void take(text);
  };

  const groups = splitGroups(typedLink === null ? key : "");
  const otherAddress = otherKind(address, "recover");
  const otherKey = otherKind(key, "recover");
  const ready =
    address.trim() !== "" &&
    key.trim() !== "" &&
    typedLink === null &&
    otherAddress === null &&
    otherKey === null &&
    (name === null || nameProblem(name) === null);
  const marks = (field: "address" | "key") =>
    error?.field === field || error?.field === "both" ? true : undefined;

  const start = () => {
    if (!ready || action.pending) return;
    setError(null);
    setFilled(false);
    // A file still being read must not change the fields under a running recovery.
    round.current += 1;
    void action.run(async () => {
      // Without a name from the system the backend refuses the blank one, and the field appears.
      const sent = cleanName(name ?? (await backend.defaultDeviceName().catch(() => "")));
      const link = sheet !== null && sheet.address === address.trim() ? sheet.link : null;
      // With an earlier attempt pending (security review "recovery" H1), this call lets the
      // new device join first, so the account can come into being right here: the setup
      // stays on screen for the old devices, the new key and the folders.
      onHold(true);
      let failed: RecoverError | NameError | null;
      let verified = true;
      try {
        if (link !== null) {
          const result = await backend.recoverAccount(link, normalizeCode(key), sent);
          failed = result.ok ? null : result.error;
        } else {
          const result = await backend.recoverWithKey(address.trim(), normalizeCode(key), sent);
          failed = result.ok ? null : result.error;
          if (result.ok) verified = result.value.verified;
        }
      } catch (failure) {
        onHold(false);
        throw failure;
      }
      if (failed === null) {
        if (verified) onNext(sent, { address, sheet });
        else setAsking({ name: sent, address });
        return;
      }
      onHold(false);
      if (failed === "blank" || failed === "edgeWhitespace") {
        setName(sent);
        setRefused(failed);
      } else if (failed === "wrongSheet" && link === null) {
        // Only an address and a key were typed, so there is no file or link to speak of.
        setError({ text: t("error.recovery.wrongServer"), field: "address" });
        addressInput.current?.focus();
      } else setError({ text: recoverErrorText(failed, t), field: refusedField(failed) });
    });
  };

  if (asking !== null) {
    return (
      <div className="step-form">
        {step}
        <h1 id={titleId} className="step-title" tabIndex={-1}>
          {t("recover.trust.title")}
        </h1>
        <p className="step-body">
          {t("recover.trust.body", { app: t("app.name"), host: shortAddress(asking.address) })}
        </p>
        <div className="step-actions">
          <button
            type="button"
            className="button secondary"
            onClick={() => {
              onHold(false);
              setAsking(null);
            }}
          >
            {t("setup.back")}
          </button>
          <button
            type="button"
            className="button primary"
            onClick={() => {
              onNext(asking.name, { address: asking.address, sheet });
            }}
          >
            {t("recover.trust.yes")}
          </button>
        </div>
      </div>
    );
  }

  return (
    <form
      className="step-form"
      onSubmit={(event) => {
        event.preventDefault();
        start();
      }}
    >
      {step}
      <h1 id={titleId} className="step-title" tabIndex={-1}>
        {t("recover.title")}
      </h1>
      <p className="step-body">{t("recover.note")}</p>
      <div className="field">
        <label htmlFor={addressId} className="field-label">
          {t("recover.addressLabel")}
        </label>
        <input
          id={addressId}
          ref={addressInput}
          className="input"
          value={address}
          placeholder="drive.example.com"
          autoComplete="off"
          autoCapitalize="off"
          spellCheck={false}
          inputMode="url"
          data-autofocus
          autoFocus
          aria-invalid={marks("address")}
          aria-describedby={otherAddress !== null ? addressMessageId : undefined}
          onPaste={paste("address")}
          onChange={(event) => {
            const value = event.target.value;
            setAddress(value);
            // An emptied field starts over without the link, also for the same address.
            if (value.trim() === "") setSheet(null);
            setFilled(false);
            setError(null);
          }}
        />
        <div id={addressMessageId} aria-live="polite">
          {otherAddress !== null && (
            <OtherLinkHint kind={otherAddress} link={address} onSwitch={onSwitch} />
          )}
        </div>
      </div>
      <div className="field">
        <label htmlFor={keyId} className="field-label">
          {t("recover.codeLabel")}
        </label>
        <input
          id={keyId}
          ref={keyInput}
          className="input code-input wide"
          value={key}
          autoComplete="off"
          autoCapitalize="characters"
          spellCheck={false}
          aria-describedby={otherKey !== null || groups.length > 0 ? helpId : undefined}
          aria-invalid={marks("key")}
          onPaste={paste("key")}
          onChange={(event) => {
            setKey(event.target.value);
            setFilled(false);
            setError(null);
          }}
        />
        {otherKey !== null ? (
          <div id={helpId}>
            <OtherLinkHint kind={otherKey} link={key} onSwitch={onSwitch} />
          </div>
        ) : (
          <p id={helpId} className="field-help code-preview" aria-hidden={groups.length === 0}>
            {groups.join(" ")}
          </p>
        )}
      </div>
      {/* Right below the fields: in a low window the action row covers what comes last. */}
      {filled && (
        <Feedback tone="ok">
          {address.trim() === ""
            ? t("recover.filledKey")
            : key.trim() === ""
              ? t("recover.filledAddress")
              : t("recover.filled")}
        </Feedback>
      )}
      {error && <Feedback tone="error">{error.text}</Feedback>}
      {action.error !== null && <Feedback tone="error">{setupErrorText(action.error, t)}</Feedback>}
      <div className="keep-actions key-file">
        <button
          type="button"
          className="button secondary"
          onClick={() => {
            fileInput.current?.click();
          }}
        >
          {t("recover.openFile")}
        </button>
        {camera && (
          <button
            type="button"
            className="button secondary"
            disabled={action.pending}
            onClick={() => {
              void action.run(async () => {
                const scanned = await backend.scanWithCamera();
                if (scanned) await takeLatest.current(scanned);
              });
            }}
          >
            {t("setup.connect.scan")}
          </button>
        )}
        <span className="field-help">{t("recover.dropHint")}</span>
        <input
          ref={fileInput}
          type="file"
          accept=".txt,text/plain"
          hidden
          aria-label={t("recover.openFile")}
          onChange={(event) => {
            const file = event.target.files?.[0];
            if (file) void takeFile(file);
            // The same file can be chosen again.
            event.target.value = "";
          }}
        />
      </div>
      {name !== null && (
        <DeviceNameField
          value={name}
          refused={refused}
          autoFocus
          onChange={(next) => {
            setRefused(null);
            setName(next);
          }}
        />
      )}
      <div className="step-actions">
        <button type="button" className="button secondary" onClick={onBack}>
          {t("setup.back")}
        </button>
        <button type="submit" className="button primary" aria-disabled={!ready || action.pending}>
          {t("recover.cleanup.confirm")}
        </button>
      </div>
    </form>
  );
}

/**
 * The last step of the recovery. It starts by itself with every old device; the shell's native
 * question names them. The list to choose from appears only when that did not go through.
 */
function CleanupStep({
  titleId,
  step,
  onHold,
  onBack,
  onRestart,
  onNext,
}: {
  readonly titleId: string;
  readonly step: React.ReactNode;
  readonly onHold: (hold: boolean) => void;
  readonly onBack: () => void;
  readonly onRestart: () => void;
  readonly onNext: (code: RecoveryCode) => void;
}) {
  const t = useT();
  const language = useLanguage();
  const backend = useBackend();
  const now = useNow();
  const [devices, reloadDevices] = useLoad(() => backend.recoveryDevices(), [backend]);
  // Every old device starts chosen: who recovers has usually lost them, and a device left in
  // the account keeps reading it. Keeping all of them stays possible. A device that turns up
  // later starts chosen as well.
  const [kept, setKept] = useState<ReadonlySet<DeviceId>>(new Set());
  const [ended, setEnded] = useState<RecoveryEnded | null>(null);
  const [changed, setChanged] = useState(false);
  const [unreachable, setUnreachable] = useState(false);
  /** The list is on screen: the first, automatic try ended without the new key. */
  const [choosing, setChoosing] = useState(false);
  const action = useAction();
  const confirm = t("recover.cleanup.confirm");
  const finish = (remove: readonly DeviceId[]) => {
    void action.run(async () => {
      // The account comes into being in this call; the setup stays on screen for the new code
      // although the snapshot then says "done". After "unreachable" or a thrown error it stays
      // held, because the append may have gone through (the engine then finishes the join by
      // itself), and the same step finishes the recovery.
      onHold(true);
      setChanged(false);
      setUnreachable(false);
      // Removing devices asks natively and names them (follow-up check N-2); after a "no"
      // there the step stays as it is.
      let result: Awaited<ReturnType<typeof backend.finishRecoveryCleanup>>;
      try {
        result = await backend.finishRecoveryCleanup(remove);
      } catch (failure) {
        setChoosing(true);
        throw failure;
      }
      if (result.ok && result.value !== null) {
        onNext(result.value);
        return;
      }
      setChoosing(true);
      if (result.ok) {
        onHold(false);
        return;
      }
      switch (result.error) {
        case "unreachable":
          setUnreachable(true);
          break;
        case "listChanged":
          // Nothing was written: the person chooses again from the account's devices as they
          // are now (security review "recovery" M1).
          onHold(false);
          setChanged(true);
          reloadDevices();
          break;
        default:
          onHold(false);
          setEnded(result.error);
      }
    });
  };
  const loaded = devices.status === "ready";
  const nothingToRemove = loaded && devices.data.length === 0;
  const started = useRef(false);
  useEffect(() => {
    if (!loaded || started.current) return;
    started.current = true;
    finish(devices.data.map((device) => device.id));
    // Runs once, when the devices arrive; every later try is the person's.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [loaded]);

  if (ended !== null) {
    return (
      <div className="step-form">
        {step}
        <h1 id={titleId} className="step-title" tabIndex={-1}>
          {t("recover.cleanup.title")}
        </h1>
        <Feedback tone="error">{recoveryEndedText(ended, t)}</Feedback>
        <div className="step-actions">
          <button type="button" className="button secondary" onClick={onBack}>
            {t("common.cancel")}
          </button>
          <button type="button" className="button primary" data-autofocus onClick={onRestart}>
            {t("recover.restart")}
          </button>
        </div>
      </div>
    );
  }

  if (!choosing) {
    return (
      <div className="step-form">
        {step}
        <h1 id={titleId} className="step-title" tabIndex={-1}>
          {t("recover.title")}
        </h1>
        {devices.status === "failed" ? (
          <>
            <Feedback tone="error">{setupErrorText(devices.error, t)}</Feedback>
            <div className="step-actions">
              <button type="button" className="button secondary" onClick={onBack}>
                {t("common.cancel")}
              </button>
              <button type="button" className="button primary" onClick={reloadDevices}>
                {t("recover.cleanup.retry")}
              </button>
            </div>
          </>
        ) : (
          <Loading />
        )}
      </div>
    );
  }

  return (
    <div className="step-form">
      {step}
      <h1 id={titleId} className="step-title" tabIndex={-1}>
        {t("recover.cleanup.title")}
      </h1>
      {!nothingToRemove && <p className="step-body">{t("recover.cleanup.body")}</p>}
      {changed && <Feedback tone="info">{t("recover.cleanup.changed")}</Feedback>}
      {devices.status === "loading" && <Loading />}
      {devices.status === "failed" && (
        <Feedback tone="error">{setupErrorText(devices.error, t)}</Feedback>
      )}
      {devices.status === "ready" && (
        <ul className="choice-list">
          {devices.data.map((device) => {
            const label = recoveryDeviceLabel(device, devices.data, language, t);
            return (
              <li key={device.id} className="choice-row">
                <label className="choice-check">
                  <input
                    type="checkbox"
                    checked={!kept.has(device.id)}
                    aria-label={t("recover.cleanup.remove", { device: label })}
                    onChange={(event) => {
                      const next = new Set(kept);
                      if (event.target.checked) next.delete(device.id);
                      else next.add(device.id);
                      setKept(next);
                    }}
                  />
                  {device.kind === "laptop" ? <LaptopIcon /> : <DesktopIcon />}
                  <span className="choice-text">
                    <span className="row-name">{label}</span>
                    {device.lastSeen !== null && (
                      <span className="row-sub">
                        {lastSeenText(device.lastSeen, t, language, now)}
                      </span>
                    )}
                  </span>
                </label>
              </li>
            );
          })}
        </ul>
      )}
      {!nothingToRemove && (
        <p className="step-note">{t("recover.cleanup.note", { button: confirm })}</p>
      )}
      {unreachable && <Feedback tone="error">{t("error.server.unreachable")}</Feedback>}
      {action.error !== null && <Feedback tone="error">{setupErrorText(action.error, t)}</Feedback>}
      <div className="step-actions">
        <button type="button" className="button secondary" onClick={onBack}>
          {t("common.cancel")}
        </button>
        <button
          type="button"
          className="button primary"
          aria-disabled={devices.status !== "ready" || action.pending}
          onClick={() => {
            if (devices.status !== "ready" || action.pending) return;
            finish(
              devices.data.filter((device) => !kept.has(device.id)).map((device) => device.id),
            );
          }}
        >
          {/* After a failure the same step finishes the recovery (the engine kept the choice,
              or completes the pending recovery), so the button says so. */}
          {unreachable || action.error !== null ? t("recover.cleanup.retry") : confirm}
        </button>
      </div>
    </div>
  );
}
