import { describe, expect, it } from "vitest";

import { BackendError } from "../errors";
import type { BackendEvent, PairInput } from "../types";
import { MOCK_CHANGES_PAGE, MOCK_INPUTS, MockBackend, readableClipboard } from "./mockBackend";
import { SCENARIOS, scenarioState } from "./scenarios";

describe("mock scenarios", () => {
  it("each produce a different state", () => {
    const now = Date.now();
    const states = SCENARIOS.map((scenario) => JSON.stringify(scenarioState(scenario.id, now)));
    expect(new Set(states).size).toBe(SCENARIOS.length);
  });

  it("cover every warning kind of the interface", () => {
    const kinds = new Set(
      SCENARIOS.flatMap((scenario) =>
        scenarioState(scenario.id, Date.now()).warnings.map((w) => w.kind),
      ),
    );
    expect([...kinds].sort()).toEqual(
      [
        "conflicts",
        "diskFull",
        "foldersNeedUpdate",
        "foldersUnreadable",
        "generated",
        "generatedExcluded",
        "ignoreChanged",
        "ignoreHeld",
        "incomingDelete",
        "massDelete",
        "missingFolder",
        "names",
        "noRecoveryCode",
        "olderState",
        "quota",
        "quotaFull",
        "recoveryPending",
        "refused",
        "removalReported",
        "removed",
        "removedHeads",
        "renewKey",
        "scopeLocked",
        "serverDisk",
        "serverIdentity",
        "suspect",
        "suspiciousChanges",
        "treeLimit",
        "updateRequired",
      ].sort(),
    );
  });

  it("switch and announce the new state", async () => {
    const mock = new MockBackend();
    const events: BackendEvent[] = [];
    mock.subscribe((event) => events.push(event));
    mock.setScenario("setup");
    expect(events.at(-1)).toMatchObject({ type: "snapshot", snapshot: { setup: "needed" } });
    expect((await mock.getSnapshot()).setup).toBe("needed");
  });
});

