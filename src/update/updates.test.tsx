// @vitest-environment happy-dom

import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, describe, expect, it, vi } from "vitest";

import { MockBackend } from "../backend/mock/mockBackend";
import { createI18n, I18nContext } from "../i18n";
import {
  button,
  cleanup,
  click,
  dialog,
  dialogTitle,
  field,
  flush,
  maybeButton,
  openMenu,
  renderApp,
  text,
} from "../test/harness";
import { BackendContext } from "../ui/backendContext";
import { UpdatesProvider, useUpdates } from "./UpdatesContext";
import { CHECK_INTERVAL_MS, FIRST_CHECK_DELAY_MS } from "./updateState";

afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

function hint(): HTMLElement | null {
  return document.querySelector(".topbar .update-hint");
}

describe("updates in the window", () => {
  it("checks from the menu, shows the update, installs it and restarts", async () => {
    const { mock } = await renderApp();
    expect(hint()).toBeNull();
    await openMenu("Nach Updates suchen");
    expect(mock.calls).toContain("checkUpdate");
    expect(dialogTitle()).toBe("Updates");
    expect(dialog()?.textContent).toContain("Version 0.2.0 ist da.");
    // The header shows the waiting update too.
    expect(hint()?.textContent).toBe("Update");
    await click(button(/^Jetzt aktualisieren$/));
    await flush(12);
    expect(mock.calls).toContain("installUpdate");
    expect(dialog()?.textContent).toContain(
      "Version 0.2.0 ist installiert. Hangar Drive startet neu.",
    );
    expect(hint()?.textContent).toBe("Startet neu …");
    expect(hint()?.getAttribute("aria-disabled")).toBe("true");
  });

  it("installs with one click on the header's hint after an automatic find", async () => {
    const { mock } = await renderApp();
    await openMenu("Nach Updates suchen");
    await click(button(/^Später$/));
    expect(dialog()).toBeNull();
    const shown = hint();
    if (!shown) throw new Error("no hint");
    expect(shown.getAttribute("aria-label")).toBe(
      "Update: Version 0.2.0 installieren. Hangar Drive startet danach neu.",
    );
    await click(shown);
    await flush(12);
    expect(mock.calls).toContain("installUpdate");
    expect(hint()?.textContent).toBe("Startet neu …");
  });

  it("keeps the update waiting after a native no", async () => {
    const { mock } = await renderApp();
    await openMenu("Nach Updates suchen");
    await click(button(/^Später$/));
    mock.controls.nativeConfirm = "no";
    const shown = hint();
    if (!shown) throw new Error("no hint");
    await click(shown);
    await flush(8);
    expect(hint()?.textContent).toBe("Update");
  });

  it("says when there is nothing newer and when the check failed", async () => {
    const { mock } = await renderApp();
    mock.controls.update = "upToDate";
    await openMenu("Nach Updates suchen");
    expect(dialog()?.textContent).toContain("Hangar Drive ist auf dem neuesten Stand.");
    expect(hint()).toBeNull();
    await click(button(/^Schließen$/));
    mock.controls.failNext = "unexpected";
    await openMenu("Nach Updates suchen");
    expect(dialog()?.textContent).toContain("Gerade lässt sich nicht nach Updates suchen.");
    await click(button(/^Erneut versuchen$/));
    expect(dialog()?.textContent).toContain("Hangar Drive ist auf dem neuesten Stand.");
  });

  it("offers no update functions in a build without an updater key, and says why", async () => {
    await renderApp("updateOff");
    await expect(openMenu("Nach Updates suchen")).rejects.toThrow(
      'no menu entry "Nach Updates suchen"',
    );
    // A fresh window, without the menu left open by the search.
    await renderApp("updateOff");
    await openMenu("Einstellungen");
    expect(text()).toContain(
      "Diese Version von Hangar Drive aktualisiert sich nicht selbst. Neue Versionen lädst du von der Projektseite herunter.",
    );
    expect(() => field("Automatisch nach Updates suchen")).toThrow();
  });

  it("puts the switch back and says so when the setting could not be saved", async () => {
    const { mock } = await renderApp();
    await openMenu("Einstellungen");
    mock.controls.failNext = "unexpected";
    await click(field("Automatisch nach Updates suchen"));
    expect(mock.calls).toContain("setAutoUpdateCheck:false");
    expect(field("Automatisch nach Updates suchen").checked).toBe(true);
    expect((await mock.getSettings()).autoUpdateCheck).toBe(true);
    expect(dialog()?.textContent).toContain("Etwas ist schiefgegangen.");
    // The next try goes through and the message goes away.
    await click(field("Automatisch nach Updates suchen"));
    expect(field("Automatisch nach Updates suchen").checked).toBe(false);
    expect(dialog()?.textContent).not.toContain("Etwas ist schiefgegangen.");
  });

  it("keeps the switch for checks on its own and checks from Settings", async () => {
    const { mock } = await renderApp();
    await openMenu("Einstellungen");
    const toggle = field("Automatisch nach Updates suchen");
    expect(toggle.checked).toBe(true);
    expect(toggle.getAttribute("role")).toBe("switch");
    await click(toggle);
    expect(mock.calls).toContain("setAutoUpdateCheck:false");
    expect(field("Automatisch nach Updates suchen").checked).toBe(false);
    expect((await mock.getSettings()).autoUpdateCheck).toBe(false);
    await click(button(/^Nach Updates suchen$/));
    expect(text()).toContain("Version 0.2.0 ist da.");
    expect(maybeButton("Jetzt aktualisieren")).toBeDefined();
  });
});

