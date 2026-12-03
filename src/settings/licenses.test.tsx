// @vitest-environment happy-dom

import { afterEach, describe, expect, it, vi } from "vitest";

import {
  all,
  cleanup,
  click,
  dialog,
  dialogTitle,
  flush,
  key,
  openMenu,
  renderApp,
} from "../test/harness";

afterEach(() => {
  cleanup();
});

describe("licenses", () => {
  it("are a row of the Updates group that reads the notices only when opened", async () => {
    const { mock } = await renderApp();
    const read = vi
      .spyOn(mock, "getLicenses")
      .mockResolvedValue("| ring | 0.17.14 | Apache-2.0 AND ISC |");
    await openMenu("Einstellungen");
    const updates = all('[role="dialog"] .settings-group').find(
      (group) => group.querySelector("h3")?.textContent === "Updates",
    );
    expect(updates?.textContent).toContain("Lizenzen");
    expect(updates?.textContent).toContain(
      "Die Open-Source-Bausteine in Hangar Drive und ihre Lizenzen.",
    );
    expect(read).not.toHaveBeenCalled();

    await click("Anzeigen");
    expect(read).toHaveBeenCalledTimes(1);
    expect(dialogTitle()).toBe("Lizenzen");
    const notices = dialog()?.querySelector("pre");
    expect(notices?.textContent).toBe("| ring | 0.17.14 | Apache-2.0 AND ISC |");
    expect(notices?.getAttribute("lang")).toBe("en");
    expect(notices?.tabIndex).toBe(0);
  });

  it("closes over Settings, which stays open", async () => {
    await renderApp();
    await openMenu("Einstellungen");
    await click("Anzeigen");
    expect(dialogTitle()).toBe("Lizenzen");
    const licenses = dialog();
    if (!licenses) throw new Error("no dialog");
    await key(licenses, "Escape");
    await flush();
    expect(dialogTitle()).toBe("Einstellungen");
  });

  it("says so when the notices cannot be read", async () => {
    const { mock } = await renderApp();
    vi.spyOn(mock, "getLicenses").mockRejectedValue(new Error("gone"));
    await openMenu("Einstellungen");
    await click("Anzeigen");
    expect(dialog()?.querySelector('[role="alert"]')).not.toBeNull();
    expect(dialog()?.querySelector("pre")).toBeNull();
  });
});