describe("mock magic inputs", () => {
  const mock = new MockBackend();

  it("check invite links", async () => {
    expect(await mock.checkInvite(MOCK_INPUTS.invite)).toEqual({
      ok: true,
      value: { host: "drive.example.org", pinned: false },
    });
    expect(await mock.checkInvite(MOCK_INPUTS.invitePinned)).toEqual({
      ok: true,
      value: { host: "drive.example.org", pinned: true },
    });
    expect(await mock.checkInvite(MOCK_INPUTS.inviteDeep)).toEqual({
      ok: true,
      value: { host: "drive.example.org", pinned: false },
    });
    expect(await mock.checkInvite("hello")).toEqual({ ok: false, error: "notALink" });
    expect(await mock.checkInvite("https://a.org/join#used")).toEqual({ ok: false, error: "used" });
    expect(await mock.checkInvite("https://a.org/join#expired")).toEqual({
      ok: false,
      error: "expired",
    });
    expect(await mock.checkInvite("https://a.org/join#offline")).toEqual({
      ok: false,
      error: "unreachable",
    });
    expect(await mock.checkInvite("http://a.org/join#x")).toEqual({ ok: false, error: "insecure" });
    expect(await mock.checkInvite("http://localhost:8080/join#x")).toMatchObject({ ok: true });
  });

  it("check pairing input", async () => {
    const pair = (input: PairInput, name = "Laptop") => mock.startPairing(input, name);
    expect(await pair({ kind: "link", link: "nope" })).toEqual({
      ok: false,
      error: "notALink",
    });
    expect(await pair({ kind: "link", link: "hangar-drive://pair#toomany" })).toEqual({
      ok: false,
      error: "tooMany",
    });
    expect(await pair({ kind: "typed", server: "drive.example.org", code: "abc" })).toEqual({
      ok: false,
      error: "typo",
    });
    expect(
      await pair({
        kind: "typed",
        server: "drive.example.org",
        code: "7KQ2 MX9H TRW8 CZB3 NF6J AQ1V E5",
      }),
    ).toMatchObject({ ok: true, value: { path: "typed" } });
    const link: PairInput = { kind: "link", link: MOCK_INPUTS.pair };
    expect(await pair(link, " Laptop")).toEqual({ ok: false, error: "edgeWhitespace" });
    expect(await pair(link, "")).toEqual({ ok: false, error: "blank" });
    expect(await pair(link)).toMatchObject({ ok: true, value: { path: "link" } });
  });

  it("refuses links with white space, as the engine's parsers do", async () => {
    const spaced = (link: string) => `${link.slice(0, 8)} ${link.slice(8)}`;
    expect(await mock.checkInvite(spaced(MOCK_INPUTS.invite))).toEqual({
      ok: false,
      error: "notALink",
    });
    expect(await mock.inspectLink(`${MOCK_INPUTS.pair}\n`)).toEqual({
      ok: false,
      error: "notALink",
    });
    expect(await mock.startPairing({ kind: "link", link: spaced(MOCK_INPUTS.pair) }, "L")).toEqual({
      ok: false,
      error: "notALink",
    });
    expect(await mock.inspectLink(MOCK_INPUTS.pair)).toMatchObject({ ok: true });
  });

  it("check recovery codes", async () => {
    const code = "D7KQ M2XP 9H4T RW8C ZB3N F6JA Q1VE K5SY";
    const sheet = MOCK_INPUTS.recoverLink;
    const recover = (link: string, typed: string, name = "Laptop") =>
      mock.recoverAccount(link, typed, name);
    expect(await recover(sheet, code)).toEqual({ ok: true, value: null });
    expect(await recover(sheet, "D7KQ")).toEqual({ ok: false, error: "typo" });
    expect(await recover(sheet, `H${code.slice(1)}`)).toEqual({ ok: false, error: "otherApp" });
    expect(await recover(sheet, `0000${code.slice(4)}`)).toEqual({ ok: false, error: "unknown" });
    expect(await recover(sheet, `1111${code.slice(4)}`)).toEqual({ ok: false, error: "used" });
    expect(await recover("drive.example.org", code)).toEqual({ ok: false, error: "unknown" });
    expect(await recover("hangar-drive://recover#foreign", code)).toEqual({
      ok: false,
      error: "wrongSheet",
    });
    expect(await recover("hangar-drive://recover#offline", code)).toEqual({
      ok: false,
      error: "unreachable",
    });
    expect(await recover(sheet, code, " Laptop")).toEqual({ ok: false, error: "edgeWhitespace" });
  });

  it.each(["renewKeyNotSaved", "renewKeyServerChanged"] as const)(
    "keep %s until a new key is confirmed",
    async (scenario) => {
      const backend = new MockBackend({ scenario });
      await expect(backend.dismissSuspect("renewKey")).rejects.toMatchObject({
        code: "unexpected",
      });
      expect((await backend.getSnapshot()).warnings).toHaveLength(1);
      const code = await backend.renewRecoveryCode();
      await backend.confirmRecoveryGroup(code.groups[code.checkGroup - 1] ?? "");
      expect((await backend.getSnapshot()).warnings).toEqual([]);
    },
  );

  it("recover with the address and the key alone", async () => {
    const code = "D7KQ M2XP 9H4T RW8C ZB3N F6JA Q1VE K5SY";
    const server = MOCK_INPUTS.recoverServer;
    const recover = (host: string, typed = code, name = "Laptop") =>
      mock.recoverWithKey(host, typed, name);
    expect(await recover(server)).toEqual({ ok: true, value: { verified: true } });
    expect(await recover(`https://${server}/`)).toMatchObject({ ok: true });
    // An older key cannot tell whether the server is the right one.
    expect(await recover(server, `5555${code.slice(4)}`)).toEqual({
      ok: true,
      value: { verified: false },
    });
    for (const [host, error] of [
      ["server", "badAddress"],
      ["http://drive.example.org", "insecure"],
      ["insecure.example.org", "insecure"],
      ["offline.example.org", "unreachable"],
      ["old.example.org", "serverTooOld"],
      ["own.example.org", "needsFile"],
      ["moved.example.org", "wrongSheet"],
    ] as const)
      expect(await recover(host)).toEqual({ ok: false, error });
    expect(await recover(server, "D7KQ")).toEqual({ ok: false, error: "typo" });
    expect(await recover(server, `1111${code.slice(4)}`)).toEqual({ ok: false, error: "used" });
    expect(await recover(server, code, "")).toEqual({ ok: false, error: "blank" });
  });

  // As the engine: nameless devices before the join, the account only after the last step,
  // which can also end the recovery.
  it("join a recovered device only in its last step", async () => {
    const fresh = new MockBackend({ scenario: "setup" });
    const code = "D7KQ M2XP 9H4T RW8C ZB3N F6JA Q1VE K5SY";
    expect(await fresh.recoverAccount(MOCK_INPUTS.recoverLink, code, "Neu")).toMatchObject({
      ok: true,
    });
    const devices = await fresh.recoveryDevices();
    expect(devices.length).toBeGreaterThan(0);
    expect(devices.every((device) => device.name === "" && device.added > 0)).toBe(true);
    expect((await fresh.getSnapshot()).setup).toBe("needed");
    const done = await fresh.finishRecoveryCleanup([]);
    expect(done.ok && done.value !== null).toBe(true);
    expect((await fresh.getSnapshot()).setup).toBe("done");

    const ended = new MockBackend({ scenario: "setup" });
    await ended.recoverAccount(MOCK_INPUTS.recoverLink, `2222${code.slice(4)}`, "Neu");
    expect(await ended.finishRecoveryCleanup([])).toEqual({ ok: false, error: "used" });
    expect((await ended.getSnapshot()).setup).toBe("needed");
    // Nothing waits any more: the engine refuses, and the recovery starts again.
    await expect(ended.finishRecoveryCleanup([])).rejects.toMatchObject({ code: "unexpected" });

    const offline = new MockBackend({ scenario: "setup" });
    await offline.recoverAccount(MOCK_INPUTS.recoverLink, `3333${code.slice(4)}`, "Neu");
    expect(await offline.finishRecoveryCleanup([])).toEqual({ ok: false, error: "unreachable" });
    expect((await offline.finishRecoveryCleanup([])).ok).toBe(true);

    const changed = new MockBackend({ scenario: "setup" });
    await changed.recoverAccount(MOCK_INPUTS.recoverLink, `4444${code.slice(4)}`, "Neu");
    const before = (await changed.recoveryDevices()).length;
    expect(await changed.finishRecoveryCleanup([])).toEqual({ ok: false, error: "listChanged" });
    expect(await changed.recoveryDevices()).toHaveLength(before + 1);
    expect((await changed.finishRecoveryCleanup([])).ok).toBe(true);
  });

  it("read links offline", async () => {
    expect(await mock.inspectLink(MOCK_INPUTS.pair)).toEqual({
      ok: true,
      value: {
        kind: "pair",
        host: "drive.example.org",
        account: "3f9a12c08b7e44d1a0b2c3d4e5f60718",
        pinned: false,
      },
    });
    expect(await mock.inspectLink(MOCK_INPUTS.pairIdn)).toMatchObject({
      ok: true,
      value: { host: "xn--drve-6pa.example.org" },
    });
    expect(await mock.inspectLink(MOCK_INPUTS.pairPinned)).toMatchObject({
      value: { pinned: true },
    });
    expect(await mock.inspectLink(MOCK_INPUTS.recoverLink)).toMatchObject({
      value: { kind: "recover" },
    });
    expect(await mock.inspectLink("hangar-drive://pair#damaged")).toEqual({
      ok: false,
      error: "damaged",
    });
    expect(await mock.inspectLink("hello")).toEqual({ ok: false, error: "notALink" });
  });

  it("hold a start link until the window listens", async () => {
    const early = new MockBackend({ scenario: "deepLinkPair" });
    const events: BackendEvent[] = [];
    early.subscribe((event) => events.push(event));
    await Promise.resolve();
    expect(events).toEqual([{ type: "openLink", link: MOCK_INPUTS.pair }]);
  });

  it("take in changes of a removed device and name the state before them", async () => {
    const heads = new MockBackend({ scenario: "removedHeads" });
    expect(await heads.acceptRemovedHeads("f-photos")).toEqual({
      kind: "accepted",
      count: 1,
      beforeEntryId: "t3",
    });
    const snapshot = await heads.getSnapshot();
    expect(snapshot.warnings).toEqual([]);
    expect(snapshot.folders.find((folder) => folder.id === "f-photos")?.status).toEqual({
      kind: "upToDate",
    });
  });
});

