// Recent changes of a folder (UX 9.5): file by file, newest first, with what happened, when and
// on which device. The engine compares the versions and pages the list; this tab only shows it.
// A deleted file comes back through the trash's restore, a changed one leads to the version
// before the change, so nothing here has rules of its own.

import { useEffect, useRef, useState } from "react";

import type { ChangeEntry, ChangePage, FolderId } from "../backend/types";
import { displayName, useLanguage, useT } from "../i18n";
import { useBackend, useNow, useSnapshot } from "../ui/backendContext";
import { FileIcon, FolderIcon } from "../ui/icons";
import { Feedback, Loading } from "../ui/parts";
import { errorText, useAction, useLoad } from "../ui/useAsync";
import { useOutcome } from "./outcome";
import { changeDir, changeLine } from "./restoreText";

export function ChangesTab({
  folderId,
  onEarlier,
}: {
  readonly folderId: FolderId;
  /** Opens the versions tab on the version before a change. */
  readonly onEarlier: (beforeId: string) => void;
}) {
  const t = useT();
  const backend = useBackend();
  const days = useSnapshot().account?.retentionDays ?? 30;
  const [first] = useLoad(() => backend.getChanges(folderId, null), [backend, folderId]);
  const [older, setOlder] = useState<readonly ChangePage[]>([]);
  const more = useAction();
  // The count line takes the focus when the last page removed the button that had it.
  const shownRef = useRef<HTMLParagraphElement>(null);
  const focusShown = useRef(false);
  useEffect(() => {
    if (!focusShown.current) return;
    focusShown.current = false;
    shownRef.current?.focus();
  });

  if (first.status === "loading") return <Loading />;
  if (first.status === "failed")
    return <Feedback tone="error">{errorText(first.error, t)}</Feedback>;
  const pages = [first.data, ...older];
  const entries = pages.flatMap((page) => page.entries);
  const next = pages[pages.length - 1]?.next ?? null;
  const expired = pages.reduce((sum, page) => sum + page.expiredCount, 0);

  return (
    <div className="trash">
      {entries.length > 0 ? (
        <ul className="trash-list" aria-label={t("changes.list")}>
          {entries.map((entry) => (
            <ChangeRow key={entry.id} folderId={folderId} entry={entry} onEarlier={onEarlier} />
          ))}
        </ul>
      ) : (
        // A quiet stretch of history can fill a page without a row while older changes remain.
        next === null && <p className="empty-line">{t("changes.empty")}</p>
      )}
      <div className="trash-foot">
        {next !== null && (
          <button
            type="button"
            className="button secondary"
            aria-disabled={more.pending || undefined}
            aria-busy={more.pending || undefined}
            onClick={() => {
              if (more.pending) return;
              void more.run(async () => {
                const page = await backend.getChanges(folderId, next);
                setOlder((pages) => [...pages, page]);
                if (page.next === null) focusShown.current = true;
              });
            }}
          >
            {more.pending ? t("changes.loadingMore") : t("changes.more")}
          </button>
        )}
        {entries.length > 0 && (
          <p ref={shownRef} tabIndex={-1} className="muted" aria-live="polite">
            {t("changes.shown", { count: entries.length })}
          </p>
        )}
        {more.error !== null && <Feedback tone="error">{errorText(more.error, t)}</Feedback>}
        {next === null && expired > 0 && (
          <p className="muted">{t("restore.expiredOlder", { count: expired })}</p>
        )}
        <p className="muted">{t("restore.retention", { days })}</p>
      </div>
    </div>
  );
}

function ChangeRow({
  folderId,
  entry,
  onEarlier,
}: {
  readonly folderId: FolderId;
  readonly entry: ChangeEntry;
  readonly onEarlier: (beforeId: string) => void;
}) {
  const t = useT();
  const language = useLanguage();
  const backend = useBackend();
  const now = useNow();
  const outcome = useOutcome();
  // Set once the file came back from here, so the row stops offering it.
  const [back, setBack] = useState(false);
  const name = displayName(entry.name);
  const dir = changeDir(entry);
  const trashId = back ? null : entry.trashId;

  return (
    <li>
      <div className="trash-row">
        <span className="row-icon small">
          {entry.kind === "dir" ? <FolderIcon size={18} /> : <FileIcon size={18} />}
        </span>
        <span className="trash-text">
          <span className="trash-name">{name}</span>
          <span className="trash-sub">
            {dir ? `${dir}\\ ` : ""}
            {changeLine(entry, language, t, now)}
          </span>
        </span>
        {trashId !== null ? (
          <button
            type="button"
            className="button secondary small"
            aria-label={t("changes.restoreOf", { name })}
            disabled={outcome.action.pending}
            onClick={() => {
              void outcome.action.run(async () => {
                const result = await backend.restoreTrash(folderId, [trashId]);
                outcome.show(result, (count) => t("trash.restored", { count }));
                if (result.kind === "done") setBack(true);
              });
            }}
          >
            {t("trash.restore")}
          </button>
        ) : entry.change === "deleted" && !back ? (
          <span className="muted">{t("changes.isBack")}</span>
        ) : entry.change === "changed" ? (
          <button
            type="button"
            className="button secondary small"
            aria-label={t("changes.earlierOf", { name })}
            onClick={() => {
              onEarlier(entry.beforeId);
            }}
          >
            {t("changes.earlier")}
          </button>
        ) : null}
      </div>
      {outcome.line}
      {outcome.action.error !== null && (
        <Feedback tone="error">{errorText(outcome.action.error, t)}</Feedback>
      )}
    </li>
  );
}
