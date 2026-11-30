// @vitest-environment happy-dom

// A folder the engine could not open at start (a newer version stopped it, or its stored state
// does not read) is not in the engine at all: every command on it ends in "unknown folder". Its
// row menu offers only what works without the engine.

import { afterEach, describe, expect, it } from "vitest";

import { all, cleanup, click, renderApp, renderWith } from "../test/harness";
import { pinClock } from "../test/clock";

pinClock();

afterEach(() => {
  cleanup();
});

function menuItems(): (string | null)[] {
  return all('[role="menuitem"]').map((item) => item.textContent);
}

describe("a folder that did not open", () => {
  it("offers only opening it in the row menu", async () => {
    await renderApp("folderUnopened");
    await click("Aktionen für „Fotos“");
    expect(menuItems()).toEqual(["Im Explorer öffnen"]);
  });

  // Groups live in the settings, not in the engine: moving works for such a folder too.
  it("still moves it into a group", async () => {
    const { mock } = await renderApp("folderUnopened");
    await mock.setFolderGroups([{ id: "g1", name: "Arbeit", folders: ["f-main"] }]);
    await renderWith(mock);
    await click("Aktionen für „Fotos“");
    expect(menuItems()).toEqual(["Im Explorer öffnen", "In Gruppe verschieben …"]);
  });

  it("keeps the full menu for a folder that opened", async () => {
    await renderApp("folderUnopened");
    await click("Aktionen für „Hangar Drive“");
    expect(menuItems()).toContain("Pausieren");
    expect(menuItems()).toContain("Frühere Versionen");
  });
});