describe("mock controls", () => {
  it("decide the outcome of the next folder pick and restore", async () => {
    const mock = new MockBackend();
    mock.controls.pick = "network";
    expect(await mock.pickFolder({ kind: "new" })).toEqual({
      kind: "refused",
      reason: "network",
      folder: null,
    });
    mock.controls.pick = "nested";
    expect(await mock.pickFolder({ kind: "new" })).toMatchObject({
      reason: "nested",
      folder: "Hangar Drive",
    });
    mock.controls.restore = "waitBudget";
    expect(await mock.resetFolder("f-main", "t1")).toMatchObject({ kind: "waitBudget" });
  });

  it("fail the next call on request", async () => {
    const mock = new MockBackend();
    mock.controls.failNext = "notImplemented";
    await expect(mock.getSettings()).rejects.toBeInstanceOf(BackendError);
    await expect(mock.getSettings()).resolves.toMatchObject({ autostart: true });
  });

  it("create a recovery code that starts with D and checks one group", async () => {
    const mock = new MockBackend({ random: () => 0.5 });
    const result = await mock.beginAccount(MOCK_INPUTS.invite, "Laptop");
    if (!result.ok) throw new Error("expected a code");
    expect(result.value.groups).toHaveLength(8);
    expect(result.value.groups[0]?.startsWith("D")).toBe(true);
    expect(result.value.checkGroup).toBeGreaterThan(1);
    const group = result.value.groups[result.value.checkGroup - 1] ?? "";
    expect(await mock.confirmRecoveryGroup("WRONG")).toBe("wrong");
    expect(await mock.confirmRecoveryGroup(group.toLowerCase())).toBe("confirmed");
  });

  it("finish the setup into a state with one folder", async () => {
    const mock = new MockBackend({ scenario: "setup" });
    const place = await mock.defaultFolderPlace();
    await mock.finishSetup(place.token);
    const snapshot = await mock.getSnapshot();
    expect(snapshot.setup).toBe("done");
    expect(snapshot.folders.map((folder) => folder.name)).toEqual(["Hangar Drive"]);
  });
});

