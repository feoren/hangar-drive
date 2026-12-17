// First start (UX 4): three doors, because there are exactly three situations. A new account, an
// additional device, or only the key when no device is left. A link from the OS or a link of
// another kind pasted into a field opens the door it belongs to, with the link filled in.
//
// A recovery that sent its one change but could not join yet (warning `recoveryPending`) takes
// the place of the welcome: the engine finishes it by itself, and typing the key again does too.
// The other doors are not offered then, because starting over would throw away its new device key. A
// way out stays ("Discard the recovery"), behind a warning and the shell's native question, so a
// recovery whose server is gone for good does not lock the device in this screen.

import { useRef, useState } from "react";

import type { IncomingLink } from "../App";
import type { LinkKind } from "../backend/types";
import { cleanLink, linkKind } from "../domain/links";

import { useT } from "../i18n";
import { useBackend, useSnapshot } from "../ui/backendContext";
import { noOverlay, useFocusKeeper } from "../ui/focusKeeper";
import { Feedback } from "../ui/parts";
import { StatusMark } from "../ui/StatusMark";
import { setupErrorText, useAction } from "../ui/useAsync";
import { NewAccountFlow } from "./NewAccountFlow";
import { PairFlow } from "./PairFlow";
import { PendingResetWarning } from "./PendingReset";
import { RecoverFlow } from "./RecoverFlow";

type Door = "welcome" | "new" | "pair" | "recover" | "ready";

const DOOR: Record<LinkKind, Door> = { invite: "new", pair: "pair", recover: "recover" };

export function SetupFlow({
  link,
  onHold,
  held,
  onFinished,
}: {
  /** The last link the OS handed over while the setup was on screen. */
  readonly link: IncomingLink | null;
  /** The setup stays on screen although the account may exist (`onHold`). */
  readonly held: boolean;
  /** Keeps the setup on screen after the account exists, for the "All set" screen. */
  readonly onHold: (hold: boolean) => void;
  readonly onFinished: () => void;
}) {
  const backend = useBackend();
  const snapshot = useSnapshot();
  const pending = snapshot.warnings.some((warning) => warning.kind === "recoveryPending");
  const page = useRef<HTMLDivElement>(null);
  // A new step takes the focus: its marked control, else its title, so a keyboard or screen
  // reader user starts where the step starts instead of at the top of the page (UX 12).
  useFocusKeeper(page, {
    near: false,
    inFront: noOverlay,
    fallback: (root) =>
      root.querySelector<HTMLElement>("[data-autofocus]") ??
      root.querySelector<HTMLElement>("h1[tabindex]"),
  });
  // The account exists and only the first folder is open (after a reload or a restart in step
  // 3): the new account's last step, with no way back to a door that would make another one.
  const folderOpen = snapshot.setup === "folder";
  const [door, setDoor] = useState<Door>(folderOpen ? "new" : "welcome");
  // The link a door starts with, and a counter so a new link opens the door afresh.
  const [start, setStart] = useState<{ link: string; round: number }>({ link: "", round: 0 });
  const [handled, setHandled] = useState(0);
  const go = (kind: LinkKind, text: string) => {
    setDoor(DOOR[kind]);
    setStart((last) => ({ link: cleanLink(text), round: last.round + 1 }));
  };
  if (link && link.at !== handled) {
    setHandled(link.at);
    const kind = linkKind(link.link);
    // While a recovery is pending, only the sheet's link opens a door (it finishes the recovery).
    // Once the account exists or is being made, no link opens another door: the step on screen
    // may show a new key that nobody has saved yet.
    const busy = held || snapshot.setup !== "needed";
    if (kind && !busy && (!pending || kind === "recover")) {
      go(kind, link.link);
    }
  }
  const welcome = () => {
    setDoor("welcome");
    setStart((last) => ({ link: "", round: last.round + 1 }));
  };

  return (
    <div ref={page} className="setup">
      <main className="setup-page" key={`${door}-${String(start.round)}`}>
        {door === "welcome" &&
          (pending ? (
            <RecoveryPending
              onAgain={() => {
                setDoor("recover");
              }}
            />
          ) : (
            <Welcome onChoose={setDoor} />
          ))}
        {door === "new" && (
          <NewAccountFlow
            initialLink={start.link}
            initialStep={folderOpen ? 3 : 1}
            onSwitch={go}
            onBack={welcome}
            onHold={onHold}
            onFinish={async (token) => {
              // Held for "All set": the folder ends the setup state before that page is seen.
              onHold(true);
              let added = false;
              try {
                // A folder that holds files is asked about natively; after a "no" the setup state
                // (`setup: "folder"`) keeps the step on screen, not the hold, so a first folder
                // that comes another way afterwards still ends the setup.
                added = (await backend.finishSetup(token)) === "confirmed";
                if (added) setDoor("ready");
              } finally {
                if (!added) onHold(false);
              }
            }}
          />
        )}
        {door === "pair" && (
          <PairFlow
            initialLink={start.link}
            onSwitch={go}
            onBack={welcome}
            onHold={onHold}
            onDone={onFinished}
          />
        )}
        {door === "recover" && (
          <RecoverFlow
            initialLink={start.link}
            onSwitch={go}
            onBack={welcome}
            onHold={onHold}
            onDone={onFinished}
          />
        )}
        {door === "ready" && <Ready onDone={onFinished} />}
      </main>
    </div>
  );
}

