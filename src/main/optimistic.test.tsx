// @vitest-environment happy-dom

// The window never waits for the engine: every command runs on the engine's one thread, which
// answers only between slices of its work. Answers to a banner, pausing and resuming show at once,
// come back with the error when the command fails, and run once however often they are pressed.

import { act } from "react";
import { afterEach, describe, expect, it } from "vitest";

import {
  button,
  cleanup,
  click,
  dialog,
  flush,
  maybeButton,
  renderApp,
  text,
} from "../test/harness";
import { pinClock } from "../test/clock";

pinClock();

afterEach(() => {
  cleanup();
});

function banner(): HTMLElement | null {
  return document.querySelector(".banner");
}

function heading(): string {
  return document.querySelector("h1")?.textContent ?? "";
}

function count(calls: readonly string[], prefix: string): number {
  return calls.filter((call) => call.startsWith(prefix)).length;
}

const FAILED = "Etwas ist schiefgegangen. Deine Dateien sind nicht betroffen.";

describe("banners answer at once", () => {
  it("hides the banner while the engine has not answered yet, and says so once it has", async () => {
    const { mock } = await renderApp("suspect");
    expect(heading()).toBe("Braucht deine Hilfe");
    mock.holdCalls("dismissSuspect");
    await click("Das war ich");
    expect(mock.calls).toContain("dismissSuspect");
    expect(banner()).toBeNull();
    // The header and the tray follow at once, not only the banner area.
    expect(heading()).not.toBe("Braucht deine Hilfe");
    expect(mock.tray?.icon).not.toBe("attention");
    // The focus stays in the banner area instead of falling out of the window.
    const area = document.activeElement;
    expect(area?.getAttribute("tabindex")).toBe("-1");
    expect(area?.closest("main")).not.toBeNull();
    // A live snapshot from before the command still shows the warning; it stays hidden.
    mock.pushSnapshot();
    await flush();
    expect(banner()).toBeNull();
    expect(text()).not.toContain("Ausgeblendet auf diesem Gerät.");
    mock.releaseCalls();
    await flush();
    expect(banner()).toBeNull();
    expect(text()).toContain("Ausgeblendet auf diesem Gerät.");
    expect(document.querySelector('[role="status"].feedback')).not.toBeNull();
  });

  it("brings the banner back with the error and the focus when the answer fails", async () => {
    const { mock } = await renderApp("suspect");
    mock.holdCalls("dismissSuspect");
    await click("Das war ich");
    expect(banner()).toBeNull();
    mock.releaseCalls("unexpected");
    await flush();
    const back = banner();
    expect(back?.textContent).toContain("Auf „Büro-PC“ wurden sehr viele Dateien verändert");
    const error = back?.querySelector('.feedback-error[role="alert"]');
    expect(error?.textContent).toContain(FAILED);
    expect(document.activeElement).toBe(back);
    expect(heading()).toBe("Braucht deine Hilfe");
  });

  it("runs a call once, however often its button is pressed", async () => {
    const { mock } = await renderApp("suspect");
    mock.holdCalls("dismissSuspect");
    const me = button("Das war ich");
    await click(me);
    await click(me);
    expect(count(mock.calls, "dismissSuspect")).toBe(1);
    mock.releaseCalls();
    await flush();
    expect(count(mock.calls, "dismissSuspect")).toBe(1);
  });

  it("ignores the second click of a double click", async () => {
    const { mock } = await renderApp("suspect");
    await act(async () => {
      button("Das war ich").dispatchEvent(
        new MouseEvent("click", { bubbles: true, cancelable: true, detail: 2 }),
      );
      await Promise.resolve();
    });
    await flush();
    expect(mock.calls).not.toContain("dismissSuspect");
    expect(banner()).not.toBeNull();
  });

  it("keeps a weighty call's banner and shows only its button busy", async () => {
    const { mock } = await renderApp("suspicious");
    mock.holdCalls("resolveSuspicious");
    const revert = button("Stand vom Server zurückholen");
    await click(revert);
    await click(revert);
    expect(count(mock.calls, "resolveSuspicious")).toBe(1);
    expect(banner()).not.toBeNull();
    expect(revert.getAttribute("aria-busy")).toBe("true");
    expect(revert.getAttribute("aria-disabled")).toBe("true");
    // The other button of the banner and the rest of the window stay usable meanwhile.
    expect(button("Was jetzt?").getAttribute("aria-busy")).toBeNull();
    await click("Was jetzt?");
    expect(dialog()).not.toBeNull();
    await click("Schließen");
    mock.releaseCalls();
    await flush();
    expect(text()).toContain("214 Dateien kommen vom Server zurück.");
    expect(count(mock.calls, "resolveSuspicious")).toBe(1);
  });

  it("hides the recovery sheet reminder at once and brings it back if confirming fails", async () => {
    const { mock } = await renderApp("recoveryPeriodic");
    mock.holdCalls("confirmRecoveryReminder");
    await click("Ich habe ihn noch");
    expect(banner()).toBeNull();
    mock.releaseCalls("unexpected");
    await flush();
    expect(banner()?.textContent).toContain(FAILED);
    expect(document.activeElement).toBe(banner());
    mock.holdCalls("confirmRecoveryReminder");
    await click("Ich habe ihn noch");
    expect(banner()).toBeNull();
    mock.releaseCalls();
    await flush();
    expect(banner()).toBeNull();
    expect(text()).toContain("Danke. Bewahre ihn weiter sicher auf.");
  });

  it("answers generated directories in the banner at once", async () => {
    const { mock } = await renderApp("generated");
    mock.holdCalls("answerGenerated");
    await click("Ausnehmen");
    expect(banner()).toBeNull();
    expect(maybeButton("Weiter synchronisieren")).toBeUndefined();
    mock.releaseCalls();
    await flush();
    expect(text()).toContain("3 Ordner sind auf diesem Gerät ausgenommen.");
    expect(banner()).toBeNull();
  });

  it("brings the banner back without a word when the answer took none of the directories", async () => {
    const { mock } = await renderApp("generated");
    mock.holdCalls("answerGenerated");
    await click("Ausnehmen");
    expect(banner()).toBeNull();
    // The engine knows the directories no longer when the answer runs: it takes none.
    mock.forgetWarnings();
    mock.releaseCalls();
    await flush();
    expect(banner()).not.toBeNull();
    expect(text()).not.toContain("0 Ordner");
    expect(text()).not.toContain("ausgenommen.");
  });

  it("hides the started-over folder list at once", async () => {
    const { mock } = await renderApp("folderListUnreadable");
    mock.holdCalls("dismissSuspect");
    await click("Ausblenden");
    expect(banner()).toBeNull();
    mock.releaseCalls();
    await flush();
    expect(banner()).toBeNull();
  });
});