describe("places by token (security review L2)", () => {
  it("names every place with a token and takes nothing else", async () => {
    const mock = new MockBackend();
    const picked = await mock.pickFolder({ kind: "new" });
    if (picked.kind !== "picked") throw new Error("expected a place");
    expect(picked.token).not.toBe("");
    await expect(mock.countLocalFiles(picked.path)).rejects.toBeInstanceOf(BackendError);
    await expect(mock.addFolder("C:\\Users\\Alex\\Projekte 2027")).rejects.toBeInstanceOf(
      BackendError,
    );
    await mock.addFolder(picked.token);
    expect((await mock.getSnapshot()).folders.map((folder) => folder.path)).toContain(picked.path);
    // A token names one place once.
    await expect(mock.addFolder(picked.token)).rejects.toBeInstanceOf(BackendError);
  });

  it("adds only a folder picked as a new folder", async () => {
    const mock = new MockBackend();
    const setup = await mock.pickFolder({ kind: "setup" });
    const account = await mock.pickFolder({ kind: "account", folderId: "f-photos" });
    const proposed = await mock.defaultFolderPlace();
    if (setup.kind !== "picked" || account.kind !== "picked") throw new Error("expected places");
    for (const token of [setup.token, account.token, proposed.token]) {
      await expect(mock.addFolder(token)).rejects.toBeInstanceOf(BackendError);
    }
  });

  it("proposes account folders with a token each and joins by token", async () => {
    const mock = new MockBackend({ scenario: "setup" });
    const { folders } = await mock.listAccountFolders();
    expect(folders.every((folder) => folder.proposedToken !== "")).toBe(true);
    const first = folders[0];
    if (!first) throw new Error("expected a folder");
    await mock.joinFolders([{ folderId: first.id, token: first.proposedToken }]);
    expect((await mock.getSnapshot()).folders.map((folder) => folder.path)).toEqual([
      first.proposedPath,
    ]);
  });

  it("gives an empty token for a found folder, which has moved already", async () => {
    const mock = new MockBackend({ scenario: "missingFolder" });
    const result = await mock.findMissingFolder("f-photos");
    expect(result).toMatchObject({ kind: "picked", token: "" });
  });
});

