// In-memory backend for the dev server and the tests. It plays every state of the UX concept:
// the scenarios (scenarios.ts) set the overall state, `controls` decide the outcome of the next
// action (a refused folder, a restore that waits, a pairing that fails), and a few magic inputs
// produce the error texts of the setup flows (listed in MOCK_INPUTS).

import { normalizeCode } from "../../domain/codes";
import { findInvite, linkKind } from "../../domain/links";
import { strictNameProblem } from "../../domain/names";
import { windowsNameProblem } from "../../domain/windowsNames";
import type { Language } from "../../i18n";
import { pauseUntil, type TrayModel } from "../../tray/trayModel";
import { BackendError, type BackendErrorCode } from "../errors";
import type {
  About,
  Confirmation,
  ReanchorOutcome,
  ResetOutcome,
  HeadsAnswer,
  JoinOutcome,
  MassDeleteOutcome,
  IgnoreAnswer,
  RecoveryCheck,
  AccountFolder,
  ActivityEntry,
  Backend,
  BackendEvent,
  ChangePage,
  ConflictComparison,
  ConflictChoice,
  ConflictGroup,
  ConflictsSettled,
  DeleteOutcome,
  Device,
  DeviceId,
  DeviceList,
  ExplorerRequest,
  HoldReason,
  FamilyApp,
  FamilyMember,
  FolderChoice,
  FolderId,
  FolderGroup,
  FolderLocation,
  FolderLocationChoice,
  FolderLocationRefusal,
  FolderView,
  FolderPlace,
  FolderRefusal,
  HandoverNotice,
  InspectedLink,
  InviteCheck,
  InviteError,
  LinkError,
  Millis,
  DeviceNameError,
  NameError,
  NameIssue,
  NotesProblem,
  NotesView,
  GeneratedAnswer,
  GeneratedEntry,
  GeneratedFiles,
  NotSyncedEntry,
  NumberRows,
  PairAnswer,
  ServerConfirm,
  PairError,
  PairInput,
  PairWaiting,
  PairingOffer,
  PauseDuration,
  PickPurpose,
  PickResult,
  RecoverError,
  RecoveryCode,
  RecoveryReminder,
  RecoveryCleanupError,
  RecoverySheetDocument,
  RenameError,
  RestoreOutcome,
  Result,
  SaveResult,
  Settings,
  ShownVersions,
  Snapshot,
  StorageFolder,
  StorageOverview,
  Timeline,
  TrafficHistory,
  TrafficSample,
  TrashItem,
  Unsubscribe,
  UpdateCheck,
  UpdateOutcome,
  VersionTree,
} from "../types";
import { GENERATED_COUNT_LIMIT } from "../types";
import * as fx from "./fixtures";
import {
  baseState,
  scenarioState,
  START_LINKS,
  type MockState,
  type ScenarioId,
} from "./scenarios";

/** Inputs that make the setup flows fail, for trying every error text by hand. */
export const MOCK_INPUTS = {
  invite: "https://drive.example.org/join#k7Qm2xR9",
  /** Token, server ID and pin: a server without a public certificate (N3). */
  invitePinned: "https://drive.example.org/join#k7Qm2xR9.9c41d07e.Zp3Q",
  inviteDeep: START_LINKS.invite,
  inviteErrors: "…#used, …#expired, …#offline, http://…, anything without #",
  pair: START_LINKS.pair,
  pairPinned: "hangar-drive://pair#pin",
  /** A host with a letter outside ASCII, shown in punycode. */
  pairIdn: "hangar-drive://pair#idn",
  /** Joins an account with devices the person does not know. */
  pairStranger: "hangar-drive://pair#stranger",
  pairErrors: "…#expired, …#declined, …#toomany, …#other, …#offline, …#damaged",
  recoverLink: START_LINKS.recover,
  recoverLinkErrors: "…#damaged, …#offline, …#insecure",
  recoverServer: "drive.example.org",
  recoverServerErrors:
    "offline.…, insecure.…, old.…: server too old, own.…: needs the file, moved.…: not the key's server, http://…, a word without a dot",
  recovery:
    "any 32 characters; starting with H: other app, 0000…: unknown, 1111…: used; at the last step 2222…: used meanwhile, 3333…: offline once, 4444…: the list changes once, 5555…: an older key (server not checked)",
} as const;

/**
 * Rows of one page of recent changes; the engine's 100, small here so the eight example rows
 * need a second page and "load older" can be tried.
 */
export const MOCK_CHANGES_PAGE = 5;

/** The version "Update now" and the update check find (the mock app is 0.1.0). */
const MOCK_UPDATE_VERSION = "0.2.0";

/** The place the folder dialog of "Place for new folders" picks. */
export const MOCK_CHOSEN_LOCATION = "D:\\Sync";

/** The host of the "idn" pairing link before the window sees it in punycode. */
const IDN_HOST = "drïve.example.org";

export interface MockControls {
  /** Outcome of the next folder picker. */
  pick: "ok" | "existing" | Exclude<FolderRefusal, "wrongFolder"> | "wrongFolder" | "cancel";
  /** Outcome of the next folder dialog of "Place for new folders" in the settings. */
  location: "ok" | FolderLocationRefusal | "cancel";
  /**
   * The chosen place for new folders as the shell finds it at use: there and fine, gone (its
   * drive is not attached) or refused by the checks now (it lies in a folder that syncs since).
   */
  locationNow: "usable" | "unreachable" | "refused";
  /** Outcome of the next restore. */
  restore: "done" | "renamed" | "waitBudget" | "noSpace" | "expired" | "failed";
  save: "saved" | "inSync" | "inCloud" | "cancel";
  /**
   * The person's answer to the native confirmation of the shell (security review L2), asked
   * before a folder is deleted everywhere, before a device is added and before a new server key
   * is trusted.
   */
  nativeConfirm: "yes" | "no";
  /** The folder's list of exclusions is full: an answer to exclude comes back "full". */
  exclusionsFull: boolean;
  /**
   * `countGenerated` and `answerGenerated` wait until `releaseGenerated()`, as they do while the
   * engine hashes a large folder.
   */
  holdGenerated: boolean;
  /** What "Update now" finds; "off" is a build without an updater key (`About.updates`). */
  update: "upToDate" | "installed" | "off";
  /** How a new device answers the next pairing offer of this device. */
  pairAnswer: "link" | "typed" | "none";
  /** The name of the account's device the new device's name looks like, or null. */
  pairLookAlike: string | null;
  folderNumber: "number" | "offline";
  olderCheck: "stillOlder" | "resolved";
  /**
   * The next confirmed re-anchor finds many files that look encrypted and stops for them
   * instead ("held"), as the engine does before anything goes out.
   */
  reanchorHeld: boolean;
  clipboard: string;
  /** Files already at a place an account folder comes to (merge question, UX 6.5). */
  localFiles: number;
  /** The sister apps installed for this user (the Hangar family in the settings). */
  family: readonly FamilyApp[];
  /** The next call of any method fails with this code. */
  failNext: BackendErrorCode | null;
  /**
   * The first page of recent changes holds no rows but has more, as the engine answers when
   * its first pairs of versions changed nothing a person sees.
   */
  changesEmptyFirstPage: boolean;
  /** What "sync again" of an excluded directory answers: the entries both sides hold there. */
  includeCopies: number;
  /** Conflicts `settleConflicts` cannot end (a file open in another program). */
  conflictsInUse: number;
}

export interface MockOptions {
  scenario?: ScenarioId;
  /** Delay of every call in ms, so loading states are visible in the dev server. */
  latency?: number;
  /** Factor for the simulated waits (pairing, sync progress); 0 runs them at once. */
  timeScale?: number;
  /** Simulate sync progress over time. */
  animate?: boolean;
  now?: () => Millis;
  random?: () => number;
}

const DEFAULT_CONTROLS: MockControls = {
  pick: "ok",
  location: "ok",
  locationNow: "usable",
  restore: "done",
  save: "saved",
  nativeConfirm: "yes",
  exclusionsFull: false,
  holdGenerated: false,
  pairLookAlike: null,
  update: "installed",
  pairAnswer: "link",
  folderNumber: "number",
  olderCheck: "stillOlder",
  reanchorHeld: false,
  clipboard: MOCK_INPUTS.invite,
  localFiles: 0,
  family: ["hangar"],
  failNext: null,
  changesEmptyFirstPage: false,
  includeCopies: 0,
  conflictsInUse: 0,
};

export class MockBackend implements Backend {
  readonly kind = "mock";
  readonly controls: MockControls = { ...DEFAULT_CONTROLS };
  /** Calls in order, for tests. */
  readonly calls: string[] = [];
  /** The last tray model the window sent. */
  tray: TrayModel | null = null;
  /** How many tray models the window sent. */
  trayUpdates = 0;
  /** The last recovery sheet the window printed or saved. */
  sheet: RecoverySheetDocument | null = null;

  private state: MockState;
  private scenario: ScenarioId;
  private readonly listeners = new Set<(event: BackendEvent) => void>();
  private readonly latency: number;
  private readonly timeScale: number;
  private readonly animate: boolean;
  private readonly now: () => Millis;
  private readonly random: () => number;
  private timers = new Set<ReturnType<typeof setTimeout>>();
  private ticker: ReturnType<typeof setInterval> | null = null;
  /** Seconds the mock's first walk of a folder has taken so far. */
  private walkTicks = 0;
  private recovery: RecoveryCode | null = null;
  /** The code of a recovery between `recoverAccount` and `finishRecoveryCleanup`. */
  private recovering: string | null = null;
  /** A device another device added while the person chose (the 4444… code), once. */
  private recoveryAdded: Device | null = null;
  /** The server did not answer the last step once (the 3333… code). */
  private recoveryUnanswered = false;
  private offer: PairingOffer | null = null;
  private undoTokens = new Map<string, () => void>();
  /** Conflict versions that changed on the disk since the list (`editConflictVersion`). */
  private readonly editedVersions = new Set<string>();
  /** Places handed out with a token, as the shell keeps them (security review L2). */
  /** `kind`: what a picked folder is for, or "proposed" for a place the backend proposed. */
  private places = new Map<
    string,
    { path: string; name: string; kind: PickPurpose["kind"] | "proposed" }
  >();
  /** The place for new folders the person chose in the settings; null is the default. */
  private chosenLocation: string | null = null;
  private hiddenTrash = new Set<string>();
  private counter = 0;
  /** Calls of generated directories held by `controls.holdGenerated`. */
  private heldGenerated: (() => void)[] = [];
  /** Names of the calls `holdCalls` holds, and the calls waiting for `releaseCalls`. */
  private holding = new Set<string>();
  private heldCalls: ((fail: BackendErrorCode | null) => void)[] = [];
  /** Events sent before the window listened, delivered when it subscribes (like the shell). */
  private held: BackendEvent[] = [];
  private readonly trafficListeners = new Set<(sample: TrafficSample) => void>();
  private trafficTicker: ReturnType<typeof setInterval> | null = null;
  private traffic: TrafficHistory = { tick: 0, up: [], down: [], sent: 0, received: 0 };

  constructor(options: MockOptions = {}) {
    this.latency = options.latency ?? 0;
    this.timeScale = options.timeScale ?? 0;
    this.animate = options.animate ?? false;
    this.now = options.now ?? Date.now;
    this.random = options.random ?? Math.random;
    this.scenario = options.scenario ?? "upToDate";
    this.state = scenarioState(this.scenario, this.now());
    this.startTicker();
    this.announceScenario();
  }

  // -------------------------------------------------------------------------------------------
  // Mock controls

  get currentScenario(): ScenarioId {
    return this.scenario;
  }

  setScenario(id: ScenarioId): void {
    this.scenario = id;
    this.state = scenarioState(id, this.now());
    this.recovery = null;
    this.offer = null;
    this.places.clear();
    this.emitSnapshot();
    this.announceScenario();
  }

