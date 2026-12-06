// The top of the main window for Hangar's notes folder (ADR 0003, sections 4 and 5): the consent
// card, a refused folder with the folder on the way that causes it, or why "Synchronisieren" did
// not apply. Not a dialog: it takes no focus and leaves the rest of the window usable.
//
// The card's input rules: neither button is the default, Enter presses neither, both stay
// inactive until the card was on screen for a second in a focused window, and a press in its
// first 500 ms is discarded (notesModel.ts). Escape closes the card without a decision; it comes
// back the next time the window is shown. "Synchronisieren" then asks natively in the shell.

import { useId, type KeyboardEvent, type MouseEvent } from "react";

import type { NotesCard as Card, NotesProblem, NotesRefusal } from "../backend/types";
import { useT, type MessageKey, type Translate } from "../i18n";
import { Feedback } from "../ui/parts";
import { errorText } from "../ui/useAsync";
import { useNotes } from "./NotesContext";
import { LOCAL_SHARE_FIX, notesPanel, opensLocalShare, swallowsKey } from "./notesModel";
import { useCardGate } from "./useCardGate";

export function NotesPanel() {
  const notes = useNotes();
  if (notes?.view == null) return null;
  const panel = notesPanel(notes.view, notes.problem, notes.dismissed);
  if (panel === null) return null;
  switch (panel.kind) {
    case "card":
      // A new path is a new card: its input rules start over.
      return <ConsentCard key={panel.card.path} card={panel.card} />;
    case "refusal":
      return <RefusalPanel refusal={panel.refusal} />;
    case "problem":
      return <ProblemPanel problem={panel.problem} />;
  }
}

export function problemText(problem: NotesProblem, t: Translate): string {
  switch (problem) {
    case "serverAdmitsOldApps":
      return t("notes.problem.serverAdmitsOldApps", { app: t("app.name") });
    case "folderNotUsable":
      return t("notes.problem.folderNotUsable");
    case "syncedElsewhere":
      return t("notes.problem.syncedElsewhere", { action: t("folder.menu.stop") });
    case "inProgress":
    case "failed":
      return t("notes.problem.failed");
  }
}

function ConsentCard({ card }: { readonly card: Card }) {
  const t = useT();
  const titleId = useId();
  const notes = useNotes();
  const input = useCardGate();
  if (!notes) return null;
  const inactive = !input.active || notes.pending;

  const press = (event: MouseEvent, decision: "grant" | "decline") => {
    // The second click of a double click, and anything before the card could be read, is lost.
    if (event.detail > 1 || inactive || !input.accepts()) return;
    void notes.run((backend) =>
      decision === "grant" ? backend.notesGrant() : backend.notesDecline(),
    );
  };

  const onKeyDown = (event: KeyboardEvent) => {
    if (swallowsKey(event.key)) {
      event.preventDefault();
      return;
    }
    if (event.key === "Escape") {
      event.preventDefault();
      event.stopPropagation();
      notes.dismiss();
    }
  };

  return (
    <section
      className="banner banner-info notes-card"
      aria-labelledby={titleId}
      onKeyDown={onKeyDown}
    >
      <div className="banner-text">
        <h2 id={titleId} className="banner-title">
          {t("notes.card.title")}
        </h2>
        <p className="notes-label">{t("notes.card.folder")}</p>
        <p className="notes-path">{card.path}</p>
        <p className="banner-body">{t("notes.card.where")}</p>
        <p className="banner-body">{t("notes.card.paths")}</p>
        {card.joinsExisting && <p className="banner-body">{t("notes.card.join")}</p>}
        {notes.problem !== null && (
          <Feedback tone="error">{problemText(notes.problem, t)}</Feedback>
        )}
        {notes.error !== null && <Feedback tone="error">{errorText(notes.error, t)}</Feedback>}
      </div>
      <div className="banner-actions">
        <button
          type="button"
          className="button secondary small"
          aria-disabled={inactive || undefined}
          onClick={(event) => {
            press(event, "decline");
          }}
        >
          {t("notes.card.notNow")}
        </button>
        <button
          type="button"
          className="button secondary small"
          aria-disabled={inactive || undefined}
          aria-busy={notes.pending || undefined}
          onClick={(event) => {
            press(event, "grant");
          }}
        >
          {t("notes.card.sync")}
        </button>
      </div>
    </section>
  );
}

/** The sentence per refusal; `.other` would read as a plural form in i18n.ts, so "unsafe". */
const REFUSAL_TEXT: Record<NotesRefusal["kind"], MessageKey> = {
  openToOthers: "notes.refusal.openToOthers",
  foreignOwner: "notes.refusal.foreignOwner",
  link: "notes.refusal.link",
  other: "notes.refusal.unsafe",
};

/** Why the folder is refused, with the folder on the way; Drive changes nothing itself. */
export function RefusalText({ refusal }: { readonly refusal: NotesRefusal }) {
  const t = useT();
  return (
    <>
      <p className="banner-body">{t(REFUSAL_TEXT[refusal.kind])}</p>
      {refusal.kind !== "other" && refusal.level !== null && (
        <p className="notes-path">{refusal.level}</p>
      )}
      {opensLocalShare(refusal) && (
        <>
          <p className="banner-body">{t("notes.refusal.command")}</p>
          <p className="notes-path">
            <code>{LOCAL_SHARE_FIX}</code>
          </p>
        </>
      )}
      <p className="banner-body">{t("notes.refusal.fix", { app: t("app.name") })}</p>
    </>
  );
}

function RefusalPanel({ refusal }: { readonly refusal: NotesRefusal }) {
  const t = useT();
  const titleId = useId();
  return (
    <section className="banner banner-attention notes-card" aria-labelledby={titleId}>
      <div className="banner-text">
        <h2 id={titleId} className="banner-title">
          {t("notes.refusal.title")}
        </h2>
        <RefusalText refusal={refusal} />
      </div>
    </section>
  );
}

function ProblemPanel({ problem }: { readonly problem: NotesProblem }) {
  const t = useT();
  const titleId = useId();
  const notes = useNotes();
  return (
    <section className="banner banner-attention notes-card" role="status" aria-labelledby={titleId}>
      <div className="banner-text">
        <h2 id={titleId} className="banner-title">
          {t("notes.problem.title")}
        </h2>
        <p className="banner-body">{problemText(problem, t)}</p>
      </div>
      <div className="banner-actions">
        <button
          type="button"
          className="button secondary small"
          onClick={() => {
            notes?.clearProblem();
          }}
        >
          {t("common.close")}
        </button>
      </div>
    </section>
  );
}