describe("checks on their own", () => {
  let root: Root | null = null;

  function Probe() {
    const updates = useUpdates();
    return <p className="probe">{updates.state.kind}</p>;
  }

  async function mount(mock: MockBackend): Promise<void> {
    const host = document.createElement("div");
    document.body.append(host);
    root = createRoot(host);
    await act(async () => {
      root?.render(
        <BackendContext.Provider value={mock}>
          <I18nContext.Provider value={createI18n("de")}>
            <UpdatesProvider development={false}>
              <Probe />
            </UpdatesProvider>
          </I18nContext.Provider>
        </BackendContext.Provider>,
      );
      await Promise.resolve();
    });
  }

  async function wait(ms: number): Promise<void> {
    await act(async () => {
      await vi.advanceTimersByTimeAsync(ms);
    });
  }

  function probe(): string {
    return document.querySelector(".probe")?.textContent ?? "";
  }

  afterEach(() => {
    act(() => {
      root?.unmount();
    });
    root = null;
    document.body.replaceChildren();
  });

  it("look shortly after the start and then every six hours, silently", async () => {
    vi.useFakeTimers();
    const mock = new MockBackend();
    mock.controls.update = "upToDate";
    await mount(mock);
    await wait(FIRST_CHECK_DELAY_MS - 100);
    expect(mock.calls).not.toContain("checkUpdate");
    await wait(200);
    expect(mock.calls.filter((call) => call === "checkUpdate")).toHaveLength(1);
    // Nothing new: no message.
    expect(probe()).toBe("idle");
    mock.controls.update = "installed";
    await wait(CHECK_INTERVAL_MS);
    expect(mock.calls.filter((call) => call === "checkUpdate")).toHaveLength(2);
    expect(probe()).toBe("available");
  });

  it("stay away while the setting is off or this build has no updater key", async () => {
    vi.useFakeTimers();
    const quiet = new MockBackend();
    await quiet.setAutoUpdateCheck(false);
    await mount(quiet);
    await wait(FIRST_CHECK_DELAY_MS + CHECK_INTERVAL_MS);
    expect(quiet.calls).not.toContain("checkUpdate");
    act(() => {
      root?.unmount();
    });
    const keyless = new MockBackend({ scenario: "updateOff" });
    await mount(keyless);
    await wait(FIRST_CHECK_DELAY_MS + CHECK_INTERVAL_MS);
    expect(keyless.calls).not.toContain("checkUpdate");
    expect(probe()).toBe("off");
  });
});
