// @vitest-environment happy-dom

// Both versions of a conflict side by side (UX 7.1): offered for texts and images only, the
// differing lines marked, "Keep this one" per side as in the list, and the keyboard path into the
// view and back.

import { act } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";

import {
  all,
  button,
  cleanup,
  click,
  dialog,
  dialogTitle,
  flush,
  key,
  renderApp,
  text,
} from "../test/harness";
import { comparison } from "../backend/mock/fixtures";
import { pinClock } from "../test/clock";
import { imageScale } from "./ConflictCompare";

pinClock();

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

/** The card of the conflict whose original is `name`. */
function card(name: string): HTMLElement {
  const found = all(".group-card").find(
    (element) => element.querySelector(".group-title")?.textContent.includes(name) ?? false,
  );
  if (!found) throw new Error(`no card ${name}`);
  return found;
}

function compareIn(name: string): HTMLElement | null {
  return (
    Array.from(card(name).querySelectorAll("button")).find(
      (element) => element.textContent === "Vergleichen",
    ) ?? null
  );
}

async function openCompare(name: string) {
  const harness = await renderApp("compare");
  await click("Ansehen");
  const compare = compareIn(name);
  if (!compare) throw new Error(`no compare for ${name}`);
  await click(compare);
  return harness;
}

describe("comparing two versions (UX 7.1)", () => {
  it("is offered for texts and images, not for other files", async () => {
    await renderApp("compare");
    await click("Ansehen");
    expect(compareIn("Reiseplan.txt")).not.toBeNull();
    expect(compareIn("Protokoll.md")).not.toBeNull();
    expect(compareIn("Strand.JPG")).not.toBeNull();
    expect(compareIn("Bericht.docx")).toBeNull();
  });

  it("shows two texts side by side with the lines that differ", async () => {
    const { mock } = await openCompare("Reiseplan.txt");
    expect(mock.calls).toContain("compareConflict:c3:c3-b");
    expect(dialogTitle()).toBe("Fassungen vergleichen");
    expect(dialog()?.classList.contains("dialog-large")).toBe(true);
    expect(text()).toContain("4 Zeilen unterscheiden sich.");
    // Name, device, time and size per side.
    const heads = all(".compare-head .version-text").map((head) => head.textContent);
    expect(heads[0]).toContain("Reiseplan.txt");
    expect(heads[0]).toContain("Fassung von Büro-PC");
    expect(heads[1]).toContain("Reiseplan (Konflikt Arbeitslaptop 2026-12-03).txt");
    expect(heads[1]).toContain("Fassung von Arbeitslaptop");
    const changed = all(".diff-changed .diff-text").map((line) => line.textContent);
    expect(changed).toEqual([
      "- Hotel am Rossio, Check-in ab 14 Uhr",
      "- Hotel am Rossio, Check-in ab 15 Uhr",
      "- Mittag im Time Out Market",
      "- Abendessen im Bairro Alto, Tisch für vier um 20 Uhr reserviert, Bestätigung kam per Mail",
      "- LX Factory, falls Zeit bleibt",
    ]);
    // The keep buttons name their side for screen readers.
    const keeps = all(".compare-head button");
    expect(keeps.map((keep) => keep.textContent)).toEqual(["Diese behalten", "Diese behalten"]);
    for (const keep of keeps) {
      const described = document.getElementById(keep.getAttribute("aria-describedby") ?? "");
      expect(described?.textContent).toContain("Reiseplan");
    }
  });

  it("keeps one side with the action of the list and offers undo", async () => {
    const { mock } = await openCompare("Reiseplan.txt");
    const keep = vi.spyOn(mock, "keepConflictVersion");
    const keeps = all(".compare-head button");
    await click(keeps[1] ?? document.body);
    expect(mock.calls).toContain("keepConflictVersion:c3-b");
    // Bound to what was shown: both stamps and the copies the window listed.
    const shown = comparison("c3", "c3-b");
    if (shown.kind !== "text") throw new Error("text expected");
    expect(keep).toHaveBeenCalledWith("c3", "c3-b", {
      copies: ["c3-b"],
      compared: {
        original: shown.stamps.original,
        other: { id: "c3-b", stamp: shown.stamps.other },
      },
    });
    expect(dialogTitle()).toBe("Dateien in zwei Fassungen");
    expect(text()).toContain(
      "Erledigt. Die andere Fassung findest du 30 Tage lang unter Frühere Versionen.",
    );
    expect(button("Rückgängig")).toBeTruthy();
    expect(all(".group-card .group-title").map((title) => title.textContent)).not.toContain(
      "Reiseplan.txt Reisen",
    );
  });

  // Security review N1: a version changed on the disk after it was shown is not kept blind.
  it("keeps nothing when a version changed since it was shown, and compares again", async () => {
    const { mock } = await openCompare("Reiseplan.txt");
    mock.editConflictVersion("c3-b");
    await click(all(".compare-head button")[1] ?? document.body);
    expect(text()).toContain("Eine Fassung hat sich geändert, seit sie hier angezeigt wurde.");
    expect(dialogTitle()).toBe("Fassungen vergleichen");
    expect(mock.calls.filter((call) => call === "compareConflict:c3:c3-b")).toHaveLength(2);
    expect(all(".diff-changed .diff-text").map((line) => line.textContent)).toContain(
      "Nachträglich geändert.",
    );
    // What is shown now can be kept.
    await click(all(".compare-head button")[1] ?? document.body);
    expect(dialogTitle()).toBe("Dateien in zwei Fassungen");
    expect(button("Rückgängig")).toBeTruthy();
  });

  // Security review N2: "the same text" only for the same bytes.
  it("names a difference only in line ends and the byte order mark", async () => {
    await openCompare("Einkauf.txt");
    // Both at once in one sentence, never two sentences that each say "only".
    expect(all(".compare-summary").map((summary) => summary.textContent)).toEqual([
      "Die Fassungen unterscheiden sich nur in den Zeilenenden und in einer unsichtbaren Markierung am Dateianfang (BOM).",
    ]);
    expect(text()).not.toContain("denselben Text");
    expect(all(".diff-changed")).toHaveLength(0);
    // The byte order mark at the start is no character of the first line.
    expect(all(".diff-invisible")).toHaveLength(0);
  });

  it("says the same text only for identical texts", async () => {
    const { mock } = await renderApp("compare");
    vi.spyOn(mock, "compareConflict").mockResolvedValue({
      kind: "text",
      original: "eins\r\nzwei\r\n",
      other: "eins\r\nzwei\r\n",
      stamps: { original: "a".repeat(64), other: "a".repeat(64) },
    });
    await click("Ansehen");
    await click(compareIn("Reiseplan.txt") ?? document.body);
    expect(text()).toContain("Beide Fassungen haben denselben Text.");
  });

  it("shows invisible characters as their codes, with a hint", async () => {
    await openCompare("Rechnung.txt");
    expect(text()).toContain("Die Texte enthalten unsichtbare Zeichen.");
    expect(all(".diff-invisible").map((mark) => mark.textContent)).toEqual([
      "U+202E",
      "U+202C",
      "U+200B",
    ]);
    // None of them reaches the page as the character itself.
    const shown = all(".diff-text")
      .map((line) => line.textContent)
      .join("\n");
    for (const code of [0x200b, 0x202c, 0x202e]) {
      expect(shown.includes(String.fromCodePoint(code))).toBe(false);
    }
    expect(text()).toContain("2 Zeilen unterscheiden sich.");
  });

  it("goes in with the focus on its title and back with Escape to the same Compare", async () => {
    await openCompare("Reiseplan.txt");
    expect(document.activeElement?.id).toBe(dialog()?.getAttribute("aria-labelledby"));
    await key(dialog() ?? document.body, "Escape");
    expect(dialog()).not.toBeNull();
    expect(dialogTitle()).toBe("Dateien in zwei Fassungen");
    expect(document.activeElement).toBe(compareIn("Reiseplan.txt"));

    await click(compareIn("Protokoll.md") ?? document.body);
    await click("Zurück zur Liste");
    expect(document.activeElement).toBe(compareIn("Protokoll.md"));
    await key(dialog() ?? document.body, "Escape");
    expect(dialog()).toBeNull();
  });

  it("compares the original with another copy when there are several", async () => {
    const { mock } = await openCompare("Protokoll.md");
    expect(text()).toContain("2 Zeilen unterscheiden sich.");
    const pick = document.querySelector("select");
    if (!(pick instanceof HTMLSelectElement)) throw new Error("no select");
    expect(Array.from(pick.options).map((option) => option.textContent)).toEqual([
      "Protokoll (Konflikt Arbeitslaptop 2026-12-03).md",
      "Protokoll (Konflikt Tablet 2026-12-03).md",
    ]);
    await act(async () => {
      pick.value = "c4-c";
      pick.dispatchEvent(new Event("change", { bubbles: true }));
      await Promise.resolve();
    });
    await flush();
    expect(mock.calls).toContain("compareConflict:c4:c4-c");
    expect(text()).toContain("1 Zeile unterscheidet sich.");
    // The engine did not name that copy's device: time and size only, no empty "Fassung von".
    const other = all(".compare-head .version-text")[1]?.textContent ?? "";
    expect(other).toContain("Protokoll (Konflikt Tablet 2026-12-03).md");
    expect(other).not.toContain("Fassung von");
  });

  it("shows texts as text, never as markup", async () => {
    const { mock } = await renderApp("compare");
    vi.spyOn(mock, "compareConflict").mockResolvedValue({
      kind: "text",
      original: "<b>bold</b>\n<img src=x>\n",
      other: "<b>bold</b>\n",
      stamps: { original: "a".repeat(64), other: "b".repeat(64) },
    });
    await click("Ansehen");
    await click(compareIn("Reiseplan.txt") ?? document.body);
    expect(dialog()?.querySelector("b, .diff img")).toBeNull();
    expect(text()).toContain("<b>bold</b>");
    expect(text()).toContain("<img src=x>");
  });

  it("shows both images, named by their files", async () => {
    await openCompare("Strand.JPG");
    const images = all(".compare-image img");
    expect(images.map((image) => image.getAttribute("alt"))).toEqual(["Strand.JPG", "strand.jpg"]);
    for (const image of images)
      expect(image.getAttribute("src")).toMatch(/^data:image\/png;base64,/);
  });

  it("says why when the versions cannot be shown after all", async () => {
    const { mock } = await renderApp("compare");
    vi.spyOn(mock, "compareConflict").mockResolvedValue({
      kind: "unavailable",
      reason: "tooLarge",
    });
    await click("Ansehen");
    await click(compareIn("Reiseplan.txt") ?? document.body);
    expect(text()).toContain("Eine der Fassungen ist zu groß, um sie hier zu zeigen.");
    await click("Beide öffnen");
    expect(mock.calls).toContain("openConflict:c3");
  });

  it("puts the versions one under the other in a narrow window", async () => {
    vi.stubGlobal("matchMedia", (query: string) => ({
      matches: true,
      media: query,
      addEventListener: () => undefined,
      removeEventListener: () => undefined,
    }));
    await openCompare("Reiseplan.txt");
    const sides = all(".compare-side");
    expect(sides).toHaveLength(2);
    expect(all(".diff-row")).toHaveLength(0);
    // Every line of each version, without the gaps of the side by side rows.
    expect(sides[0]?.querySelectorAll(".diff-cell")).toHaveLength(16);
    expect(sides[1]?.querySelectorAll(".diff-cell")).toHaveLength(17);
    expect(sides[0]?.querySelectorAll(".diff-gap")).toHaveLength(0);
  });
});

describe("imageScale", () => {
  it("gives both images the scale of the wider one", () => {
    expect(imageScale([null, { width: 10, height: 10 }])).toEqual({
      canvas: undefined,
      widths: [undefined, undefined],
    });
    const scale = imageScale([
      { width: 400, height: 300 },
      { width: 200, height: 600 },
    ]);
    expect(scale.widths).toEqual(["100%", "50%"]);
    // No wider than the wider image, and the taller one fits 60 % of the window's height.
    expect(scale.canvas).toBe(`min(100%, 400px, calc(60vh * ${String(400 / 600)}))`);
  });
});
