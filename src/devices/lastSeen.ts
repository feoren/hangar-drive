// When a device was last seen (UX 10.1), in words. The server keeps the time only to the hour, so
// anything within the last hour reads "in the last hour": "5 minutes ago" would claim a precision
// the server never had.

import type { Device, Millis } from "../backend/types";
import { formatRelative } from "../format";
import type { Language, Translate } from "../i18n";

const HOUR = 60 * 60 * 1000;

/** "zuletzt in der letzten Stunde" or "zuletzt vor 3 Std."; a time ahead of the clock is recent. */
export function lastSeenText(
  lastSeen: Millis,
  t: Translate,
  language: Language,
  now: Millis,
): string {
  if (now - lastSeen < HOUR) return t("devices.lastSeenRecent");
  return t("devices.lastSeen", { when: formatRelative(language, lastSeen, now) });
}

/** The second line of a device row: "Dieses Gerät", the last seen time, or nothing without one. */
export function deviceSeenLine(
  device: Device,
  t: Translate,
  language: Language,
  now: Millis,
): string | null {
  if (device.isThis) return t("devices.this");
  return device.lastSeen === null ? null : lastSeenText(device.lastSeen, t, language, now);
}
