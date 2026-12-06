// Dialogs of the folder rows: stop syncing, folder number, entries that are never synced, the
// directories this device excludes, and "Add folder". Neither "Delete everywhere" nor joining a
// folder that is not empty (6.5) has a dialog of its own: the shell asks natively (security
// review L2, H1), see FolderList and `bring` below.

import { Fragment, useEffect, useId, useRef, useState } from "react";

import {
  GENERATED_COUNT_LIMIT,
  type Folder,
  type FolderId,
  type FolderPlace,
  type GeneratedEntry,
  type NotSyncedEntry,
  type Warning,
} from "../backend/types";
import { formatLongDateTime, formatSize } from "../format";
import { displayName, useLanguage, useT, type Language, type Translate } from "../i18n";
import { useBackend, useSnapshot } from "../ui/backendContext";
import { ConfirmDialog } from "../ui/ConfirmDialog";
import { Dialog } from "../ui/Dialog";
import { FolderIcon, PlusIcon } from "../ui/icons";
import { Feedback, Loading, NumberRows } from "../ui/parts";
import { errorText, useAction, useLoad } from "../ui/useAsync";
import { folderRefusalText } from "./BannerArea";
import {
  filesLine,
  openRows,
  withAnswered,
  withoutAnswered,
  type FilesLine,
} from "./generatedList";

export function StopFolderDialog({
  folder,
  onClose,
}: {
  readonly folder: Folder;
  readonly onClose: () => void;
}) {
  const t = useT();
  const backend = useBackend();
  return (
    <ConfirmDialog
      title={t("folder.stop.title", { folder: folder.name })}
      confirmLabel={t("folder.stop.confirm")}
      onConfirm={() => backend.stopFolder(folder.id)}
      onClose={onClose}
    >
      <p>{t("folder.stop.body")}</p>
    </ConfirmDialog>
  );
}

export function FolderNumberDialog({
  folder,
  onClose,
}: {
  readonly folder: Folder;
  readonly onClose: () => void;
}) {
  const t = useT();
  const backend = useBackend();
  const titleId = useId();
  const [loaded] = useLoad(() => backend.getFolderNumber(folder.id), [backend, folder.id]);
  return (
    <Dialog labelledBy={titleId} onClose={onClose}>
      <h2 id={titleId} className="dialog-title">
        {t("folder.number.title", { folder: folder.name })}
      </h2>
      {loaded.status === "loading" && <Loading />}
      {loaded.status === "failed" && <Feedback tone="error">{errorText(loaded.error, t)}</Feedback>}
      {loaded.status === "ready" &&
        (loaded.data.kind === "offline" ? (
          <p className="dialog-body">{t("folder.number.offline", { app: t("app.name") })}</p>
        ) : (
          <>
            {folder.freezeDays !== null && (
              // The row shows only "5 Tage ohne Neues"; the whole sentence is said here.
              <p className="dialog-body">{t("freeze.line", { days: folder.freezeDays })}</p>
            )}
            <p className="dialog-body">
              {folder.freezeDays !== null ? t("freeze.compareBody") : t("folder.number.body")}
            </p>
            <NumberRows rows={loaded.data.number} label={t("folder.menu.number")} />
          </>
        ))}
      <div className="dialog-actions">
        <button type="button" className="button secondary" onClick={onClose}>
          {t("common.close")}
        </button>
      </div>
    </Dialog>
  );
}

/** Why an entry is not synced; a held file names the time it goes out by itself. */
export function notSyncedReason(entry: NotSyncedEntry, language: Language, t: Translate): string {
  switch (entry.reason) {
    case "link":
      return t("names.notSynced.link");
    case "system":
      return t("names.notSynced.system");
    case "suspicious":
      // The engine always names the time; without one the file goes out with the next round.
      return t("names.notSynced.suspicious", {
        time: formatLongDateTime(language, entry.until ?? Date.now()),
      });
    case "tooLargeForNotes":
      return t("names.notSynced.tooLargeForNotes");
  }
}