/** The row of the folder named `name` (the first one of that name). */
function row(name: string): HTMLElement {
  const found = Array.from(document.querySelectorAll<HTMLElement>(".folder-row")).find(
    (element) => element.querySelector(".row-name")?.textContent === name,
  );
  if (!found) throw new Error(`no row "${name}"`);
  return found;
}

function chip(label: string): string {
  const found = Array.from(document.querySelectorAll<HTMLElement>(".state-filter button")).find(
    (element) => (element.getAttribute("aria-label") ?? element.textContent).startsWith(label),
  );
  return found?.textContent ?? "";
}

describe("pausing and resuming show at once, and only what holds", () => {
  it("shows a folder's pause under way until the engine answered, even under a live snapshot", async () => {
    const { mock } = await renderApp();
    mock.holdCalls("pauseFolder");
    await click("Aktionen für „Fotos“");
    await click("Pausieren");
    expect(mock.calls).toContain("pauseFolder");
    // No pause is claimed before the engine confirmed it: the engine may still send a commit.
    expect(button("Fotos, D:\\Fotos, Wird angehalten …")).toBeTruthy();
    expect(maybeButton("Fotos, D:\\Fotos, Angehalten")).toBeUndefined();
    // A progress snapshot from before the command ran does not take the pause back.
    mock.pushSnapshot();
    await flush();
    expect(button("Fotos, D:\\Fotos, Wird angehalten …")).toBeTruthy();
    // The menu offers what comes next already.
    await click("Aktionen für „Fotos“");
    expect(maybeButton("Fortsetzen")).toBeDefined();
    expect(maybeButton("Pausieren")).toBeUndefined();
    mock.releaseCalls();
    await flush();
    expect(button("Fotos, D:\\Fotos, Angehalten")).toBeTruthy();
    expect(count(mock.calls, "pauseFolder")).toBe(1);
  });

  it("takes a folder's pause back with the error below the row when it fails", async () => {
    const { mock } = await renderApp();
    mock.holdCalls("pauseFolder");
    await click("Aktionen für „Fotos“");
    await click("Pausieren");
    expect(button("Fotos, D:\\Fotos, Wird angehalten …")).toBeTruthy();
    mock.releaseCalls("unexpected");
    await flush();
    expect(maybeButton("Fotos, D:\\Fotos, Wird angehalten …")).toBeUndefined();
    expect(maybeButton("Fotos, D:\\Fotos, Angehalten")).toBeUndefined();
    const fotos = button("Fotos, D:\\Fotos").closest(".folder-row");
    expect(fotos?.querySelector(".feedback-error")?.textContent).toContain(FAILED);
  });

  it("shows a resumed folder as resuming, busy, never as up to date before the snapshot", async () => {
    const { mock } = await renderApp("mixedStates");
    expect(chip("Fertig")).toBe("Fertig6");
    expect(chip("Wird synchronisiert")).toBe("Wird synchronisiert4");
    mock.holdCalls("resumeFolder");
    await click("Aktionen für „Archiv“");
    await click("Fortsetzen");
    expect(row("Archiv").textContent).toContain("Wird fortgesetzt …");
    expect(row("Archiv").textContent).not.toContain("Aktuell");
    expect(row("Archiv").querySelector<HTMLElement>(".row-icon")?.dataset.tone).toBe("busy");
    // Counted where it is: at work, not done.
    expect(chip("Fertig")).toBe("Fertig6");
    expect(chip("Wird synchronisiert")).toBe("Wird synchronisiert5");
    mock.releaseCalls();
    await flush();
    // The snapshot speaks now.
    expect(row("Archiv").textContent).not.toContain("Wird fortgesetzt");
    expect(row("Archiv").textContent).toContain("Aktuell");
    expect(chip("Fertig")).toBe("Fertig7");
  });

  it("sends a second choice of the row while the first waits, in the order chosen", async () => {
    const { mock } = await renderApp();
    mock.holdCalls("pauseFolder", "resumeFolder");
    await click("Aktionen für „Fotos“");
    await click("Pausieren");
    await click("Aktionen für „Fotos“");
    await click("Fortsetzen");
    // The engine has the pause and gets the resume after it: neither is lost or turned around,
    // however the backend finishes the calls it runs.
    mock.releaseCalls(null, true);
    await flush();
    const sent = mock.calls.filter((call) => call === "pauseFolder" || call === "resumeFolder");
    expect(sent).toEqual(["pauseFolder", "resumeFolder"]);
    expect(maybeButton("Fotos, D:\\Fotos, Angehalten")).toBeUndefined();
    expect(maybeButton("Fotos, D:\\Fotos, Aktuell")).toBeDefined();
  });

  it("resumes from the status at once and keeps the focus in its panel", async () => {
    const { mock } = await renderApp("paused");
    mock.holdCalls("resume");
    await click(document.querySelector<HTMLElement>(".status-button") ?? document.body);
    await click("Fortsetzen");
    expect(mock.calls).toContain("resume");
    expect(heading()).toBe("Wird fortgesetzt …");
    // Not resumed yet: the icon keeps the pause that still holds, and no second "Fortsetzen".
    expect(mock.tray?.icon).toBe("paused");
    expect(mock.tray?.tooltip).toContain("Wird fortgesetzt …");
    expect(maybeButton("Fortsetzen")).toBeUndefined();
    expect(document.activeElement).toBe(document.querySelector(".status-panel"));
    mock.pushSnapshot();
    await flush();
    expect(heading()).toBe("Wird fortgesetzt …");
    mock.releaseCalls();
    await flush();
    expect(heading()).not.toContain("Angehalten");
    expect(heading()).not.toContain("Wird fortgesetzt");
    expect(mock.tray?.icon).not.toBe("paused");
  });

  it("brings the pause back with the error in the status panel when resuming fails", async () => {
    const { mock } = await renderApp("paused");
    mock.holdCalls("resume");
    await click(document.querySelector<HTMLElement>(".status-button") ?? document.body);
    await click("Fortsetzen");
    mock.releaseCalls("unexpected");
    await flush();
    expect(heading()).toContain("Angehalten");
    expect(document.querySelector(".status-panel")?.textContent).toContain(FAILED);
    expect(maybeButton("Fortsetzen")).toBeDefined();
  });

  it("pauses from the tray: under way at once, paused once the engine answered", async () => {
    const { mock } = await renderApp();
    mock.holdCalls("pause");
    await act(async () => {
      mock.clickTray("pause:hour");
      await Promise.resolve();
    });
    await flush();
    expect(mock.calls).toContain("pause:hour");
    expect(heading()).toBe("Wird angehalten …");
    expect(mock.tray?.tooltip).toContain("Wird angehalten …");
    expect(mock.tray?.icon).not.toBe("paused");
    mock.releaseCalls();
    await flush();
    expect(mock.tray?.icon).toBe("paused");
    expect(heading()).toContain("Angehalten");
  });

  it("takes the pause chosen last, even when the first one's answer would come after it", async () => {
    const { mock } = await renderApp();
    mock.holdCalls("pause");
    await act(async () => {
      mock.clickTray("pause:hour");
      await Promise.resolve();
    });
    await act(async () => {
      mock.clickTray("pause:manual");
      await Promise.resolve();
    });
    await flush();
    expect(heading()).toBe("Wird angehalten …");
    // The second choice goes out only once the engine answered the first, so however the backend
    // finishes the calls it runs, the pause chosen last holds: until resumed, not for an hour.
    mock.releaseCalls(null, true);
    await flush();
    const sent = mock.calls.filter((call) => call.startsWith("pause:"));
    expect(sent).toEqual(["pause:hour", "pause:manual"]);
    expect(heading()).toBe("Angehalten");
    expect(mock.tray?.icon).toBe("paused");
  });
});
