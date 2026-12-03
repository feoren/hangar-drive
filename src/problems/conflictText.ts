// The line under a version of a conflict, in the list and in the side by side view.

import type { ConflictVersion, Millis } from "../backend/types";
import { formatRelative, formatSize } from "../format";
import type { Language, Translate } from "../i18n";

/**
 * "Fassung von Laptop, vor 5 Min., 48 KB". The engine does not always know the writing device;
 * then the line names time and size only instead of an empty device.
 */
export function versionLine(
  version: ConflictVersion,
  language: Language,
  now: Millis,
  t: Translate,
): string {
  const time = formatRelative(language, version.modified, now);
  return t("conflict.versionSize", {
    version: version.device ? t("conflict.version", { device: version.device, time }) : time,
    size: formatSize(language, version.size),
  });
}
