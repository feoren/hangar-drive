import { describe, expect, it, vi } from "vitest";

import { MockBackend } from "../mock/mockBackend";
import { BackendError } from "../errors";
import type { BackendEvent, TrafficSample } from "../types";
import { backendChoice, insideTauri } from "../index";
import {
  codeOf,
  commandName,
  EVENT_CHANNEL,
  isMissingCommand,
  TRAFFIC_CHANNEL,
  TauriBackend,
  type Invoke,
  type Listen,
} from "./tauriBackend";

function backendWith(answers: Record<string, unknown>, listen?: Listen) {
  const calls: { command: string; args: Record<string, unknown> | undefined }[] = [];
  const invoke: Invoke = (command, args) => {
    calls.push({ command, args });
    if (!(command in answers)) return Promise.reject(new Error(`command ${command} not found`));
    return Promise.resolve(answers[command]);
  };
  const noListen: Listen = () => Promise.resolve(() => undefined);
  return { backend: new TauriBackend(invoke, listen ?? noListen), calls };
}

describe("tauri backend", () => {
  it("names commands in snake_case", () => {
    expect(commandName("getSnapshot")).toBe("get_snapshot");
    expect(commandName("confirmRecoveryGroup")).toBe("confirm_recovery_group");
  });

  it("recognizes a command that does not exist yet", () => {
    expect(isMissingCommand("command get_snapshot not found", "get_snapshot")).toBe(true);
    expect(isMissingCommand(new Error("Command get_snapshot not found"), "get_snapshot")).toBe(
      true,
    );
    expect(isMissingCommand("disk full", "get_snapshot")).toBe(false);
  });

  it("reports a missing command as notImplemented, naming the command once", async () => {
    const warn = vi.spyOn(console, "warn").mockImplementation(() => undefined);
    const { backend } = backendWith({});
    const first = await backend.getSettings().catch((error: unknown) => error);
    expect(first).toBeInstanceOf(BackendError);
    expect(first).toMatchObject({ code: "notImplemented", command: "get_settings" });
    await backend.getSettings().catch(() => undefined);
    expect(warn).toHaveBeenCalledTimes(1);
    warn.mockRestore();
  });

  it("checks answers and refuses a wrong shape", async () => {
    const { backend } = backendWith({ get_settings: { autostart: "yes", language: "de" } });
    await expect(backend.getSettings()).rejects.toMatchObject({ code: "badResponse" });
    const good = backendWith({ get_settings: { autostart: true, language: "system" } });
    await expect(good.backend.getSettings()).resolves.toEqual({
      autostart: true,
      language: "system",
      folderView: "list",
      showTraffic: true,
      folderGroups: [],
      // A shell from before the update setting looks for updates on its own.
      autoUpdateCheck: true,
      // A shell from before that setting excludes generated folders without a question.
      autoExcludeGenerated: true,
    });
    const grid = backendWith({
      get_settings: { autostart: true, language: "system", folderView: "grid" },
    });
    await expect(grid.backend.getSettings()).resolves.toMatchObject({ folderView: "grid" });
    const wrong = backendWith({
      get_settings: { autostart: true, language: "system", folderView: "tiles" },
    });
    await expect(wrong.backend.getSettings()).rejects.toMatchObject({ code: "badResponse" });
    const hidden = backendWith({
      get_settings: { autostart: true, language: "system", showTraffic: false },
    });
    await expect(hidden.backend.getSettings()).resolves.toMatchObject({ showTraffic: false });
    const odd = backendWith({
      get_settings: { autostart: true, language: "system", showTraffic: "no" },
    });
    await expect(odd.backend.getSettings()).rejects.toMatchObject({ code: "badResponse" });
    const grouped = backendWith({
      get_settings: {
        autostart: true,
        language: "system",
        folderGroups: [{ id: "g1", name: "Arbeit", folders: ["f-main"] }],
      },
    });
    await expect(grouped.backend.getSettings()).resolves.toMatchObject({
      folderGroups: [{ id: "g1", name: "Arbeit", folders: ["f-main"] }],
    });
  });

  it("decodes a full snapshot from the mock unchanged", async () => {
    const snapshot = await new MockBackend({ scenario: "many" }).getSnapshot();
    const { backend } = backendWith({ get_snapshot: JSON.parse(JSON.stringify(snapshot)) });
    await expect(backend.getSnapshot()).resolves.toEqual(snapshot);
    // The engine's states of the overall security review (H2, M2, M3) decode too, so a snapshot
    // with one of them does not break the window.
    for (const scenario of ["removalReported", "treeLimit"] as const) {
      const state = await new MockBackend({ scenario }).getSnapshot();
      const bridge = backendWith({ get_snapshot: JSON.parse(JSON.stringify(state)) });
      await expect(bridge.backend.getSnapshot()).resolves.toEqual(state);
    }
  });

  it("decodes the generated directories and sends exactly the answered entries", async () => {
    const state = await new MockBackend({ scenario: "generated" }).getSnapshot();
    const bridge = backendWith({ get_snapshot: JSON.parse(JSON.stringify(state)) });
    await expect(bridge.backend.getSnapshot()).resolves.toEqual(state);
    const list = [{ id: "x-1", path: "web/node_modules", kind: "nodeModules", files: null }];
    const counted = [
      { id: "g-1", files: 1234 },
      { id: "g-2", files: null },
    ];
    const { backend, calls } = backendWith({
      list_exclusions: list,
      count_generated: counted,
      answer_generated: { kind: "done", count: 2 },
      include_excluded: 3,
    });
    await expect(backend.listExclusions("f-main")).resolves.toEqual(list);
    await expect(backend.countGenerated("f-main")).resolves.toEqual(counted);
    await expect(backend.answerGenerated("f-main", ["g-1", "g-2"], true)).resolves.toEqual({
      kind: "done",
      count: 2,
    });
    // No question: the answer is how many entries both sides hold there.
    await expect(backend.includeExcluded("f-main", "x-1")).resolves.toBe(3);
    expect(calls).toEqual([
      { command: "list_exclusions", args: { folderId: "f-main" } },
      { command: "count_generated", args: { folderId: "f-main" } },
      {
        command: "answer_generated",
        args: { folderId: "f-main", entryIds: ["g-1", "g-2"], exclude: true },
      },
      { command: "include_excluded", args: { folderId: "f-main", entryId: "x-1" } },
    ]);
    // A kind this window does not know is no exclusion it could show.
    const odd = backendWith({
      list_exclusions: [{ ...list[0], kind: "build" }],
      count_generated: [{ id: "g-1", files: "many" }],
      answer_generated: { kind: "partly" },
    });
    await expect(odd.backend.listExclusions("f-main")).rejects.toMatchObject({
      code: "badResponse",
    });
    await expect(odd.backend.countGenerated("f-main")).rejects.toMatchObject({
      code: "badResponse",
    });
    await expect(odd.backend.answerGenerated("f-main", [], true)).rejects.toMatchObject({
      code: "badResponse",
    });
    const full = backendWith({ answer_generated: { kind: "full" } });
    await expect(full.backend.answerGenerated("f-main", ["g-1"], true)).resolves.toEqual({
      kind: "full",
    });
  });

  it("decodes the storage overview with and without the server's numbers", async () => {
    for (const scenario of ["upToDate", "storageOffline", "storageBusy"] as const) {
      const overview = await new MockBackend({ scenario }).getStorageOverview();
      const { backend, calls } = backendWith({
        get_storage_overview: JSON.parse(JSON.stringify(overview)),
      });
      await expect(backend.getStorageOverview()).resolves.toEqual(overview);
      expect(calls).toEqual([{ command: "get_storage_overview", args: {} }]);
    }
    const busy = await new MockBackend({ scenario: "storageBusy" }).getStorageOverview();
    expect(busy.reach).toBe("busy");
    expect(busy.server).toBeNull();
    const overview = await new MockBackend().getStorageOverview();
    const odd = backendWith({
      get_storage_overview: {
        ...overview,
        folders: [{ ...overview.folders[0], place: "somewhere" }],
      },
    });
    await expect(odd.backend.getStorageOverview()).rejects.toMatchObject({ code: "badResponse" });
  });

  it("sends the cursor of the recent changes and decodes their page", async () => {
    const page = await new MockBackend().getChanges("f-main", null);
    const { backend, calls } = backendWith({ get_changes: JSON.parse(JSON.stringify(page)) });
    await expect(backend.getChanges("f-main", "ab:3")).resolves.toEqual(page);
    expect(calls).toEqual([
      { command: "get_changes", args: { folderId: "f-main", cursor: "ab:3" } },
    ]);
    const odd = backendWith({
      get_changes: { ...page, entries: [{ ...page.entries[0], change: "touched" }] },
    });
    await expect(odd.backend.getChanges("f-main", null)).rejects.toMatchObject({
      code: "badResponse",
    });
  });

  // Security review "recovery" H1 and L1: both recovery banners come through exactly as the
  // engine writes them (serde tag "kind", camelCase).
  it("decodes the two recovery warnings", async () => {
    for (const scenario of [
      "noRecoveryCode",
      "renewKeyNotSaved",
      "renewKeyServerChanged",
      "recoveryPending",
      "foldersUnreadable",
      "folderListUnreadable",
    ] as const) {
      const state = await new MockBackend({ scenario }).getSnapshot();
      const bridge = backendWith({ get_snapshot: JSON.parse(JSON.stringify(state)) });
      await expect(bridge.backend.getSnapshot()).resolves.toEqual(state);
    }
    const snapshot = await new MockBackend({ scenario: "upToDate" }).getSnapshot();
    const wire = {
      ...snapshot,
      warnings: [
        { kind: "noRecoveryCode", id: "noRecoveryCode" },
        { kind: "recoveryPending", id: "recoveryPending" },
      ],
    };
    const decoded = await backendWith({ get_snapshot: wire }).backend.getSnapshot();
    expect(decoded.warnings).toEqual(wire.warnings);
  });

  it("decodes why a new key is needed, and refuses another reason", async () => {
    const snapshot = await new MockBackend({ scenario: "upToDate" }).getSnapshot();
    for (const reason of ["notSaved", "serverChanged"]) {
      const warnings = [{ kind: "renewKey", id: "renewKey", reason }];
      const bridge = backendWith({ get_snapshot: { ...snapshot, warnings } });
      expect((await bridge.backend.getSnapshot()).warnings).toEqual(warnings);
    }
    for (const warning of [
      { kind: "renewKey", id: "renewKey", reason: "other" },
      { kind: "renewKey", id: "renewKey", reason: null },
      { kind: "renewKey", id: "renewKey" },
      { kind: "renewKey", reason: "notSaved" },
    ]) {
      const bridge = backendWith({ get_snapshot: { ...snapshot, warnings: [warning] } });
      await expect(bridge.backend.getSnapshot()).rejects.toMatchObject({ code: "badResponse" });
    }
  });

  // Follow-up review LOW 2 and LOW 7: the unreadable folders as the engine writes them, a wrong
  // shape refused; the reset's outcome, with the pending recovery as one of them.
  it("decodes the unreadable folders and the reset outcomes", async () => {
    const snapshot = await new MockBackend({ scenario: "upToDate" }).getSnapshot();
    const warning = {
      kind: "foldersUnreadable",
      id: "foldersUnreadable",
      folders: ["Docs"],
      folderList: false,
    };
    const decoded = await backendWith({
      get_snapshot: { ...snapshot, warnings: [warning] },
    }).backend.getSnapshot();
    expect(decoded.warnings).toEqual([warning]);
    await expect(
      backendWith({
        get_snapshot: { ...snapshot, warnings: [{ ...warning, folders: "Docs" }] },
      }).backend.getSnapshot(),
    ).rejects.toMatchObject({ code: "badResponse" });
    for (const outcome of ["confirmed", "declined", "recoveryPending"]) {
      await expect(backendWith({ reset_device: outcome }).backend.resetDevice()).resolves.toBe(
        outcome,
      );
    }
    await expect(
      backendWith({ reset_device: "pending" }).backend.resetDevice(),
    ).rejects.toMatchObject({ code: "badResponse" });
    const forced = backendWith({ reset_device_discarding_recovery: "declined" });
    await expect(forced.backend.resetDeviceDiscardingRecovery()).resolves.toBe("declined");
    expect(forced.calls[0]?.command).toBe("reset_device_discarding_recovery");
  });

  // Folders a newer app version set up: the names as the engine writes them (serde tag "kind",
  // camelCase); a wrong shape is refused instead of showing an empty banner.
  it("decodes the folders that need a newer version", async () => {
    for (const scenario of ["foldersNeedUpdate", "foldersNeedUpdateMany"] as const) {
      const state = await new MockBackend({ scenario }).getSnapshot();
      const bridge = backendWith({ get_snapshot: JSON.parse(JSON.stringify(state)) });
      await expect(bridge.backend.getSnapshot()).resolves.toEqual(state);
    }
    const snapshot = await new MockBackend({ scenario: "upToDate" }).getSnapshot();
    const warning = { kind: "foldersNeedUpdate", id: "foldersNeedUpdate", folders: ["Notes"] };
    const decoded = await backendWith({
      get_snapshot: { ...snapshot, warnings: [warning] },
    }).backend.getSnapshot();
    expect(decoded.warnings).toEqual([warning]);
    for (const wrong of [
      { ...warning, folders: "Notes" },
      { ...warning, folders: [1] },
    ]) {
      await expect(
        backendWith({ get_snapshot: { ...snapshot, warnings: [wrong] } }).backend.getSnapshot(),
      ).rejects.toMatchObject({ code: "badResponse" });
    }
  });

  // Locked notes scopes: the shape the engine writes (serde tag "kind", camelCase); a wrong shape
  // is refused instead of showing a banner without its scopes.
  it("decodes locked notes scopes", async () => {
    const state = await new MockBackend({ scenario: "scopeLocked" }).getSnapshot();
    const bridge = backendWith({ get_snapshot: JSON.parse(JSON.stringify(state)) });
    await expect(bridge.backend.getSnapshot()).resolves.toEqual(state);
    const snapshot = await new MockBackend({ scenario: "upToDate" }).getSnapshot();
    const warning = {
      kind: "scopeLocked",
      id: "scopeLocked-00ff",
      folderId: "00ff",
      folderName: "Notes",
      scopes: ["general", "3f2a9c41d07e4b6a8e15c2d9f0a7b364"],
    };
    const decoded = await backendWith({
      get_snapshot: { ...snapshot, warnings: [warning] },
    }).backend.getSnapshot();
    expect(decoded.warnings).toEqual([warning]);
    for (const wrong of [
      { ...warning, scopes: "general" },
      { ...warning, scopes: [1] },
      { ...warning, folderId: 7 },
      { kind: "scopeLocked", id: warning.id, folderId: warning.folderId, scopes: warning.scopes },
    ]) {
      await expect(
        backendWith({ get_snapshot: { ...snapshot, warnings: [wrong] } }).backend.getSnapshot(),
      ).rejects.toMatchObject({ code: "badResponse" });
    }
  });

  // A newer engine may add a banner this window does not know: the snapshot still arrives
  // (instead of an empty window), without that banner. A known kind of the wrong shape, an item
  // without a kind and a wrong list still fail.
  it("leaves out warnings and notices of an unknown kind, and nothing else", async () => {
    const snapshot = await new MockBackend({ scenario: "conflicts" }).getSnapshot();
    const future = {
      ...snapshot,
      warnings: [{ kind: "fromTheFuture", id: "x", extra: 1 }, ...snapshot.warnings],
      notices: [{ kind: "newNotice" }, { kind: "quota" }],
    };
    const decoded = await backendWith({ get_snapshot: future }).backend.getSnapshot();
    expect(decoded.warnings).toEqual(snapshot.warnings);
    expect(decoded.notices).toEqual([{ kind: "quota" }]);
    for (const warnings of [
      [{ kind: "conflicts", id: "conflicts", count: "two" }],
      [{ id: "no-kind" }],
      [{ kind: 3, id: "number-kind" }],
      ["noRecoveryCode"],
      { kind: "noRecoveryCode", id: "noRecoveryCode" },
    ]) {
      await expect(
        backendWith({ get_snapshot: { ...snapshot, warnings } }).backend.getSnapshot(),
      ).rejects.toMatchObject({ code: "badResponse" });
    }
  });

  it("decodes a folder's size, null before the first scan, and refuses a wrong one", async () => {
    const snapshot = await new MockBackend({ scenario: "upToDate" }).getSnapshot();
    const unscanned = {
      ...snapshot,
      folders: snapshot.folders.map((folder, index) =>
        index === 1 ? { ...folder, bytes: null } : folder,
      ),
    };
    const decoded = await backendWith({ get_snapshot: unscanned }).backend.getSnapshot();
    expect(decoded.folders.map((folder) => folder.bytes)).toEqual([2_412_000_000, null]);
    const wrong = {
      ...snapshot,
      folders: snapshot.folders.map((folder) => ({ ...folder, bytes: "2,4 GB" })),
    };
    await expect(backendWith({ get_snapshot: wrong }).backend.getSnapshot()).rejects.toMatchObject({
      code: "badResponse",
    });
  });

  it("decodes a folder's file count, null before the first scan and from an older shell", async () => {
    const snapshot = await new MockBackend({ scenario: "upToDate" }).getSnapshot();
    const decoded = await backendWith({ get_snapshot: snapshot }).backend.getSnapshot();
    expect(decoded.folders.map((folder) => folder.fileCount)).toEqual([1_234, 18_406]);
    const older = {
      ...snapshot,
      folders: snapshot.folders.map((folder) =>
        Object.fromEntries(Object.entries(folder).filter(([name]) => name !== "fileCount")),
      ),
    };
    const fromOlder = await backendWith({ get_snapshot: older }).backend.getSnapshot();
    expect(fromOlder.folders.map((folder) => folder.fileCount)).toEqual([null, null]);
    const unscanned = {
      ...snapshot,
      folders: snapshot.folders.map((folder) => ({ ...folder, fileCount: null })),
    };
    const fromUnscanned = await backendWith({ get_snapshot: unscanned }).backend.getSnapshot();
    expect(fromUnscanned.folders.map((folder) => folder.fileCount)).toEqual([null, null]);
    const wrong = {
      ...snapshot,
      folders: snapshot.folders.map((folder) => ({ ...folder, fileCount: "1.234" })),
    };
    await expect(backendWith({ get_snapshot: wrong }).backend.getSnapshot()).rejects.toMatchObject({
      code: "badResponse",
    });
  });

  it("reads the traffic history and the readings on their own channel", async () => {
    const history = { tick: 3, up: [0, 5, 7], down: [1, 2, 3], sent: 12, received: 6 };
    const { backend, calls } = backendWith({ get_traffic: history });
    await expect(backend.getTraffic()).resolves.toEqual(history);
    expect(calls).toEqual([{ command: "get_traffic", args: {} }]);
    await expect(
      backendWith({ get_traffic: { ...history, up: "fast" } }).backend.getTraffic(),
    ).rejects.toMatchObject({ code: "badResponse" });

    const box: { channel: string; handler: ((payload: unknown) => void) | null } = {
      channel: "",
      handler: null,
    };
    const listen: Listen = (channel, next) => {
      box.channel = channel;
      box.handler = next;
      return Promise.resolve(() => undefined);
    };
    const warn = vi.spyOn(console, "warn").mockImplementation(() => undefined);
    const samples: TrafficSample[] = [];
    const stop = backendWith({}, listen).backend.subscribeTraffic((sample) => samples.push(sample));
    await Promise.resolve();
    expect(box.channel).toBe(TRAFFIC_CHANNEL);
    const sample = { tick: 4, up: 5_200_000, down: 0, sent: 9, received: 1 };
    box.handler?.(sample);
    box.handler?.({ tick: 5, up: -1 });
    expect(samples).toEqual([sample]);
    expect(warn).toHaveBeenCalled();
    stop();
    warn.mockRestore();
  });

  it("decodes results with their error codes", async () => {
    const { backend, calls } = backendWith({ check_invite: { ok: false, error: "used" } });
    await expect(backend.checkInvite("https://x/join#y")).resolves.toEqual({
      ok: false,
      error: "used",
    });
    expect(calls[0]).toEqual({ command: "check_invite", args: { link: "https://x/join#y" } });
    const bad = backendWith({ check_invite: { ok: false, error: "weird" } });
    await expect(bad.backend.checkInvite("x")).rejects.toMatchObject({ code: "badResponse" });
  });

  it("passes the backend's busy code through", async () => {
    const invoke: Invoke = () => Promise.reject(new Error("x"));
    const busy: Invoke = () => Promise.reject(Object.assign(new Error("busy"), { code: "busy" }));
    await expect(new TauriBackend(invoke).resume()).rejects.toMatchObject({ code: "unexpected" });
    await expect(new TauriBackend(busy).resume()).rejects.toMatchObject({ code: "busy" });
  });

  // Security review 0.2.0, low: the shell runs each command on a worker of its own, so two quick
  // changes of a setting could take effect in either order. The window sends a setting only once
  // the one before has answered, so the last choice is the one that stays; a failed one does not
  // hold the next back.
  it("sends a setting only after the one before has answered", async () => {
    const sent: { command: string; args: Record<string, unknown> | undefined }[] = [];
    const answers: { resolve: () => void; reject: (error: Error) => void }[] = [];
    const invoke: Invoke = (command, args) => {
      sent.push({ command, args });
      return new Promise((resolve, reject) => {
        answers.push({
          resolve: () => {
            resolve(null);
          },
          reject,
        });
      });
    };
    const backend = new TauriBackend(invoke);
    const first = backend.setShowTraffic(false);
    const second = backend.setFolderGroups([]);
    const third = backend.setShowTraffic(true);
    await vi.waitFor(() => {
      expect(sent).toHaveLength(1);
    });
    await new Promise((resolve) => setTimeout(resolve, 10));
    expect(sent.map((call) => call.command)).toEqual(["set_show_traffic"]);
    answers[0]?.reject(new Error("disk full"));
    await expect(first).rejects.toMatchObject({ code: "unexpected" });
    await vi.waitFor(() => {
      expect(sent).toHaveLength(2);
    });
    expect(sent[1]?.command).toBe("set_folder_groups");
    answers[1]?.resolve();
    await second;
    await vi.waitFor(() => {
      expect(sent).toHaveLength(3);
    });
    expect(sent[2]).toEqual({ command: "set_show_traffic", args: { on: true } });
    answers[2]?.resolve();
    await third;
  });

  it("delivers checked events and drops unreadable ones", async () => {
    const box: { handler: ((payload: unknown) => void) | null } = { handler: null };
    const listen: Listen = (channel, next) => {
      expect(channel).toBe(EVENT_CHANNEL);
      box.handler = next;
      return Promise.resolve(() => undefined);
    };
    const warn = vi.spyOn(console, "warn").mockImplementation(() => undefined);
    const { backend } = backendWith({}, listen);
    const events: BackendEvent[] = [];
    const stop = backend.subscribe((event) => events.push(event));
    await Promise.resolve();
    const deliver = (payload: unknown) => {
      if (!box.handler) throw new Error("not listening");
      box.handler(payload);
    };
    deliver({ type: "trayAction", actionId: "quit" });
    deliver({ type: "nonsense" });
    expect(events).toEqual([{ type: "trayAction", actionId: "quit" }]);
    expect(warn).toHaveBeenCalled();
    stop();
    warn.mockRestore();
  });
});

