// What became of a folder another program proposed (`hangar-drive://add-folder`, ADR 0004) when
// the shell did not ask about it natively: the device is not set up yet, the folder syncs
// already, or it cannot be synced. Only says so; the window never adds a folder from here.

import { useId } from "react";

import type { HandoverNotice } from "../backend/types";
import { useT, type Translate } from "../i18n";
import { Dialog } from "../ui/Dialog";
import { folderRefusalText } from "./BannerArea";

function noticeTexts(notice: HandoverNotice, t: Translate): { title: string; body: string } {
  const app = t("app.name");
  switch (notice.kind) {
    case "notSetUp":
      return {
        title: t("handover.notSetUp.title", { app }),
        body: t("handover.notSetUp.body", { app }),
      };
    case "alreadySynced":
      return {
        title: t("handover.synced.title"),
        body: t("handover.synced.body", { folder: notice.folder }),
      };
    case "refused":
      return {
        title: t("handover.refused.title"),
        body: folderRefusalText(notice.reason, notice.folder, t),
      };
    case "missing":
      return { title: t("handover.refused.title"), body: t("handover.missing.body") };
    case "guarded":
      return { title: t("handover.refused.title"), body: t("handover.guarded.body", { app }) };
    case "failed":
      return { title: t("handover.refused.title"), body: t("handover.failed.body", { app }) };
  }
}

export function HandoverNoticeDialog({
  notice,
  onClose,
}: {
  readonly notice: HandoverNotice;
  readonly onClose: () => void;
}) {
  const t = useT();
  const titleId = useId();
  const { title, body } = noticeTexts(notice, t);
  return (
    <Dialog labelledBy={titleId} onClose={onClose}>
      <h2 id={titleId} className="dialog-title">
        {title}
      </h2>
      <p className="dialog-body">{body}</p>
      <div className="dialog-actions">
        <button type="button" className="button primary" data-autofocus onClick={onClose}>
          {t("common.close")}
        </button>
      </div>
    </Dialog>
  );
}
