import { describe, expect, it } from "vitest";

import { folders } from "../backend/mock/fixtures";
import type { FolderGroup } from "../backend/types";
import { explorerStep } from "./explorerRequest";
import { ALL_TAB } from "./groupRules";

const groups: FolderGroup[] = [{ id: "g-work", name: "Arbeit", folders: ["f-main"] }];

describe("explorerStep", () => {
  it("opens the earlier versions of a file in its folder", () => {
    expect(
      explorerStep(
        { kind: "versions", folderId: "f-photos", path: "a/b.jpg" },
        folders(),
        [],
        ALL_TAB,
      ),
    ).toEqual({
      kind: "dialog",
      dialog: { kind: "restore", folderId: "f-photos", tab: "versions", path: "a/b.jpg" },
    });
  });

  it("stays on a tab that shows the folder and leaves one that does not", () => {
    const show = { kind: "show", folderId: "f-main", path: null, file: false } as const;
    expect(explorerStep(show, folders(), groups, "g-work")).toEqual({
      kind: "reveal",
      folderId: "f-main",
      tab: null,
      item: null,
    });
    const photos = { ...show, folderId: "f-photos" };
    expect(explorerStep(photos, folders(), groups, "g-work")).toMatchObject({ tab: ALL_TAB });
  });

  it("names the item by the last part of its path", () => {
    const step = explorerStep(
      { kind: "show", folderId: "f-photos", path: "Urlaub 2026/Strand Ü.jpg", file: true },
      folders(),
      [],
      ALL_TAB,
    );
    expect(step).toMatchObject({
      kind: "reveal",
      item: {
        folderId: "f-photos",
        folder: "Fotos",
        item: "Strand Ü.jpg",
        path: "Urlaub 2026/Strand Ü.jpg",
        file: true,
      },
    });
  });

  it("does nothing for a folder the window does not know", () => {
    expect(
      explorerStep(
        { kind: "show", folderId: "gone", path: null, file: false },
        folders(),
        [],
        ALL_TAB,
      ),
    ).toBeNull();
    expect(
      explorerStep({ kind: "versions", folderId: "gone", path: "a" }, folders(), [], ALL_TAB),
    ).toBeNull();
  });
});