export function NotSyncedDialog({
  folder,
  onClose,
}: {
  readonly folder: Folder;
  readonly onClose: () => void;
}) {
  const t = useT();
  const backend = useBackend();
  const titleId = useId();
  const language = useLanguage();
  const [loaded] = useLoad(() => backend.listNotSynced(folder.id), [backend, folder.id]);
  return (
    <Dialog labelledBy={titleId} size="medium" onClose={onClose}>
      <h2 id={titleId} className="dialog-title">
        {t("names.notSynced", { count: folder.notSyncedCount })}
      </h2>
      {loaded.status === "loading" && <Loading />}
      {loaded.status === "failed" && <Feedback tone="error">{errorText(loaded.error, t)}</Feedback>}
      {loaded.status === "ready" && (
        <ul className="plain-list">
          {loaded.data.map((entry) => (
            <li key={entry.path} className="plain-item">
              <span className="plain-name">{displayName(entry.path)}</span>
              <span className="plain-sub">{notSyncedReason(entry, language, t)}</span>
            </li>
          ))}
        </ul>
      )}
      <div className="dialog-actions">
        <button type="button" className="button secondary" onClick={onClose}>
          {t("common.close")}
        </button>
      </div>
    </Dialog>
  );
}

/**
 * A path with a line break opportunity after each "/", so a narrow window wraps it between its
 * parts ("web/" and "node_modules") instead of inside a name.
 */
function breakAtSlashes(path: string) {
  return path.split("/").map((part, index, parts) => (
    <Fragment key={index}>
      {part}
      {index < parts.length - 1 && (
        <>
          /<wbr />
        </>
      )}
    </Fragment>
  ));
}

/**
 * The directories this device leaves out of a folder (generated ones the person excluded), each
 * with "sync again". The list reloads after each one, so it shows what the engine holds.
 */
export function ExcludedDialog({
  folder,
  onClose,
}: {
  readonly folder: Folder;
  readonly onClose: () => void;
}) {
  const t = useT();
  const backend = useBackend();
  const titleId = useId();
  const bodyId = useId();
  const [round, setRound] = useState(0);
  const [done, setDone] = useState<string | null>(null);
  const action = useAction();
  const heading = useRef<HTMLHeadingElement>(null);
  const [loaded] = useLoad(() => backend.listExclusions(folder.id), [backend, folder.id, round]);
  const include = (entry: GeneratedEntry) => {
    void action.run(async () => {
      // No question: where files differ, both versions stay and the local one becomes a copy.
      const copies = await backend.includeExcluded(folder.id, entry.id);
      const path = displayName(entry.path);
      setDone(
        copies > 0
          ? t("excluded.includedCopies", { path, count: copies })
          : t("excluded.included", { path }),
      );
      // The row and its button go with the reload: focus stays in the dialog, at its top.
      heading.current?.focus();
      setRound((n) => n + 1);
    });
  };
  return (
    <Dialog labelledBy={titleId} describedBy={bodyId} size="medium" onClose={onClose}>
      <h2 id={titleId} ref={heading} className="dialog-title" tabIndex={-1}>
        {t("excluded.title")}
      </h2>
      <p id={bodyId} className="dialog-body">
        {t("excluded.body")}
      </p>
      {loaded.status === "loading" && <Loading />}
      {loaded.status === "failed" && <Feedback tone="error">{errorText(loaded.error, t)}</Feedback>}
      {loaded.status === "ready" && loaded.data.length === 0 && (
        <p className="dialog-body">{t("excluded.empty")}</p>
      )}
      {loaded.status === "ready" && loaded.data.length > 0 && (
        <ul className="plain-list">
          {loaded.data.map((entry) => (
            <li key={entry.id} className="plain-item with-action">
              <span className="plain-text">
                <span className="plain-name">{breakAtSlashes(displayName(entry.path))}</span>
                <span className="plain-sub">{t(`generated.kind.${entry.kind}`)}</span>
              </span>
              <button
                type="button"
                className="button secondary"
                disabled={action.pending}
                aria-label={`${t("excluded.include")}: ${displayName(entry.path)}`}
                onClick={() => {
                  include(entry);
                }}
              >
                {t("excluded.include")}
              </button>
            </li>
          ))}
        </ul>
      )}
      {done !== null && <Feedback tone="ok">{done}</Feedback>}
      {action.error !== null && <Feedback tone="error">{errorText(action.error, t)}</Feedback>}
      <div className="dialog-actions">
        <button type="button" className="button secondary" onClick={onClose}>
          {t("common.close")}
        </button>
      </div>
    </Dialog>
  );
}

