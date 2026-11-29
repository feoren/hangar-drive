import { describe, expect, it } from "vitest";

import type { Device } from "../backend/types";
import { createTranslator } from "../i18n";
import { deviceSeenLine, lastSeenText } from "./lastSeen";

const NOW = new Date(2026, 10, 26, 14, 0).getTime();
const MINUTE = 60 * 1000;
const HOUR = 60 * MINUTE;
const de = createTranslator("de");
const en = createTranslator("en");

function device(isThis: boolean, lastSeen: number | null): Device {
  return { id: "d", name: "Büro-PC", kind: "desktop", isThis, lastSeen, added: NOW - 40 * HOUR };
}

describe("last seen (UX 10.1)", () => {
  it("says the last hour without minutes, the server keeps the hour only", () => {
    expect(lastSeenText(NOW - 5 * MINUTE, de, "de", NOW)).toBe("zuletzt in der letzten Stunde");
    expect(lastSeenText(NOW - 59 * MINUTE, en, "en", NOW)).toBe("last seen within the past hour");
    // A time ahead of this computer's clock is recent, never "in 2 hours".
    expect(lastSeenText(NOW + 2 * HOUR, de, "de", NOW)).toBe("zuletzt in der letzten Stunde");
  });

  it("says how long ago from the first full hour on", () => {
    expect(lastSeenText(NOW - 3 * HOUR, de, "de", NOW)).toBe("zuletzt vor 3 Std.");
  });

  it("names this device and says nothing without a time", () => {
    expect(deviceSeenLine(device(true, NOW), de, "de", NOW)).toBe("Dieses Gerät");
    expect(deviceSeenLine(device(true, null), de, "de", NOW)).toBe("Dieses Gerät");
    expect(deviceSeenLine(device(false, null), de, "de", NOW)).toBeNull();
    expect(deviceSeenLine(device(false, NOW - 2 * HOUR), de, "de", NOW)).toBe("zuletzt vor 2 Std.");
  });
});
