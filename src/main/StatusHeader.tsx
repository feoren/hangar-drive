// The status of the main window (UX 6.3): the tray's state as a compact item in the header, its
// mark and a short word, with the sentence and the quiet lines as tooltip and in a small panel
// that the item opens (with the action of the state, such as "Fortsetzen"). Screen readers get the
// sentence as the page heading and hear only changes of the state itself, never the per-file
// counts (UX 12), through a separate live region.

import { useEffect, useId, useLayoutEffect, useRef, useState, type RefObject } from "react";

import { preparingFolders } from "../domain/preparation";
import { formatSize, formatTime } from "../format";
import { useLanguage, useT } from "../i18n";
import { stateText, waitingLines, type TrayState } from "../tray/trayModel";
import { useBackend, useIntents, useNow, useSnapshot } from "../ui/backendContext";
import { usePreparations, useTrayState } from "../ui/appContext";
import { Feedback } from "../ui/parts";
import { useFitWindow } from "../ui/fitWindow";
import { StatusMark } from "../ui/StatusMark";
import { errorText, useAction } from "../ui/useAsync";
import { estimateText } from "./FolderList";

export function markTone(state: TrayState, danger: boolean): string {
  switch (state.kind) {
    case "attention":
      return danger ? "tone-danger" : "tone-attention";
    case "syncing":
      return "tone-active";
    case "upToDate":
      return "tone-ok";
    default:
      return "tone-quiet";
  }
}

interface StatusAction {
  readonly label: string;
  readonly run: () => Promise<void>;
}

/** Everything the status says: the sentence, a short form for the header, lines, one action. */
function useStatus() {
  const t = useT();
  const language = useLanguage();
  const backend = useBackend();
  const intents = useIntents();
  const snapshot = useSnapshot();
  const state = useTrayState();
  const now = useNow();
  const preparations = usePreparations();
  // While folders are only prepared, the files to sync would read as a hang at 0 B/s: the header
  // names the preparation and its time left instead (ADR 0001, amendment 2026-11-30).
  // A pause or resume under way speaks first: it is what the person just asked for.
  const preparing =
    state.kind === "syncing" && state.changing === undefined
      ? preparingFolders(snapshot.folders)
      : null;
  const estimate = estimateText(preparations.all, language, t);
  const sentence =
    preparing === null
      ? stateText(state, t, language, now)
      : `${t("main.status.preparing", { count: preparing })} · ${estimate}`;
  // The offline sentence and the preparation's are too long for the header: their short forms
  // leave out the reason and the number of folders, which the tooltip and the name keep. A
  // preparation without an estimate yet says only that it prepares.
  const short =
    state.kind === "offline"
      ? t("main.status.offline")
      : preparing === null
        ? sentence
        : preparations.all.kind === "estimating"
          ? t("main.status.preparingShort.estimating")
          : t("main.status.preparingShort", { time: estimate });

  const { sync } = snapshot;
  const lines: string[] = [];
  let action: StatusAction | null = null;
  switch (state.kind) {
    case "syncing":
      if (sync.bytesLeft > 0) {
        lines.push(t("main.status.remaining", { size: formatSize(language, sync.bytesLeft) }));
      }
      break;
    case "paused":
      // "Wird fortgesetzt …" at once; a failure brings the pause back with the error below.
      if (state.changing !== undefined) break;
      action = {
        label: t("tray.resume"),
        run: () => intents.run({ kind: "resume" }, () => backend.resume()),
      };
      break;
    case "offline":
      if (state.reason === "noNetwork") {
        lines.push(t("offline.noNetwork"));
      } else {
        lines.push(t("offline.server", { app: t("app.name") }));
        action = { label: t("common.retry"), run: () => backend.retryConnection() };
      }
      break;
    case "attention":
      lines.push(t("main.status.attention"));
      break;
    case "upToDate":
      lines.push(...waitingLines(snapshot, t));
      if (sync.waitingMetered > 0) {
        action = { label: t("tray.syncNow"), run: () => backend.syncNow() };
      }
      if (lines.length === 0 && sync.lastSync !== null) {
        lines.push(t("main.status.lastSync", { time: formatTime(language, sync.lastSync) }));
      }
      break;
    case "setup":
      break;
  }
  return { state, sentence, short, lines, action };
}

