// @vitest-environment happy-dom

// The storage overview (ADR 0001, amendment "storage overview"): what the account takes on the
// server, the earlier versions apart from the quota with when they come free, the largest
// folders and files, and the way to a file's versions. It only reads: no call of the window
// deletes anything, and without the server it says where the sizes come from.

import { afterEach, describe, expect, it } from "vitest";

import {
  all,
  button,
  cleanup,
  click,
  dialog,
  dialogTitle,
  key,
  openMenu,
  renderApp,
} from "../test/harness";

afterEach(() => {
  cleanup();
});

function within(): HTMLElement {
  const current = dialog();
  if (!current) throw new Error("no dialog");
  return current;
}

/** Text with the no-break spaces of the number formats as plain spaces. */
function plain(value: string | null | undefined): string {
  return (value ?? "").replace(/[\u00a0\u202f]/g, " ");
}

function rows(section: string): string[] {
  const head = all(".section-label").find((el) => el.textContent === section);
  const list = head?.parentElement?.querySelector(".storage-list");
  return Array.from(list?.querySelectorAll(".storage-row .plain-name") ?? []).map(
    (el) => el.textContent,
  );
}

describe("storage overview", () => {
  it("shows the account, the earlier versions apart from the quota and when they come free", async () => {
    const { mock } = await renderApp("upToDate");
    await openMenu("Speicherplatz");
    expect(dialogTitle()).toBe("Speicherplatz");
    const view = within();
    expect(plain(view.textContent)).toContain("107 GB von 200 GB belegt");
    expect(plain(view.textContent)).toContain("92,6 GB frei");
    const meter = view.querySelector('[role="meter"]');
    expect(plain(meter?.getAttribute("aria-valuetext"))).toBe(
      "107 GB von 200 GB belegt, 92,6 GB frei",
    );
    expect(plain(view.querySelector(".storage-older-head")?.textContent)).toBe(
      "Frühere Versionen und Papierkorb8,7 GB",
    );
    expect(plain(view.textContent)).toContain(
      "Diese zählen nicht zu deinem Speicher. Dein Server hebt sie 30 Tage auf",
    );
    expect(plain(view.textContent)).toContain("2,4 GB davon werden in den nächsten 7 Tagen frei.");
    expect(plain(view.textContent)).toContain("ist alles andere frei.");
    expect(plain(view.textContent)).toContain(
      "1 GB ohne festes Datum: Dein Server hält immer die letzten 10 Stände jedes Ordners",
    );
    // "Everything else" comes after the part it leaves out.
    const notes = Array.from(view.querySelectorAll(".storage-note")).map((el) =>
      plain(el.textContent),
    );
    expect(notes.findIndex((note) => note.includes("ohne festes Datum"))).toBeLessThan(
      notes.findIndex((note) => note.includes("ist alles andere frei")),
    );
    // The reason why no device frees them early, one click away.
    await click(button("Warum kann ich frühere Versionen nicht selbst löschen?"));
    expect(view.querySelector("details")?.open).toBe(true);
    expect(plain(view.textContent)).toContain("könnte die Schadsoftware das auch");
    // Largest first, with where each folder is; a deleted folder only with its days left.
    expect(rows("Ordner")).toEqual(["Fotos", "Musik", "Hangar Drive", "Altes Projekt"]);
    const subs = Array.from(view.querySelectorAll(".storage-list .plain-sub")).map((el) =>
      plain(el.textContent),
    );
    expect(subs[0]).toMatch(/^Auf diesem Gerät · .* frühere Versionen$/);
    expect(subs[1]).toMatch(/^Auf deinen anderen Geräten/);
    expect(subs[3]).toMatch(/^Gelöscht · noch 12 Tage/);
    expect(rows("Größte Dateien")[0]).toBe("Hochzeit Anna und Ben, ganzer Tag in voller Länge.mp4");
    // Reading changes nothing: one read, and no call that deletes, restores or resets.
    expect(mock.calls.filter((call) => call === "getStorageOverview")).toHaveLength(1);
    expect(mock.calls.filter((call) => /^(delete|restore|reset|remove|stop)/.test(call))).toEqual(
      [],
    );
  });

  it("reaches the reason with the keyboard", async () => {
    await renderApp("upToDate");
    await openMenu("Speicherplatz");
    const summary = within().querySelector<HTMLElement>("summary");
    if (!summary) throw new Error("no disclosure");
    // Tab from the last button comes round to the disclosure, never past it.
    const close = button("Schließen");
    close.focus();
    await key(close, "Tab");
    expect(document.activeElement).toBe(summary);
    await key(summary, "Tab", { shiftKey: true });
    expect(document.activeElement).toBe(close);
  });

  it("opens a large file's earlier versions", async () => {
    const { mock } = await renderApp("upToDate");
    await openMenu("Speicherplatz");
    await click(button("Frühere Versionen von Urlaub 2026 Drohne.mov"));
    expect(dialogTitle()).toContain("Fotos");
    expect(mock.calls).toContain("getTimeline:f-photos:Videos/Urlaub 2026 Drohne.mov");
  });

  it("says where the sizes come from without the server", async () => {
    await renderApp("storageOffline");
    await openMenu("Speicherplatz");
    const view = within();
    expect(plain(view.textContent)).toContain("Dein Server ist gerade nicht erreichbar.");
    expect(view.querySelector('[role="meter"]')).toBeNull();
    expect(plain(view.textContent)).not.toContain("Frühere Versionen und Papierkorb");
    // A deleted folder is not listed without the server's word that it still holds it.
    expect(rows("Ordner")).toEqual(["Fotos", "Musik", "Hangar Drive"]);
  });

  it("says the server is busy, not away, when it refused the report for now", async () => {
    await renderApp("storageBusy");
    await openMenu("Speicherplatz");
    const view = within();
    expect(plain(view.textContent)).toContain(
      "Dein Server ist gerade ausgelastet. Die Größen unten stammen von diesem Gerät.",
    );
    expect(plain(view.textContent)).not.toContain("nicht erreichbar");
    expect(view.querySelector('[role="meter"]')).toBeNull();
    expect(rows("Ordner")).toEqual(["Fotos", "Musik", "Hangar Drive"]);
  });

  it("lists the ten largest folders and counts the rest", async () => {
    await renderApp("storageOverview");
    await openMenu("Speicherplatz");
    expect(rows("Ordner")).toHaveLength(10);
    expect(rows("Ordner")[0]).toBe("Videos");
    expect(plain(within().textContent)).toContain("Und 6 weitere Ordner");
    // Above 90 % of the quota the bar takes the warning color.
    expect(within().querySelector(".storage-gauge")?.classList.contains("is-full")).toBe(false);
  });

  it("opens from the storage line and from the full quota's banner", async () => {
    await renderApp("storage");
    await click(button("Was belegt Platz?"));
    expect(dialogTitle()).toBe("Speicherplatz");
    expect(within().querySelector(".storage-gauge")?.classList.contains("is-full")).toBe(false);
    cleanup();
    await renderApp("quota");
    await click(button("Was belegt Platz?"));
    expect(dialogTitle()).toBe("Speicherplatz");
    expect(within().querySelector(".storage-gauge")?.classList.contains("is-full")).toBe(true);
  });
});
