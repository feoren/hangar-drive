// @vitest-environment happy-dom

// Where the keyboard focus goes when a banner it was on goes away (UX 12): to the next banner, else
// to the line below that says how the answer went, else to the status heading. Never to the page.

import { act } from "react";
import { afterEach, describe, expect, it } from "vitest";

import { button, cleanup, click, dialog, flush, key, renderApp } from "../test/harness";
import { pinClock } from "../test/clock";

pinClock();

afterEach(() => {
  cleanup();
});

function banner(): HTMLElement | null {
  return document.querySelector(".banner");
}

function heading(): HTMLElement | null {
  return document.querySelector("h1");
}

/** Focuses a banner's button and presses it, as the keyboard does. */
async function pressWithKeyboard(label: string): Promise<void> {
  const target = button(label);
  await act(async () => {
    target.focus();
    await Promise.resolve();
  });
  expect(document.activeElement).toBe(target);
  await click(target);
}

describe("focus after a banner goes (UX 12)", () => {
  it("goes to the status heading while the answer runs, then to the line with the answer", async () => {
    const { mock } = await renderApp("recoveryPeriodic");
    mock.holdCalls("confirmRecoveryReminder");
    await pressWithKeyboard("Ich habe ihn noch");
    expect(banner()).toBeNull();
    // No next banner and no line yet: the heading that opens the content, never the page.
    expect(document.activeElement).toBe(heading());
    expect(heading()?.getAttribute("tabindex")).toBe("-1");
    mock.releaseCalls();
    await flush();
    const slot = document.querySelector(".banner-slot");
    expect(slot?.textContent).toContain("Danke. Bewahre ihn weiter sicher auf.");
    expect(document.activeElement).toBe(slot);
  });

  it("stays on the heading when the answer leaves no line", async () => {
    const { mock } = await renderApp("folderListUnreadable");
    mock.holdCalls("dismissSuspect");
    await pressWithKeyboard("Ausblenden");
    expect(document.activeElement).toBe(heading());
    mock.releaseCalls();
    await flush();
    expect(banner()).toBeNull();
    expect(document.querySelector(".banner-slot")?.childElementCount).toBe(0);
    expect(document.activeElement).toBe(heading());
  });

  it("goes to the next banner when another one waits", async () => {
    await renderApp("mixedStates");
    // Two banners: the missing folder in front, the generated directories behind it.
    expect(banner()?.textContent).toContain("USB-Stick");
    await pressWithKeyboard("Noch 1 weiterer Hinweis");
    // Stepping through the banners replaces the one that had the focus.
    expect(banner()?.textContent).toContain("Code");
    expect(document.activeElement).toBe(banner());
    await pressWithKeyboard("Ausnehmen");
    expect(banner()?.textContent).toContain("USB-Stick");
    expect(document.activeElement).toBe(banner());
  });

  it("follows a banner that a call kept busy and the engine then ended", async () => {
    await renderApp("suspicious");
    await pressWithKeyboard("Stand vom Server zurückholen");
    await flush();
    expect(banner()).toBeNull();
    const slot = document.querySelector(".banner-slot");
    expect(slot?.textContent).toContain("214 Dateien kommen vom Server zurück.");
    expect(document.activeElement).toBe(slot);
  });

  it("follows a banner that ended while its dialog was open", async () => {
    const { mock } = await renderApp("recoveryPeriodic");
    await pressWithKeyboard("Neu erstellen");
    const open = dialog();
    expect(open).not.toBeNull();
    // A new code made in the dialog ends the reminder; the window asks again once it closes.
    await mock.confirmRecoveryReminder();
    if (open) await key(open, "Escape");
    expect(dialog()).toBeNull();
    expect(banner()).toBeNull();
    expect(document.activeElement).toBe(heading());
  });

  it("takes no focus back when the person clicked beside the banner while its call ran", async () => {
    const { mock } = await renderApp("suspicious");
    mock.holdCalls("resolveSuspicious");
    await pressWithKeyboard("Stand vom Server zurückholen");
    // A click on a spot that focuses nothing: the focus leaves the banner for the page.
    await act(async () => {
      document.body.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true }));
      if (document.activeElement instanceof HTMLElement) document.activeElement.blur();
      await Promise.resolve();
    });
    expect(document.activeElement).toBe(document.body);
    mock.releaseCalls();
    await flush();
    expect(document.querySelector(".banner-slot")?.textContent).toContain(
      "214 Dateien kommen vom Server zurück.",
    );
    expect(document.activeElement).toBe(document.body);
  });

  it("takes no focus when a banner goes while the person is elsewhere", async () => {
    const { mock } = await renderApp("suspicious");
    const search = document.querySelector<HTMLInputElement>('input[type="search"]');
    // The banner had the focus once; then the person went on to the search.
    await pressWithKeyboard("Was jetzt?");
    await key(document.body, "Escape");
    const open = dialog();
    if (open) await key(open, "Escape");
    await act(async () => {
      search?.focus();
      await Promise.resolve();
    });
    await act(async () => {
      void mock.resolveSuspicious("w-suspicious", "revert");
      await Promise.resolve();
    });
    await flush();
    expect(banner()).toBeNull();
    expect(document.activeElement).toBe(search);
  });
});