/** "1.234 Dateien", "mehr als 100.000 Dateien" at the counting limit, or that they are counted. */
function filesText(line: FilesLine, t: Translate): string | null {
  switch (line.kind) {
    case "counting":
      return t("generated.counting");
    case "counted":
      return line.files >= GENERATED_COUNT_LIMIT
        ? t("generated.filesMore", { count: line.files })
        : t("generated.files", { count: line.files });
    case "none":
      return null;
  }
}

/**
 * A folder's generated directories when there are more than the banner names (security review
 * M1): each with its path, what it is and how many files it holds, decided on its own. "Exclude
 * all" sits below the full list only, so nothing is answered that the person has not seen.
 *
 * Nothing here waits for the engine, which answers only between slices of its work (hashing a
 * large folder can hold it for a while): the rows are the warning's, as the snapshot holds it
 * now; the file counts follow from a walk off the engine thread; and an answered row leaves at
 * once and comes back with the error if the answer fails.
 */
export function GeneratedDialog({
  warning,
  onClose,
}: {
  readonly warning: Extract<Warning, { kind: "generated" }>;
  readonly onClose: () => void;
}) {
  const t = useT();
  const backend = useBackend();
  const snapshot = useSnapshot();
  const titleId = useId();
  const bodyId = useId();
  const [answered, setAnswered] = useState<ReadonlySet<string>>(() => new Set());
  const [done, setDone] = useState<string | null>(null);
  const [failure, setFailure] = useState<unknown>(null);
  const heading = useRef<HTMLHeadingElement>(null);
  const [counts] = useLoad(
    () => backend.countGenerated(warning.folderId),
    [backend, warning.folderId],
  );
  // The folder's warning as the engine holds it now; gone once nothing is open any more.
  const current = snapshot.warnings.find(
    (w): w is Extract<Warning, { kind: "generated" }> =>
      w.kind === "generated" && w.folderId === warning.folderId,
  );
  const rows = openRows(current?.entries ?? [], answered);
  // What is still open; once all are answered the title keeps what the banner saw.
  const open = rows.length > 0 ? rows.length : warning.entries.length;
  const answer = (entries: readonly GeneratedEntry[], exclude: boolean) => {
    const ids = entries.map((entry) => entry.id);
    setAnswered((before) => withAnswered(before, ids));
    setFailure(null);
    // The answered rows and their buttons are gone at once: focus stays in the dialog.
    heading.current?.focus();
    void backend.answerGenerated(warning.folderId, ids, exclude).then(
      (outcome) => {
        if (outcome.kind === "full") {
          setAnswered((before) => withoutAnswered(before, ids));
          setDone(t("generated.full"));
          return;
        }
        setDone(
          exclude
            ? t("generated.excluded", { count: outcome.count })
            : t("generated.kept", { count: outcome.count }),
        );
      },
      (caught: unknown) => {
        setAnswered((before) => withoutAnswered(before, ids));
        setFailure(caught);
      },
    );
  };
  return (
    <Dialog labelledBy={titleId} describedBy={bodyId} size="medium" onClose={onClose}>
      <h2 id={titleId} ref={heading} className="dialog-title" tabIndex={-1}>
        {t("generated.title", { count: open, folder: warning.folderName })}
      </h2>
      <p id={bodyId} className="dialog-body">
        {t("generated.dialogBody")}
      </p>
      {/* All answered: the dialog stays and says so, with the last answer's line below. Closing
          by itself would take the person's place away under the cursor and the screen reader's
          focus; one sentence and "Schließen" is calmer. */}
      {rows.length === 0 && <p className="dialog-body">{t("generated.allAnswered")}</p>}
      {rows.length > 0 && (
        <ul className="plain-list">
          {rows.map((entry) => {
            const name = displayName(entry.path);
            const files = filesText(filesLine(counts, entry.id), t);
            return (
              <li key={entry.id} className="plain-item with-action">
                <span className="plain-text">
                  <span className="plain-name">{breakAtSlashes(name)}</span>
                  <span className="plain-sub">
                    {files === null
                      ? t(`generated.kind.${entry.kind}`)
                      : `${t(`generated.kind.${entry.kind}`)} · ${files}`}
                  </span>
                </span>
                <button
                  type="button"
                  className="button secondary"
                  aria-label={`${t("generated.keep")}: ${name}`}
                  onClick={() => {
                    answer([entry], false);
                  }}
                >
                  {t("generated.keep")}
                </button>
                <button
                  type="button"
                  className="button secondary"
                  aria-label={`${t("generated.exclude")}: ${name}`}
                  onClick={() => {
                    answer([entry], true);
                  }}
                >
                  {t("generated.exclude")}
                </button>
              </li>
            );
          })}
        </ul>
      )}
      {done !== null && <Feedback tone="ok">{done}</Feedback>}
      {failure !== null && <Feedback tone="error">{errorText(failure, t)}</Feedback>}
      <div className="dialog-actions">
        {rows.length > 1 && (
          <button
            type="button"
            className="button secondary"
            onClick={() => {
              answer(rows, true);
            }}
          >
            {t("generated.excludeAll")}
          </button>
        )}
        <button type="button" className="button secondary" onClick={onClose}>
          {t("common.close")}
        </button>
      </div>
    </Dialog>
  );
}

