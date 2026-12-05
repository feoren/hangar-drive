// The storage overview (ADR 0001, amendment "storage overview"): what the account takes on the
// server, which folders and files take the most, and when earlier versions free their space by
// themselves. It deletes nothing: no device may free earlier versions early, since they are the
// way back after malware on a device; the "why" says so in plain words.

import { useId } from "react";

import type { LargeFile, StorageFolder, StorageOverview, StorageServer } from "../backend/types";
import { formatDate, formatSize } from "../format";
import { displayName, useLanguage, useT } from "../i18n";
import { useBackend, useNow } from "../ui/backendContext";
import { Dialog } from "../ui/Dialog";
import { FileIcon, FolderIcon } from "../ui/icons";
import { Feedback, Loading } from "../ui/parts";
import { errorText, useLoad } from "../ui/useAsync";
import type { Open } from "./openDialog";

/** The bar of the account turns to the warning color from this share of the quota on. */
const FULL_SHARE = 0.9;

export function StorageDialog({
  open,
  onClose,
}: {
  readonly open: Open;
  readonly onClose: () => void;
}) {
  const t = useT();
  const backend = useBackend();
  const titleId = useId();
  const [overview] = useLoad(() => backend.getStorageOverview(), [backend]);
  return (
    <Dialog labelledBy={titleId} size="medium" onClose={onClose}>
      <div className="view-head">
        <h2 id={titleId} className="dialog-title">
          {t("storage.title")}
        </h2>
      </div>
      <div className="view-body">
        {overview.status === "loading" && <Loading />}
        {overview.status === "failed" && (
          <Feedback tone="error">{errorText(overview.error, t)}</Feedback>
        )}
        {overview.status === "ready" && <Overview overview={overview.data} open={open} />}
      </div>
      <div className="dialog-actions">
        <button type="button" className="button secondary" onClick={onClose}>
          {t("common.close")}
        </button>
      </div>
    </Dialog>
  );
}

function Overview({ overview, open }: { readonly overview: StorageOverview; readonly open: Open }) {
  const t = useT();
  return (
    <>
      {overview.server !== null ? (
        <Account server={overview.server} />
      ) : (
        <Feedback tone="info">{t(withoutServerKey(overview.reach))}</Feedback>
      )}
      {overview.folders.length > 0 && (
        <Folders folders={overview.folders} more={overview.moreFolders} />
      )}
      <Largest files={overview.largest} open={open} />
    </>
  );
}

/** Why the server's numbers are missing; a busy server answered and is not called away. */
function withoutServerKey(
  reach: StorageOverview["reach"],
): "storage.unsupported" | "storage.busy" | "storage.offline" {
  switch (reach) {
    case "unsupported":
      return "storage.unsupported";
    case "busy":
      return "storage.busy";
    case "server":
    case "offline":
      return "storage.offline";
  }
}

function Account({ server }: { readonly server: StorageServer }) {
  const t = useT();
  const language = useLanguage();
  const now = useNow();
  const size = (bytes: number) => formatSize(language, bytes);
  const share = server.quota > 0 ? Math.min(1, server.current / server.quota) : 0;
  const days = server.retentionDays;
  const used = { used: size(server.current), quota: size(server.quota) };
  return (
    <section className="storage-account">
      <p className="storage-used">
        <span className="storage-figure">{t("storage.used", used)}</span>
        <span className="storage-free">{t("storage.free", { free: size(server.free) })}</span>
      </p>
      <div
        className={share >= FULL_SHARE ? "storage-gauge is-full" : "storage-gauge"}
        role="meter"
        aria-label={t("storage.title")}
        aria-valuemin={0}
        aria-valuemax={server.quota}
        aria-valuenow={Math.min(server.current, server.quota)}
        aria-valuetext={t("storage.meter", { ...used, free: size(server.free) })}
      >
        <span className="storage-gauge-fill" style={{ width: `${String(share * 100)}%` }} />
      </div>
      <div className="storage-older">
        <p className="storage-older-head">
          <span>{t("storage.older")}</span>
          <span className="storage-figure">{size(server.older)}</span>
        </p>
        <p className="storage-note">{t("storage.older.body", { days })}</p>
        {server.olderSoon > 0 && (
          <p className="storage-note">
            {t("storage.older.soon", { size: size(server.olderSoon) })}
          </p>
        )}
        {/* The part without a date first, so "everything else" below has its reference. */}
        {server.olderKept > 0 && (
          <p className="storage-note">
            {t("storage.older.kept", { size: size(server.olderKept), count: server.keptStates })}
          </p>
        )}
        {server.olderAllBy !== null && (
          <p className="storage-note">
            {t(server.olderKept > 0 ? "storage.older.allByRest" : "storage.older.allBy", {
              date: formatDate(language, server.olderAllBy, now),
            })}
          </p>
        )}
        <details className="disclosure">
          <summary>{t("storage.why")}</summary>
          <p className="storage-note">{t("storage.why.body", { days })}</p>
        </details>
      </div>
    </section>
  );
}

