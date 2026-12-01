// @vitest-environment happy-dom

// The intents over the snapshot (ui/intents.ts): what they change, when the snapshot takes over,
// and that nothing stays laid over it for long once the command answered.

import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, describe, expect, it, vi } from "vitest";

import { MockBackend } from "../backend/mock/mockBackend";
import type { ScenarioId } from "../backend/mock/scenarios";
import type { Snapshot } from "../backend/types";
import {
  applyIntent,
  intentKey,
  reached,
  SETTLE_MS,
  useIntentLayer,
  withIntents,
  type Intent,
  type Intents,
} from "./intents";

Reflect.set(globalThis, "IS_REACT_ACT_ENVIRONMENT", true);

async function snapshotOf(scenario: ScenarioId): Promise<Snapshot> {
  const mock = new MockBackend({ scenario });
  const snapshot = await mock.getSnapshot();
  mock.dispose();
  return snapshot;
}

function statusOf(snapshot: Snapshot, folderId: string): string | undefined {
  return snapshot.folders.find((folder) => folder.id === folderId)?.status.kind;
}

/** What a folder's row shows: a pause or resume under way, else its status. */
function shownOf(snapshot: Snapshot, folderId: string): string | undefined {
  const folder = snapshot.folders.find((item) => item.id === folderId);
  return folder?.changing ?? folder?.status.kind;
}

const PAUSE_PHOTOS: Intent = { kind: "folder", folderId: "f-photos", paused: true };

describe("intents over the snapshot", () => {
  it("shows a pause of syncing as under way until the command answered", async () => {
    const running = await snapshotOf("upToDate");
    const asked = applyIntent(running, { kind: "pause", until: 5 }, false);
    expect(asked.sync.changing).toBe("pausing");
    expect(asked.sync.pause, "no protection claimed before the engine confirmed it").toBeNull();
    const paused = applyIntent(running, { kind: "pause", until: 5 }, true);
    expect(paused.sync.pause).toEqual({ until: 5 });
    expect(paused.sync.changing).toBeUndefined();
    expect(reached(paused, { kind: "pause", until: null })).toBe(true);
    const resuming = applyIntent(paused, { kind: "resume" }, false);
    expect(resuming.sync.changing).toBe("resuming");
    expect(resuming.sync.pause).toEqual({ until: 5 });
    expect(applyIntent(paused, { kind: "resume" }, true).sync.pause).toBeNull();
    // Only the global pause: the engine keeps a folder's own pause when syncing resumes.
    const both = await snapshotOf("paused");
    const resumed = applyIntent(both, { kind: "resume" }, true);
    expect(resumed.folders.map((folder) => folder.status.kind)).toEqual(
      both.folders.map((folder) => folder.status.kind),
    );
  });

  it("pauses one folder, never claims a resumed one up to date, leaves a stopped one", async () => {
    const running = await snapshotOf("upToDate");
    expect(shownOf(applyIntent(running, PAUSE_PHOTOS, false), "f-photos")).toBe("pausing");
    const paused = applyIntent(running, PAUSE_PHOTOS, true);
    expect(statusOf(paused, "f-photos")).toBe("paused");
    expect(paused.folders.filter((folder) => folder.status.kind === "paused")).toHaveLength(1);
    for (const answered of [false, true]) {
      const resumed = applyIntent(paused, { ...PAUSE_PHOTOS, paused: false }, answered);
      expect(shownOf(resumed, "f-photos")).toBe("resuming");
      expect(statusOf(resumed, "f-photos")).not.toBe("upToDate");
    }
    const stopped = await snapshotOf("missingFolder");
    expect(applyIntent(stopped, PAUSE_PHOTOS, false)).toBe(stopped);
  });

  it("hides a banner", async () => {
    const suspect = await snapshotOf("suspect");
    const id = suspect.warnings[0]?.id ?? "";
    const hidden = applyIntent(suspect, { kind: "warningGone", warningId: id }, false);
    expect(hidden.warnings).toHaveLength(0);
    expect(reached(hidden, { kind: "warningGone", warningId: id })).toBe(true);
  });

  it("keeps the same snapshot where nothing changes", async () => {
    const running = await snapshotOf("upToDate");
    expect(applyIntent(running, { kind: "resume" }, false)).toBe(running);
    expect(withIntents(running, [])).toBe(running);
  });

  it("lets a live snapshot from before the answer not take an intent back", async () => {
    const before = await snapshotOf("upToDate");
    const asked = [{ id: 1, intent: PAUSE_PHOTOS, answered: false }];
    expect(shownOf(withIntents(before, asked), "f-photos")).toBe("pausing");
    // Answered, but the snapshot still shows the state from before: the intent still shows.
    const answered = [{ id: 1, intent: PAUSE_PHOTOS, answered: true }];
    expect(shownOf(withIntents(before, answered), "f-photos")).toBe("paused");
    // Answered and shown by the snapshot: the snapshot speaks for itself.
    const after = applyIntent(before, PAUSE_PHOTOS, true);
    expect(withIntents(after, answered)).toBe(after);
  });

  it("gives intents about the same thing the same key", () => {
    expect(intentKey({ kind: "pause", until: null })).toBe(intentKey({ kind: "resume" }));
    expect(intentKey(PAUSE_PHOTOS)).toBe(intentKey({ ...PAUSE_PHOTOS, paused: false }));
    expect(intentKey(PAUSE_PHOTOS)).not.toBe(
      intentKey({ kind: "folder", folderId: "f-main", paused: true }),
    );
  });
});