  /** The events a scenario starts with: a link the OS handed over, a folder that stopped. */
  private announceScenario(): void {
    const { startLink, removedHeads } = this.state;
    if (startLink) this.emit({ type: "openLink", link: startLink });
    if (removedHeads) this.emit({ type: "removedHeads", ...removedHeads });
  }

  /** Simulates the OS handing over a `hangar-drive://` link. */
  openLink(link: string): void {
    this.emit({ type: "openLink", link });
  }

  /** Simulates a folder another program proposed that the shell answers with a notice. */
  handOverFolder(notice: HandoverNotice): void {
    this.emit({ type: "folderHandover", notice });
  }

  /** Simulates a verb of the Explorer's context menu that the shell checked. */
  explorerRequest(request: ExplorerRequest): void {
    this.emit({ type: "explorerRequest", request });
  }

  /**
   * Simulates the network and the energy saver: `files` large files wait for `reason`; null lets
   * them go (they count as work under way then).
   */
  setTransferHold(reason: HoldReason | null, files = 3): void {
    if (reason) {
      this.state.sync.waitingMetered = files;
      this.state.sync.waitingReason = reason;
    } else {
      this.state.sync.pendingFiles += this.state.sync.waitingMetered;
      this.state.sync.waitingMetered = 0;
      this.state.sync.waitingReason = null;
    }
    this.emitSnapshot();
  }

  setCamera(on: boolean): void {
    this.state.camera = on;
    this.emitSnapshot();
  }

  /** Simulates the click on an OS notification. */
  clickNotification(warningId: string): void {
    this.emit({ type: "focusWarning", warningId });
  }

  /** Simulates a click in the native tray menu. */
  clickTray(actionId: string): void {
    this.emit({ type: "trayAction", actionId });
  }

  /** Simulates a new device that answers the open pairing offer. */
  answerOffer(path: "link" | "typed"): void {
    if (!this.offer) return;
    this.emit({
      type: "pairRequest",
      request: {
        offerId: this.offer.id,
        deviceName: "MacBook",
        path,
        safety: fx.numberRows(7),
        similarTo: this.controls.pairLookAlike,
      },
    });
  }

  /**
   * Takes one traffic reading of `up` and `down` bytes per second, as the shell's sampler does
   * once a second, and sends it to the traffic line.
   */
  pushTraffic(up: number, down: number): TrafficSample {
    const last = (values: readonly number[], value: number) => [...values, value].slice(-60);
    const t = this.traffic;
    this.traffic = {
      tick: t.tick + 1,
      up: last(t.up, up),
      down: last(t.down, down),
      sent: t.sent + up,
      received: t.received + down,
    };
    const sample = { ...this.traffic, up, down };
    for (const listener of this.trafficListeners) listener(sample);
    return sample;
  }

  /** Simulated rates while files sync: a few MB/s in the direction the folders move. */
  private simulatedRates(): [number, number] {
    const sync = this.state.sync;
    if (sync.pendingFiles === 0 || sync.pause || sync.connection.kind !== "online") return [0, 0];
    const kinds = new Set(this.state.folders.map((folder) => folder.status.kind));
    const rate = () => Math.round(1_500_000 + this.random() * 4_000_000);
    const down = kinds.has("downloading") ? rate() : 0;
    const up = kinds.has("uploading") || down === 0 ? rate() : 0;
    return [up, down];
  }

  dispose(): void {
    for (const timer of this.timers) clearTimeout(timer);
    this.timers.clear();
    if (this.ticker) clearInterval(this.ticker);
    this.ticker = null;
    if (this.trafficTicker) clearInterval(this.trafficTicker);
    this.trafficTicker = null;
    this.listeners.clear();
    this.trafficListeners.clear();
  }

  // -------------------------------------------------------------------------------------------
  // Plumbing

  /**
   * Holds every later call of these methods (by name, as `calls` starts them) until
   * `releaseCalls`, as every command waits while the engine works through a large folder.
   */
  holdCalls(...names: string[]): void {
    for (const name of names) this.holding.add(name);
  }

  /**
   * Lets the held calls go on, or fail with `fail`; later calls are not held any more. With
   * `lastFirst` the call held last goes on first, as the backend may finish commands it runs on
   * threads of their own in any order.
   */
  releaseCalls(fail: BackendErrorCode | null = null, lastFirst = false): void {
    this.holding.clear();
    const held = lastFirst ? [...this.heldCalls].reverse() : this.heldCalls;
    this.heldCalls = [];
    for (const resume of held) resume(fail);
  }

  /**
   * Sends the state again, as the engine's live progress does between slices of its work: while
   * a call is held, it still shows the state from before that call.
   */
  pushSnapshot(): void {
    this.emitSnapshot();
  }

  /**
   * Forgets every warning without sending a snapshot, as an engine whose questions were answered
   * elsewhere before a held call runs: an answer then takes none of them.
   */
  forgetWarnings(): void {
    this.state.warnings = [];
  }

  private async call(name: string): Promise<void> {
    this.calls.push(name);
    if (this.holding.has(name.split(":")[0] ?? name)) {
      const fail = await new Promise<BackendErrorCode | null>((resolve) => {
        this.heldCalls.push(resolve);
      });
      if (fail) throw new BackendError(fail, name);
    }
    if (this.latency > 0) {
      await new Promise((resolve) => setTimeout(resolve, this.latency));
    } else {
      await Promise.resolve();
    }
    const fail = this.controls.failNext;
    if (fail) {
      this.controls.failNext = null;
      throw new BackendError(fail, name);
    }
  }

  private later(ms: number, run: () => void): void {
    const timer = setTimeout(() => {
      this.timers.delete(timer);
      run();
    }, ms * this.timeScale);
    this.timers.add(timer);
  }

  private emit(event: BackendEvent): void {
    if (this.listeners.size === 0) {
      if (
        event.type === "openLink" ||
        event.type === "removedHeads" ||
        event.type === "folderHandover" ||
        event.type === "explorerRequest"
      ) {
        this.held.push(event);
      }
      return;
    }
    for (const listener of this.listeners) listener(event);
  }

  private snapshot(): Snapshot {
    const s = this.state;
    return {
      setup: s.setup,
      sync: { ...s.sync },
      folders: [...s.folders],
      activity: [...s.activity],
      warnings: [...s.warnings],
      notices: [...s.notices],
      storage: s.storage,
      account: s.account,
      remoteFolders: [...s.remoteFolders],
      deletedFolders: [...s.deletedFolders],
      env: { camera: s.camera },
    };
  }

  private emitSnapshot(): void {
    this.emit({ type: "snapshot", snapshot: this.snapshot() });
  }

  private startTicker(): void {
    if (!this.animate) return;
    this.trafficTicker = setInterval(() => {
      const [up, down] = this.simulatedRates();
      this.pushTraffic(up, down);
    }, 1000);
    this.ticker = setInterval(() => {
      // A preparation reads the disk; nothing is transferred meanwhile.
      if (this.advancePreparations()) {
        this.emitSnapshot();
        return;
      }
      const sync = this.state.sync;
      if (sync.pendingFiles === 0 || sync.pause || sync.connection.kind !== "online") return;
      const step = Math.min(sync.pendingFiles, 7);
      sync.pendingFiles -= step;
      sync.bytesLeft = Math.max(0, sync.bytesLeft - step * 7_000_000);
      this.state.folders = this.state.folders.map((folder) => {
        const status = folder.status;
        if (status.kind !== "uploading" && status.kind !== "downloading") return folder;
        const count = Math.max(0, status.count - step);
        return { ...folder, status: count === 0 ? { kind: "upToDate" } : { ...status, count } };
      });
      if (sync.pendingFiles === 0) {
        sync.lastSync = this.now();
        sync.lastFile = { name: "Urlaub 120.jpg", at: this.now() };
      }
      this.emitSnapshot();
    }, 1000);
  }

  /**
   * Moves every preparation on by about 95 MB of reading per second, a usual disk; a finished one
   * goes idle, and the first walk of a folder turns into its preparation after a few seconds.
   * Returns whether any folder still prepares.
   */
  private advancePreparations(): boolean {
    let any = false;
    this.state.folders = this.state.folders.map((folder) => {
      const phase = folder.phase;
      if (folder.status.kind === "paused" || folder.status.kind === "stopped") return folder;
      if (phase.kind === "scanning") {
        any = true;
        this.walkTicks += 1;
        if (this.walkTicks < 8) return folder;
        const files = 15_678;
        const bytes = 24_000_000_000;
        this.state.sync.pendingFiles += files;
        this.state.sync.bytesLeft += bytes;
        return {
          ...folder,
          status: { kind: "uploading", count: files },
          phase: {
            kind: "preparing",
            filesDone: 0,
            filesTotal: files,
            bytesDone: 0,
            bytesTotal: bytes,
          },
          bytes,
          fileCount: files,
        };
      }
      if (phase.kind !== "preparing") return folder;
      any = true;
      const step = 95_000_000;
      const bytesDone = Math.min(phase.bytesTotal, phase.bytesDone + step);
      if (bytesDone >= phase.bytesTotal) {
        // The mock sends what was prepared at once.
        this.state.sync.pendingFiles = Math.max(0, this.state.sync.pendingFiles - phase.filesTotal);
        this.state.sync.bytesLeft = Math.max(0, this.state.sync.bytesLeft - phase.bytesTotal);
        return { ...folder, status: { kind: "upToDate" }, phase: { kind: "idle" } };
      }
      const filesDone = Math.min(
        phase.filesTotal,
        Math.round((phase.filesTotal * bytesDone) / Math.max(1, phase.bytesTotal)),
      );
      return { ...folder, phase: { ...phase, bytesDone, filesDone } };
    });
    return any;
  }

  private id(prefix: string): string {
    this.counter += 1;
    return `${prefix}-${String(this.counter)}`;
  }

  private removeWarning(id: string): void {
    this.state.warnings = this.state.warnings.filter((warning) => warning.id !== id);
  }

  private setStatus(folderId: FolderId, status: MockState["folders"][number]["status"]): void {
    this.state.folders = this.state.folders.map((folder) =>
      folder.id === folderId ? { ...folder, status } : folder,
    );
  }

  private folderName(folderId: FolderId): string {
    return this.state.folders.find((folder) => folder.id === folderId)?.name ?? folderId;
  }

  /** Hands out a place under a fresh token. */
  private place(
    path: string,
    name: string,
    kind: PickPurpose["kind"] | "proposed" = "proposed",
  ): FolderPlace {
    const token = this.id("place");
    this.places.set(token, { path, name, kind });
    return { path, name, token };
  }

  /** The place a token names; an unknown token is refused like the shell does. */
  private placeOf(
    token: string,
    command: string,
  ): { path: string; name: string; kind: PickPurpose["kind"] | "proposed" } {
    const found = this.places.get(token);
    if (!found) throw new BackendError("unexpected", command, "unknown place token");
    return found;
  }

  private undoable(revert: () => void): string {
    const token = this.id("undo");
    this.undoTokens.set(token, revert);
    return token;
  }

  private syncConflictBanner(): void {
    const count = this.state.conflicts.length;
    const others = this.state.warnings.filter((warning) => warning.kind !== "conflicts");
    const had = this.state.warnings.some((warning) => warning.kind === "conflicts");
    this.state.warnings =
      had && count > 0 ? [...others, { kind: "conflicts", id: "w-conflicts", count }] : others;
  }

  private syncNamesBanner(): void {
    const count = this.state.nameIssues.length;
    const others = this.state.warnings.filter((warning) => warning.kind !== "names");
    const had = this.state.warnings.some((warning) => warning.kind === "names");
    this.state.warnings =
      had && count > 0 ? [...others, { kind: "names", id: "w-names", count }] : others;
  }

  // -------------------------------------------------------------------------------------------
  // Backend

  async getSnapshot(): Promise<Snapshot> {
    await this.call("getSnapshot");
    return this.snapshot();
  }