describe("native confirmations, updates and the clipboard", () => {
  it("keep the folder and decline the device on a native no", async () => {
    const mock = new MockBackend();
    mock.controls.nativeConfirm = "no";
    expect(await mock.deleteFolderEverywhere("f-photos")).toBe("kept");
    expect((await mock.getSnapshot()).folders.map((folder) => folder.id)).toContain("f-photos");
    const offer = await mock.createPairingOffer();
    expect(await mock.answerPairRequest(offer.id, true)).toBe("declined");
    mock.controls.nativeConfirm = "yes";
    expect(await mock.deleteFolderEverywhere("f-photos")).toBe("deleted");
  });

  it("report whether updates are on and refuse to update while they are off", async () => {
    const mock = new MockBackend();
    expect((await mock.getAbout()).updates).toBe(true);
    expect(await mock.checkUpdate()).toEqual({ kind: "available", version: "0.2.0" });
    const progress: (number | null)[] = [];
    mock.subscribe((event) => {
      if (event.type === "updateProgress") progress.push(event.percent);
    });
    expect(await mock.installUpdate()).toEqual({ kind: "installed", version: "0.2.0" });
    expect(progress).toEqual([null, 30, 70, 100]);
    mock.controls.update = "upToDate";
    expect(await mock.checkUpdate()).toEqual({ kind: "upToDate" });
    const off = new MockBackend({ scenario: "updateOff" });
    expect((await off.getAbout()).updates).toBe(false);
    await expect(off.installUpdate()).rejects.toMatchObject({ code: "updatesOff" });
    await expect(off.checkUpdate()).rejects.toMatchObject({ code: "updatesOff" });
  });

  it("let only links and codes of the app through, like the shell", () => {
    expect(readableClipboard(MOCK_INPUTS.invite)).toBe(MOCK_INPUTS.invite);
    expect(readableClipboard(` ${MOCK_INPUTS.pair}\n`)).toBe(MOCK_INPUTS.pair);
    expect(readableClipboard("D7KQ M2XP 9H4T RW8C ZB3N F6JA Q1VE K5SY")).not.toBe("");
    expect(readableClipboard("Einkaufsliste: Milch, Brot")).toBe("");
    expect(readableClipboard("nope")).toBe("");
    expect(readableClipboard("")).toBe("");
  });

  it("take a whole invite out of a mail's text and only exact codes, like the shell", () => {
    const invite = "https://example.org/drive/join#k7Qm2xR9k7Qm2xR9k7Qm2x";
    expect(readableClipboard(`Hier ist dein Link: ${invite}. Viele Grüße`)).toBe(invite);
    expect(readableClipboard(MOCK_INPUTS.inviteDeep)).toBe(MOCK_INPUTS.inviteDeep);
    expect(readableClipboard("D7KQ-M2XP-9H4T-RW8C-ZB3N-F6JA-Q1VE-K5SY")).not.toBe("");
    expect(readableClipboard("D7KQ M2XP 9H4T")).toBe("");
    expect(readableClipboard("Termin 2026 12 17")).toBe("");
  });

  it("reset this device into the setup", async () => {
    const mock = new MockBackend();
    await mock.resetDevice();
    expect((await mock.getSnapshot()).setup).toBe("needed");
  });
});

