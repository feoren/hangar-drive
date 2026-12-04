// @vitest-environment happy-dom

// The `.git` data devices of version 0.1.0 left on the server (ADR 0001, amendment "removing old
// Git data"): the folder menu offers to remove it with its size, and the shell asks natively.

import { afterEach, describe, expect, it } from "vitest";

import { all, cleanup, click, renderApp } from "../test/harness";
import { pinClock } from "../test/clock";

pinClock();

afterEach(() => {
  cleanup();
});

function menuTexts(): (string | null)[] {
  return all('[role="menuitem"]').map((item) => item.textContent);
}

describe("old Git data on the server", () => {
  it("is offered in the folder menu with its size and removed after the shell's question", async () => {
    const { mock } = await renderApp("oldGit");
    await click("Aktionen für „Hangar Drive“");
    expect(menuTexts()).toContainEqual(
      expect.stringContaining("Alte Git-Daten vom Server entfernen (1,5"),
    );
    await click("Alte Git-Daten vom Server entfernen");
    expect(mock.calls).toContain("removeOldGit:f-main");
    expect(document.body.textContent).toContain("Die alten Git-Daten sind vom Server entfernt.");
    await click("Aktionen für „Hangar Drive“");
    expect(menuTexts()).not.toContainEqual(expect.stringContaining("Git-Daten"));
    // The line stays until the next look into the menu, not for the rest of the session.
    expect(document.body.textContent).not.toContain("vom Server entfernt.");
  });

  it("stays offered when the person says no in the shell's question", async () => {
    const { mock } = await renderApp("oldGit");
    mock.controls.nativeConfirm = "no";
    await click("Aktionen für „Hangar Drive“");
    await click("Alte Git-Daten vom Server entfernen");
    expect(mock.calls).toContain("removeOldGit:f-main");
    expect(document.body.textContent).not.toContain("vom Server entfernt.");
    await click("Aktionen für „Hangar Drive“");
    expect(menuTexts()).toContainEqual(expect.stringContaining("Alte Git-Daten"));
  });

  it("is not offered for a folder without old Git data", async () => {
    await renderApp();
    await click("Aktionen für „Hangar Drive“");
    expect(menuTexts()).not.toContainEqual(expect.stringContaining("Git-Daten"));
  });
});