describe("the sync engine's shapes", () => {
  // ADR 0003, section 6: the stops and the held entries of a folder profile, as the engine writes
  // them. Before, either value failed the whole snapshot or the list.
  it("decodes the stop reasons and held entries of a folder profile", async () => {
    for (const scenario of ["profileMismatch", "notesFolder"] as const) {
      const state = await new MockBackend({ scenario }).getSnapshot();
      const bridge = backendWith({ get_snapshot: JSON.parse(JSON.stringify(state)) });
      await expect(bridge.backend.getSnapshot()).resolves.toEqual(state);
    }
    const snapshot = await new MockBackend({ scenario: "upToDate" }).getSnapshot();
    const [first] = snapshot.folders;
    if (first === undefined) throw new Error("the scenario has a folder");
    for (const reason of ["profileMismatch", "secondNotesFolder"] as const) {
      const folder = { ...first, status: { kind: "stopped", reason } };
      const decoded = await backendWith({
        get_snapshot: { ...snapshot, folders: [folder] },
      }).backend.getSnapshot();
      expect(decoded.folders[0]?.status).toEqual({ kind: "stopped", reason });
    }
    const odd = { ...first, status: { kind: "stopped", reason: "profile" } };
    await expect(
      backendWith({ get_snapshot: { ...snapshot, folders: [odd] } }).backend.getSnapshot(),
    ).rejects.toMatchObject({ code: "badResponse" });

    const held = [{ path: "Anhänge\\Scan.pdf", reason: "tooLargeForNotes", until: null }];
    const { backend, calls } = backendWith({ list_not_synced: held });
    await expect(backend.listNotSynced("f-notes")).resolves.toEqual(held);
    expect(calls).toEqual([{ command: "list_not_synced", args: { folderId: "f-notes" } }]);
    const wrong = backendWith({
      list_not_synced: [{ path: "a.md", reason: "tooLarge", until: null }],
    });
    await expect(wrong.backend.listNotSynced("f-notes")).rejects.toMatchObject({
      code: "badResponse",
    });
  });

  it("decodes the removed-device warning and stop reason from the mock unchanged", async () => {
    const snapshot = await new MockBackend({ scenario: "removedHeads" }).getSnapshot();
    const { backend } = backendWith({ get_snapshot: JSON.parse(JSON.stringify(snapshot)) });
    await expect(backend.getSnapshot()).resolves.toEqual(snapshot);
  });

  it("decodes the recovery code with its sheet and sends the sheet document", async () => {
    const mock = new MockBackend();
    const code = await mock.beginAccount("https://drive.example.org/join#k7Qm2xR9", "Laptop");
    const value = code.ok ? code.value : null;
    const { backend, calls } = backendWith({
      begin_account: { ok: true, value },
      print_recovery_sheet: null,
      recover_account: { ok: false, error: "edgeWhitespace" },
    });
    await expect(backend.beginAccount("x", "Laptop")).resolves.toEqual({ ok: true, value });
    const bad = backendWith({ begin_account: { ok: true, value: { ...value, sheet: null } } });
    await expect(bad.backend.beginAccount("x", "y")).rejects.toMatchObject({ code: "badResponse" });
    const document = {
      language: "de-DE",
      title: "t",
      fields: [{ label: "a", value: "b" }],
      notes: [],
      qrLink: "hangar-drive://recover#x",
      fileName: "f.txt",
    };
    await backend.printRecoverySheet(document);
    expect(calls.at(-1)).toEqual({ command: "print_recovery_sheet", args: { document } });
    await expect(backend.recoverAccount("hangar-drive://recover#x", "C", " N")).resolves.toEqual({
      ok: false,
      error: "edgeWhitespace",
    });
    expect(calls.at(-1)?.args).toEqual({
      sheet: "hangar-drive://recover#x",
      code: "C",
      deviceName: " N",
    });
  });

  it("sends the address and the key, and reads whether the server was checked", async () => {
    for (const answer of [
      { ok: true, value: { verified: true } },
      { ok: true, value: { verified: false } },
      ...[
        "typo",
        "unknown",
        "used",
        "otherApp",
        "unreachable",
        "insecure",
        "wrongSheet",
        "badAddress",
        "serverTooOld",
        "needsFile",
        "blank",
        "edgeWhitespace",
      ].map((error) => ({ ok: false, error })),
    ]) {
      const { backend, calls } = backendWith({ recover_with_key: answer });
      await expect(backend.recoverWithKey("drive.example.org", "K", "N")).resolves.toEqual(answer);
      expect(calls).toEqual([
        {
          command: "recover_with_key",
          args: { server: "drive.example.org", key: "K", deviceName: "N" },
        },
      ]);
    }
    for (const answer of [
      null,
      { ok: true, value: null },
      { ok: true, value: {} },
      { ok: true, value: { verified: "yes" } },
      { ok: false, error: "listChanged" },
    ]) {
      const { backend } = backendWith({ recover_with_key: answer });
      await expect(backend.recoverWithKey("s", "k", "n")).rejects.toMatchObject({
        code: "badResponse",
      });
    }
  });

  // The last step of a recovery: the new code, a "no" in the native question, or the end of
  // the recovery with its reason.
  it("decodes how the recovery cleanup ended", async () => {
    const mock = new MockBackend();
    const code = await mock.beginAccount("https://drive.example.org/join#k7Qm2xR9", "Laptop");
    const value = code.ok ? code.value : null;
    for (const [answer, expected] of [
      [
        { ok: true, value },
        { ok: true, value },
      ],
      [
        { ok: true, value: null },
        { ok: true, value: null },
      ],
      [
        { ok: false, error: "used" },
        { ok: false, error: "used" },
      ],
      [
        { ok: false, error: "unreachable" },
        { ok: false, error: "unreachable" },
      ],
      [
        { ok: false, error: "listChanged" },
        { ok: false, error: "listChanged" },
      ],
    ] as const) {
      const { backend, calls } = backendWith({ finish_recovery_cleanup: answer });
      await expect(backend.finishRecoveryCleanup(["d1"])).resolves.toEqual(expected);
      expect(calls.at(-1)).toEqual({
        command: "finish_recovery_cleanup",
        args: { remove: ["d1"] },
      });
    }
    // The old answer (a bare code) and an unknown reason are refused.
    for (const answer of [value, { ok: false, error: "typo" }]) {
      const { backend } = backendWith({ finish_recovery_cleanup: answer });
      await expect(backend.finishRecoveryCleanup([])).rejects.toMatchObject({
        code: "badResponse",
      });
    }
  });

  it("decodes invite checks, read links and taken-in heads", async () => {
    const { backend, calls } = backendWith({
      check_invite: { ok: true, value: { host: "xn--drve-6pa.example.org", pinned: true } },
      inspect_link: {
        ok: true,
        value: { kind: "pair", host: "h", account: "3f9a", pinned: false },
      },
      accept_removed_heads: { kind: "accepted", count: 2, beforeEntryId: null },
    });
    await expect(backend.checkInvite("l")).resolves.toEqual({
      ok: true,
      value: { host: "xn--drve-6pa.example.org", pinned: true },
    });
    await expect(backend.inspectLink("l")).resolves.toMatchObject({ value: { kind: "pair" } });
    await expect(backend.acceptRemovedHeads("f")).resolves.toEqual({
      kind: "accepted",
      count: 2,
      beforeEntryId: null,
    });
    expect(calls.at(-1)).toEqual({ command: "accept_removed_heads", args: { folderId: "f" } });
  });

  it("delivers the removedHeads and openLink events", async () => {
    const box: { handler: ((payload: unknown) => void) | null } = { handler: null };
    const listen: Listen = (_channel, next) => {
      box.handler = next;
      return Promise.resolve(() => undefined);
    };
    const { backend } = backendWith({}, listen);
    const events: BackendEvent[] = [];
    backend.subscribe((event) => events.push(event));
    await Promise.resolve();
    const heads = {
      type: "removedHeads",
      folderId: "f",
      heads: [{ commit: "c", deviceId: "d", deviceName: "", sequence: 4 }],
    };
    box.handler?.(heads);
    box.handler?.({ type: "openLink", link: "hangar-drive://pair#x" });
    expect(events).toEqual([heads, { type: "openLink", link: "hangar-drive://pair#x" }]);
  });

  it("delivers the notices of a proposed folder", async () => {
    const box: { handler: ((payload: unknown) => void) | null } = { handler: null };
    const listen: Listen = (_channel, next) => {
      box.handler = next;
      return Promise.resolve(() => undefined);
    };
    const { backend } = backendWith({}, listen);
    const events: BackendEvent[] = [];
    backend.subscribe((event) => events.push(event));
    await Promise.resolve();
    const notices = [
      { kind: "notSetUp" },
      { kind: "missing" },
      { kind: "alreadySynced", folder: "Docs" },
      { kind: "refused", reason: "nested", folder: "Docs" },
      { kind: "refused", reason: "noAccess", folder: null },
      { kind: "guarded" },
      { kind: "failed" },
    ];
    for (const notice of notices) box.handler?.({ type: "folderHandover", notice });
    expect(events).toEqual(notices.map((notice) => ({ type: "folderHandover", notice })));
  });

  it("delivers the Explorer's requests and drops malformed ones", async () => {
    const box: { handler: ((payload: unknown) => void) | null } = { handler: null };
    const listen: Listen = (_channel, next) => {
      box.handler = next;
      return Promise.resolve(() => undefined);
    };
    const { backend } = backendWith({}, listen);
    const events: BackendEvent[] = [];
    backend.subscribe((event) => events.push(event));
    await Promise.resolve();
    const requests = [
      { kind: "show", folderId: "f", path: "a/b.txt", file: true },
      { kind: "show", folderId: "f", path: null, file: false },
      { kind: "versions", folderId: "f", path: "a/b.txt" },
    ];
    for (const request of requests) box.handler?.({ type: "explorerRequest", request });
    const warn = vi.spyOn(console, "warn").mockImplementation(() => undefined);
    for (const request of [
      { kind: "run", folderId: "f", path: "a.exe" },
      { kind: "versions", folderId: "f", path: null },
      { kind: "show", folderId: "f", path: "a" },
    ]) {
      box.handler?.({ type: "explorerRequest", request });
    }
    expect(warn).toHaveBeenCalledTimes(3);
    warn.mockRestore();
    expect(events).toEqual(requests.map((request) => ({ type: "explorerRequest", request })));
  });
});

