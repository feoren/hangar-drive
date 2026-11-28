// @vitest-environment happy-dom

import { afterEach, describe, expect, it, vi } from "vitest";

import {
  all,
  cleanup,
  click,
  dialogTitle,
  field,
  openMenu,
  renderApp,
  renderWith,
  text,
} from "../test/harness";
import { pinClock } from "../test/clock";

// Relative times ("vor 1 Std.", "Heute") come from fixtures placed relative to now.
pinClock();

afterEach(() => {
  cleanup();
});

describe("settings (UX 11)", () => {
  it("has only autostart, the network tiles, the language and updates, then account and about", async () => {
    await renderApp();
    await openMenu("Einstellungen");
    expect(dialogTitle()).toBe("Einstellungen");
    expect(all('[role="dialog"] input[type="checkbox"], [role="dialog"] select')).toHaveLength(4);
    expect(text()).toContain("Server: drive.example.org");
    expect(text()).toContain("Versionen bleiben 30 Tage erhalten.");
    expect(text()).toContain("Version 0.1.0");
    expect(text()).toContain("Deine Dateien liegen auf diesem Computer unverschlüsselt.");
    expect(text()).toContain("Auf dem Server sind deine Dateien verschlüsselt.");
  });

  it("switches autostart", async () => {
    const { mock } = await renderApp();
    await openMenu("Einstellungen");
    const toggle = field("Beim Anmelden starten");
    expect(toggle.checked).toBe(true);
    expect(toggle.getAttribute("role")).toBe("switch");
    await click(toggle);
    expect(mock.calls).toContain("setAutostart");
    expect(field("Beim Anmelden starten").checked).toBe(false);
  });

  it("shows or hides the network tiles in the header at once and keeps the choice", async () => {
    const { mock } = await renderApp();
    expect(document.querySelector(".topbar .traffic")).not.toBeNull();
    await openMenu("Einstellungen");
    const toggle = field("Netzwerkanzeige in der Kopfzeile");
    expect(toggle.checked).toBe(true);
    expect(toggle.getAttribute("role")).toBe("switch");
    await click(toggle);
    expect(mock.calls).toContain("setShowTraffic:false");
    expect(field("Netzwerkanzeige in der Kopfzeile").checked).toBe(false);
    expect(document.querySelector(".topbar .traffic")).toBeNull();
    // Read again on the next start.
    await renderWith(mock);
    expect(document.querySelector(".topbar .traffic")).toBeNull();
    await openMenu("Einstellungen");
    await click(field("Netzwerkanzeige in der Kopfzeile"));
    expect(mock.calls).toContain("setShowTraffic:true");
    expect(document.querySelector(".topbar .traffic")).not.toBeNull();
  });

  it("lists every language by its own name, the system first", async () => {
    await renderApp();
    await openMenu("Einstellungen");
    const options = all("select option").map((option) => option.textContent);
    expect(options[0]).toBe("Wie das System");
    expect(options).toContain("Ελληνικά");
    expect(options).toContain("简体中文");
    expect(options).toHaveLength(13);
  });

  it("shows the error report before saving it", async () => {
    const { mock } = await renderApp();
    await openMenu("Einstellungen");
    await click("Fehlerbericht speichern");
    expect(text()).toContain("Das steht im Fehlerbericht");
    expect(document.querySelector(".report-preview")?.textContent).toContain("Hangar Drive 0.1.0");
    await click("Speichern");
    expect(mock.calls).toContain("saveErrorReport");
    expect(text()).toContain("Gespeichert: C:\\Users\\Alex\\Documents");
  });

  it("lists the keyboard shortcuts in the help", async () => {
    await renderApp();
    await openMenu("Hilfe");
    expect(all("kbd").map((element) => element.textContent)).toEqual([
      "F1",
      "Strg+,",
      "Strg+Umschalt+D",
      "Esc",
      "Umschalt+F10",
      "Leertaste",
    ]);
  });

  // ADR 0002: internally X.Y.Z+B, shown as X.Y.Z-B, whether the build number comes with the version
  // (release build) or separately (development build).
  it.each([
    { version: "0.1.0+12", build: null },
    { version: "0.1.0", build: 12 },
    { version: "0.1.0+12", build: 12 },
  ])("shows $version with build $build as Version 0.1.0-12", async (about) => {
    const { mock } = await renderApp();
    vi.spyOn(mock, "getAbout").mockResolvedValue({ ...about, updates: true });
    await openMenu("Einstellungen");
    const line = all('[role="dialog"] .info-line')
      .map((element) => element.textContent)
      .find((content) => content.startsWith("Version "));
    expect(line).toBe("Version 0.1.0-12");
  });
});

describe("reset this device", () => {
  // Security review M4: the shell asks natively, so the window asks nothing before it; "no"
  // there keeps everything as it was and shows no error.
  it("asks natively only, then goes back to the welcome", async () => {
    const { mock } = await renderApp();
    await openMenu("Einstellungen");
    expect(text()).toContain("Hilfe");
    mock.controls.nativeConfirm = "no";
    await click("Dieses Gerät zurücksetzen");
    expect(mock.calls).toContain("resetDevice");
    expect(text()).not.toContain("Dieses Gerät wirklich zurücksetzen?");
    expect(text()).toContain("Einstellungen");
    expect(document.querySelector(".error-text, .feedback.error")).toBeNull();
    mock.controls.nativeConfirm = "yes";
    await click("Dieses Gerät zurücksetzen");
    expect(document.querySelector("h1")?.textContent).toBe("Willkommen bei Hangar Drive");
  });

  // Follow-up review LOW 7: a recovery that is not finished makes the shell refuse the plain
  // reset without a question; the window says what is at stake, and only "Reset anyway" plus
  // the native question resets.
  it("explains a pending recovery before it resets anyway", async () => {
    const { mock } = await renderApp();
    mock.resetDevice = () => Promise.resolve("recoveryPending");
    await openMenu("Einstellungen");
    await click("Dieses Gerät zurücksetzen");
    expect(text()).toContain("Die Wiederherstellung ist noch nicht abgeschlossen");
    expect(text()).toContain(
      "Setzt du dieses Gerät jetzt zurück, geht sein neuer Schlüssel verloren. Hast du kein anderes Gerät mehr, kommst du dann vielleicht nie mehr an dein Konto.",
    );
    await click("Abbrechen");
    expect(text()).not.toContain("Die Wiederherstellung ist noch nicht abgeschlossen");
    await click("Dieses Gerät zurücksetzen");
    mock.controls.nativeConfirm = "no";
    await click("Trotzdem zurücksetzen");
    expect(mock.calls).toContain("resetDeviceDiscardingRecovery");
    expect(text()).toContain("Die Wiederherstellung ist noch nicht abgeschlossen");
    mock.controls.nativeConfirm = "yes";
    await click("Trotzdem zurücksetzen");
    expect(document.querySelector("h1")?.textContent).toBe("Willkommen bei Hangar Drive");
  });

  // Security review M4: turning autostart off asks natively; "no" leaves it on.
  it("turns autostart off only after the native question", async () => {
    const { mock } = await renderApp();
    await openMenu("Einstellungen");
    const autostart = () => document.querySelector<HTMLInputElement>('input[role="switch"]');
    expect(autostart()?.checked).toBe(true);
    mock.controls.nativeConfirm = "no";
    await click(autostart() ?? document.body);
    expect(mock.calls).toContain("setAutostart");
    expect(autostart()?.checked).toBe(true);
    mock.controls.nativeConfirm = "yes";
    await click(autostart() ?? document.body);
    expect(autostart()?.checked).toBe(false);
  });
});
