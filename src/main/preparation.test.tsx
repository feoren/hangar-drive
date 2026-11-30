// @vitest-environment happy-dom

// A large first sync in the window (ADR 0001, amendment "preparation progress and folder status
// icon"): the rows say how far the preparation is, with a thin progress bar, and the header sums
// the folders up with a calm time left instead of the files to sync at 0 B/s.

import { act } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { MockBackend } from "../backend/mock/mockBackend";
import { all, cleanup, renderWith } from "../test/harness";
import { FIXED_NOW } from "../test/clock";

afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

async function render(animate: boolean): Promise<void> {
  vi.useFakeTimers({ toFake: ["setInterval", "clearInterval", "setTimeout", "Date"] });
  vi.setSystemTime(FIXED_NOW);
  const mock = new MockBackend({ scenario: "preparing", animate });
  await mock.setLanguage("de");
  await renderWith(mock);
}

/** Lets `ms` pass one second at a time, as the snapshots arrive. */
async function advance(ms: number): Promise<void> {
  for (let passed = 0; passed < ms; passed += 1000) {
    await act(async () => {
      await vi.advanceTimersByTimeAsync(1000);
    });
  }
}

function row(name: string): HTMLElement {
  const found = all(".folder-row").find(
    (el) => el.querySelector(".row-name")?.textContent === name,
  );
  if (!found) throw new Error(`no row ${name}`);
  return found;
}

function header(): string {
  return document.querySelector(".topbar .status-button")?.getAttribute("aria-label") ?? "";
}

function short(): string {
  return document.querySelector(".topbar .status-short")?.textContent ?? "";
}

function tooltip(): string {
  return document.querySelector(".topbar .status-button")?.getAttribute("title") ?? "";
}

describe("preparation in the window", () => {
  it("shows the percent and a progress bar instead of the files to upload", async () => {
    await render(false);
    const photos = row("Fotos");
    expect(photos.querySelector(".row-status")?.textContent).toBe("Wird vorbereitet · 38\u00a0%");
    expect(photos.textContent).not.toContain("Lädt hoch");
    const bar = photos.querySelector<HTMLElement>("[role=progressbar]");
    expect(bar?.getAttribute("aria-valuenow")).toBe("38");
    expect(bar?.getAttribute("aria-valuemin")).toBe("0");
    expect(bar?.getAttribute("aria-valuemax")).toBe("100");
    expect(bar?.getAttribute("aria-valuetext")).toBe("38\u00a0%, Restzeit wird geschätzt …");
    expect(bar?.getAttribute("aria-label")).toBe("Vorbereitung von Fotos");
    // The bar sits outside the row's button, so the row stays one control.
    expect(bar?.closest("button")).toBeNull();
    // The icon says the same: blue with an arrow.
    expect(photos.querySelector(".row-icon")?.getAttribute("data-tone")).toBe("busy");
    // A first walk has no total yet: words only, no bar.
    const music = row("Musik");
    expect(music.querySelector(".row-status")?.textContent).toBe("Wird vorbereitet …");
    expect(music.querySelector("[role=progressbar]")).toBeNull();
  });

  it("sums the preparing folders up in the header, with the time left after a minute", async () => {
    await render(true);
    // The syncing state shows after its hysteresis of two seconds.
    await advance(3_000);
    expect(header()).toBe("3 Ordner werden vorbereitet · Restzeit wird geschätzt …");
    // The header's words stay short enough for a narrow window; the number of folders and the
    // full sentence stay in the tooltip and the name.
    expect(short()).toBe("Wird vorbereitet …");
    expect(tooltip()).toContain("3 Ordner werden vorbereitet · Restzeit wird geschätzt …");
    await advance(70_000);
    expect(header()).toMatch(/^2 Ordner werden vorbereitet · noch etwa \d+ Min\.$/);
    expect(short()).toMatch(/^Wird vorbereitet · noch etwa \d+ Min\.$/);
    expect(tooltip()).toContain(header());
    const photos = row("Fotos");
    expect(photos.querySelector("[role=progressbar]")?.getAttribute("aria-valuetext")).toMatch(
      /^\d+\u00a0%, noch etwa \d+ Min\.$/,
    );
    // The estimate holds for 30 seconds; it never counts down second by second.
    const shown = header();
    await advance(10_000);
    expect(header()).toBe(shown);
  });
});