  subscribe(listener: (event: BackendEvent) => void): Unsubscribe {
    this.listeners.add(listener);
    const held = this.held;
    this.held = [];
    if (held.length > 0) {
      void Promise.resolve().then(() => {
        for (const event of held) listener(event);
      });
    }
    return () => {
      this.listeners.delete(listener);
    };
  }

  // Not through `call`: the traffic line asks on its own when it mounts, and must neither take
  // a failure a test set up for an action (`failNext`) nor show up in the recorded calls.
  getTraffic(): Promise<TrafficHistory> {
    return Promise.resolve({ ...this.traffic });
  }

  subscribeTraffic(listener: (sample: TrafficSample) => void): Unsubscribe {
    this.trafficListeners.add(listener);
    return () => {
      this.trafficListeners.delete(listener);
    };
  }

  async readClipboardText(): Promise<string> {
    await this.call("readClipboardText");
    return readableClipboard(this.controls.clipboard);
  }

  async checkInvite(link: string): Promise<Result<InviteCheck, InviteError>> {
    await this.call("checkInvite");
    return parseInvite(link);
  }

  async inspectLink(link: string): Promise<Result<InspectedLink, LinkError>> {
    await this.call("inspectLink");
    // Like the engine's parsers: a link with white space is not a link (the window cleans it).
    if (hasSpace(link)) return { ok: false, error: "notALink" };
    const kind = linkKind(link);
    if (kind === null) return { ok: false, error: "notALink" };
    if (kind === "invite") {
      const invite = parseInvite(link);
      if (invite.ok) return { ok: true, value: { kind, ...invite.value } };
      return { ok: false, error: invite.error === "insecure" ? "insecure" : "damaged" };
    }
    const fragment = (link.split("#")[1] ?? "").toLowerCase();
    if (fragment === "damaged") return { ok: false, error: "damaged" };
    if (fragment === "insecure") return { ok: false, error: "insecure" };
    return {
      ok: true,
      value: {
        kind,
        host: fragment === "idn" ? new URL(`https://${IDN_HOST}/`).hostname : fx.HOST,
        account: fragment === "stranger" ? fx.STRANGER_ACCOUNT : fx.ACCOUNT,
        pinned: fragment === "pin",
      },
    };
  }

  async defaultDeviceName(): Promise<string> {
    await this.call("defaultDeviceName");
    return fx.THIS_DEVICE;
  }

  async beginAccount(
    link: string,
    deviceName: string,
  ): Promise<Result<RecoveryCode, InviteError | NameError>> {
    await this.call("beginAccount");
    const invite = parseInvite(link);
    if (!invite.ok) return invite;
    const nameError = strictNameProblem(deviceName);
    if (nameError) return { ok: false, error: nameError };
    this.recovery = this.newRecoveryCode();
    return { ok: true, value: this.recovery };
  }

  private newRecoveryCode(): RecoveryCode {
    return {
      groups: fx.recoveryCode(this.random),
      checkGroup: 2 + Math.floor(this.random() * 7),
      sheet: {
        serverUrl: `https://${fx.HOST}/`,
        serverId: fx.SERVER_ID,
        accountId: fx.ACCOUNT,
        genesisAnchor: fx.GENESIS,
        pin: null,
        link: START_LINKS.recover,
      },
    };
  }

  async printRecoverySheet(document: RecoverySheetDocument): Promise<void> {
    await this.call("printRecoverySheet");
    this.sheet = document;
  }

  async saveRecoveryFile(document: RecoverySheetDocument): Promise<SaveResult> {
    await this.call("saveRecoveryFile");
    this.sheet = document;
    return this.saveResult(`${fx.HOME}\\Documents\\${document.fileName}`);
  }

  private saveResult(path: string): SaveResult {
    switch (this.controls.save) {
      case "saved":
        return { kind: "saved", path };
      case "inSync":
        return { kind: "inSyncFolder" };
      case "inCloud":
        return { kind: "inCloudFolder" };
      case "cancel":
        return { kind: "cancelled" };
    }
  }

  async copyRecoveryCode(): Promise<void> {
    await this.call("copyRecoveryCode");
  }

  async confirmRecoveryGroup(group: string): Promise<RecoveryCheck> {
    await this.call("confirmRecoveryGroup");
    const code = this.recovery;
    if (!code) return "wrong";
    const expected = code.groups[code.checkGroup - 1];
    if (normalizeCode(group) !== expected) return "wrong";
    // A renewed code of a set-up account asks natively before it replaces the old one.
    if (this.state.setup === "done" && this.controls.nativeConfirm === "no") return "declined";
    this.state.recoveryCreated = this.now();
    this.state.recoveryReminder = { due: false, reason: null };
    // As the engine: the confirmed group of a new setup creates the account, and the setup goes
    // on with its last step, the first folder (`setup: "folder"`).
    if (this.state.setup === "needed") {
      this.state.setup = "folder";
      this.emitSnapshot();
    }
    // As the engine: a confirmed code ends "no valid recovery code" and "new key needed".
    const left = this.state.warnings.filter(
      (warning) => warning.kind !== "noRecoveryCode" && warning.kind !== "renewKey",
    );
    if (left.length < this.state.warnings.length) {
      this.state.warnings = left;
      this.emitSnapshot();
    }
    return "confirmed";
  }

  async defaultFolderPlace(): Promise<FolderPlace> {
    await this.call("defaultFolderPlace");
    // As the shell: the default place is the first folder itself, a chosen place gets a new
    // folder in it (the mock's chosen place is empty).
    if (this.location().kind === "chosen") {
      return this.place(`${this.locationBase()}\\Hangar Drive`, "Hangar Drive");
    }
    const base = this.locationBase();
    return this.place(base, base.split("\\").at(-1) ?? "Hangar Drive");
  }

  async pickFolder(purpose: PickPurpose): Promise<PickResult> {
    await this.call("pickFolder");
    return this.pick(purpose);
  }

  private pick(purpose: PickPurpose): PickResult {
    const choice = this.controls.pick;
    switch (choice) {
      case "cancel":
        return { kind: "cancelled" };
      case "ok":
        return purpose.kind === "new" || purpose.kind === "setup"
          ? {
              kind: "picked",
              ...this.place(`${fx.HOME}\\Projekte 2027`, "Projekte 2027", purpose.kind),
            }
          : { kind: "picked", ...this.place(`${fx.HOME}\\Neu`, "Neu", purpose.kind) };
      case "existing":
        return {
          kind: "picked",
          ...this.place(`${fx.HOME}\\Bilder`, "Bilder", purpose.kind),
        };
      default:
        return {
          kind: "refused",
          reason: choice,
          folder: choice === "nested" ? "Hangar Drive" : null,
        };
    }
  }

  async countLocalFiles(token: string): Promise<number> {
    await this.call("countLocalFiles");
    const { path } = this.placeOf(token, "countLocalFiles");
    if (this.timeScale > 0)
      await new Promise((resolve) => setTimeout(resolve, 900 * this.timeScale));
    if (path.endsWith("\\Bilder")) return 214;
    return this.controls.localFiles;
  }

  async finishSetup(token: string): Promise<Confirmation> {
    await this.call("finishSetup");
    // As the shell: a first folder that holds files is added only after a native yes.
    if (this.declinesJoin(token)) return "declined";
    const { path, name } = this.placeOf(token, "finishSetup");
    this.places.delete(token);
    const fresh = baseState(this.now());
    this.state = {
      ...fresh,
      folders: [
        {
          id: "f-main",
          name,
          path,
          status: { kind: "upToDate" },
          phase: { kind: "idle" },
          freezeDays: null,
          notSyncedCount: 0,
          heldCount: 0,
          bytes: 48_200_000,
          fileCount: 312,
          excludedCount: 0,
          oldGitBytes: 0,
        },
      ],
      activity: [],
      remoteFolders: [],
      deletedFolders: [],
      conflicts: [],
      nameIssues: [],
      storage: { used: 0, quota: 100_000_000_000 },
      account: { host: fx.HOST, retentionDays: 30, hasOtherDevices: false },
      devices: [fx.devices(this.now())[0]].filter(
        (device): device is Device => device !== undefined,
      ),
    };
    this.state.sync.lastFile = null;
    this.emitSnapshot();
    return "confirmed";
  }

  async scanWithCamera(): Promise<string | null> {
    await this.call("scanWithCamera");
    return this.state.camera ? MOCK_INPUTS.pair : null;
  }

  async startPairing(
    input: PairInput,
    deviceName: string,
  ): Promise<Result<PairWaiting, PairError | NameError>> {
    await this.call("startPairing");
    const parsed =
      input.kind === "link" ? parsePairLink(input.link) : parseTyped(input.server, input.code);
    if (!parsed.ok) return parsed;
    const nameError = strictNameProblem(deviceName);
    if (nameError) return { ok: false, error: nameError };
    const outcome = parsed.value;
    // The account this device joins decides which devices it sees right after (N2).
    const stranger = input.kind === "link" && input.link.toLowerCase().endsWith("#stranger");
    this.state.devices = stranger ? fx.strangerDevices(this.now()) : fx.devices(this.now());
    this.later(2500, () => {
      // As the engine: the joined account is stored (setup "done") before the result goes out.
      if (outcome === "ok") {
        this.state.setup = "done";
        this.emitSnapshot();
      }
      this.emit({
        type: "pairResult",
        result: outcome === "ok" ? { kind: "joined" } : { kind: "failed", error: outcome },
      });
    });
    return { ok: true, value: { path: input.kind, safety: fx.numberRows(7) } };
  }

  async cancelPairing(): Promise<void> {
    await this.call("cancelPairing");
    for (const timer of this.timers) clearTimeout(timer);
    this.timers.clear();
  }

  async listAccountFolders(): Promise<{ folders: AccountFolder[]; free: number }> {
    await this.call("listAccountFolders");
    const proposal = (id: string, name: string, size: number): AccountFolder => {
      // Always a new folder below the place for new folders, never one of the home folder (H1, N8).
      const place = this.place(`${this.locationBase()}\\${name}`, name);
      return { id, name, size, proposedPath: place.path, proposedToken: place.token };
    };
    // The account's folders, and any other folder the other devices have (scenarios add some).
    const known = [
      { id: "f-main", name: "Hangar Drive", size: 12_400_000_000 },
      { id: "f-photos", name: "Fotos", size: 48_000_000_000 },
      { id: "f-music", name: "Musik", size: 18_300_000_000 },
    ];
    const more = this.state.remoteFolders.filter(
      (folder) => !known.some((item) => item.id === folder.id),
    );
    const folders = [...known, ...more].map((folder) =>
      proposal(folder.id, folder.name, folder.size),
    );
    return { folders, free: 120_000_000_000 };
  }

  async joinFolders(choices: readonly FolderChoice[]): Promise<readonly FolderId[]> {
    await this.call("joinFolders");
    const declined = choices
      .filter((choice) => this.declinesJoin(choice.token))
      .map((choice) => choice.folderId);
    const joined = choices.filter((choice) => !declined.includes(choice.folderId));
    if (joined.length === 0) return declined;
    const now = this.now();
    const all = await this.listAccountFoldersQuiet();
    this.state = {
      ...baseState(now),
      folders: joined.map((choice) => ({
        id: choice.folderId,
        name: all.find((folder) => folder.id === choice.folderId)?.name ?? choice.folderId,
        path: this.placeOf(choice.token, "joinFolders").path,
        status: { kind: "downloading", count: 240 },
        phase: { kind: "idle" },
        freezeDays: null,
        notSyncedCount: 0,
        heldCount: 0,
        bytes: null,
        fileCount: null,
        excludedCount: 0,
        oldGitBytes: 0,
      })),
      activity: [],
      conflicts: [],
      nameIssues: [],
    };
    this.state.sync.pendingFiles = 240;
    this.state.sync.bytesLeft = 9_800_000_000;
    this.emitSnapshot();
    return declined;
  }

