// Files in two versions (UX 7.1): nothing to decide, both versions are already there. Tidying up
// is optional: "Keep both" is the default and ends the entry; "Keep this one" puts the chosen
// content under the original name, with undo. Texts and images can be compared side by side
// first ("Compare"), in the same dialog; Escape and "Back to the list" return to the list.

import { useId, useState } from "react";

import { BackendError } from "../backend/errors";
import type { ConflictGroup } from "../backend/types";
import { displayName, useLanguage, useT } from "../i18n";
import { useBackend, useNow, useSnapshot } from "../ui/backendContext";
import { Dialog } from "../ui/Dialog";
import { Feedback, Loading } from "../ui/parts";
import { errorText, useAction, useLoad } from "../ui/useAsync";
import { ConflictCompare } from "./ConflictCompare";
import { versionLine } from "./conflictText";

export function ConflictsDialog({ onClose }: { readonly onClose: () => void }) {
  const t = useT();
  const backend = useBackend();
  const titleId = useId();
  const [loaded, reload] = useLoad(() => backend.listConflicts(), [backend]);
  const [feedback, setFeedback] = useState<{ text: string; undo: string | null } | null>(null);
  const action = useAction();
  const days = useSnapshot().account?.retentionDays ?? 30;
  // The group shown side by side, and the one whose "Compare" gets the focus back.
  const [comparing, setComparing] = useState<string | null>(null);
  const [cameFrom, setCameFrom] = useState<string | null>(null);
  const compared =
    loaded.status === "ready" ? loaded.data.find((group) => group.id === comparing) : undefined;

  const back = () => {
    setCameFrom(comparing);
    setComparing(null);
  };

  return (
    <Dialog
      labelledBy={titleId}
      size={compared ? "large" : "medium"}
      onClose={compared ? back : onClose}
      closeOnOutside={!compared}
      focusKey={compared ? `compare-${compared.id}` : "list"}
    >
      {compared ? (
        <ConflictCompare
          group={compared}
          titleId={titleId}
          onKept={(undo) => {
            setFeedback({ text: t("conflict.keptThis", { days }), undo });
            setCameFrom(null);
            setComparing(null);
            reload();
          }}
          onBack={back}
        />
      ) : (
        <>
          <h2 id={titleId} className="dialog-title">
            {t("conflict.title")}
          </h2>
          {loaded.status === "loading" && <Loading />}
          {loaded.status === "failed" && (
            <Feedback tone="error">{errorText(loaded.error, t)}</Feedback>
          )}
          {feedback && (
            <Feedback
              action={
                feedback.undo && (
                  <button
                    type="button"
                    className="link-button inline"
                    onClick={() => {
                      const token = feedback.undo;
                      if (!token) return;
                      void action.run(async () => {
                        await backend.undo(token);
                        setFeedback({ text: t("common.undone"), undo: null });
                        reload();
                      });
                    }}
                  >
                    {t("common.undo")}
                  </button>
                )
              }
            >
              {feedback.text}
            </Feedback>
          )}
          {action.error !== null && <Feedback tone="error">{errorText(action.error, t)}</Feedback>}
          {loaded.status === "ready" &&
            (loaded.data.length === 0 ? (
              <p className="empty-line">{t("conflict.allDone")}</p>
            ) : (
              <div className="group-list">
                {loaded.data.map((group, index) => (
                  <ConflictCard
                    key={group.id}
                    group={group}
                    focus={
                      cameFrom === group.id
                        ? "compare"
                        : index === 0 && !loaded.data.some((other) => other.id === cameFrom)
                          ? "keepBoth"
                          : null
                    }
                    onCompare={() => {
                      setComparing(group.id);
                    }}
                    onDone={(text, undo) => {
                      setFeedback({ text, undo });
                      reload();
                    }}
                  />
                ))}
              </div>
            ))}
          <div className="dialog-actions">
            <button type="button" className="button secondary" onClick={onClose}>
              {t("common.close")}
            </button>
          </div>
        </>
      )}
    </Dialog>
  );
}

function ConflictCard({
  group,
  focus,
  onCompare,
  onDone,
}: {
  readonly group: ConflictGroup;
  /** The control the dialog focuses when it shows the list. */
  readonly focus: "keepBoth" | "compare" | null;
  readonly onCompare: () => void;
  readonly onDone: (text: string, undo: string | null) => void;
}) {
  const t = useT();
  const language = useLanguage();
  const backend = useBackend();
  const now = useNow();
  const days = useSnapshot().account?.retentionDays ?? 30;
  const action = useAction();
  const original = group.versions.find((version) => version.original) ?? group.versions[0];
  const headingId = useId();

  return (
    <section className="group-card" aria-labelledby={headingId}>
      <h3 id={headingId} className="group-title">
        <span className="bidi-name">{displayName(original?.name ?? "")}</span>
        {group.path && <span className="group-path"> {displayName(group.path)}</span>}
      </h3>
      {group.kind === "caseOnly" && <p className="muted">{t("conflict.caseOnly")}</p>}
      <ul className="version-list">
        {group.versions.map((version) => (
          <li key={version.id} className="version-row">
            <span className="version-text">
              <span className="version-name">{displayName(version.name)}</span>
              <span className="version-sub">{versionLine(version, language, now, t)}</span>
            </span>
            <button
              type="button"
              className="button secondary small"
              disabled={action.pending}
              onClick={() => {
                void action.run(async () => {
                  // Only the copies listed here are deleted, never one added since. Without
                  // compared stamps the backend checks none, so `changed` cannot come.
                  const kept = await backend.keepConflictVersion(group.id, version.id, {
                    copies: group.versions.filter((v) => !v.original).map((v) => v.id),
                  });
                  if (!kept.ok) throw new BackendError("unexpected", "keepConflictVersion");
                  onDone(t("conflict.keptThis", { days }), kept.value.undoToken);
                });
              }}
            >
              {t("conflict.keepThis")}
            </button>
          </li>
        ))}
      </ul>
      {action.error !== null && <Feedback tone="error">{errorText(action.error, t)}</Feedback>}
      <div className="group-actions">
        {group.compare !== null && group.versions.length > 1 && (
          <button
            type="button"
            className="button secondary small"
            data-autofocus={focus === "compare" ? true : undefined}
            disabled={action.pending}
            onClick={onCompare}
          >
            {t("conflict.compare")}
          </button>
        )}
        <button
          type="button"
          className="button secondary small"
          disabled={action.pending}
          onClick={() => {
            void action.run(() => backend.openConflict(group.id));
          }}
        >
          {t("conflict.openBoth")}
        </button>
        <button
          type="button"
          className="button primary small"
          data-autofocus={focus === "keepBoth" ? true : undefined}
          disabled={action.pending}
          onClick={() => {
            void action.run(async () => {
              await backend.keepBothConflict(group.id);
              onDone(t("conflict.keptBoth"), null);
            });
          }}
        >
          {t("conflict.keepBoth")}
        </button>
      </div>
    </section>
  );
}
