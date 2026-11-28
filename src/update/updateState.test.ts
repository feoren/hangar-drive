import { describe, expect, it } from "vitest";

import { BackendError } from "../backend/errors";
import { createTranslator } from "../i18n";
import {
  checksOnItsOwn,
  failureText,
  hintLabel,
  lastCheckedText,
  hintTitle,
  INITIAL_UPDATE_STATE,
  nextUpdateState,
  shownPercent,
  updateHint,
  updateStatusLine,
  type UpdateEvent,
  type UpdateState,
} from "./updateState";

const t = createTranslator("de");

function run(events: readonly UpdateEvent[], from: UpdateState = INITIAL_UPDATE_STATE) {
  return events.reduce(nextUpdateState, from);
}

const AVAILABLE = { kind: "available", version: "0.3.0+57" } as const;
const offline = new BackendError("unexpected", "checkUpdate", "offline");
const off = new BackendError("updatesOff", "checkUpdate", "updates are off");

describe("update state", () => {
  it("lets automatic checks only bring an update, never a message", () => {
    expect(run([{ type: "checked", result: { kind: "upToDate" }, manual: false }])).toEqual({
      kind: "idle",
    });
    expect(run([{ type: "checkFailed", error: offline, manual: false }])).toEqual({
      kind: "idle",
    });
    expect(run([{ type: "checked", result: AVAILABLE, manual: false }])).toEqual({
      kind: "available",
      version: "0.3.0+57",
    });
    // An automatic check that fails keeps the waiting update.
    expect(
      run([
        { type: "checked", result: AVAILABLE, manual: false },
        { type: "checkFailed", error: offline, manual: false },
      ]),
    ).toEqual({ kind: "available", version: "0.3.0+57" });
    // A withdrawn release takes its update away.
    expect(
      run([
        { type: "checked", result: AVAILABLE, manual: false },
        { type: "checked", result: { kind: "upToDate" }, manual: false },
      ]),
    ).toEqual({ kind: "idle" });
    // A later automatic check that went through clears the failure of one the person started,
    // so Settings never keeps an old "could not look" next to a fresh "last checked".
    expect(
      run([
        { type: "checkStarted" },
        { type: "checkFailed", error: offline, manual: true },
        { type: "checked", result: { kind: "upToDate" }, manual: false },
      ]),
    ).toEqual({ kind: "idle" });
  });

  it("answers a check the person started, also with nothing new or a failure", () => {
    expect(run([{ type: "checkStarted" }])).toEqual({ kind: "checking", version: null });
    expect(
      run([
        { type: "checkStarted" },
        { type: "checked", result: { kind: "upToDate" }, manual: true },
      ]),
    ).toEqual({ kind: "current" });
    expect(
      run([{ type: "checkStarted" }, { type: "checkFailed", error: offline, manual: true }]),
    ).toEqual({ kind: "failed", during: "check", error: offline, version: null });
    // An automatic answer while the person waits is their answer.
    expect(
      run([
        { type: "checkStarted" },
        { type: "checked", result: { kind: "upToDate" }, manual: false },
      ]),
    ).toEqual({ kind: "current" });
    // Closing the dialog while it looks leaves nothing on screen; the answer still comes.
    expect(run([{ type: "checkStarted" }, { type: "dismiss" }])).toEqual({ kind: "idle" });
    expect(
      run([
        { type: "checkStarted" },
        { type: "checked", result: { kind: "upToDate" }, manual: true },
        { type: "dismiss" },
      ]),
    ).toEqual({ kind: "idle" });
  });

  it("keeps a known update through a check the person started that fails or is closed", () => {
    const checking = run([{ type: "checkStarted" }], AVAILABLE);
    expect(checking).toEqual({ kind: "checking", version: "0.3.0+57" });
    // The header keeps offering it while the check runs.
    expect(updateHint(checking)).toEqual({ kind: "available", version: "0.3.0+57" });
    const failed = nextUpdateState(checking, {
      type: "checkFailed",
      error: offline,
      manual: true,
    });
    expect(failed).toEqual({
      kind: "failed",
      during: "check",
      error: offline,
      version: "0.3.0+57",
    });
    // A failed check is no failed install: the hint still offers the update.
    expect(updateHint(failed)).toEqual({ kind: "available", version: "0.3.0+57" });
    if (failed.kind !== "failed") throw new Error("not failed");
    expect(failureText(failed, t)).toContain("Gerade lässt sich nicht nach Updates suchen.");
    expect(nextUpdateState(failed, { type: "dismiss" })).toEqual(AVAILABLE);
    expect(nextUpdateState(checking, { type: "dismiss" })).toEqual(AVAILABLE);
  });

  it("goes through the install: question, download, restart", () => {
    const installing = run([
      { type: "checked", result: AVAILABLE, manual: false },
      { type: "installStarted", version: "0.3.0+57" },
    ]);
    expect(installing).toEqual({ kind: "installing", version: "0.3.0+57", percent: null });
    const half = nextUpdateState(installing, { type: "progress", percent: 50 });
    expect(half).toEqual({ kind: "installing", version: "0.3.0+57", percent: 50 });
    // Nothing else changes a running install.
    for (const event of [
      { type: "checkStarted" },
      { type: "checked", result: { kind: "upToDate" }, manual: true },
      { type: "checkFailed", error: offline, manual: true },
      { type: "installStarted", version: "9.9.9" },
      { type: "dismiss" },
    ] satisfies UpdateEvent[]) {
      expect(nextUpdateState(half, event)).toBe(half);
    }
    expect(
      nextUpdateState(half, {
        type: "installed",
        outcome: { kind: "installed", version: "0.3.0+57" },
      }),
    ).toEqual({ kind: "restarting", version: "0.3.0+57" });
    // Progress outside an install is ignored.
    expect(nextUpdateState(AVAILABLE, { type: "progress", percent: 10 })).toBe(AVAILABLE);
  });

  it("keeps the update waiting after a native no or a failed install", () => {
    const installing = run([], { kind: "installing", version: "0.3.0+57", percent: 20 });
    expect(
      nextUpdateState(installing, { type: "installed", outcome: { kind: "declined" } }),
    ).toEqual(AVAILABLE);
    const failed = nextUpdateState(installing, { type: "installFailed", error: offline });
    expect(failed).toEqual({
      kind: "failed",
      during: "install",
      error: offline,
      version: "0.3.0+57",
    });
    expect(updateHint(failed)).toEqual({ kind: "failed", version: "0.3.0+57" });
    expect(nextUpdateState(failed, { type: "dismiss" })).toEqual(AVAILABLE);
    expect(
      nextUpdateState(installing, { type: "installed", outcome: { kind: "upToDate" } }),
    ).toEqual({ kind: "current" });
    // Started from the banner without a check: no version known, nothing waits after a no.
    const blind = run([{ type: "installStarted", version: null }]);
    expect(nextUpdateState(blind, { type: "installed", outcome: { kind: "declined" } })).toEqual({
      kind: "idle",
    });
    expect(nextUpdateState(blind, { type: "installFailed", error: offline })).toEqual({
      kind: "failed",
      during: "install",
      error: offline,
      version: null,
    });
  });

  it("turns off for good when the shell says updates are off", () => {
    expect(run([{ type: "off" }])).toEqual({ kind: "off" });
    expect(run([{ type: "checkFailed", error: off, manual: false }])).toEqual({ kind: "off" });
    expect(run([{ type: "installFailed", error: off }], AVAILABLE)).toEqual({ kind: "off" });
    expect(run([{ type: "off" }, { type: "checked", result: AVAILABLE, manual: true }])).toEqual({
      kind: "off",
    });
  });

  it("looks on its own only where updates are on, the setting is on and not in development", () => {
    expect(checksOnItsOwn(INITIAL_UPDATE_STATE, true, false)).toBe(true);
    expect(checksOnItsOwn(INITIAL_UPDATE_STATE, false, false)).toBe(false);
    expect(checksOnItsOwn(INITIAL_UPDATE_STATE, true, true)).toBe(false);
    expect(checksOnItsOwn({ kind: "off" }, true, false)).toBe(false);
  });
});