function Welcome({ onChoose }: { readonly onChoose: (door: Door) => void }) {
  const t = useT();
  const app = t("app.name");
  return (
    <div className="welcome">
      <StatusMark icon="upToDate" size={72} className="welcome-mark" />
      <h1 className="welcome-title">{t("welcome.title", { app })}</h1>
      <p className="welcome-body">{t("welcome.body")}</p>
      <div className="welcome-doors">
        <button
          type="button"
          className="button primary large"
          autoFocus
          onClick={() => {
            onChoose("new");
          }}
        >
          {t("welcome.invite")}
        </button>
        <button
          type="button"
          className="button secondary large"
          onClick={() => {
            onChoose("pair");
          }}
        >
          {t("welcome.pair", { app })}
        </button>
      </div>
      <button
        type="button"
        className="link-button welcome-recover"
        onClick={() => {
          onChoose("recover");
        }}
      >
        {t("welcome.recover")}
      </button>
    </div>
  );
}

/**
 * A recovery is being finished (security review "recovery" H1): calm, no decision, and the one
 * thing the person can do, typing the code again.
 */
function RecoveryPending({ onAgain }: { readonly onAgain: () => void }) {
  const t = useT();
  const [discarding, setDiscarding] = useState(false);
  return (
    <div className="welcome">
      <StatusMark icon="syncing" size={72} className="welcome-mark" />
      <h1 className="welcome-title" tabIndex={-1}>
        {t("recoveryPending.title")}
      </h1>
      <p className="welcome-body" role="status">
        {t("recoveryPending.body", { app: t("app.name") })}
      </p>
      <button type="button" className="link-button welcome-recover" onClick={onAgain}>
        {t("recoveryPending.again")}
      </button>
      {discarding ? (
        <PendingResetWarning
          onCancel={() => {
            setDiscarding(false);
          }}
        />
      ) : (
        <button
          type="button"
          className="link-button welcome-recover"
          onClick={() => {
            setDiscarding(true);
          }}
        >
          {t("recoveryPending.discard")}
        </button>
      )}
    </div>
  );
}

function Ready({ onDone }: { readonly onDone: () => void }) {
  const t = useT();
  const backend = useBackend();
  const action = useAction();
  const app = t("app.name");
  return (
    <div className="welcome ready">
      <StatusMark icon="upToDate" size={72} className="welcome-mark tone-ok" />
      <h1 className="welcome-title" tabIndex={-1}>
        {t("setup.ready.title")}
      </h1>
      <p className="welcome-body">{t("setup.ready.body", { app })}</p>
      <div className="welcome-doors">
        <button
          type="button"
          className="button primary large"
          autoFocus
          disabled={action.pending}
          onClick={() => {
            void action.run(async () => {
              await backend.openFolder(null);
              onDone();
            });
          }}
        >
          {t("setup.ready.open")}
        </button>
        <button type="button" className="button secondary large" onClick={onDone}>
          {t("setup.ready.continue")}
        </button>
      </div>
      {action.error !== null && <Feedback tone="error">{setupErrorText(action.error, t)}</Feedback>}
      <p className="tray-hint">{t("setup.ready.trayHint", { app })}</p>
    </div>
  );
}
