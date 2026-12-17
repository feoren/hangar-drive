// The recovery sheet, version 4 (UX 4.2 step 2, 4.4), "the key" to the person: the server address
// and the key on top, because the two are all a recovery asks for, then in the clear what the sheet's
// link carries except the tag (only the link and its QR code hold it; nobody types it), plus the
// plain sentences. The link's tag binds the server address, the server ID and the pin as well as
// the account, so a link with another address or pin is refused before anything is sent. The
// window words it in the person's language; the backend only lays it out for printing (with a QR
// code of the link) or writes a text file.

import type { RecoveryCode, RecoverySheetDocument } from "../backend/types";
import { groupHex } from "../domain/links";
import { formatLongDate } from "../format";
import { LOCALES, type Language, type Translate } from "../i18n";

/** "2026-12-16 22-30-05" in local time, as part of a file name on every system. */
function fileStamp(now: number): string {
  const at = new Date(now);
  const two = (value: number) => String(value).padStart(2, "0");
  const day = [at.getFullYear(), two(at.getMonth() + 1), two(at.getDate())].join("-");
  return `${day} ${[at.getHours(), at.getMinutes(), at.getSeconds()].map(two).join("-")}`;
}

export function recoverySheetDocument(
  code: RecoveryCode,
  t: Translate,
  language: Language,
  now: number,
  deviceName?: string,
): RecoverySheetDocument {
  const app = t("app.name");
  const sheet = code.sheet;
  const fields: { label: string; value: string }[] = [
    { label: t("recover.addressLabel"), value: sheet.serverUrl },
    { label: t("recover.codeLabel"), value: code.groups.join(" ") },
    { label: t("sheet.serverId"), value: groupHex(sheet.serverId) },
    { label: t("sheet.accountId"), value: groupHex(sheet.accountId) },
    { label: t("sheet.anchor"), value: groupHex(sheet.genesisAnchor) },
  ];
  if (sheet.pin !== null) fields.push({ label: t("sheet.pin"), value: sheet.pin });
  fields.push(
    { label: t("sheet.link"), value: sheet.link },
    { label: t("sheet.date"), value: formatLongDate(language, now) },
  );
  if (deviceName) fields.push({ label: t("sheet.device"), value: deviceName });
  return {
    language: LOCALES[language],
    title: t("sheet.title", { app }),
    fields,
    notes: [
      t("sheet.note.what"),
      t("sheet.note.access"),
      t("sheet.note.gone"),
      t("sheet.note.how", { app, door: t("welcome.recover") }),
    ],
    qrLink: sheet.link,
    // With the time, so a new key never replaces the file of one that may still be the valid one.
    fileName: t("sheet.fileName", { app }).replace(/\.txt$/, ` ${fileStamp(now)}.txt`),
  };
}