  /** The shell's native question for a place that holds files (H1), answered by the controls. */
  private declinesJoin(token: string): boolean {
    const { path } = this.placeOf(token, "join");
    const files = path.endsWith("\\Bilder") ? 214 : this.controls.localFiles;
    return files > 0 && this.controls.nativeConfirm === "no";
  }

  private listAccountFoldersQuiet(): Promise<{ id: string; name: string }[]> {
    return Promise.resolve([
      { id: "f-main", name: "Hangar Drive" },
      { id: "f-photos", name: "Fotos" },
      { id: "f-music", name: "Musik" },
    ]);
  }

  async recoverAccount(
    sheet: string,
    code: string,
    deviceName: string,
  ): Promise<Result<null, RecoverError | NameError>> {
    await this.call("recoverAccount");
    const link = sheet;
    if (hasSpace(link) || linkKind(link) !== "recover") return { ok: false, error: "unknown" };
    const fragment = (link.split("#")[1] ?? "").toLowerCase();
    if (fragment === "insecure") return { ok: false, error: "insecure" };
    if (fragment === "offline") return { ok: false, error: "unreachable" };
    if (fragment === "damaged") return { ok: false, error: "unknown" };
    if (fragment === "foreign") return { ok: false, error: "wrongSheet" };
    return this.startRecovery(code, deviceName, () => null);
  }

  /** What both ways into a recovery share; `server` answers for the server, asked last. */
  private startRecovery(
    code: string,
    deviceName: string,
    server: () => RecoverError | null,
  ): Result<null, RecoverError | NameError> {
    const nameError = strictNameProblem(deviceName);
    if (nameError) return { ok: false, error: nameError };
    const clean = normalizeCode(code);
    if (clean.startsWith("H") && clean.length === 32) return { ok: false, error: "otherApp" };
    if (!/^[0-9A-HJKMNP-TV-Z]{32}$/.test(clean)) return { ok: false, error: "typo" };
    const refused = server();
    if (refused) return { ok: false, error: refused };
    if (clean.startsWith("0000")) return { ok: false, error: "unknown" };
    if (clean.startsWith("1111")) return { ok: false, error: "used" };
    // As the engine: an earlier attempt that is still pending lets its device join first, so the
    // account exists from here on and the last step needs no second change.
    if (this.state.warnings.some((warning) => warning.kind === "recoveryPending")) {
      this.state.warnings = this.state.warnings.filter(
        (warning) => warning.kind !== "recoveryPending",
      );
      this.state.setup = "done";
      this.emitSnapshot();
    }
    // As the engine: signed in as the recovery device, nothing written yet.
    this.recovering = clean;
    this.recoveryAdded = null;
    this.recoveryUnanswered = false;
    return { ok: true, value: null };
  }