describe("update texts", () => {
  it("shows the hint only while an update waits, installs or failed to install", () => {
    expect(updateHint(INITIAL_UPDATE_STATE)).toBeNull();
    expect(updateHint({ kind: "current" })).toBeNull();
    expect(
      updateHint({ kind: "failed", during: "install", error: offline, version: null }),
    ).toBeNull();
    expect(updateHint({ kind: "checking", version: null })).toBeNull();
    const hint = updateHint(AVAILABLE);
    expect(hint).toEqual({ kind: "available", version: "0.3.0+57" });
    if (hint === null) throw new Error("no hint");
    expect(hintLabel(hint, t)).toBe("Update");
    expect(hintTitle(hint, t)).toBe(
      "Version 0.3.0-57 installieren. Hangar Drive startet danach neu.",
    );
    const loading = updateHint({ kind: "installing", version: null, percent: 41.6 });
    expect(loading).toEqual({ kind: "installing", percent: 42 });
    if (loading === null) throw new Error("no hint");
    expect(hintLabel(loading, t)).toBe("Update wird geladen · 42 %");
  });

  it("keeps the percent whole and inside 0 to 100", () => {
    expect(shownPercent(null)).toBeNull();
    expect(shownPercent(Number.NaN)).toBeNull();
    expect(shownPercent(-3)).toBe(0);
    expect(shownPercent(140)).toBe(100);
    expect(shownPercent(99.5)).toBe(100);
  });

  it("words the status line of Settings for every state", () => {
    const at = new Date(2026, 10, 29, 14, 31).getTime();
    const later = new Date(2026, 10, 29, 18, 0).getTime();
    expect(updateStatusLine(INITIAL_UPDATE_STATE, null, "de", t, later)).toBe("");
    expect(updateStatusLine(INITIAL_UPDATE_STATE, at, "de", t, later)).toBe(
      "Zuletzt gesucht um 14:31.",
    );
    expect(updateStatusLine({ kind: "checking", version: null }, at, "de", t)).toBe(
      "Suche nach Updates …",
    );
    expect(updateStatusLine({ kind: "current" }, at, "de", t)).toBe(
      "Hangar Drive ist auf dem neuesten Stand.",
    );
    expect(updateStatusLine(AVAILABLE, at, "de", t)).toBe("Version 0.3.0-57 ist da.");
    expect(updateStatusLine({ kind: "restarting", version: "0.3.0+57" }, at, "de", t)).toBe(
      "Version 0.3.0-57 ist installiert. Hangar Drive startet neu.",
    );
    expect(
      updateStatusLine(
        { kind: "failed", during: "check", error: offline, version: null },
        at,
        "de",
        t,
      ),
    ).toContain("Gerade lässt sich nicht nach Updates suchen.");
    expect(
      updateStatusLine(
        { kind: "failed", during: "install", error: offline, version: "0.3.0" },
        at,
        "de",
        t,
      ),
    ).toBe("Das Update hat nicht geklappt. Versuch es später noch einmal.");
    expect(updateStatusLine({ kind: "off" }, at, "de", t)).toContain(
      "aktualisiert sich nicht selbst",
    );
  });

  it("names the day of the last check when it was not today", () => {
    const yesterday = new Date(2026, 10, 28, 14, 5).getTime();
    const now = new Date(2026, 10, 29, 9, 0).getTime();
    expect(lastCheckedText(yesterday, "de", t, now)).toBe("Zuletzt gesucht am 28. Nov. um 14:05.");
    expect(lastCheckedText(yesterday, "en", createTranslator("en"), now)).toBe(
      "Last checked on Nov 28 at 02:05 PM.",
    );
    expect(updateStatusLine(INITIAL_UPDATE_STATE, yesterday, "de", t, now)).toBe(
      "Zuletzt gesucht am 28. Nov. um 14:05.",
    );
  });
});