describe("pairing", () => {
  it("sends the new device's name with the input and decodes its refusal", async () => {
    const { backend, calls } = backendWith({
      start_pairing: { ok: false, error: "blank" },
    });
    const input = { kind: "link", link: "hangar-drive://pair#x" } as const;
    await expect(backend.startPairing(input, "Laptop")).resolves.toEqual({
      ok: false,
      error: "blank",
    });
    expect(calls.at(-1)).toEqual({
      command: "start_pairing",
      args: { input, deviceName: "Laptop" },
    });
  });

  it("decodes an offer with its QR code as an SVG document", async () => {
    const offer = await new MockBackend().createPairingOffer();
    expect(offer.qrSvg).toMatch(/^<\?xml[^>]*\?><svg /);
    const { backend } = backendWith({ create_pairing_offer: JSON.parse(JSON.stringify(offer)) });
    await expect(backend.createPairingOffer()).resolves.toEqual(offer);
    const bad = backendWith({ create_pairing_offer: { ...offer, qrSvg: undefined } });
    await expect(bad.backend.createPairingOffer()).rejects.toMatchObject({ code: "badResponse" });
  });
});

describe("backend choice", () => {
  it("uses Tauri only inside the app when the build says auto", () => {
    expect(backendChoice()).toBe("auto");
    expect(insideTauri({})).toBe(false);
    expect(insideTauri({ __TAURI_INTERNALS__: {} })).toBe(true);
  });
});