describe("intent layer", () => {
  let root: Root | null = null;
  let layer: { snapshot: Snapshot | null; intents: Intents } | null = null;

  function Probe({ raw }: { readonly raw: Snapshot }) {
    layer = useIntentLayer(raw);
    return null;
  }

  async function show(raw: Snapshot): Promise<void> {
    if (!root) {
      const host = document.createElement("div");
      document.body.append(host);
      root = createRoot(host);
    }
    const current = root;
    await act(async () => {
      current.render(<Probe raw={raw} />);
      await Promise.resolve();
    });
  }

  function shownStatus(): string | undefined {
    return layer?.snapshot ? shownOf(layer.snapshot, "f-photos") : undefined;
  }

  afterEach(() => {
    const current = root;
    if (current) {
      act(() => {
        current.unmount();
      });
    }
    root = null;
    layer = null;
    document.body.replaceChildren();
    vi.useRealTimers();
  });

  it("ends an answered intent after a short while when no snapshot shows it", async () => {
    vi.useFakeTimers();
    const raw = await snapshotOf("upToDate");
    await show(raw);
    let answer: () => void = () => undefined;
    let done: Promise<void> = Promise.resolve();
    await act(async () => {
      done =
        layer?.intents.run(
          PAUSE_PHOTOS,
          () =>
            new Promise<void>((resolve) => {
              answer = resolve;
            }),
        ) ?? Promise.resolve();
      await Promise.resolve();
    });
    expect(shownStatus()).toBe("pausing");
    await act(async () => {
      answer();
      await done;
    });
    expect(shownStatus()).toBe("paused");
    await act(async () => {
      await vi.advanceTimersByTimeAsync(SETTLE_MS);
    });
    expect(shownStatus()).not.toBe("paused");
  });

  it("takes an intent back at once when its command fails, and a newer one replaces it", async () => {
    const raw = await snapshotOf("upToDate");
    await show(raw);
    let fail: (error: Error) => void = () => undefined;
    let first: Promise<void> = Promise.resolve();
    await act(async () => {
      first =
        layer?.intents.run(
          PAUSE_PHOTOS,
          () =>
            new Promise<void>((_resolve, reject) => {
              fail = reject;
            }),
        ) ?? Promise.resolve();
      await Promise.resolve();
    });
    expect(shownStatus()).toBe("pausing");
    await act(async () => {
      fail(new Error("refused"));
      await first.catch(() => undefined);
    });
    expect(shownStatus()).toBe("upToDate");
    await expect(first).rejects.toThrow("refused");
  });

  it("takes an intent back when the result says nothing changed", async () => {
    const raw = await snapshotOf("upToDate");
    await show(raw);
    await act(async () => {
      await layer?.intents.run(
        PAUSE_PHOTOS,
        () => Promise.resolve("full"),
        (r) => r !== "full",
      );
    });
    expect(shownStatus()).toBe("upToDate");
  });
});