describe("mock transfer hold", () => {
  it("names why large files wait and lets them go on sync now", async () => {
    const mock = new MockBackend({ scenario: "metered" });
    expect((await mock.getSnapshot()).sync).toMatchObject({
      waitingMetered: 3,
      waitingReason: "meteredNetwork",
    });
    mock.setTransferHold("energySaver", 2);
    expect((await mock.getSnapshot()).sync).toMatchObject({
      waitingMetered: 2,
      waitingReason: "energySaver",
    });
    await mock.syncNow();
    expect((await mock.getSnapshot()).sync).toMatchObject({
      waitingMetered: 0,
      waitingReason: null,
    });
    mock.setTransferHold(null);
    expect((await mock.getSnapshot()).sync.waitingReason).toBeNull();
  });

  it("has a scenario for the energy saver", async () => {
    const mock = new MockBackend({ scenario: "energySaver" });
    expect((await mock.getSnapshot()).sync.waitingReason).toBe("energySaver");
  });
});

describe("mock last seen", () => {
  it("lists the devices not seen for long, never this one", async () => {
    const mock = new MockBackend();
    const list = await mock.listDevices();
    expect(list.notSeenDays).toBe(30);
    expect(list.notSeenForLong).toEqual(["d-old"]);
  });
});

describe("mock recovery reminder", () => {
  it("is quiet by default, due in its scenarios and ends on confirming", async () => {
    expect(await new MockBackend().getRecoveryReminder()).toEqual({ due: false, reason: null });
    const old = new MockBackend({ scenario: "recoveryOldSheet" });
    expect(await old.getRecoveryReminder()).toEqual({ due: true, reason: "oldSheet" });
    const periodic = new MockBackend({ scenario: "recoveryPeriodic" });
    expect(await periodic.getRecoveryReminder()).toEqual({ due: true, reason: "periodic" });
    await periodic.confirmRecoveryReminder();
    expect(await periodic.getRecoveryReminder()).toEqual({ due: false, reason: null });
    expect(periodic.calls).toContain("confirmRecoveryReminder");
  });

  it("pages the recent changes and drops the restore of a file that came back", async () => {
    const mock = new MockBackend();
    const first = await mock.getChanges("f-main", null);
    expect(first.entries).toHaveLength(MOCK_CHANGES_PAGE);
    expect(first.next).toBe(String(MOCK_CHANGES_PAGE));
    const second = await mock.getChanges("f-main", first.next);
    expect(second.next).toBeNull();
    expect(new Set([...first.entries, ...second.entries].map((e) => e.id)).size).toBe(8);
    const deleted = first.entries.find((e) => e.trashId !== null);
    await mock.restoreTrash("f-main", [deleted?.trashId ?? ""]);
    const again = await mock.getChanges("f-main", null);
    expect(again.entries.find((e) => e.id === deleted?.id)?.trashId).toBeNull();
    await expect(mock.getChanges("f-main", "nonsense")).rejects.toMatchObject({
      code: "unexpected",
    });
  });

  it("ends once a renewed code is confirmed", async () => {
    const mock = new MockBackend({ scenario: "recoveryOldSheet" });
    const code = await mock.renewRecoveryCode();
    expect(await mock.confirmRecoveryGroup(code.groups[code.checkGroup - 1] ?? "")).toBe(
      "confirmed",
    );
    expect(await mock.getRecoveryReminder()).toEqual({ due: false, reason: null });
  });
});