/**
 * The sentence as the page's heading and the live region, at the start of the content. The heading
 * takes the focus when an answered banner leaves nothing behind it (BannerArea.tsx
 * `focusBannerArea`), so the focus starts again at the top of the content, not of the page.
 */
export function StatusHeading({
  heading,
}: {
  readonly heading: RefObject<HTMLHeadingElement | null>;
}) {
  const { state, sentence } = useStatus();
  // The live region keeps the sentence from the moment the state kind changed.
  const [announced, setAnnounced] = useState({ kind: state.kind, text: sentence });
  if (announced.kind !== state.kind) setAnnounced({ kind: state.kind, text: sentence });
  return (
    <>
      <h1 ref={heading} className="sr-only" tabIndex={-1}>
        {sentence}
      </h1>
      <p className="sr-only" role="status">
        {announced.text}
      </p>
    </>
  );
}

/** The compact status in the header; it opens a small panel with the details and the action. */
export function StatusHeader({ danger }: { readonly danger: boolean }) {
  const t = useT();
  const { state, sentence, short, lines, action } = useStatus();
  const run = useAction();
  const [open, setOpen] = useState(false);
  const button = useRef<HTMLButtonElement>(null);
  const panel = useRef<HTMLDivElement>(null);
  useFitWindow(panel, open);
  const panelId = useId();
  const linesId = useId();

  useLayoutEffect(() => {
    if (open) panel.current?.focus();
  }, [open]);

  // "Fortsetzen" goes with the pause it ends: the focus stays in the panel instead of falling out.
  const actionLabel = action?.label ?? null;
  useLayoutEffect(() => {
    const active = document.activeElement;
    if (open && actionLabel === null && (active === null || active === document.body)) {
      panel.current?.focus();
    }
  }, [open, actionLabel]);

  useEffect(() => {
    if (!open) return;
    const close = (event: MouseEvent) => {
      const target = event.target;
      if (!(target instanceof Node)) return;
      if (panel.current?.contains(target) || button.current?.contains(target)) return;
      setOpen(false);
    };
    document.addEventListener("mousedown", close);
    return () => {
      document.removeEventListener("mousedown", close);
    };
  }, [open]);

  const closeAndFocus = () => {
    setOpen(false);
    button.current?.focus();
  };

  const statusAction = action;
  return (
    <div className="status">
      <button
        ref={button}
        type="button"
        className="quiet-button status-button"
        aria-label={sentence}
        aria-describedby={lines.length > 0 ? linesId : undefined}
        aria-expanded={open}
        aria-controls={open ? panelId : undefined}
        title={[sentence, ...lines].join("\n")}
        onClick={() => {
          setOpen(!open);
        }}
      >
        <StatusMark
          icon={state.kind}
          size={22}
          className={`status-mark ${markTone(state, danger)}`}
        />
        <span className="status-short">{short}</span>
      </button>
      <span id={linesId} className="sr-only">
        {lines.join(" ")}
      </span>
      {open && (
        <div
          ref={panel}
          id={panelId}
          className="status-panel"
          role="group"
          aria-label={sentence}
          tabIndex={-1}
          onKeyDown={(event) => {
            if (event.key === "Escape") {
              event.preventDefault();
              event.stopPropagation();
              closeAndFocus();
            }
          }}
        >
          <p className="status-title">{sentence}</p>
          {lines.map((line) => (
            <p key={line} className="status-line">
              {line}
            </p>
          ))}
          {statusAction && (
            <div className="status-actions">
              <button
                type="button"
                className="button secondary small"
                aria-disabled={run.pending || undefined}
                aria-busy={run.pending || undefined}
                onClick={() => {
                  void run.run(statusAction.run);
                }}
              >
                {statusAction.label}
              </button>
            </div>
          )}
          {run.error !== null && <Feedback tone="error">{errorText(run.error, t)}</Feedback>}
        </div>
      )}
    </div>
  );
}