/**
 * "Add folder" (UX 6.3): folders of the other devices first, then any folder here. With nothing
 * to offer from the other devices, the picker opens at once; the dialog only appears to explain a
 * refused folder or a failure.
 */
export function AddFolderDialog({ onClose }: { readonly onClose: () => void }) {
  const t = useT();
  const language = useLanguage();
  const backend = useBackend();
  const snapshot = useSnapshot();
  const titleId = useId();
  const action = useAction();
  const [message, setMessage] = useState<string | null>(null);
  const [info, setInfo] = useState<string | null>(null);
  // Decided once when the dialog opens, so a folder that appears meanwhile does not change it.
  const [direct] = useState(
    () => snapshot.remoteFolders.length === 0 && snapshot.deletedFolders.length === 0,
  );
  const started = useRef(false);

  /**
   * The backend proposes the place (and its token) right when the person asks, so a folder that
   * appeared a moment ago has one too. Without a proposal the person picks the place.
   */
  const placeFor = async (folderId: FolderId): Promise<FolderPlace | null> => {
    const proposals = await backend.listAccountFolders();
    const found = proposals.folders.find((folder) => folder.id === folderId);
    if (found) return { path: found.proposedPath, name: found.name, token: found.proposedToken };
    const picked = await backend.pickFolder({ kind: "account", folderId });
    if (picked.kind === "refused") setMessage(folderRefusalText(picked.reason, picked.folder, t));
    return picked.kind === "picked" ? picked : null;
  };

  /**
   * Joins the folder at `token`. A place that holds files is asked about natively by the shell
   * (6.5, security review H1); "Choose another folder" there opens the picker and tries again.
   */
  const join = async (folderId: FolderId, token: string): Promise<void> => {
    const outcome = await backend.addAccountFolder(folderId, token);
    if (outcome === "joined") {
      onClose();
      return;
    }
    const picked = await backend.pickFolder({ kind: "account", folderId });
    if (picked.kind === "refused") setMessage(folderRefusalText(picked.reason, picked.folder, t));
    if (picked.kind === "picked") await join(folderId, picked.token);
  };

  const bring = (folderId: FolderId) => {
    setMessage(null);
    void action.run(async () => {
      const place = await placeFor(folderId);
      if (place) await join(folderId, place.token);
    });
  };

  /** `quiet`: opened straight from the window, so a cancelled picker closes everything again. */
  const chooseOther = (quiet = false) => {
    setMessage(null);
    void action.run(async () => {
      const result = await backend.pickFolder({ kind: "new" });
      if (result.kind === "cancelled") {
        if (quiet) onClose();
        return;
      }
      if (result.kind === "refused") {
        setMessage(folderRefusalText(result.reason, result.folder, t));
        return;
      }
      await backend.addFolder(result.token);
      onClose();
    });
  };

  /**
   * Brings a deleted folder back and, when the account proposes a place for it, straight onto
   * this device: whoever brings a folder back wants it here. Without a proposal it waits in the
   * list of the other devices' folders, and the line says so.
   */
  const bringBack = (folderId: FolderId, name: string) => {
    setMessage(null);
    setInfo(null);
    void action.run(async () => {
      await backend.restoreDeletedFolder(folderId);
      const proposals = await backend.listAccountFolders();
      const found = proposals.folders.find((folder) => folder.id === folderId);
      if (found) {
        await join(folderId, found.proposedToken);
        return;
      }
      setInfo(t("folder.deleted.back", { folder: name }));
    });
  };

  useEffect(() => {
    if (!direct || started.current) return;
    started.current = true;
    chooseOther(true);
    // Runs once, for the picker that replaces an empty dialog.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  // The picker is the dialog while it is open; the window stays as it is behind it.
  if (direct && message === null && action.error === null) return null;

  const remote = snapshot.remoteFolders;
  const deleted = snapshot.deletedFolders;
  return (
    <Dialog labelledBy={titleId} size="medium" onClose={onClose}>
      <h2 id={titleId} className="dialog-title">
        {t("main.addFolder")}
      </h2>
      {remote.length > 0 && (
        <section className="dialog-section">
          <h3 className="section-label">{t("main.addFolder.remote")}</h3>
          <ul className="plain-list">
            {remote.map((folder) => (
              <li key={folder.id} className="plain-item with-action">
                <FolderIcon />
                <span className="plain-name">
                  {folder.name}
                  <span className="plain-sub"> {formatSize(language, folder.size)}</span>
                </span>
                <button
                  type="button"
                  className="button secondary small"
                  disabled={action.pending}
                  onClick={() => {
                    bring(folder.id);
                  }}
                >
                  {t("main.addFolder.bring")}
                </button>
              </li>
            ))}
          </ul>
        </section>
      )}
      {deleted.length > 0 && (
        <section className="dialog-section">
          <h3 className="section-label">{t("folder.deleted.section")}</h3>
          <ul className="plain-list">
            {deleted.map((folder) => (
              <li key={folder.id} className="plain-item with-action">
                <FolderIcon />
                <span className="plain-name">
                  {folder.name}
                  <span className="plain-sub">
                    {" "}
                    {t("folder.deleted.daysLeft", { days: folder.daysLeft })}
                  </span>
                </span>
                <button
                  type="button"
                  className="button secondary small"
                  disabled={action.pending}
                  onClick={() => {
                    bringBack(folder.id, folder.name);
                  }}
                >
                  {t("folder.deleted.restore")}
                </button>
              </li>
            ))}
          </ul>
        </section>
      )}
      <div className="dialog-section">
        <button
          type="button"
          className="button secondary with-icon"
          data-autofocus={remote.length === 0 ? true : undefined}
          disabled={action.pending}
          onClick={() => {
            chooseOther();
          }}
        >
          <PlusIcon size={18} />
          {remote.length + deleted.length > 0 ? t("main.addFolder.new") : t("main.addFolder")}
        </button>
      </div>
      {info && <Feedback>{info}</Feedback>}
      {message && <Feedback tone="error">{message}</Feedback>}
      {action.error !== null && <Feedback tone="error">{errorText(action.error, t)}</Feedback>}
      <div className="dialog-actions">
        <button type="button" className="button secondary" onClick={onClose}>
          {t("common.close")}
        </button>
      </div>
    </Dialog>
  );
}
