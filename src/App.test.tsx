// @vitest-environment happy-dom

import { afterEach, describe, expect, it, vi } from "vitest";

import { MockBackend } from "./backend/mock/mockBackend";
import { TauriBackend } from "./backend/tauri/tauriBackend";
import {
  all,
  button,
  cleanup,
  click,
  dialogTitle,
  flush,
  key,
  openMenu,
  renderApp,
  renderWith,
  text,
} from "./test/harness";
import { pinClock } from "./test/clock";

// Relative times ("vor 1 Std.", "Heute") come from fixtures placed relative to now.
pinClock();

afterEach(() => {
  cleanup();
});

describe("App", () => {
  it("shows the setup on first start and the main window afterwards", async () => {
    await renderApp("setup");
    expect(text()).toContain("Willkommen bei Hangar Drive");
    cleanup();
    await renderApp("upToDate");
    expect(document.querySelector("h1")?.textContent).toBe("Alles aktuell");
  });

  it("speaks the language from the settings", async () => {
    const mock = new MockBackend();
    await mock.setLanguage("en");
    await renderWith(mock);
    expect(document.querySelector("h1")?.textContent).toBe("Up to date");
    expect(document.documentElement.lang).toBe("en");
  });

  it("changes the language at once when the person picks another one", async () => {
    const { mock } = await renderApp();
    await openMenu("Einstellungen");
    const select = all("select")[0];
    if (!(select instanceof HTMLSelectElement)) throw new Error("no select");
    select.value = "fr";
    select.dispatchEvent(new Event("change", { bubbles: true }));
    await flush();
    expect(dialogTitle()).toBe(document.querySelector('[role="dialog"] h2')?.textContent);
    expect(mock.calls).toContain("setLanguage:fr");
    expect(document.documentElement.lang).toBe("fr");
  });

  it("keeps the tray in step with the window", async () => {
    const { mock } = await renderApp("paused");
    expect(mock.tray?.icon).toBe("paused");
    expect(mock.tray?.tooltip).toMatch(/^Hangar Drive: Angehalten bis /);
    await click(/^Angehalten bis /);
    await click("Fortsetzen");
    expect(mock.tray?.icon).toBe("upToDate");
  });

  it("sends the tray model only when it changed", async () => {
    const { mock } = await renderApp("upToDate");
    const sent = mock.trayUpdates;
    expect(sent).toBeGreaterThan(0);
    // A snapshot that changes nothing the tray shows (the camera is not in the tray).
    mock.setCamera(true);
    await flush();
    mock.setCamera(false);
    await flush();
    expect(mock.trayUpdates).toBe(sent);
    mock.clickTray("pause:hour");
    await flush();
    expect(mock.tray?.icon).toBe("paused");
    expect(mock.trayUpdates).toBe(sent + 1);
  });

  it("runs the actions chosen in the tray menu", async () => {
    const { mock } = await renderApp("upToDate");
    mock.clickTray("pause:hour");
    await flush();
    expect(mock.calls).toContain("pause:hour");
    mock.clickTray("open-folder:f-photos");
    await flush();
    expect(mock.calls).toContain("openFolder:f-photos");
    mock.clickTray("quit");
    await flush();
    expect(mock.calls).toContain("quit");
  });

  it("brings the banner forward when a notification is clicked", async () => {
    const { mock } = await renderApp("many");
    // The mass deletion question opens by itself; close it first.
    await key(document.activeElement ?? document.body, "Escape");
    expect(document.querySelector(".banner-title")?.textContent).toBe("342 Dateien gelöscht");
    mock.clickNotification("w-conflicts");
    await flush();
    expect(document.querySelector(".banner-title")?.textContent).toBe(
      "2 Dateien gibt es in zwei Fassungen",
    );
    expect(document.activeElement?.classList.contains("banner")).toBe(true);
    expect(mock.calls).toContain("showWindow");
  });

  // ADR 0004: a folder another program proposed ends in a native question or in one of these
  // notices; the window only says why and never adds a folder itself.
  describe("a proposed folder", () => {
    it("tells a device without an account to set up first, over the setup", async () => {
      const { mock } = await renderApp("setup");
      mock.handOverFolder({ kind: "notSetUp" });
      await flush();
      expect(dialogTitle()).toBe("Richte Hangar Drive zuerst ein");
      expect(text()).toContain("Das geht, sobald Hangar Drive auf diesem Gerät eingerichtet ist.");
      expect(mock.calls).toContain("showWindow");
      await click("Schließen");
      expect(dialogTitle()).toBe("");
      expect(text()).toContain("Willkommen bei Hangar Drive");
    });

    it("says that a folder syncs already, and why another one is refused", async () => {
      const { mock } = await renderApp("upToDate");
      mock.handOverFolder({ kind: "alreadySynced", folder: "Fotos" });
      await flush();
      expect(dialogTitle()).toBe("Dieser Ordner wird schon synchronisiert");
      expect(text()).toContain("Er gehört zu „Fotos“.");
      await click("Schließen");
      mock.handOverFolder({ kind: "refused", reason: "system", folder: null });
      await flush();
      expect(dialogTitle()).toBe("Dieser Ordner kann nicht synchronisiert werden");
      expect(text()).toContain("Dieser Ordner gehört zum System.");
      await click("Schließen");
      mock.handOverFolder({ kind: "refused", reason: "nested", folder: "Fotos" });
      await flush();
      expect(text()).toContain("Dieser Ordner liegt in „Fotos“ oder enthält ihn.");
      await click("Schließen");
      mock.handOverFolder({ kind: "guarded" });
      await flush();
      expect(dialogTitle()).toBe("Dieser Ordner kann nicht synchronisiert werden");
      expect(text()).toContain("füge ihn direkt in Hangar Drive hinzu.");
      await click("Schließen");
      mock.handOverFolder({ kind: "missing" });
      await flush();
      expect(dialogTitle()).toBe("Dieser Ordner kann nicht synchronisiert werden");
      expect(text()).toContain("Diesen Ordner gibt es auf diesem Gerät nicht (mehr).");
      expect(text()).not.toContain("darf in diesen Ordner nicht schreiben");
      await click("Schließen");
      mock.handOverFolder({ kind: "failed" });
      await flush();
      expect(text()).toContain(
        "Der Ordner wurde nicht hinzugefügt. Deine Dateien sind nicht betroffen. Füge ihn direkt in Hangar Drive hinzu.",
      );
      expect(text()).not.toContain("Versuch es noch mal");
    });

    it("keeps a notice that came before the window listened", async () => {
      const mock = new MockBackend({ scenario: "setup" });
      await mock.setLanguage("de");
      mock.handOverFolder({ kind: "notSetUp" });
      await renderWith(mock);
      expect(dialogTitle()).toBe("Richte Hangar Drive zuerst ein");
    });

    it("never treats the add-folder link as one of the window's links", async () => {
      const { mock } = await renderApp("upToDate");
      mock.openLink("hangar-drive://add-folder?path=%2Fhome%2Fmarker");
      await flush();
      expect(dialogTitle()).toBe("");
      expect(mock.calls.some((call) => call.startsWith("addFolder"))).toBe(false);
    });
  });

  it("says so when the app on the Tauri side cannot do something yet", async () => {
    const warn = vi.spyOn(console, "warn").mockImplementation(() => undefined);
    const mock = new MockBackend();
    const snapshot = await mock.getSnapshot();
    const tauri = new TauriBackend(
      (command) => {
        if (command === "get_snapshot")
          return Promise.resolve(JSON.parse(JSON.stringify(snapshot)));
        if (command === "update_tray") return Promise.resolve(null);
        return Promise.reject(new Error(`command ${command} not found`));
      },
      () => Promise.resolve(() => undefined),
    );
    await renderWith(tauri);
    await openMenu("Settings");
    expect(text()).toContain("This version of Hangar Drive cannot do that yet.");
    expect(button("Close")).toBeTruthy();
    warn.mockRestore();
  });
});