function Folders({
  folders,
  more,
}: {
  readonly folders: readonly StorageFolder[];
  readonly more: number;
}) {
  const t = useT();
  const language = useLanguage();
  const headId = useId();
  const total = (folder: StorageFolder) => folder.current + (folder.older ?? 0);
  // The bars compare the folders with each other, the largest fills the track.
  const largest = Math.max(1, ...folders.map(total));
  const place = (folder: StorageFolder) =>
    folder.place === "deleted"
      ? t("storage.place.deleted", {
          left: t("folder.deleted.daysLeft", { days: folder.daysLeft ?? 0 }),
        })
      : t(folder.place === "here" ? "storage.place.here" : "storage.place.elsewhere");
  return (
    <section className="dialog-section" aria-labelledby={headId}>
      <h3 id={headId} className="section-label">
        {t("storage.folders")}
      </h3>
      <ul className="plain-list storage-list">
        {folders.map((folder) => (
          <li key={folder.id} className="storage-row">
            <FolderIcon />
            <span className="plain-text">
              <span className="plain-name">{displayName(folder.name)}</span>
              <span className="plain-sub">
                {[
                  place(folder),
                  folder.older
                    ? t("storage.folder.older", { size: formatSize(language, folder.older) })
                    : null,
                ]
                  .filter((part) => part !== null)
                  .join(" · ")}
              </span>
              <span className="storage-bar" aria-hidden="true">
                <span
                  className="storage-bar-current"
                  style={{ width: `${String((folder.current / largest) * 100)}%` }}
                />
                <span
                  className="storage-bar-older"
                  style={{ width: `${String(((folder.older ?? 0) / largest) * 100)}%` }}
                />
              </span>
            </span>
            <span className="storage-size">{formatSize(language, total(folder))}</span>
          </li>
        ))}
      </ul>
      {more > 0 && <p className="storage-more">{t("storage.moreFolders", { count: more })}</p>}
    </section>
  );
}

function Largest({ files, open }: { readonly files: readonly LargeFile[]; readonly open: Open }) {
  const t = useT();
  const language = useLanguage();
  const headId = useId();
  return (
    <section className="dialog-section" aria-labelledby={headId}>
      <h3 id={headId} className="section-label">
        {t("storage.largest")}
      </h3>
      {files.length === 0 ? (
        <p className="storage-note">{t("storage.largest.empty")}</p>
      ) : (
        <ul className="plain-list storage-list">
          {files.map((file) => {
            const dir = file.path.split("/").slice(0, -1).join("/");
            return (
              <li key={`${file.folderId}/${file.path}`} className="storage-row with-action">
                <FileIcon />
                <span className="plain-text">
                  <span className="plain-name">{displayName(file.name)}</span>
                  <span className="plain-sub">
                    <span className="bidi-name">{displayName(file.folderName)}</span>
                    {dir !== "" && (
                      <>
                        {" · "}
                        <span className="bidi-name">{displayName(dir)}</span>
                      </>
                    )}
                  </span>
                </span>
                <span className="storage-size">{formatSize(language, file.size)}</span>
                <button
                  type="button"
                  className="button secondary small"
                  aria-label={t("storage.versions.label", { name: displayName(file.name) })}
                  onClick={() => {
                    open({
                      kind: "restore",
                      folderId: file.folderId,
                      tab: "versions",
                      path: file.path,
                    });
                  }}
                >
                  {t("storage.versions")}
                </button>
              </li>
            );
          })}
        </ul>
      )}
    </section>
  );
}