const SHEET = {
  language: "de-DE",
  title: "t",
  fields: [{ label: "a", value: "b" }],
  notes: [],
  qrLink: "hangar-drive://recover#x",
  fileName: "f.txt",
};

describe("tauri backend after the security review (L2, M2)", () => {
  const place = { path: "C:\\Users\\Alex\\Docs", name: "Docs", token: "t0k" };

  it("reads places with their token and sends only tokens back", async () => {
    const { backend, calls } = backendWith({
      pick_folder: { kind: "picked", ...place },
      default_folder_place: place,
      count_local_files: 3,
      finish_setup: "declined",
      add_folder: null,
      add_account_folder: "declined",
      join_folders: ["f"],
      list_account_folders: {
        folders: [
          { id: "f", name: "Docs", size: 1, proposedPath: place.path, proposedToken: "p1" },
        ],
        free: 9,
      },
    });
    await expect(backend.pickFolder({ kind: "new" })).resolves.toEqual({
      kind: "picked",
      ...place,
    });
    await expect(backend.defaultFolderPlace()).resolves.toEqual(place);
    await expect(backend.listAccountFolders()).resolves.toMatchObject({
      folders: [{ proposedToken: "p1" }],
    });
    await backend.countLocalFiles("t0k");
    await expect(backend.finishSetup("t0k")).resolves.toBe("declined");
    await backend.addFolder("t0k");
    await expect(backend.addAccountFolder("f", "t0k")).resolves.toBe("declined");
    await expect(backend.joinFolders([{ folderId: "f", token: "p1" }])).resolves.toEqual(["f"]);
    expect(calls.slice(3).map((call) => [call.command, call.args])).toEqual([
      ["count_local_files", { token: "t0k" }],
      ["finish_setup", { token: "t0k" }],
      ["add_folder", { token: "t0k" }],
      ["add_account_folder", { folderId: "f", token: "t0k" }],
      ["join_folders", { choices: [{ folderId: "f", token: "p1" }] }],
    ]);
    const old = backendWith({ default_folder_place: { path: "C:\\x", name: "x" } });
    await expect(old.backend.defaultFolderPlace()).rejects.toMatchObject({ code: "badResponse" });
  });

  // The place for new folders comes from the shell's own dialog: the window sends no path.
  it("reads the place for new folders and never sends a path for it", async () => {
    const unreachable = { kind: "unreachable", path: "D:\\Sync", fallback: "C:\\Hangar Drive" };
    const { backend, calls } = backendWith({
      get_folder_location: unreachable,
      choose_folder_location: { kind: "refused", reason: "nested", folder: "Docs" },
      reset_folder_location: { kind: "standard", path: "C:\\Hangar Drive" },
    });
    await expect(backend.getFolderLocation()).resolves.toEqual(unreachable);
    await expect(backend.chooseFolderLocation()).resolves.toEqual({
      kind: "refused",
      reason: "nested",
      folder: "Docs",
    });
    await expect(backend.resetFolderLocation()).resolves.toEqual({
      kind: "standard",
      path: "C:\\Hangar Drive",
    });
    expect(calls.map((call) => [call.command, call.args])).toEqual([
      ["get_folder_location", {}],
      ["choose_folder_location", {}],
      ["reset_folder_location", {}],
    ]);
    const chosen = backendWith({
      choose_folder_location: { kind: "chosen", location: { kind: "chosen", path: "D:\\Sync" } },
    });
    await expect(chosen.backend.chooseFolderLocation()).resolves.toEqual({
      kind: "chosen",
      location: { kind: "chosen", path: "D:\\Sync" },
    });
    const broken = backendWith({ get_folder_location: { kind: "unreachable", path: "D:\\Sync" } });
    await expect(broken.backend.getFolderLocation()).rejects.toMatchObject({
      code: "badResponse",
    });
    const refused = { kind: "refused", path: "D:\\Sync", fallback: "C:\\Hangar Drive" };
    const now = backendWith({ get_folder_location: refused });
    await expect(now.backend.getFolderLocation()).resolves.toEqual(refused);
  });

  // The folder dialog stays open as long as the person likes; it is not one of the settings
  // changes sent one after the other, so it never holds a change of the language back. The
  // shell numbers the writes of the settings file, so the two cannot overwrite each other.
  it("sends other settings while the folder dialog for new folders is open", async () => {
    const sent: string[] = [];
    let close: (answer: unknown) => void = () => undefined;
    const invoke: Invoke = (command) => {
      sent.push(command);
      if (command === "choose_folder_location") {
        return new Promise((resolve) => (close = resolve));
      }
      return Promise.resolve(null);
    };
    const backend = new TauriBackend(invoke, () => Promise.resolve(() => undefined));
    const choice = backend.chooseFolderLocation();
    await backend.setLanguage("en");
    expect(sent).toEqual(["choose_folder_location", "set_language"]);
    close({ kind: "cancelled" });
    await expect(choice).resolves.toEqual({ kind: "cancelled" });
  });

  // The window names a sister by its word only; a sister a newer shell knows is left out.
  it("reads the Hangar family and names a sister by its word only", async () => {
    const { backend, calls } = backendWith({
      get_family: [
        { app: "hangar", installed: true },
        { app: "hangar-note", installed: false },
        { app: "hangar-backup", installed: false },
        { app: "hangar-later", installed: true },
      ],
      open_sibling: null,
      open_sibling_page: null,
    });
    await expect(backend.getFamily()).resolves.toEqual([
      { app: "hangar", installed: true },
      { app: "hangar-note", installed: false },
      { app: "hangar-backup", installed: false },
    ]);
    await backend.openSibling("hangar");
    await backend.openSiblingPage("hangar-note");
    expect(calls.slice(1)).toEqual([
      { command: "open_sibling", args: { app: "hangar" } },
      { command: "open_sibling_page", args: { app: "hangar-note" } },
    ]);
    const broken = backendWith({ get_family: [{ app: "hangar", installed: "yes" }] });
    await expect(broken.backend.getFamily()).rejects.toMatchObject({ code: "badResponse" });
  });

  it("reads the notes folder's view from the five notes commands and sends no arguments", async () => {
    const view = {
      available: true,
      consent: "requested",
      folder: "ok",
      card: { path: "/home/marker/.local/share/com.feoren.hangar/notes", joinsExisting: true },
      refusal: null,
      notesFolderId: null,
      problem: null,
    };
    const { backend, calls } = backendWith({
      get_notes: view,
      notes_enable: view,
      notes_grant: { ...view, consent: "granted", card: null, notesFolderId: "ab".repeat(16) },
      notes_decline: { ...view, consent: "declined", card: null },
      notes_end: { ...view, consent: "declined", card: null },
    });
    await expect(backend.getNotes()).resolves.toEqual(view);
    await expect(backend.notesEnable()).resolves.toEqual(view);
    await expect(backend.notesGrant()).resolves.toMatchObject({
      consent: "granted",
      notesFolderId: "ab".repeat(16),
    });
    await expect(backend.notesDecline()).resolves.toMatchObject({ consent: "declined" });
    await expect(backend.notesEnd()).resolves.toMatchObject({ consent: "declined" });
    expect(calls).toEqual(
      ["get_notes", "notes_enable", "notes_grant", "notes_decline", "notes_end"].map((command) => ({
        command,
        args: {},
      })),
    );
  });

  it("reads a refusal with its level and takes an unknown reason or problem as the general one", async () => {
    const refused = {
      available: true,
      consent: "requested",
      folder: "refused",
      card: null,
      refusal: { kind: "openToOthers", level: "/home/marker/.local/share" },
      notesFolderId: null,
      problem: "serverAdmitsOldApps",
    };
    const later = {
      ...refused,
      refusal: { kind: "somethingNew", level: null },
      problem: "somethingNew",
    };
    const elsewhere = { ...refused, refusal: null, problem: "syncedElsewhere" };
    const { backend } = backendWith({
      get_notes: refused,
      notes_grant: later,
      notes_enable: elsewhere,
    });
    await expect(backend.getNotes()).resolves.toEqual(refused);
    await expect(backend.notesEnable()).resolves.toEqual(elsewhere);
    await expect(backend.notesGrant()).resolves.toMatchObject({
      refusal: { kind: "other", level: null },
      problem: "failed",
    });
    const shapes: unknown[] = [
      { ...refused, consent: "maybe" },
      { ...refused, folder: "elsewhere" },
      { ...refused, problem: 3 },
      { ...refused, refusal: { kind: 1, level: null } },
      { ...refused, card: { path: "x" } },
      { ...refused, available: "yes" },
    ];
    for (const shape of shapes) {
      const broken = backendWith({ get_notes: shape });
      await expect(broken.backend.getNotes()).rejects.toMatchObject({ code: "badResponse" });
    }
  });

  it("reads the notes view the mock answers unchanged", async () => {
    const mock = new MockBackend({ scenario: "notesCard" });
    const view = await mock.getNotes();
    const { backend } = backendWith({ get_notes: view });
    await expect(backend.getNotes()).resolves.toEqual(view);
  });

  it("reads a refused place in a cloud folder", async () => {
    const { backend } = backendWith({ save_recovery_file: { kind: "inCloudFolder" } });
    await expect(backend.saveRecoveryFile(SHEET)).resolves.toEqual({ kind: "inCloudFolder" });
  });

  it("reads the update outcome and turns 'updates are off' into its own code", async () => {
    const { backend } = backendWith({
      install_update: { kind: "installed", version: "0.2.0" },
      get_about: { version: "0.1.0", build: 3 },
    });
    await expect(backend.installUpdate()).resolves.toEqual({ kind: "installed", version: "0.2.0" });
    // A shell without the proposed `updates` field reads as "on".
    await expect(backend.getAbout()).resolves.toEqual({
      version: "0.1.0",
      build: 3,
      updates: true,
    });
    const off = new TauriBackend(
      () =>
        // The shell rejects with its `CommandError` object, not an Error (error.rs).
        // eslint-disable-next-line @typescript-eslint/prefer-promise-reject-errors
        Promise.reject({
          code: "unexpected",
          kind: "unexpected",
          message:
            "updates are off: tauri.conf.json carries no updater public key (plugins.updater.pubkey) and endpoint",
        }),
      () => Promise.resolve(() => undefined),
    );
    await expect(off.installUpdate()).rejects.toMatchObject({ code: "updatesOff" });
    await expect(off.checkUpdate()).rejects.toMatchObject({ code: "updatesOff" });
    expect(codeOf({ code: "busy" })).toBe("busy");
    expect(codeOf({ code: "unexpected", message: "disk full" })).toBe("unexpected");
    // The engine's kind says when the server did not answer; the window says so in words.
    expect(codeOf({ code: "unexpected", kind: "offline", message: "unreachable" })).toBe("offline");
  });

  it("reads the update check, sends the update setting and reads the download events", async () => {
    const { backend, calls } = backendWith({
      check_update: { kind: "available", version: "0.3.0+57" },
      set_auto_update_check: null,
    });
    await expect(backend.checkUpdate()).resolves.toEqual({
      kind: "available",
      version: "0.3.0+57",
    });
    await backend.setAutoUpdateCheck(false);
    expect(calls.at(-1)).toEqual({ command: "set_auto_update_check", args: { on: false } });
    const ignore = backendWith({
      set_auto_exclude_generated: null,
      edit_ignore_file: null,
      edit_global_ignore_file: null,
    });
    await ignore.backend.setAutoExcludeGenerated(false);
    expect(ignore.calls.at(-1)).toEqual({
      command: "set_auto_exclude_generated",
      args: { on: false },
    });
    // Only the folder is named; the shell knows the one file it opens.
    await ignore.backend.editIgnoreFile("f-main");
    expect(ignore.calls.at(-1)).toEqual({
      command: "edit_ignore_file",
      args: { folderId: "f-main" },
    });
    // The global list takes no argument at all: the shell knows its one file.
    await ignore.backend.editGlobalIgnoreFile();
    expect(ignore.calls.at(-1)).toEqual({ command: "edit_global_ignore_file", args: {} });
    const held = backendWith({ resolve_ignore_change: { kind: "kept" } });
    await expect(held.backend.resolveIgnoreChange("ignoreHeld-f-main", false)).resolves.toEqual({
      kind: "kept",
    });
    expect(held.calls.at(-1)).toEqual({
      command: "resolve_ignore_change",
      args: { warningId: "ignoreHeld-f-main", accept: false },
    });
    const oddAnswer = backendWith({ resolve_ignore_change: { kind: "maybe" } });
    await expect(oddAnswer.backend.resolveIgnoreChange("w", true)).rejects.toMatchObject({
      code: "badResponse",
    });
    const none = backendWith({ check_update: { kind: "upToDate" } });
    await expect(none.backend.checkUpdate()).resolves.toEqual({ kind: "upToDate" });
    const odd = backendWith({ check_update: { kind: "available" } });
    await expect(odd.backend.checkUpdate()).rejects.toMatchObject({ code: "badResponse" });

    const handlers: ((payload: unknown) => void)[] = [];
    const listen: Listen = (_channel, handler) => {
      handlers.push(handler);
      return Promise.resolve(() => undefined);
    };
    const events: BackendEvent[] = [];
    const listening = backendWith({}, listen);
    listening.backend.subscribe((event) => events.push(event));
    await Promise.resolve();
    const send = handlers[0];
    if (!send) throw new Error("not listening");
    send({ type: "updateProgress", percent: 42 });
    send({ type: "updateProgress", percent: null });
    expect(events).toEqual([
      { type: "updateProgress", percent: 42 },
      { type: "updateProgress", percent: null },
    ]);
  });

  it("reads how the native question ended from the shell's answer", async () => {
    const kept = backendWith({ delete_folder_everywhere: "kept" });
    await expect(kept.backend.deleteFolderEverywhere("f-photos")).resolves.toBe("kept");
    const gone = backendWith({ delete_folder_everywhere: "deleted" });
    await expect(gone.backend.deleteFolderEverywhere("f-photos")).resolves.toBe("deleted");
    expect(gone.calls).toEqual([
      { command: "delete_folder_everywhere", args: { folderId: "f-photos" } },
    ]);
    const added = backendWith({ answer_pair_request: "added" });
    await expect(added.backend.answerPairRequest("o", true)).resolves.toBe("added");
    expect(added.calls).toEqual([
      { command: "answer_pair_request", args: { offerId: "o", accept: true } },
    ]);
    const declined = backendWith({ answer_pair_request: "declined" });
    await expect(declined.backend.answerPairRequest("o", false)).resolves.toBe("declined");
    // An answer without the outcome is a broken shell, not a silent "kept".
    const silent = backendWith({ delete_folder_everywhere: null });
    await expect(silent.backend.deleteFolderEverywhere("f-photos")).rejects.toMatchObject({
      code: "badResponse",
    });
  });

  it("resets this device", async () => {
    const { backend, calls } = backendWith({ reset_device: "confirmed" });
    await expect(backend.resetDevice()).resolves.toBe("confirmed");
    expect(calls).toEqual([{ command: "reset_device", args: {} }]);
  });

  // Security review M4: the answers of the native questions, "declined" included, decode; an
  // answer of the old shape does not pass silently.
  it("decodes the answers of the native questions", async () => {
    const { backend } = backendWith({
      remove_device: "declined",
      disconnect_this_device: "confirmed",
      reanchor: "declined",
      set_autostart: "declined",
      confirm_recovery_group: "declined",
      resolve_mass_delete: { kind: "declined" },
      accept_removed_heads: { kind: "declined" },
      install_update: { kind: "declined" },
    });
    await expect(backend.removeDevice("d")).resolves.toBe("declined");
    await expect(backend.disconnectThisDevice()).resolves.toBe("confirmed");
    await expect(backend.reanchor("f", true)).resolves.toBe("declined");
    await expect(backend.setAutostart(false)).resolves.toBe("declined");
    await expect(backend.confirmRecoveryGroup("ABCD")).resolves.toBe("declined");
    await expect(backend.resolveMassDelete("w", "delete")).resolves.toEqual({ kind: "declined" });
    await expect(backend.acceptRemovedHeads("f")).resolves.toEqual({ kind: "declined" });
    await expect(backend.installUpdate()).resolves.toEqual({ kind: "declined" });
    const old = backendWith({ confirm_recovery_group: true, remove_device: null });
    await expect(old.backend.confirmRecoveryGroup("ABCD")).rejects.toMatchObject({
      code: "badResponse",
    });
    await expect(old.backend.removeDevice("d")).rejects.toMatchObject({ code: "badResponse" });
  });

  // Security review S1 of the re-anchor: "held" (the folder stopped for files that look
  // encrypted) decodes for the re-anchor, and only there.
  it("decodes a re-anchor that stopped for files that look encrypted", async () => {
    const { backend } = backendWith({ reanchor: "held", remove_device: "held" });
    await expect(backend.reanchor("f", true)).resolves.toBe("held");
    await expect(backend.removeDevice("d")).rejects.toMatchObject({ code: "badResponse" });
  });
});