  /**
   * As the engine: the same recovery without the link. The server's name picks the case (see
   * MOCK_INPUTS); a key that starts with 5555 is an older one that cannot check the server.
   */
  async recoverWithKey(
    server: string,
    key: string,
    deviceName: string,
  ): Promise<Result<{ readonly verified: boolean }, RecoverError | NameError>> {
    await this.call("recoverWithKey");
    const host = server.replace(/^https:\/\//i, "").replace(/\/.*$/, "");
    if (/^http:\/\//i.test(server)) return { ok: false, error: "insecure" };
    if (!/^[a-z0-9-]+(\.[a-z0-9-]+)+(:\d+)?$/i.test(host))
      return { ok: false, error: "badAddress" };
    const started = this.startRecovery(key, deviceName, () => {
      if (host.startsWith("offline.")) return "unreachable";
      if (host.startsWith("insecure.")) return "insecure";
      if (host.startsWith("old.")) return "serverTooOld";
      if (host.startsWith("own.")) return "needsFile";
      if (host.startsWith("moved.")) return "wrongSheet";
      return null;
    });
    if (!started.ok) return started;
    return { ok: true, value: { verified: !normalizeCode(key).startsWith("5555") } };
  }

  async setDeviceName(name: string): Promise<Result<null, DeviceNameError>> {
    await this.call("setDeviceName");
    const nameError = strictNameProblem(name);
    return nameError ? { ok: false, error: nameError } : { ok: true, value: null };
  }

  /**
   * As the shell: a name that looks like another device's (here: equal ignoring case) is taken
   * only after the native question; "no" there answers `looksLike`.
   */
  private looksLikeOther(deviceId: DeviceId, name: string): boolean {
    const folded = name.toLocaleLowerCase();
    return this.state.devices.some(
      (device) => device.id !== deviceId && device.name.toLocaleLowerCase() === folded,
    );
  }

  /** As the engine before the join: from the device log, without the sealed names. */
  async recoveryDevices(): Promise<readonly Device[]> {
    await this.call("recoveryDevices");
    const listed = this.recoveryAdded
      ? [...fx.devices(this.now()), this.recoveryAdded]
      : fx.devices(this.now());
    return listed.map((device): Device => ({
      ...device,
      name: "",
      kind: "laptop",
      isThis: false,
      lastSeen: null,
    }));
  }

  /**
   * As the engine: the one step that adds this device; the account exists only afterwards. A
   * device added meanwhile (4444…, once) asks for a new choice, a server that does not answer
   * (3333…, once) for another try; a code another device made unusable meanwhile (2222…) ends
   * the recovery. Without a recovery in progress the engine refuses.
   */
  async finishRecoveryCleanup(
    remove: readonly DeviceId[],
  ): Promise<Result<RecoveryCode | null, RecoveryCleanupError>> {
    await this.call(`finishRecoveryCleanup:${String(remove.length)}`);
    if (remove.length > 0 && this.controls.nativeConfirm === "no") return { ok: true, value: null };
    const code = this.recovering;
    if (code?.startsWith("4444") && this.recoveryAdded === null) {
      const now = this.now();
      this.recoveryAdded = {
        id: "d-new",
        name: "",
        kind: "laptop",
        isThis: false,
        lastSeen: null,
        added: now,
      };
      return { ok: false, error: "listChanged" };
    }
    if (code === null) throw new BackendError("unexpected", "finishRecoveryCleanup");
    if (code.startsWith("3333") && !this.recoveryUnanswered) {
      this.recoveryUnanswered = true;
      return { ok: false, error: "unreachable" };
    }
    this.recovering = null;
    this.recoveryAdded = null;
    if (code.startsWith("2222")) return { ok: false, error: "used" };
    this.recovery = this.newRecoveryCode();
    this.state.setup = "done";
    this.emitSnapshot();
    return { ok: true, value: this.recovery };
  }

  // Everyday

  async openFolder(folderId: FolderId | null, path?: string): Promise<void> {
    await this.call(`openFolder:${folderId ?? "default"}${path ? `:${path}` : ""}`);
  }

  async editIgnoreFile(folderId: FolderId): Promise<void> {
    await this.call(`editIgnoreFile:${folderId}`);
  }

  async editGlobalIgnoreFile(): Promise<void> {
    await this.call("editGlobalIgnoreFile");
  }

  async resolveIgnoreChange(warningId: string, accept: boolean): Promise<IgnoreAnswer> {
    await this.call(`resolveIgnoreChange:${accept ? "accept" : "keep"}`);
    if (accept && this.controls.nativeConfirm === "no") return { kind: "declined" };
    const warning = this.state.warnings.find((item) => item.id === warningId);
    if (warning?.kind !== "ignoreHeld") return { kind: "stale" };
    this.removeWarning(warningId);
    // As the engine: a change taken over is named like any change of the list.
    if (accept) {
      this.state.warnings = [
        ...this.state.warnings,
        {
          kind: "ignoreChanged",
          id: `ignoreChanged-${warning.folderId}`,
          folderId: warning.folderId,
          folderName: warning.folderName,
          device: warning.device,
          ignored: warning.count,
          freed: 0,
          global: false,
        },
      ];
    }
    this.emitSnapshot();
    return { kind: accept ? "accepted" : "kept" };
  }

  async pause(duration: PauseDuration): Promise<void> {
    await this.call(`pause:${duration}`);
    this.state.sync.pause = { until: pauseUntil(duration, this.now()) };
    this.emitSnapshot();
  }

  async resume(): Promise<void> {
    await this.call("resume");
    this.state.sync.pause = null;
    this.state.folders = this.state.folders.map((folder) =>
      folder.status.kind === "paused" ? { ...folder, status: { kind: "upToDate" } } : folder,
    );
    this.emitSnapshot();
  }

  async syncNow(): Promise<void> {
    await this.call("syncNow");
    const waiting = this.state.sync.waitingMetered;
    this.state.sync.waitingMetered = 0;
    this.state.sync.waitingReason = null;
    this.state.sync.pendingFiles += waiting;
    this.emitSnapshot();
  }

  async retryConnection(): Promise<void> {
    await this.call("retryConnection");
    this.state.sync.connection = { kind: "online" };
    this.state.sync.lastSync = this.now();
    this.emitSnapshot();
  }

  async pauseFolder(folderId: FolderId): Promise<void> {
    await this.call("pauseFolder");
    this.setStatus(folderId, { kind: "paused" });
    this.emitSnapshot();
  }

  async resumeFolder(folderId: FolderId): Promise<void> {
    await this.call("resumeFolder");
    this.setStatus(folderId, { kind: "upToDate" });
    this.emitSnapshot();
  }

  async addFolder(token: string): Promise<void> {
    await this.call("addFolder");
    const { path, name, kind } = this.placeOf(token, "addFolder");
    // As the shell: only a folder picked as another folder of this device (security review L2).
    if (kind !== "new")
      throw new BackendError("unexpected", "addFolder", "place of another purpose");
    this.places.delete(token);
    this.state.folders = [
      ...this.state.folders,
      {
        id: this.id("f"),
        name,
        path,
        status: { kind: "uploading", count: 12 },
        phase: { kind: "idle" },
        freezeDays: null,
        notSyncedCount: 0,
        heldCount: 0,
        bytes: null,
        fileCount: null,
        excludedCount: 0,
        oldGitBytes: 0,
      },
    ];
    this.firstFolderAdded();
    this.emitSnapshot();
  }

  /** As the engine: the first folder this device adds, whichever way, ends the setup. */
  private firstFolderAdded(): void {
    if (this.state.setup === "folder") this.state.setup = "done";
  }

  async addAccountFolder(folderId: FolderId, token: string): Promise<JoinOutcome> {
    await this.call("addAccountFolder");
    if (this.declinesJoin(token)) return "declined";
    const { path } = this.placeOf(token, "addAccountFolder");
    this.places.delete(token);
    const remote = this.state.remoteFolders.find((folder) => folder.id === folderId);
    const deleted = this.state.deletedFolders.find((folder) => folder.id === folderId);
    const name = remote?.name ?? deleted?.name ?? folderId;
    this.state.remoteFolders = this.state.remoteFolders.filter((folder) => folder.id !== folderId);
    this.state.folders = [
      ...this.state.folders,
      {
        id: folderId,
        name,
        path,
        status: { kind: "downloading", count: 86 },
        phase: { kind: "idle" },
        freezeDays: null,
        notSyncedCount: 0,
        heldCount: 0,
        bytes: null,
        fileCount: null,
        excludedCount: 0,
        oldGitBytes: 0,
      },
    ];
    this.firstFolderAdded();
    this.emitSnapshot();
    return "joined";
  }

  async stopFolder(folderId: FolderId): Promise<void> {
    await this.call("stopFolder");
    const folder = this.state.folders.find((item) => item.id === folderId);
    // As the shell: stopping the notes folder through the general command ends its consent.
    if (folderId === this.state.notes.notesFolderId) this.endNotes();
    this.state.folders = this.state.folders.filter((item) => item.id !== folderId);
    if (folder) {
      this.state.remoteFolders = [
        ...this.state.remoteFolders,
        { id: folder.id, name: folder.name, size: 4_000_000_000 },
      ];
    }
    this.state.warnings = this.state.warnings.filter(
      (warning) => !("folderId" in warning) || warning.folderId !== folderId,
    );
    this.emitSnapshot();
  }

  async deleteFolderEverywhere(folderId: FolderId): Promise<DeleteOutcome> {
    await this.call("deleteFolderEverywhere");
    if (this.controls.nativeConfirm === "no") return "kept";
    const folder = this.state.folders.find((item) => item.id === folderId);
    this.state.folders = this.state.folders.filter((item) => item.id !== folderId);
    if (folder) {
      this.state.deletedFolders = [
        ...this.state.deletedFolders,
        { id: folder.id, name: folder.name, daysLeft: this.state.account?.retentionDays ?? 30 },
      ];
    }
    this.emitSnapshot();
    return "deleted";
  }

  async restoreDeletedFolder(folderId: FolderId): Promise<void> {
    await this.call("restoreDeletedFolder");
    const deleted = this.state.deletedFolders.find((folder) => folder.id === folderId);
    this.state.deletedFolders = this.state.deletedFolders.filter(
      (folder) => folder.id !== folderId,
    );
    if (deleted) {
      this.state.remoteFolders = [
        ...this.state.remoteFolders,
        { id: deleted.id, name: deleted.name, size: 2_100_000_000 },
      ];
    }
    this.emitSnapshot();
  }

  async listNotSynced(folderId: FolderId): Promise<readonly NotSyncedEntry[]> {
    await this.call(`listNotSynced:${folderId}`);
    const held = this.state.folders.find((folder) => folder.id === folderId)?.heldCount ?? 0;
    if (held > 0) return fx.heldFiles(this.now(), held);
    return folderId === fx.NOTES_FOLDER_ID ? fx.notesNotSynced() : fx.notSynced();
  }

  async listExclusions(folderId: FolderId): Promise<readonly GeneratedEntry[]> {
    await this.call(`listExclusions:${folderId}`);
    return [...(this.state.exclusions[folderId] ?? [])];
  }

  /** Lets every held call of generated directories go on (`controls.holdGenerated`). */
  releaseGenerated(): void {
    const held = this.heldGenerated;
    this.heldGenerated = [];
    for (const resume of held) resume();
  }

  private async waitIfHeld(): Promise<void> {
    if (!this.controls.holdGenerated) return;
    await new Promise<void>((resolve) => {
      this.heldGenerated.push(resolve);
    });
  }

  async countGenerated(folderId: FolderId): Promise<readonly GeneratedFiles[]> {
    await this.call(`countGenerated:${folderId}`);
    await this.waitIfHeld();
    const warning = this.state.warnings.find(
      (w) => w.kind === "generated" && w.folderId === folderId,
    );
    if (warning?.kind !== "generated") return [];
    // A stable count per entry, the first at the limit ("more than"), and from the fifth on
    // none: the engine's counting budget of one listing ran out before them.
    return warning.entries.map((entry, index) => ({
      id: entry.id,
      files: index === 0 ? GENERATED_COUNT_LIMIT : index >= 4 ? null : 40 + index * 1_311,
    }));
  }

  async answerGenerated(
    folderId: FolderId,
    entryIds: readonly string[],
    exclude: boolean,
  ): Promise<GeneratedAnswer> {
    await this.call(`answerGenerated:${folderId}:${entryIds.join(",")}:${String(exclude)}`);
    await this.waitIfHeld();
    const warning = this.state.warnings.find(
      (w) => w.kind === "generated" && w.folderId === folderId,
    );
    if (warning?.kind !== "generated") return { kind: "done", count: 0 };
    if (exclude && this.controls.exclusionsFull) return { kind: "full" };
    const answered = warning.entries.filter((entry) => entryIds.includes(entry.id));
    const left = warning.entries.filter((entry) => !entryIds.includes(entry.id));
    this.state.warnings = this.state.warnings.flatMap((w) =>
      w !== warning ? [w] : left.length > 0 ? [{ ...warning, entries: left }] : [],
    );
    if (exclude) {
      const list = [...(this.state.exclusions[folderId] ?? []), ...answered];
      this.state.exclusions = { ...this.state.exclusions, [folderId]: list };
      this.state.folders = this.state.folders.map((folder) =>
        folder.id === folderId ? { ...folder, excludedCount: list.length } : folder,
      );
    }
    this.emitSnapshot();
    return { kind: "done", count: answered.length };
  }

  async includeExcluded(folderId: FolderId, entryId: string): Promise<number> {
    await this.call(`includeExcluded:${folderId}:${entryId}`);
    const list = this.state.exclusions[folderId] ?? [];
    if (!list.some((entry) => entry.id === entryId)) {
      throw new BackendError("unexpected", "includeExcluded");
    }
    const left = list.filter((entry) => entry.id !== entryId);
    this.state.exclusions = { ...this.state.exclusions, [folderId]: left };
    this.state.folders = this.state.folders.map((folder) =>
      folder.id === folderId ? { ...folder, excludedCount: left.length } : folder,
    );
    // As the engine: the quiet notice names only what is still excluded.
    this.state.warnings = this.state.warnings.flatMap((warning) => {
      if (warning.kind !== "generatedExcluded" || warning.folderId !== folderId) return [warning];
      const entries = warning.entries.filter((entry) => entry.id !== entryId);
      return entries.length > 0 ? [{ ...warning, entries }] : [];
    });
    this.emitSnapshot();
    return this.controls.includeCopies;
  }

  async removeOldGit(folderId: FolderId): Promise<boolean> {
    await this.call(`removeOldGit:${folderId}`);
    if (!this.state.folders.some((folder) => folder.id === folderId)) {
      throw new BackendError("unexpected", "removeOldGit");
    }
    // The shell's native question naming the size, answered "no".
    if (this.controls.nativeConfirm === "no") return false;
    this.state.folders = this.state.folders.map((folder) =>
      folder.id === folderId ? { ...folder, oldGitBytes: 0 } : folder,
    );
    this.emitSnapshot();
    return true;
  }

  async getFolderNumber(
    folderId: FolderId,
  ): Promise<{ kind: "number"; number: NumberRows } | { kind: "offline" }> {
    await this.call(`getFolderNumber:${folderId}`);
    return this.controls.folderNumber === "offline"
      ? { kind: "offline" }
      : { kind: "number", number: fx.numberRows(folderId.length * 31) };
  }

  async restoreRemoteDeleted(activityId: string): Promise<number> {
    await this.call("restoreRemoteDeleted");
    const entry = this.state.activity.find((item) => item.id === activityId);
    return entry?.kind === "remoteDeleted" ? entry.count : 0;
  }

  // Problems

  async listMassDelete(warningId: string): Promise<readonly string[]> {
    await this.call("listMassDelete");
    const warning = this.state.warnings.find((item) => item.id === warningId);
    return fx.massDeleteList(warning?.kind === "massDelete" ? warning.count : 0);
  }

  async resolveMassDelete(
    warningId: string,
    decision: "restore" | "delete",
  ): Promise<MassDeleteOutcome> {
    await this.call(`resolveMassDelete:${decision}`);
    if (decision === "delete" && this.controls.nativeConfirm === "no") return { kind: "declined" };
    const warning = this.state.warnings.find((item) => item.id === warningId);
    this.removeWarning(warningId);
    this.emitSnapshot();
    return { kind: "resolved", count: warning?.kind === "massDelete" ? warning.count : 0 };
  }

  async listIncomingDelete(warningId: string): Promise<readonly string[]> {
    await this.call("listIncomingDelete");
    const warning = this.state.warnings.find((item) => item.id === warningId);
    return fx.massDeleteList(warning?.kind === "incomingDelete" ? warning.count : 0);
  }

  async resolveIncomingDelete(
    warningId: string,
    decision: "restore" | "delete",
  ): Promise<MassDeleteOutcome> {
    await this.call(`resolveIncomingDelete:${decision}`);
    if (decision === "delete" && this.controls.nativeConfirm === "no") return { kind: "declined" };
    const warning = this.state.warnings.find((item) => item.id === warningId);
    this.removeWarning(warningId);
    this.emitSnapshot();
    return { kind: "resolved", count: warning?.kind === "incomingDelete" ? warning.count : 0 };
  }

  async resolveSuspicious(
    warningId: string,
    decision: "revert" | "continue",
  ): Promise<MassDeleteOutcome> {
    await this.call(`resolveSuspicious:${decision}`);
    if (this.controls.nativeConfirm === "no") {
      return { kind: "declined" };
    }
    const warning = this.state.warnings.find((item) => item.id === warningId);
    if (warning?.kind !== "suspiciousChanges") {
      throw new BackendError("unexpected", "resolveSuspicious", "unknown warning");
    }
    this.removeWarning(warningId);
    this.state.folders = this.state.folders.map((folder) =>
      folder.id === warning.folderId ? { ...folder, status: { kind: "upToDate" } } : folder,
    );
    this.emitSnapshot();
    return { kind: "resolved", count: warning.count };
  }

  async findMissingFolder(folderId: FolderId): Promise<PickResult> {
    await this.call("findMissingFolder");
    const result = this.pick({ kind: "find", folderId });
    if (result.kind === "picked") {
      this.state.warnings = this.state.warnings.filter(
        (warning) => !(warning.kind === "missingFolder" && warning.folderId === folderId),
      );
      this.state.folders = this.state.folders.map((folder) =>
        folder.id === folderId
          ? { ...folder, path: result.path, status: { kind: "upToDate" } }
          : folder,
      );
      this.emitSnapshot();
      // The shell relocates the folder at once; the token names nothing to do.
      this.places.delete(result.token);
      return { ...result, token: "" };
    }
    return result;
  }

  async redownloadFolder(folderId: FolderId): Promise<void> {
    await this.call("redownloadFolder");
    this.state.warnings = this.state.warnings.filter(
      (warning) => !(warning.kind === "missingFolder" && warning.folderId === folderId),
    );
    this.setStatus(folderId, { kind: "downloading", count: 342 });
    this.emitSnapshot();
  }

  async getServerNumber(): Promise<{ number: NumberRows; command: string }> {
    await this.call("getServerNumber");
    return { number: fx.numberRows(3041), command: "hangar-drive-server server-key-number" };
  }

  async confirmServerNumber(): Promise<ServerConfirm> {
    await this.call("confirmServerNumber");
    if (this.controls.nativeConfirm === "no") return "declined";
    this.state.warnings = this.state.warnings.filter(
      (warning) => warning.kind !== "serverIdentity",
    );
    this.emitSnapshot();
    return "confirmed";
  }

  async fixServerWithOffer(
    link: string,
  ): Promise<Result<null, "notALink" | "otherAccount" | "expired">> {
    await this.call("fixServerWithOffer");
    const parsed = parsePairLink(link);
    if (!parsed.ok) {
      return { ok: false, error: parsed.error === "notALink" ? "notALink" : "expired" };
    }
    if (parsed.value === "otherAccount") return { ok: false, error: "otherAccount" };
    if (parsed.value === "expired") return { ok: false, error: "expired" };
    this.state.warnings = this.state.warnings.filter(
      (warning) => warning.kind !== "serverIdentity",
    );
    this.emitSnapshot();
    return { ok: true, value: null };
  }

  async checkOlderState(folderId: FolderId): Promise<"stillOlder" | "resolved"> {
    await this.call("checkOlderState");
    if (this.controls.olderCheck === "resolved") this.clearOlder(folderId);
    return this.controls.olderCheck;
  }

  private clearOlder(folderId: FolderId): void {
    this.state.warnings = this.state.warnings.filter(
      (warning) => !(warning.kind === "olderState" && warning.folderId === folderId),
    );
    this.setStatus(folderId, { kind: "upToDate" });
    this.emitSnapshot();
  }

  async reanchor(folderId: FolderId, compared: boolean): Promise<ReanchorOutcome> {
    await this.call(`reanchor:${compared ? "compared" : "blind"}`);
    if (this.controls.nativeConfirm === "no") return "declined";
    if (this.controls.reanchorHeld) {
      // As the engine: nothing goes out, and the folder waits for the decision on the files.
      this.state.warnings = [
        ...this.state.warnings.filter(
          (warning) => !(warning.kind === "olderState" && warning.folderId === folderId),
        ),
        {
          kind: "suspiciousChanges",
          id: this.id("w-suspicious"),
          folderId,
          folderName: this.folderName(folderId),
          count: 20,
        },
      ];
      this.setStatus(folderId, { kind: "stopped", reason: "suspicious" });
      this.emitSnapshot();
      return "held";
    }
    this.clearOlder(folderId);
    return "confirmed";
  }

  async dismissSuspect(warningId: string): Promise<void> {
    await this.call("dismissSuspect");
    // As the engine: these two go only with a new code, never by hiding them.
    const warning = this.state.warnings.find((item) => item.id === warningId);
    if (
      warning?.kind === "noRecoveryCode" ||
      warning?.kind === "renewKey" ||
      warning?.kind === "removalReported" ||
      warning?.kind === "foldersNeedUpdate" ||
      warning?.kind === "scopeLocked" ||
      (warning?.kind === "foldersUnreadable" && warning.folders.length > 0)
    ) {
      throw new BackendError("unexpected", "dismissSuspect", "warning cannot be dismissed");
    }
    this.removeWarning(warningId);
    this.emitSnapshot();
  }

  async acceptRemovedHeads(folderId: FolderId): Promise<HeadsAnswer> {
    await this.call(`acceptRemovedHeads:${folderId}`);
    if (this.controls.nativeConfirm === "no") return { kind: "declined" };
    const commits = new Set(
      this.state.removedHeads?.folderId === folderId
        ? this.state.removedHeads.heads.map((head) => head.commit)
        : [],
    );
    this.state.removedHeads = null;
    this.state.warnings = this.state.warnings.filter(
      (warning) => !(warning.kind === "removedHeads" && warning.folderId === folderId),
    );
    this.setStatus(folderId, { kind: "upToDate" });
    this.emitSnapshot();
    // Newest first: the entry after the oldest taken-in state is the one before all of them.
    const entries = fx.timeline(this.now(), folderId);
    const oldest = entries.reduce(
      (found, entry, index) => (commits.has(entry.id) ? index : found),
      -1,
    );
    const before = oldest === -1 ? undefined : entries[oldest + 1];
    return { kind: "accepted", count: commits.size, beforeEntryId: before?.id ?? null };
  }

  async openStorageSettings(): Promise<void> {
    await this.call("openStorageSettings");
  }

  async confirmDeviceRemoved(): Promise<Confirmation> {
    await this.call("confirmDeviceRemoved");
    if (this.controls.nativeConfirm === "no") return "declined";
    // As when the account log shows the removal: the account is forgotten, "removed" stays.
    this.state = {
      ...scenarioState("setup", this.now()),
      warnings: [{ kind: "removed", id: "removed", by: "" }],
    };
    this.emitSnapshot();
    return "confirmed";
  }

  async checkUpdate(): Promise<UpdateCheck> {
    await this.call("checkUpdate");
    if (!this.updatesOn()) {
      throw new BackendError("updatesOff", "checkUpdate", "updates are off");
    }
    return this.controls.update === "installed"
      ? { kind: "available", version: MOCK_UPDATE_VERSION }
      : { kind: "upToDate" };
  }

  async installUpdate(): Promise<UpdateOutcome> {
    await this.call("installUpdate");
    if (!this.updatesOn()) {
      throw new BackendError("updatesOff", "installUpdate", "updates are off");
    }
    switch (this.controls.update) {
      case "off":
      case "upToDate":
        return { kind: "upToDate" };
      case "installed":
        if (this.controls.nativeConfirm === "no") return { kind: "declined" };
        // The download as the shell reports it: unknown size first, then once per step.
        for (const percent of [null, 30, 70, 100]) {
          this.emit({ type: "updateProgress", percent });
          await new Promise<void>((resolve) => {
            this.later(400, resolve);
          });
        }
        return { kind: "installed", version: MOCK_UPDATE_VERSION };
    }
  }

  private updatesOn(): boolean {
    return this.state.updates && this.controls.update !== "off";
  }

  async copyErrorReport(): Promise<void> {
    await this.call("copyErrorReport");
  }

  async previewErrorReport(): Promise<string> {
    await this.call("previewErrorReport");
    return [
      "Hangar Drive 0.1.0 (mock)",
      "OS: Windows 11 23H2",
      "Connection: online, last answer 2 s ago",
      "Folders: 2 (up to date: 2)",
      "Devices: 3",
      "Last errors: none",
    ].join("\n");
  }

  async saveErrorReport(): Promise<SaveResult> {
    await this.call("saveErrorReport");
    const result = this.saveResult(`${fx.HOME}\\Documents\\Hangar Drive Fehlerbericht.txt`);
    return result.kind === "inSyncFolder" || result.kind === "inCloudFolder"
      ? { kind: "saved", path: `${fx.HOME}\\Documents\\report.txt` }
      : result;
  }

  // Conflicts and names

  async listConflicts(): Promise<readonly ConflictGroup[]> {
    await this.call("listConflicts");
    return [...this.state.conflicts];
  }

  async openConflict(groupId: string): Promise<void> {
    await this.call(`openConflict:${groupId}`);
  }

  /** A version changes on the disk after the window compared it (tests, developer mode). */
  editConflictVersion(versionId: string): void {
    this.editedVersions.add(versionId);
  }

  async keepConflictVersion(
    groupId: string,
    versionId: string,
    expected?: ShownVersions,
  ): Promise<Result<{ undoToken: string }, "changed">> {
    await this.call(`keepConflictVersion:${versionId}`);
    if (expected) {
      // As the engine: only a version the window showed, and from the comparison only the two
      // versions shown, while they are what was shown.
      const group = this.state.conflicts.find((candidate) => candidate.id === groupId);
      const original = group?.versions.find((version) => version.original);
      const { compared } = expected;
      const offered = [original?.id, ...expected.copies].filter((id) => id !== undefined);
      const allowed = compared
        ? offered.filter((id) => id === original?.id || id === compared.other.id)
        : offered;
      if (!group || !original || !allowed.includes(versionId)) {
        throw new BackendError("unexpected", "keepConflictVersion", "unknown version");
      }
      if (compared) {
        const now = fx.comparison(groupId, compared.other.id, this.editedVersions);
        if (
          now.kind === "unavailable" ||
          now.stamps.original !== compared.original ||
          now.stamps.other !== compared.other.stamp
        ) {
          return { ok: false, error: "changed" };
        }
      }
    }
    const before = [...this.state.conflicts];
    this.state.conflicts = this.state.conflicts.filter((group) => group.id !== groupId);
    this.syncConflictBanner();
    this.emitSnapshot();
    const hadBanner =
      this.state.warnings.some((warning) => warning.kind === "conflicts") || before.length > 0;
    return {
      ok: true,
      value: {
        undoToken: this.undoable(() => {
          this.state.conflicts = before;
          if (hadBanner && !this.state.warnings.some((warning) => warning.kind === "conflicts")) {
            this.state.warnings = [
              ...this.state.warnings,
              { kind: "conflicts", id: "w-conflicts", count: before.length },
            ];
          }
          this.syncConflictBanner();
        }),
      },
    };
  }

  async keepBothConflict(groupId: string): Promise<void> {
    await this.call("keepBothConflict");
    this.state.conflicts = this.state.conflicts.filter((group) => group.id !== groupId);
    this.syncConflictBanner();
    this.emitSnapshot();
  }

  /** The first conflict `count` times (tests). */
  manyConflicts(count: number): void {
    const [first] = this.state.conflicts;
    if (!first) return;
    this.state.conflicts = Array.from({ length: count }, (_, i) => ({
      ...first,
      id: `many-${String(i)}`,
    }));
    this.syncConflictBanner();
    this.emitSnapshot();
  }

  async settleConflicts(choice: ConflictChoice, shown: number): Promise<ConflictsSettled> {
    await this.call(`settleConflicts:${choice}`);
    const settled = Math.min(
      this.state.conflicts.length - this.controls.conflictsInUse,
      shown,
      500,
    );
    this.state.conflicts = this.state.conflicts.slice(settled);
    this.syncConflictBanner();
    this.emitSnapshot();
    return { settled, left: this.state.conflicts.length };
  }

  async compareConflict(groupId: string, versionId: string): Promise<ConflictComparison> {
    await this.call(`compareConflict:${groupId}:${versionId}`);
    // As the engine: only a listed group and one of its copies.
    const group = this.state.conflicts.find((candidate) => candidate.id === groupId);
    if (!group?.versions.some((version) => version.id === versionId && !version.original)) {
      throw new BackendError("unexpected", "compareConflict", "unknown conflict");
    }
    return fx.comparison(groupId, versionId, this.editedVersions);
  }

  async undo(token: string): Promise<void> {
    await this.call("undo");
    const revert = this.undoTokens.get(token);
    this.undoTokens.delete(token);
    revert?.();
    this.emitSnapshot();
  }

  async listNameIssues(): Promise<readonly NameIssue[]> {
    await this.call("listNameIssues");
    return [...this.state.nameIssues];
  }

  async renameNameIssue(issueId: string, name: string): Promise<Result<null, RenameError>> {
    await this.call("renameNameIssue");
    if (windowsNameProblem(name) || name.trim() === "") return { ok: false, error: "invalid" };
    if (name.toLowerCase() === "bericht.docx" || name.toLowerCase() === "notizen.txt") {
      return { ok: false, error: "exists" };
    }
    this.state.nameIssues = this.state.nameIssues.filter((issue) => issue.id !== issueId);
    this.syncNamesBanner();
    this.emitSnapshot();
    return { ok: true, value: null };
  }

  async ignoreNameIssue(issueId: string): Promise<void> {
    await this.call("ignoreNameIssue");
    this.state.nameIssues = this.state.nameIssues.filter((issue) => issue.id !== issueId);
    this.syncNamesBanner();
    this.emitSnapshot();
  }

  // Restore

  async getTimeline(folderId: FolderId, path?: string): Promise<Timeline> {
    await this.call(`getTimeline:${folderId}${path ? `:${path}` : ""}`);
    const entries = fx.timeline(this.now(), folderId);
    return {
      entries: path ? entries.filter((entry) => entry.changed > 0) : entries,
      expiredCount: path ? 0 : 23,
      retentionDays: this.state.account?.retentionDays ?? 30,
    };
  }

  async getTreeAt(folderId: FolderId, entryId: string): Promise<VersionTree> {
    await this.call(`getTreeAt:${folderId}:${entryId}`);
    const nodes = fx.tree(entryId);
    return {
      nodes,
      changed: nodes.filter((node) => node.kind === "file" && node.diff === "different").length,
      missing: nodes.filter((node) => node.kind === "file" && node.diff === "missing").length,
    };
  }

  private restoreOutcome(count: number, name: string): RestoreOutcome {
    switch (this.controls.restore) {
      case "done":
        return { kind: "done", count, renamedTo: null, undoToken: this.undoable(() => undefined) };
      case "renamed": {
        const dot = name.lastIndexOf(".");
        const stamp = new Date(this.now()).toISOString().slice(0, 10);
        const renamed =
          dot > 0
            ? `${name.slice(0, dot)} (wiederhergestellt ${stamp})${name.slice(dot)}`
            : `${name} (wiederhergestellt ${stamp})`;
        return {
          kind: "done",
          count,
          renamedTo: renamed,
          undoToken: this.undoable(() => undefined),
        };
      }
      case "waitBudget":
        return { kind: "waitBudget", jobId: this.id("job") };
      case "noSpace":
        return { kind: "noSpace" };
      case "expired":
        return { kind: "expired" };
      case "failed":
        return { kind: "failed" };
    }
  }

  async restoreFile(
    folderId: FolderId,
    _entryId: string,
    path: string,
    mode: "replace" | "copy",
  ): Promise<RestoreOutcome> {
    await this.call(`restoreFile:${mode}:${path}`);
    const name = path.split("/").pop() ?? path;
    const outcome = this.restoreOutcome(1, name);
    if (mode === "copy" && outcome.kind === "done" && !outcome.renamedTo) {
      const stamp = new Date(this.now()).toISOString().slice(0, 10);
      const dot = name.lastIndexOf(".");
      return {
        ...outcome,
        renamedTo:
          dot > 0
            ? `${name.slice(0, dot)} (wiederhergestellt ${stamp})${name.slice(dot)}`
            : `${name} (wiederhergestellt ${stamp})`,
      };
    }
    if (outcome.kind === "done") this.addRestoredActivity(folderId, name);
    return outcome;
  }

  private addRestoredActivity(folderId: FolderId, name: string): void {
    const entry: ActivityEntry = {
      kind: "file",
      id: this.id("a"),
      folderId,
      folderName: this.folderName(folderId),
      name,
      path: name,
      action: "restored",
      device: null,
      at: this.now(),
    };
    this.state.activity = [entry, ...this.state.activity].slice(0, 50);
    this.emitSnapshot();
  }

  async resetFolder(folderId: FolderId, entryId: string): Promise<RestoreOutcome | null> {
    await this.call(`resetFolder:${folderId}:${entryId}`);
    if (this.controls.nativeConfirm === "no") return null;
    const outcome = this.restoreOutcome(fx.tree(entryId).length, "");
    return outcome.kind === "done" ? { ...outcome, renamedTo: null } : outcome;
  }

  async cancelRestore(jobId: string): Promise<void> {
    await this.call(`cancelRestore:${jobId}`);
  }

  async findBeforeDevice(
    folderId: FolderId,
    deviceId: DeviceId,
    from: Millis,
  ): Promise<string | null> {
    await this.call(`findBeforeDevice:${folderId}:${deviceId}`);
    const device = this.state.devices.find((item) => item.id === deviceId);
    const entries = fx.timeline(this.now(), folderId);
    const index = entries.findIndex((entry, i) => {
      const next = entries[i + 1];
      return entry.device === device?.name && entry.at >= from && next !== undefined;
    });
    const before = index === -1 ? undefined : entries[index + 1];
    return before?.id ?? null;
  }

  async getTrash(folderId: FolderId): Promise<readonly TrashItem[]> {
    await this.call(`getTrash:${folderId}`);
    return fx.trash(this.now()).filter((item) => !this.hiddenTrash.has(`${folderId}:${item.id}`));
  }

  async getChanges(folderId: FolderId, cursor: string | null): Promise<ChangePage> {
    await this.call(`getChanges:${folderId}:${cursor ?? ""}`);
    if (cursor === null && this.controls.changesEmptyFirstPage) {
      return { entries: [], next: "0", expiredCount: 0 };
    }
    const start = cursor === null ? 0 : Number(cursor);
    if (!Number.isInteger(start) || start < 0) throw new BackendError("unexpected", "getChanges");
    const rows = fx
      .changes(this.now())
      .map((row) =>
        row.trashId !== null && this.hiddenTrash.has(`${folderId}:${row.trashId}`)
          ? { ...row, trashId: null }
          : row,
      );
    const end = start + MOCK_CHANGES_PAGE;
    return {
      entries: rows.slice(start, end),
      next: end < rows.length ? String(end) : null,
      expiredCount: end < rows.length ? 0 : 2,
    };
  }

  async restoreTrash(folderId: FolderId, itemIds: readonly string[]): Promise<RestoreOutcome> {
    await this.call(`restoreTrash:${String(itemIds.length)}`);
    const outcome = this.restoreOutcome(itemIds.length, "");
    if (outcome.kind === "done") {
      for (const id of itemIds) this.hiddenTrash.add(`${folderId}:${id}`);
      return { ...outcome, renamedTo: null };
    }
    return outcome;
  }

  // Storage

  /**
   * As the engine: the server's numbers only with `storageReach` "server", the folders' current
   * sizes from this device otherwise, a deleted folder only while the server reports it.
   */
  async getStorageOverview(): Promise<StorageOverview> {
    await this.call("getStorageOverview");
    const state = this.state;
    const withServer = state.storageReach === "server" && state.storage !== null;
    const current: StorageFolder[] = [
      ...state.folders.map((folder) => ({
        id: folder.id,
        name: folder.name,
        place: "here" as const,
        current: folder.bytes ?? 0,
        older: null,
        daysLeft: null,
      })),
      ...state.remoteFolders.map((folder) => ({
        id: folder.id,
        name: folder.name,
        place: "elsewhere" as const,
        current: folder.size,
        older: null,
        daysLeft: null,
      })),
    ];
    const total = current.reduce((sum, folder) => sum + folder.current, 0);
    const deletedBytes = 1_900_000_000;
    const folders: StorageFolder[] = withServer
      ? [
          ...current.map((folder) => ({
            ...folder,
            older: total > 0 ? Math.round((state.olderBytes * folder.current) / total) : 0,
          })),
          ...state.deletedFolders.map((folder) => ({
            id: folder.id,
            name: folder.name,
            place: "deleted" as const,
            current: 0,
            older: deletedBytes,
            daysLeft: folder.daysLeft,
          })),
        ]
      : current;
    const size = (folder: StorageFolder) => folder.current + (folder.older ?? 0);
    folders.sort((a, b) => size(b) - size(a) || a.name.localeCompare(b.name));
    const older = state.olderBytes + (withServer ? state.deletedFolders.length * deletedBytes : 0);
    const retentionDays = state.account?.retentionDays ?? 30;
    return {
      server:
        withServer && state.storage
          ? {
              quota: state.storage.quota,
              current: state.storage.used,
              free: Math.max(0, state.storage.quota - state.storage.used),
              older,
              olderSoon: Math.round(older * 0.28),
              olderAllBy: older > 0 ? this.now() + retentionDays * fx.DAY : null,
              olderKept: Math.round(older * 0.12),
              retentionDays,
              keptStates: 10,
            }
          : null,
      reach: state.storage === null ? "unsupported" : state.storageReach,
      folders: folders.slice(0, 10),
      moreFolders: Math.max(0, folders.length - 10),
      largest: fx
        .largestFiles()
        .filter((file) => state.folders.some((folder) => folder.id === file.folderId)),
    };
  }

  // Devices

  async listDevices(): Promise<DeviceList> {
    await this.call("listDevices");
    // As the engine: at most the retention window, at most 30 days.
    const notSeenDays = Math.min(this.state.account?.retentionDays ?? 30, 30);
    const since = this.now() - notSeenDays * fx.DAY;
    const notSeenForLong = this.state.devices
      .filter((d) => !d.isThis && d.lastSeen !== null && d.lastSeen <= since)
      .map((d) => d.id);
    return {
      devices: [...this.state.devices],
      recoveryCreated: this.state.recoveryCreated,
      notSeenForLong,
      notSeenDays,
    };
  }

  async renameDevice(deviceId: DeviceId, name: string): Promise<Result<null, DeviceNameError>> {
    await this.call("renameDevice");
    const nameError = strictNameProblem(name);
    if (nameError) return { ok: false, error: nameError };
    if (this.looksLikeOther(deviceId, name) && this.controls.nativeConfirm === "no") {
      return { ok: false, error: "looksLike" };
    }
    this.state.devices = this.state.devices.map((device) =>
      device.id === deviceId ? { ...device, name } : device,
    );
    return { ok: true, value: null };
  }

  async getSafetyNumber(deviceId: DeviceId): Promise<NumberRows> {
    await this.call(`getSafetyNumber:${deviceId}`);
    return fx.numberRows(deviceId.length * 977);
  }

  async removeDevice(deviceId: DeviceId): Promise<Confirmation> {
    await this.call(`removeDevice:${deviceId}`);
    if (this.controls.nativeConfirm === "no") return "declined";
    this.state.devices = this.state.devices.filter((device) => device.id !== deviceId);
    const others = this.state.devices.some((device) => !device.isThis);
    if (this.state.account) this.state.account = { ...this.state.account, hasOtherDevices: others };
    this.emitSnapshot();
    return "confirmed";
  }

  async resetDevice(): Promise<ResetOutcome> {
    await this.call("resetDevice");
    // As the shell: during a pending recovery nothing is asked and nothing changes.
    if (this.state.warnings.some((warning) => warning.kind === "recoveryPending")) {
      return "recoveryPending";
    }
    if (this.controls.nativeConfirm === "no") return "declined";
    this.state = scenarioState("setup", this.now());
    this.recovery = null;
    this.offer = null;
    this.places.clear();
    this.emitSnapshot();
    return "confirmed";
  }

  /** As the shell: after the native question, the pending recovery's key goes with the rest. */
  async resetDeviceDiscardingRecovery(): Promise<Confirmation> {
    await this.call("resetDeviceDiscardingRecovery");
    if (this.controls.nativeConfirm === "no") return "declined";
    this.state = scenarioState("setup", this.now());
    this.recovery = null;
    this.offer = null;
    this.recovering = null;
    this.places.clear();
    this.emitSnapshot();
    return "confirmed";
  }

  async disconnectThisDevice(): Promise<Confirmation> {
    await this.call("disconnectThisDevice");
    if (this.controls.nativeConfirm === "no") return "declined";
    this.state = scenarioState("setup", this.now());
    this.emitSnapshot();
    return "confirmed";
  }

  async createPairingOffer(): Promise<PairingOffer> {
    await this.call("createPairingOffer");
    const id = this.id("offer");
    const qr = fx.fakeQr(this.counter * 97);
    this.offer = {
      id,
      link: `hangar-drive://pair#${id}Q8w3`,
      code: ["7KQ2", "MX9H", "TRW8", "CZB3", "NF6J", "AQ1V", "E5"],
      host: fx.HOST,
      account: fx.ACCOUNT,
      qr,
      qrSvg: fx.qrSvg(qr),
      expiresAt: this.now() + 10 * fx.MINUTE,
    };
    const answer = this.controls.pairAnswer;
    if (answer !== "none")
      this.later(4000, () => {
        this.answerOffer(answer);
      });
    return this.offer;
  }

  async copyPairingLink(offerId: string): Promise<void> {
    await this.call(`copyPairingLink:${offerId}`);
    if (this.offer) this.controls.clipboard = this.offer.link;
  }

  async answerPairRequest(offerId: string, accept: boolean): Promise<PairAnswer> {
    await this.call(`answerPairRequest:${accept ? "accept" : "decline"}`);
    const added = accept && this.controls.nativeConfirm === "yes";
    if (!added || this.offer?.id !== offerId) {
      this.offer = null;
      return "declined";
    }
    this.offer = null;
    const now = this.now();
    this.state.devices = [
      {
        id: this.id("d"),
        name: "MacBook",
        kind: "laptop",
        isThis: false,
        lastSeen: now,
        added: now,
      },
      ...this.state.devices,
    ];
    if (this.state.account) this.state.account = { ...this.state.account, hasOtherDevices: true };
    this.emitSnapshot();
    return "added";
  }

  async renewRecoveryCode(): Promise<RecoveryCode> {
    await this.call("renewRecoveryCode");
    this.recovery = this.newRecoveryCode();
    return this.recovery;
  }

  async getRecoveryReminder(): Promise<RecoveryReminder> {
    await this.call("getRecoveryReminder");
    return this.state.recoveryReminder;
  }

  async confirmRecoveryReminder(): Promise<void> {
    await this.call("confirmRecoveryReminder");
    this.state.recoveryReminder = { due: false, reason: null };
  }

  // Settings

  async getSettings(): Promise<Settings> {
    await this.call("getSettings");
    return this.state.settings;
  }

  async setAutostart(on: boolean): Promise<Confirmation> {
    await this.call("setAutostart");
    if (!on && this.controls.nativeConfirm === "no") return "declined";
    this.state.settings = { ...this.state.settings, autostart: on };
    return "confirmed";
  }

  async setLanguage(language: Language | "system"): Promise<void> {
    await this.call(`setLanguage:${language}`);
    this.state.settings = { ...this.state.settings, language };
  }

  async setFolderView(view: FolderView): Promise<void> {
    await this.call(`setFolderView:${view}`);
    this.state.settings = { ...this.state.settings, folderView: view };
  }

  async setFolderGroups(groups: readonly FolderGroup[]): Promise<void> {
    await this.call(`setFolderGroups:${groups.map((group) => group.name).join("|")}`);
    this.state.settings = { ...this.state.settings, folderGroups: groups };
  }

  async setShowTraffic(on: boolean): Promise<void> {
    await this.call(`setShowTraffic:${String(on)}`);
    this.state.settings = { ...this.state.settings, showTraffic: on };
  }

  async setAutoUpdateCheck(on: boolean): Promise<void> {
    await this.call(`setAutoUpdateCheck:${String(on)}`);
    this.state.settings = { ...this.state.settings, autoUpdateCheck: on };
  }

  async setAutoExcludeGenerated(on: boolean): Promise<void> {
    await this.call(`setAutoExcludeGenerated:${String(on)}`);
    this.state.settings = { ...this.state.settings, autoExcludeGenerated: on };
    if (!on) return;
    // As the engine: every open question is answered "exclude" and named in the notice. The
    // engine does so only for directories that never synced (security review M2); the mock's
    // findings are all of that kind.
    for (const warning of this.state.warnings) {
      if (warning.kind !== "generated") continue;
      const excluded = this.state.exclusions[warning.folderId] ?? [];
      const all = [...excluded, ...warning.entries];
      this.state.exclusions = { ...this.state.exclusions, [warning.folderId]: all };
      this.state.folders = this.state.folders.map((folder) =>
        folder.id === warning.folderId ? { ...folder, excludedCount: all.length } : folder,
      );
      this.state.warnings = [
        ...this.state.warnings.filter((w) => w.id !== warning.id),
        {
          kind: "generatedExcluded",
          id: `generatedExcluded-${warning.folderId}`,
          folderId: warning.folderId,
          folderName: warning.folderName,
          entries: warning.entries,
        },
      ];
    }
    this.emitSnapshot();
  }

  async getFolderLocation(): Promise<FolderLocation> {
    await this.call("getFolderLocation");
    return this.location();
  }

  async chooseFolderLocation(): Promise<FolderLocationChoice> {
    await this.call("chooseFolderLocation");
    const outcome = this.controls.location;
    switch (outcome) {
      case "cancel":
        return { kind: "cancelled" };
      case "ok":
        this.chosenLocation = MOCK_CHOSEN_LOCATION;
        this.controls.locationNow = "usable";
        return { kind: "chosen", location: this.location() };
      default:
        return {
          kind: "refused",
          reason: outcome,
          folder: outcome === "nested" ? "Hangar Drive" : null,
        };
    }
  }

  async resetFolderLocation(): Promise<FolderLocation> {
    await this.call("resetFolderLocation");
    this.chosenLocation = null;
    return this.location();
  }

  /** Where new folders go, as the shell resolves it. */
  private location(): FolderLocation {
    const standard = `${fx.HOME}\\Hangar Drive`;
    if (this.chosenLocation === null) return { kind: "standard", path: standard };
    const now = this.controls.locationNow;
    if (now !== "usable") return { kind: now, path: this.chosenLocation, fallback: standard };
    return { kind: "chosen", path: this.chosenLocation };
  }

  /** The place new folders are proposed at. */
  private locationBase(): string {
    const location = this.location();
    return location.kind === "unreachable" || location.kind === "refused"
      ? location.fallback
      : location.path;
  }

  async getAbout(): Promise<About> {
    await this.call("getAbout");
    return { version: "0.1.0", build: null, updates: this.updatesOn() };
  }

  async getLicenses(): Promise<string> {
    await this.call("getLicenses");
    // A stand-in: the real file has several hundred kilobytes and is no part of the preview.
    return "# Third-party notices\n\n| Component | Version | License | Shipped in |\n| react | 19.3.1 | MIT | App |\n";
  }

  // Hangar family

  async getFamily(): Promise<readonly FamilyMember[]> {
    await this.call("getFamily");
    return (["hangar", "hangar-note", "hangar-backup"] as const).map((app) => ({
      app,
      installed: this.controls.family.includes(app),
    }));
  }

  async openSibling(app: FamilyApp): Promise<void> {
    await this.call(`openSibling:${app}`);
    // As the shell: the program is looked up again right before the start.
    if (!this.controls.family.includes(app)) throw new BackendError("unexpected", "openSibling");
  }

  async openSiblingPage(app: FamilyApp): Promise<void> {
    await this.call(`openSiblingPage:${app}`);
  }

  // Hangar's notes folder (ADR 0003, section 4), with the transitions of the shell's service.

  /** Simulates Hangar Note asking for the folder, as its request route does. */
  requestNotes(): void {
    const notes = this.state.notes;
    if (notes.consent === "none") {
      this.state.notes = { ...notes, consent: "requested" };
      this.emitSnapshot();
    }
  }

  private notesView(problem: NotesProblem | null = null): NotesView {
    const notes = this.state.notes;
    const card =
      notes.consent === "requested" && notes.folder === "ok" && this.state.setup === "done"
        ? { path: notes.path, joinsExisting: notes.joinsExisting }
        : null;
    return {
      available: true,
      consent: notes.consent,
      folder: notes.folder,
      card,
      refusal: notes.folder === "refused" ? notes.refusal : null,
      notesFolderId: notes.notesFolderId,
      problem,
    };
  }

  async getNotes(): Promise<NotesView> {
    await this.call("getNotes");
    return this.notesView();
  }

  async notesEnable(): Promise<NotesView> {
    await this.call("notesEnable");
    const notes = this.state.notes;
    if (notes.consent === "none" || notes.consent === "declined") {
      this.state.notes = { ...notes, consent: "requested" };
    }
    return this.notesView();
  }

  async notesGrant(): Promise<NotesView> {
    await this.call("notesGrant");
    // As the shell: no card, no question and no grant; "no" in the native question changes
    // nothing.
    if (this.notesView().card === null || this.controls.nativeConfirm === "no") {
      return this.notesView();
    }
    const problem = this.state.notes.grantProblem;
    if (problem !== null) return this.notesView(problem);
    const [notes] = fx.notesFolders();
    if (notes && !this.state.folders.some((folder) => folder.id === notes.id)) {
      this.state.folders = [...this.state.folders, notes];
    }
    this.state.notes = {
      ...this.state.notes,
      consent: "granted",
      notesFolderId: fx.NOTES_FOLDER_ID,
    };
    this.emitSnapshot();
    return this.notesView();
  }

  async notesDecline(): Promise<NotesView> {
    await this.call("notesDecline");
    if (this.state.notes.consent === "requested") {
      this.state.notes = { ...this.state.notes, consent: "declined" };
    }
    return this.notesView();
  }

  async notesEnd(): Promise<NotesView> {
    await this.call("notesEnd");
    if (this.state.notes.consent !== "granted" || this.controls.nativeConfirm === "no") {
      return this.notesView();
    }
    this.endNotes();
    this.emitSnapshot();
    return this.notesView();
  }

  /** The notes folder stops on this device: consent `declined`, its files stay. */
  private endNotes(): void {
    const id = this.state.notes.notesFolderId;
    this.state.folders = this.state.folders.filter((folder) => folder.id !== id);
    this.state.notes = { ...this.state.notes, consent: "declined", notesFolderId: null };
  }

  // Tray

  async updateTray(model: TrayModel): Promise<void> {
    this.tray = model;
    this.trayUpdates += 1;
    await Promise.resolve();
  }

  async showWindow(): Promise<void> {
    await this.call("showWindow");
  }

  async quit(): Promise<void> {
    await this.call("quit");
  }
}

// ---------------------------------------------------------------------------------------------
// Magic inputs

/**
 * What the shell lets the window read from the clipboard (clipboard.rs `readable`): a link of the
 * app, an invite, or a code; "" for anything else. White space inside a link is allowed here, as
 * the window removes it.
 */
export function readableClipboard(text: string): string {
  const trimmed = text.trim();
  if (trimmed === "" || trimmed.length > 16 * 1024) return "";
  const joined = trimmed.replace(/\s+/g, "").toLowerCase();
  const link =
    /^hangar-drive:\/\/(join|pair|recover)#/.test(joined) ||
    (/^https?:\/\//.test(joined) && joined.includes("/join#"));
  if (link) return trimmed;
  // A whole invite inside the words of a mail comes back alone, as the shell does.
  const invite = findInvite(trimmed);
  if (invite !== null) return invite;
  // A code exactly as the app prints it: eight groups of four, apart by "-" or single spaces.
  const groups = trimmed.split(trimmed.includes("-") ? "-" : " ");
  const code =
    groups.length === 8 && groups.every((group) => /^[0-9A-HJKMNP-TV-Z]{4}$/i.test(group));
  return code ? trimmed : "";
}

/** Both invite forms; the fragment `<token>.<server ID>.<pin>` marks a pinned server. */
function parseInvite(link: string): Result<InviteCheck, InviteError> {
  if (hasSpace(link)) return { ok: false, error: "notALink" };
  const text = link;
  const deep = /^hangar-drive:\/\/join#([^@]+)@(\S+)$/i.exec(text);
  const https = /^(https?:\/\/[^/#]+)[^#]*#(\S+)$/i.exec(text);
  const [base, fragment] = deep ? [deep[2] ?? "", deep[1] ?? ""] : [https?.[1], https?.[2]];
  if (base === undefined || fragment === undefined) return { ok: false, error: "notALink" };
  let url: URL;
  try {
    url = new URL(base);
  } catch {
    return { ok: false, error: "notALink" };
  }
  if (url.protocol === "http:" && url.hostname !== "localhost") {
    return { ok: false, error: "insecure" };
  }
  if (url.protocol !== "https:" && url.protocol !== "http:")
    return { ok: false, error: "notALink" };
  if (fragment === "used") return { ok: false, error: "used" };
  if (fragment === "expired") return { ok: false, error: "expired" };
  if (fragment === "offline") return { ok: false, error: "unreachable" };
  return { ok: true, value: { host: url.hostname, pinned: fragment.split(".").length >= 3 } };
}

/** The engine's link parsers refuse white space anywhere; the window removes it first. */
function hasSpace(link: string): boolean {
  return /\s/.test(link);
}

type PairOutcome = "ok" | "declined" | "otherAccount" | "expired";

function parsePairLink(link: string): Result<PairOutcome, PairError> {
  const match = /^hangar-drive:\/\/pair#(\S+)$/i.exec(link);
  if (!match) return { ok: false, error: "notALink" };
  const fragment = (match[1] ?? "").toLowerCase();
  if (fragment === "expired" || fragment === "damaged") return { ok: false, error: "expired" };
  if (fragment === "toomany") return { ok: false, error: "tooMany" };
  if (fragment === "offline") return { ok: false, error: "unreachable" };
  if (fragment === "other") return { ok: true, value: "otherAccount" };
  if (fragment === "declined") return { ok: true, value: "declined" };
  return { ok: true, value: "ok" };
}

function parseTyped(server: string, code: string): Result<PairOutcome, PairError> {
  const host = server.trim().toLowerCase();
  if (host.startsWith("http://") && !host.startsWith("http://localhost")) {
    return { ok: false, error: "insecure" };
  }
  if (host === "" || host.includes("offline")) return { ok: false, error: "unreachable" };
  const clean = normalizeCode(code);
  if (!/^[0-9A-HJKMNP-TV-Z]{26}$/.test(clean)) return { ok: false, error: "typo" };
  return { ok: true, value: "ok" };
}
