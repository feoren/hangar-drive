// @vitest-environment happy-dom

// The hook behind the recovery sheet reminder (UX 10.3): when it asks the engine, and that a
// confirmation is never undone by an answer asked for before it.

import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, describe, expect, it, vi } from "vitest";

import { MockBackend } from "../backend/mock/mockBackend";
import type { RecoveryReminder } from "../backend/types";
import { flush } from "../test/harness";
import { BackendContext } from "../ui/backendContext";
import { useRecoveryReminder } from "./recoveryReminder";

const DUE: RecoveryReminder = { due: true, reason: "periodic" };

let root: Root | null = null;

/** Shows the hook's answer as text; pressing it confirms. */
function Probe({ dialogOpen }: { readonly dialogOpen: boolean }) {
  const { reminder, confirm } = useRecoveryReminder(dialogOpen);
  return (
    <button type="button" onClick={() => void confirm()}>
      {JSON.stringify(reminder)}
    </button>
  );
}

function shown(): unknown {
  return JSON.parse(document.querySelector("button")?.textContent ?? "null");
}

async function confirm(): Promise<void> {
  await act(async () => {
    document.querySelector("button")?.click();
    await Promise.resolve();
  });
  await flush();
}

async function show(backend: MockBackend, dialogOpen: boolean): Promise<void> {
  if (!root) {
    const host = document.createElement("div");
    document.body.append(host);
    root = createRoot(host);
  }
  const current = root;
  await act(async () => {
    current.render(
      <BackendContext.Provider value={backend}>
        <Probe dialogOpen={dialogOpen} />
      </BackendContext.Provider>,
    );
    await Promise.resolve();
  });
  await flush();
}

function asked(backend: MockBackend): number {
  return backend.calls.filter((call) => call === "getRecoveryReminder").length;
}

afterEach(() => {
  const current = root;
  if (current) {
    act(() => {
      current.unmount();
    });
  }
  root = null;
  document.body.replaceChildren();
  vi.useRealTimers();
});

describe("recovery sheet reminder hook (UX 10.3)", () => {
  it("asks at the start, not under an open dialog, and again once the dialog closed", async () => {
    const backend = new MockBackend({ scenario: "recoveryPeriodic" });
    backend.calls.length = 0;
    await show(backend, false);
    expect(asked(backend)).toBe(1);
    expect(shown()).toEqual(DUE);

    await show(backend, true);
    expect(asked(backend)).toBe(1);
    await show(backend, false);
    expect(asked(backend)).toBe(2);
  });

  it("asks again when the day changes, for a window that stays open for weeks", async () => {
    vi.useFakeTimers({ toFake: ["setInterval", "clearInterval", "setTimeout", "Date"] });
    vi.setSystemTime(new Date(Date.UTC(2026, 10, 26, 23, 50)));
    const backend = new MockBackend({ scenario: "recoveryPeriodic" });
    backend.calls.length = 0;
    await show(backend, false);
    expect(asked(backend)).toBe(1);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(5 * 60 * 1000);
    });
    expect(asked(backend)).toBe(1);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(10 * 60 * 1000);
    });
    await flush();
    expect(asked(backend)).toBe(2);
  });

  it("keeps a confirmation when an answer asked for before it arrives late", async () => {
    const backend = new MockBackend({ scenario: "recoveryPeriodic" });
    await show(backend, false);
    expect(shown()).toEqual(DUE);

    let answer: (value: RecoveryReminder) => void = () => undefined;
    vi.spyOn(backend, "getRecoveryReminder").mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          answer = resolve;
        }),
    );
    // A dialog closes: a new question goes out and has no answer yet.
    await show(backend, true);
    await show(backend, false);
    await confirm();
    expect(shown()).toEqual({ due: false, reason: null });
    await act(async () => {
      answer(DUE);
      await Promise.resolve();
    });
    expect(shown()).toEqual({ due: false, reason: null });
  });
});
