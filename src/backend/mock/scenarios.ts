// Every state of the UX concept as a named scenario of the mock backend, so each one can be
// opened in the dev server (`?scenario=...` or the mock panel) and in tests.

import type {
  Account,
  ConflictGroup,
  DeletedFolder,
  Device,
  Folder,
  GeneratedEntry,
  Millis,
  NameIssue,
  NotesConsent,
  NotesFolderState,
  NotesProblem,
  NotesRefusal,
  RemoteFolder,
  RecoveryReminder,
  RemovedHead,
  ServerNotice,
  Snapshot,
  Settings,
  Storage,
  StorageOverview,
  SyncSummary,
  Warning,
  ActivityEntry,
} from "../types";
import * as fx from "./fixtures";

type Mutable<T> = { -readonly [K in keyof T]: T[K] };

export interface MockState {
  setup: Snapshot["setup"];
  sync: Mutable<SyncSummary>;
  folders: Folder[];
  activity: ActivityEntry[];
  warnings: Warning[];
  notices: ServerNotice[];
  storage: Storage | null;
  account: Account | null;
  remoteFolders: RemoteFolder[];
  deletedFolders: DeletedFolder[];
  camera: boolean;
  devices: Device[];
  recoveryCreated: Millis;
  /** What `getRecoveryReminder` answers; confirming it or a new code ends it. */
  recoveryReminder: RecoveryReminder;
  conflicts: ConflictGroup[];
  nameIssues: NameIssue[];
  settings: Settings;
  /** A link the OS hands over at start (`openLink`), held until the window listens. */
  startLink: string | null;
  /** Saved states of removed devices that stopped a folder, sent as the `removedHeads` event. */
  removedHeads: { readonly folderId: string; readonly heads: readonly RemovedHead[] } | null;
  /** Whether this build can update itself (`About.updates`); false without an updater key. */
  updates: boolean;
  /** The directories this device excludes, per folder (`listExclusions`). */
  exclusions: Record<string, GeneratedEntry[]>;
  /** Whether `getStorageOverview` has the server's numbers, and why not. */
  storageReach: StorageOverview["reach"];
  /** Earlier versions and trash on the server, spread over the folders by their size. */
  olderBytes: number;
  /** Hangar's notes folder (ADR 0003): consent, what the shell found, what the next grant does. */
  notes: MockNotes;
}

/** The notes folder as the mock plays it; `getNotes` derives the card from it. */
export interface MockNotes {
  consent: NotesConsent;
  folder: NotesFolderState;
  /** The folder path the card shows. */
  path: string;
  joinsExisting: boolean;
  refusal: NotesRefusal | null;
  notesFolderId: string | null;
  /** What the next "Synchronisieren" answers instead of attaching the folder. */
  grantProblem: NotesProblem | null;
}

/** Hangar's notes folder on this (Windows) device, as the shell computes it. */
export const NOTES_PATH = `${fx.HOME}\\AppData\\Local\\com.feoren.hangar\\notes`;

/** No Hangar notes folder on this device: nothing is offered. */
function noNotes(): MockNotes {
  return {
    consent: "none",
    folder: "missing",
    path: NOTES_PATH,
    joinsExisting: false,
    refusal: null,
    notesFolderId: null,
    grantProblem: null,
  };
}

/** The notes folder syncs on this device. */
function notesGranted(): MockNotes {
  return { ...noNotes(), consent: "granted", folder: "ok", notesFolderId: fx.NOTES_FOLDER_ID };
}

/** Links the deep link scenarios start with. */
export const START_LINKS = {
  invite: "hangar-drive://join#k7Qm2xR9@https://drive.example.org/",
  pair: "hangar-drive://pair#Z4mK8q",
  recover: "hangar-drive://recover#AQ3f9a12c0sheet",
} as const;

export const SCENARIOS = [
  { id: "upToDate", label: "Up to date" },
  { id: "setup", label: "First start (setup)" },
  { id: "setupFolder", label: "Setup restarted at the folder step" },
  { id: "empty", label: "No folder yet" },
  { id: "syncing", label: "Syncing 120 files" },
  { id: "preparing", label: "Large folders being prepared (38 %)" },
  { id: "folderStates", label: "One folder per icon state" },
  { id: "mixedStates", label: "14 folders in mixed states (filter, sort)" },
  { id: "paused", label: "Paused until tomorrow" },
  { id: "offline", label: "Offline (no network)" },
  { id: "serverSilent", label: "Server silent (5 min)" },
  { id: "serverLong", label: "Server silent for a day" },
  { id: "metered", label: "Metered network" },
  { id: "energySaver", label: "Energy saver on battery" },
  { id: "budget", label: "Upload budget reached" },
  { id: "storage", label: "Storage above 80 % and notices" },
  { id: "storageOverview", label: "Storage overview: many folders, earlier versions" },
  { id: "storageOffline", label: "Storage overview without the server" },
  { id: "storageBusy", label: "Storage overview while the server is busy" },
  { id: "conflicts", label: "Two versions" },
  { id: "compare", label: "Two versions of texts and images to compare" },
  { id: "names", label: "Names Windows refuses" },
  { id: "generated", label: "Generated directories found" },
  { id: "generatedMany", label: "Many generated directories found" },
  { id: "generatedExcluded", label: "Generated directories excluded without a question" },
  { id: "ignoreChanged", label: "Another device changed the ignore list" },
  { id: "ignoreChangedGlobal", label: "The global ignore list took files off the sync" },
  { id: "ignoreChangedRules", label: "Another device changed the ignore list for new files" },
  { id: "ignoreHeld", label: "A new ignore list waits for a decision" },
  { id: "excluded", label: "Directories excluded on this device" },
  { id: "oldGit", label: "Old Git data on the server" },
  { id: "freeze", label: "No news from other devices" },
  { id: "massDelete", label: "342 files deleted" },
  { id: "incomingDelete", label: "Another device deleted 342 files" },
  { id: "incomingDeleteUnknown", label: "Unknown device deleted 342 files" },
  { id: "missingFolder", label: "Folder missing" },
  { id: "folderUnopened", label: "Folder stopped by a newer version" },
  { id: "foldersNeedUpdate", label: "A folder needs a newer app version" },
  { id: "foldersNeedUpdateMany", label: "Two folders need a newer app version, updates off" },
  { id: "profileMismatch", label: "Folder stopped, its keys contradict its profile" },
  { id: "notesFolder", label: "Hangar Note's notes folder, a second one stopped" },
  { id: "notesCard", label: "Hangar Note asks to sync the notes (card)" },
  { id: "notesCardJoin", label: "Notes card, the account has the notes folder already" },
  { id: "notesServerOld", label: "Notes card, the server still admits old apps" },
  {
    id: "notesSyncedElsewhere",
    label: "Notes card, the account's notes folder syncs at another place here",
  },
  { id: "notesOffered", label: "Hangar's notes folder found, nobody asked yet" },
  { id: "notesHangarTooOld", label: "Hangar's notes folder found, Hangar too old" },
  { id: "notesRefusedOpen", label: "Notes folder refused: others may write (Linux)" },
  { id: "notesRefusedOwner", label: "Notes folder refused: another owner" },
  { id: "scopeLocked", label: "Notes scopes held by another app for 10 minutes" },
  { id: "scopeLockedProject", label: "One project's notes held by another app" },
  { id: "scopeLockedGeneral", label: "Only the general notes held by another app" },
  { id: "serverIdentity", label: "Server identity changed" },
  { id: "serverIdentityAlone", label: "Server identity, no other device" },
  { id: "quota", label: "Server quota full" },
  { id: "quotaFull", label: "Quota and headroom full" },
  { id: "serverDisk", label: "Server disk full" },
  { id: "diskFull", label: "Disk full here" },
  { id: "olderState", label: "Server shows older state" },
  { id: "removed", label: "This device was removed" },
  { id: "removedUnknown", label: "Removed, by an unknown device" },
  { id: "removalReported", label: "Server reports a removal" },
  { id: "treeLimit", label: "Server version too large" },
  { id: "updateRequired", label: "Update required" },
  { id: "updateOff", label: "Update required, updates off" },
  { id: "refused", label: "Server refuses this device" },
  { id: "noRecoveryCode", label: "No valid recovery code" },
  { id: "renewKeyNotSaved", label: "New key not saved yet" },
  { id: "renewKeyServerChanged", label: "New key needed, the server changed" },
  { id: "recoveryOldSheet", label: "Recovery sheet from before version 4" },
  { id: "recoveryPeriodic", label: "Recovery sheet reminder (six months)" },
  { id: "recoveryPending", label: "Recovery being finished (setup)" },
  { id: "foldersUnreadable", label: "Folders not readable after a recovery" },
  { id: "folderListUnreadable", label: "Folder list started anew after a recovery" },
  { id: "suspect", label: "Suspected ransomware" },
  { id: "suspectElsewhere", label: "Suspected ransomware, folder not here" },
  { id: "suspectUnopened", label: "Suspected ransomware, folder did not open" },
  { id: "suspicious", label: "Files on this disk look encrypted" },
  { id: "suspiciousHeld", label: "Two files held back for looking encrypted" },
  { id: "removedHeads", label: "Changes from a removed device" },
  { id: "removedHeadsMany", label: "Changes from two removed devices" },
  { id: "deepLinkInvite", label: "Setup opened by an invite link" },
  { id: "deepLinkPair", label: "Setup opened by a pairing link" },
  { id: "deepLinkRecover", label: "Setup opened by a recovery link" },
  { id: "deepLinkDone", label: "Link opened on a set-up device" },
  { id: "many", label: "Several problems at once" },
  { id: "manyFolders", label: "40 folders" },
] as const;

export type ScenarioId = (typeof SCENARIOS)[number]["id"];

export function isScenarioId(value: string | null): value is ScenarioId {
  return SCENARIOS.some((scenario) => scenario.id === value);
}

/**
 * 38 more folders for the scenario "manyFolders", so the list and the grid can be judged with a
 * long list: long names and paths, every state and both hints.
 */
function manyFolders(): Folder[] {
  const names = [
    "Rechnungen",
    "www.example.com",
    "Steuer 2019 bis 2026 mit allen Belegen und Bescheiden",
    "Hochzeitsfotos von Anna und Ben, alle Kameras",
    "Rezepte",
    "Abschlussarbeit",
    "Kundenprojekt Nordwind",
    "Scans",
    "Podcast",
    "Gartenplanung",
    "Auto",
    "Hausrenovierung Dachgeschoss",
    "Reisen",
    "Schule Kinder",
    "Archiv",
    "Bildschirmfotos",
    "Schriften",
    "Videos 2024",
  ];
  const out: Folder[] = [];
  for (let i = 0; i < 38; i += 1) {
    const base = names[i % names.length] ?? "Ordner";
    const name = i < names.length ? base : `${base} ${String(Math.floor(i / names.length) + 1)}`;
    const deep = i % 3 === 0;
    const status: Folder["status"] =
      i === 4
        ? { kind: "uploading", count: 9222 }
        : i === 9
          ? { kind: "downloading", count: 12 }
          : i === 13
            ? { kind: "paused" }
            : i === 20
              ? { kind: "stopped", reason: "missing" }
              : { kind: "upToDate" };
    out.push({
      id: `f-many-${String(i)}`,
      name,
      path: deep ? `C:\\Users\\sam\\Geteilt\\Familie\\2026\\${name}` : `D:\\${name}`,
      status,
      phase: { kind: "idle" },
      freezeDays: i === 1 ? 14 : null,
      notSyncedCount: i === 1 || i === 7 ? 3 : 0,
      heldCount: 0,
      bytes: 120_000_000 + i * 1_870_000_000,
      fileCount: 40 + i * 1311,
      excludedCount: i === 3 ? 2 : 0,
      oldGitBytes: 0,
    });
  }
  return out;
}

function baseSync(now: Millis): Mutable<SyncSummary> {
  return {
    connection: { kind: "online" },
    pause: null,
    pendingFiles: 0,
    bytesLeft: 0,
    lastSync: now - 2 * fx.MINUTE,
    lastFile: { name: "Bericht.docx", at: now - 2 * fx.MINUTE },
    waitingMetered: 0,
    waitingReason: null,
    waitingBudget: 0,
  };
}

export function baseState(now: Millis): MockState {
  return {
    setup: "done",
    sync: baseSync(now),
    folders: fx.folders(),
    activity: fx.activity(now),
    warnings: [],
    notices: [],
    // The account holds the folders here and on the other devices (107 GB) and some padding.
    storage: { used: 107_400_000_000, quota: 200_000_000_000 },
    account: { host: fx.HOST, retentionDays: 30, hasOtherDevices: true },
    remoteFolders: [{ id: "f-music", name: "Musik", size: 18_300_000_000 }],
    deletedFolders: [{ id: "f-old", name: "Altes Projekt", daysLeft: 12 }],
    camera: false,
    devices: fx.devices(now),
    recoveryCreated: now - 30 * fx.DAY,
    recoveryReminder: { due: false, reason: null },
    conflicts: fx.conflicts(now),
    nameIssues: fx.nameIssues(),
    settings: {
      autostart: true,
      language: "system",
      folderView: "list",
      showTraffic: true,
      folderGroups: [],
      autoUpdateCheck: true,
      autoExcludeGenerated: true,
    },
    startLink: null,
    removedHeads: null,
    updates: true,
    exclusions: {},
    storageReach: "server",
    olderBytes: 6_800_000_000,
    notes: noNotes(),
  };
}

function setupState(state: MockState): void {
  state.setup = "needed";
  state.folders = [];
  state.activity = [];
  state.account = null;
  state.storage = null;
  state.sync.lastSync = null;
  state.sync.lastFile = null;
}

/** Changes of removed devices stopped "Fotos"; the removed devices are gone from the list. */
function removedHeadsState(state: MockState, devices: readonly string[]): void {
  state.devices = state.devices.filter((device) => device.name !== fx.REMOVED_DEVICE);
  state.warnings = [
    {
      kind: "removedHeads",
      id: "w-heads",
      folderId: "f-photos",
      folderName: "Fotos",
      devices,
      count: devices.length + 1,
    },
  ];
  setFolderStatus(state, "f-photos", { kind: "stopped", reason: "removedHeads" });
  state.removedHeads = {
    folderId: "f-photos",
    heads: devices.map((name, index) => ({
      commit: index === 0 ? "t2" : "t4",
      deviceId: `d-removed-${String(index)}`,
      deviceName: name,
      sequence: 40 - index,
    })),
  };
}

const warn = {
  generated: (): Warning => ({
    kind: "generated",
    id: "w-generated",
    folderId: "f-main",
    folderName: "Hangar Drive",
    entries: fx.generated(),
  }),
  massDelete: (): Warning => ({
    kind: "massDelete",
    id: "w-delete",
    folderId: "f-photos",
    folderName: "Fotos",
    count: 342,
    sample: ["Urlaub 001.jpg", "Urlaub 002.jpg", "Urlaub 003.jpg"],
  }),
  incoming: (device: string | null, added: Millis | null): Warning => ({
    kind: "incomingDelete",
    id: "w-incoming",
    folderId: "f-photos",
    folderName: "Fotos",
    device,
    deviceAdded: added,
    count: 342,
    sample: ["Urlaub 001.jpg", "Urlaub 002.jpg", "Urlaub 003.jpg"],
  }),
  missing: (): Warning => ({
    kind: "missingFolder",
    id: "w-missing",
    folderId: "f-photos",
    folderName: "Fotos",
  }),
  older: (): Warning => ({
    kind: "olderState",
    id: "w-older",
    folderId: "f-main",
    folderName: "Hangar Drive",
  }),
  suspect: (now: Millis): Extract<Warning, { kind: "suspect" }> => ({
    kind: "suspect",
    id: "w-suspect",
    deviceId: "d-office",
    deviceName: fx.OTHER_DEVICE,
    folderId: "f-main",
    folderName: "Hangar Drive",
    entryId: "t4",
    days: 30,
    until: now + 90 * fx.DAY,
    lapsed: false,
  }),
};

function setFolderStatus(state: MockState, folderId: string, status: Folder["status"]): void {
  state.folders = state.folders.map((folder) =>
    folder.id === folderId ? { ...folder, status } : folder,
  );
}

const GB = 1_000_000_000;

/**
 * The first sync of large folders (ADR 0001, amendment "preparation progress and folder status
 * icon"): the engine reads and hashes 180 GB in 441,168 files before anything goes up. Without the
 * phase the row said "Uploading · 441,168" at 0 B/s. The mock moves the counters on every second.
 */
function preparingState(state: MockState): void {
  const photos = { files: 441_168, bytes: 180 * GB };
  const [main, photosFolder] = fx.folders();
  if (!main || !photosFolder) return;
  state.folders = [
    {
      ...main,
      status: { kind: "uploading", count: 9_740 },
      phase: {
        kind: "preparing",
        filesDone: 6_123,
        filesTotal: 9_740,
        bytesDone: 1.8 * GB,
        bytesTotal: 2.4 * GB,
      },
    },
    {
      ...photosFolder,
      status: { kind: "uploading", count: photos.files },
      phase: {
        kind: "preparing",
        filesDone: Math.round(photos.files * 0.38),
        filesTotal: photos.files,
        bytesDone: photos.bytes * 0.38,
        bytesTotal: photos.bytes,
      },
      bytes: photos.bytes,
      fileCount: photos.files,
    },
    {
      id: "f-music",
      name: "Musik",
      path: "D:\\Musik",
      status: { kind: "upToDate" },
      phase: { kind: "scanning" },
      freezeDays: null,
      notSyncedCount: 0,
      heldCount: 0,
      bytes: null,
      fileCount: null,
      excludedCount: 0,
      oldGitBytes: 0,
    },
  ];
  state.remoteFolders = [];
  state.sync.pendingFiles = 9_740 + photos.files;
  state.sync.bytesLeft = photos.bytes + 2.4 * GB;
}

/** Every state of the folder icon next to each other: done, work, gray, a question, an error. */
function folderStatesState(state: MockState): void {
  const [base] = fx.folders();
  if (!base) return;
  const one = (id: string, name: string, extra: Partial<Folder>): Folder => ({
    ...base,
    id,
    name,
    path: `D:\\${name}`,
    ...extra,
  });
  state.folders = [
    one("f-ok", "Dokumente", {}),
    one("f-up", "Fotos", { status: { kind: "uploading", count: 117 } }),
    one("f-down", "Projekte", { status: { kind: "downloading", count: 3 } }),
    one("f-prep", "Videos", {
      status: { kind: "uploading", count: 2_100 },
      phase: {
        kind: "preparing",
        filesDone: 800,
        filesTotal: 2_100,
        bytesDone: 38 * GB,
        bytesTotal: 100 * GB,
      },
    }),
    one("f-paused", "Archiv", { status: { kind: "paused" } }),
    one("f-wait", "Rohdaten", { phase: { kind: "waiting", reason: "meteredNetwork" } }),
    one("f-ask", "Code", {}),
    one("f-held", "Scans", { status: { kind: "stopped", reason: "suspicious" } }),
    one("f-missing", "USB-Stick", { status: { kind: "stopped", reason: "missing" } }),
  ];
  state.warnings = [
    {
      kind: "generated",
      id: "w-generated",
      folderId: "f-ask",
      folderName: "Code",
      entries: fx.generated(),
    },
    { kind: "missingFolder", id: "w-missing", folderId: "f-missing", folderName: "USB-Stick" },
  ];
  state.sync.pendingFiles = 117 + 3 + 2_100;
  state.sync.bytesLeft = 900_000_000;
  state.sync.waitingMetered = 1;
  state.sync.waitingReason = "meteredNetwork";
}

/**
 * A longer list in every state at once, for the state filter and the column sort: several folders
 * per state, two with the same name in different places, one not scanned yet (no size), names with
 * numbers and accents, so a sort by name, size or state shows its ties and its order.
 */
function mixedStatesState(state: MockState): void {
  const [base] = fx.folders();
  if (!base) return;
  const one = (
    id: string,
    name: string,
    gb: number | null,
    extra: Partial<Folder> = {},
  ): Folder => ({
    ...base,
    id,
    name,
    path: `D:\\${name}`,
    bytes: gb === null ? null : gb * GB,
    fileCount: gb === null ? null : Math.round(gb * 410),
    ...extra,
  });
  state.folders = [
    one("f-docs", "Dokumente", 2.4),
    one("f-photos", "Fotos", 86.3, { status: { kind: "uploading", count: 117 } }),
    one("f-projects", "Projekte 10", 12.1, { status: { kind: "downloading", count: 3 } }),
    one("f-projects-2", "Projekte 2", 4.2),
    one("f-videos", "Videos", 140, {
      status: { kind: "uploading", count: 2_100 },
      phase: {
        kind: "preparing",
        filesDone: 800,
        filesTotal: 2_100,
        bytesDone: 53 * GB,
        bytesTotal: 140 * GB,
      },
    }),
    one("f-archive", "Archiv", 31, { status: { kind: "paused" } }),
    one("f-raw", "Rohdaten", 18, { phase: { kind: "waiting", reason: "meteredNetwork" } }),
    one("f-code", "Code", 0.8),
    one("f-usb", "USB-Stick", 7.5, { status: { kind: "stopped", reason: "missing" } }),
    one("f-taxes", "Ärztebriefe", 0.2),
    one("f-music", "Musik", null, { phase: { kind: "scanning" } }),
    one("f-photos-old", "Fotos", 54, { path: "E:\\Sicherung\\Fotos" }),
    one("f-recipes", "Rezepte", 0.05),
    one("f-school", "Schule", 3.3),
  ];
  // "Musik" is on this device here, so "Add folder" does not offer it from the other devices.
  state.remoteFolders = [];
  state.warnings = [
    {
      kind: "generated",
      id: "w-generated",
      folderId: "f-code",
      folderName: "Code",
      entries: fx.generated(),
    },
    { kind: "missingFolder", id: "w-missing", folderId: "f-usb", folderName: "USB-Stick" },
  ];
  state.sync.pendingFiles = 117 + 3 + 2_100;
  state.sync.bytesLeft = 900_000_000;
  state.sync.waitingMetered = 1;
  state.sync.waitingReason = "meteredNetwork";
}

/** The state of a scenario. Conflicts and name issues exist in the data of every scenario, but
 *  their banners appear only in the scenarios that are about them. */
export function scenarioState(id: ScenarioId, now: Millis): MockState {
  const state = baseState(now);
  const conflictsBanner: Warning = {
    kind: "conflicts",
    id: "w-conflicts",
    count: state.conflicts.length,
  };
  const namesBanner: Warning = { kind: "names", id: "w-names", count: state.nameIssues.length };
  switch (id) {
    case "upToDate":
      break;
    case "setup":
      setupState(state);
      break;
    case "setupFolder":
      // As after a restart in the setup's last step: the account exists, no folder yet.
      state.setup = "folder";
      state.folders = [];
      state.activity = [];
      state.sync.lastSync = null;
      state.sync.lastFile = null;
      break;
    case "empty":
      state.folders = [];
      state.activity = [];
      state.sync.lastFile = null;
      break;
    case "syncing":
      state.sync.pendingFiles = 120;
      state.sync.bytesLeft = 840_000_000;
      setFolderStatus(state, "f-photos", { kind: "uploading", count: 117 });
      setFolderStatus(state, "f-main", { kind: "downloading", count: 3 });
      break;
    case "preparing":
      preparingState(state);
      break;
    case "folderStates":
      folderStatesState(state);
      break;
    case "mixedStates":
      mixedStatesState(state);
      break;
    case "paused": {
      const tomorrow = new Date(now);
      tomorrow.setDate(tomorrow.getDate() + 1);
      tomorrow.setHours(6, 0, 0, 0);
      state.sync.pause = { until: tomorrow.getTime() };
      state.folders = state.folders.map((folder) => ({ ...folder, status: { kind: "paused" } }));
      break;
    }
    case "offline":
      state.sync.connection = { kind: "noNetwork" };
      break;
    case "serverSilent":
      state.sync.connection = { kind: "serverSilent", since: now - 5 * fx.MINUTE };
      break;
    case "serverLong":
      state.sync.connection = { kind: "serverSilent", since: now - 26 * fx.HOUR };
      break;
    case "metered":
      state.sync.waitingMetered = 3;
      state.sync.waitingReason = "meteredNetwork";
      break;
    case "energySaver":
      state.sync.waitingMetered = 2;
      state.sync.waitingReason = "energySaver";
      break;
    case "budget":
      state.sync.waitingBudget = 48;
      break;
    case "storage":
      state.storage = { used: 172_800_000_000, quota: 200_000_000_000 };
      state.notices = [
        { kind: "quota" },
        { kind: "retained" },
        { kind: "budgetDevice", device: fx.OTHER_DEVICE },
        { kind: "budgetAccount" },
        { kind: "serverDisk" },
        { kind: "minCount", days: 14 },
      ];
      break;
    case "storageOverview":
      mixedStatesState(state);
      state.storage = { used: 401_000_000_000, quota: 500_000_000_000 };
      state.olderBytes = 48_600_000_000;
      // Only on the other devices; its size comes from the server.
      state.remoteFolders = [{ id: "f-films", name: "Filme", size: 38_000_000_000 }];
      break;
    case "storageOffline":
      state.sync.connection = { kind: "serverSilent", since: now - 5 * fx.MINUTE };
      state.storageReach = "offline";
      break;
    case "storageBusy":
      // The server answered, but refused the report for now: no report has come yet.
      state.storageReach = "busy";
      break;
    case "conflicts":
      state.warnings = [conflictsBanner];
      break;
    case "compare":
      state.conflicts = fx.compareConflicts(now);
      state.warnings = [{ ...conflictsBanner, count: state.conflicts.length }];
      break;
    case "names":
      state.warnings = [namesBanner];
      break;
    case "generated":
      state.warnings = [warn.generated()];
      break;
    case "generatedMany":
      state.warnings = [
        {
          kind: "generated",
          id: "w-generated",
          folderId: "f-main",
          folderName: "Hangar Drive",
          entries: fx.generatedMany(),
        },
      ];
      break;
    case "generatedExcluded":
      state.exclusions = { "f-main": fx.exclusions() };
      state.folders = state.folders.map((folder) =>
        folder.id === "f-main" ? { ...folder, excludedCount: fx.exclusions().length } : folder,
      );
      state.warnings = [
        {
          kind: "generatedExcluded",
          id: "generatedExcluded-f-main",
          folderId: "f-main",
          folderName: "Hangar Drive",
          entries: fx.exclusions(),
        },
      ];
      break;
    case "ignoreChanged":
      state.warnings = [
        {
          kind: "ignoreChanged",
          id: "ignoreChanged-f-main",
          folderId: "f-main",
          folderName: "Hangar Drive",
          device: fx.OTHER_DEVICE,
          ignored: 12,
          freed: 3,
          global: false,
        },
      ];
      break;
    case "ignoreChangedGlobal":
      state.warnings = [
        {
          kind: "ignoreChanged",
          id: "ignoreChanged-f-main",
          folderId: "f-main",
          folderName: "Hangar Drive",
          device: null,
          ignored: 7,
          freed: 0,
          global: true,
        },
      ];
      break;
    case "ignoreChangedRules":
      state.warnings = [
        {
          kind: "ignoreChanged",
          id: "ignoreChanged-f-main",
          folderId: "f-main",
          folderName: "Hangar Drive",
          device: fx.OTHER_DEVICE,
          ignored: 0,
          freed: 0,
          global: false,
        },
      ];
      break;
    case "ignoreHeld":
      state.warnings = [
        {
          kind: "ignoreHeld",
          id: "ignoreHeld-f-main",
          folderId: "f-main",
          folderName: "Hangar Drive",
          device: fx.OTHER_DEVICE,
          deviceAdded: now - 54 * fx.DAY,
          count: 1284,
          everything: false,
        },
      ];
      break;
    case "excluded":
      state.exclusions = { "f-main": fx.exclusions() };
      state.folders = state.folders.map((folder) =>
        folder.id === "f-main" ? { ...folder, excludedCount: fx.exclusions().length } : folder,
      );
      break;
    case "oldGit":
      // What devices of version 0.1.0 synced of the repository's `.git` before 0.2.
      state.folders = state.folders.map((folder) =>
        folder.id === "f-main" ? { ...folder, oldGitBytes: 1_480_000_000 } : folder,
      );
      break;
    case "freeze":
      state.folders = state.folders.map((folder, index) =>
        index === 0 ? { ...folder, freezeDays: 14, notSyncedCount: 3 } : folder,
      );
      break;
    case "massDelete":
      state.warnings = [warn.massDelete()];
      break;
    case "incomingDelete":
      state.warnings = [warn.incoming(fx.OTHER_DEVICE, now - 54 * fx.DAY)];
      break;
    case "incomingDeleteUnknown":
      state.warnings = [warn.incoming(null, null)];
      break;
    case "missingFolder":
      state.warnings = [warn.missing()];
      setFolderStatus(state, "f-photos", { kind: "stopped", reason: "missing" });
      break;
    case "folderUnopened":
      setFolderStatus(state, "f-photos", { kind: "stopped", reason: "unknown" });
      break;
    case "foldersNeedUpdate":
      // Another device set "Fotos" up with a newer app (a folder profile this one predates): it
      // waits here until the update, every other folder syncs.
      setFolderStatus(state, "f-photos", { kind: "stopped", reason: "unknown" });
      state.warnings = [{ kind: "foldersNeedUpdate", id: "foldersNeedUpdate", folders: ["Fotos"] }];
      break;
    case "foldersNeedUpdateMany":
      // Both folders the banner names have their row, each stopped; this build cannot update
      // itself, so the banner offers no button.
      setFolderStatus(state, "f-photos", { kind: "stopped", reason: "unknown" });
      state.folders = [...state.folders, fx.musicFolder({ kind: "stopped", reason: "unknown" })];
      // "Musik" is on this device here, so "Add folder" does not offer it from the other devices.
      state.remoteFolders = [];
      state.warnings = [
        { kind: "foldersNeedUpdate", id: "foldersNeedUpdate", folders: ["Fotos", "Musik"] },
      ];
      state.updates = false;
      break;
    case "profileMismatch":
      // The folder's key ring names another profile than this device saw first (ADR 0003): it
      // stays stopped, nothing goes out, and there is nothing the person could change here.
      setFolderStatus(state, "f-photos", { kind: "stopped", reason: "profileMismatch" });
      break;
    case "notesFolder":
      // The account's notes folder syncs, two notes beyond its limits stay here; a second notes
      // folder from another device stays stopped.
      state.folders = [...state.folders, ...fx.notesFolders()];
      state.notes = notesGranted();
      break;
    // Hangar's notes folder before consent (ADR 0003, section 4): the card, the switch in the
    // settings and the refusals that name the folder on the way.
    case "notesCard":
      state.notes = { ...noNotes(), consent: "requested", folder: "ok" };
      break;
    case "notesCardJoin":
      state.notes = { ...noNotes(), consent: "requested", folder: "ok", joinsExisting: true };
      break;
    case "notesServerOld":
      state.notes = {
        ...noNotes(),
        consent: "requested",
        folder: "ok",
        grantProblem: "serverAdmitsOldApps",
      };
      break;
    case "notesSyncedElsewhere":
      // The account's notes folder syncs at a place the person picked on this device: the
      // card is refused until it is stopped there (ADR 0003, section 6).
      state.notes = {
        ...noNotes(),
        consent: "requested",
        folder: "ok",
        joinsExisting: true,
        grantProblem: "syncedElsewhere",
      };
      break;
    case "notesOffered":
      state.notes = { ...noNotes(), folder: "ok" };
      break;
    case "notesHangarTooOld":
      state.notes = { ...noNotes(), folder: "hangarTooOld" };
      break;
    case "notesRefusedOpen":
      state.notes = {
        ...noNotes(),
        consent: "requested",
        folder: "refused",
        path: "/home/alex/.local/share/com.feoren.hangar/notes",
        refusal: { kind: "openToOthers", level: "/home/alex/.local/share" },
      };
      break;
    case "notesRefusedOwner":
      state.notes = {
        ...noNotes(),
        consent: "requested",
        folder: "refused",
        refusal: { kind: "foreignOwner", level: `${fx.HOME}\\AppData\\Local\\com.feoren.hangar` },
      };
      break;
    case "scopeLocked":
    case "scopeLockedProject":
    case "scopeLockedGeneral": {
      // Hangar or Hangar Note held the lock of notes scopes for about 10 minutes (ADR 0003,
      // section 7): the General area and two projects, one project alone or the General area
      // alone. Their changes wait, the folder's other scopes and every other folder sync on.
      const [notes] = fx.notesFolders();
      if (notes) state.folders = [...state.folders, notes];
      state.notes = notesGranted();
      const project = "3f2a9c41d07e4b6a8e15c2d9f0a7b364";
      const scopes = {
        scopeLocked: ["general", project, "a81c5e02f94d4c7b9b3e6d10c8f25a7e"],
        scopeLockedProject: [project],
        scopeLockedGeneral: ["general"],
      }[id];
      state.warnings = [
        {
          kind: "scopeLocked",
          id: `scopeLocked-${fx.NOTES_FOLDER_ID}`,
          folderId: fx.NOTES_FOLDER_ID,
          folderName: "Notizen",
          scopes,
        },
      ];
      break;
    }
    case "serverIdentity":
      state.warnings = [{ kind: "serverIdentity", id: "w-identity", hasOtherDevice: true }];
      break;
    case "serverIdentityAlone":
      state.warnings = [{ kind: "serverIdentity", id: "w-identity", hasOtherDevice: false }];
      state.account = { host: fx.HOST, retentionDays: 30, hasOtherDevices: false };
      break;
    case "quota":
      state.warnings = [{ kind: "quota", id: "w-quota" }];
      state.storage = { used: 100_000_000_000, quota: 100_000_000_000 };
      break;
    case "quotaFull":
      state.warnings = [{ kind: "quotaFull", id: "w-quota-full" }];
      state.storage = { used: 100_000_000_000, quota: 100_000_000_000 };
      break;
    case "serverDisk":
      state.warnings = [{ kind: "serverDisk", id: "w-server-disk" }];
      break;
    case "diskFull":
      state.warnings = [{ kind: "diskFull", id: "w-disk", needed: 2_400_000_000 }];
      break;
    case "olderState":
      state.warnings = [warn.older()];
      setFolderStatus(state, "f-main", { kind: "stopped", reason: "olderState" });
      break;
    case "removed":
      state.warnings = [{ kind: "removed", id: "w-removed", by: fx.OTHER_DEVICE }];
      break;
    case "removedUnknown":
      // The server answered `deviceRemoved` at sign-in; who removed it is not known.
      state.warnings = [{ kind: "removed", id: "w-removed", by: "" }];
      break;
    case "removalReported":
      // The server answered this device's sign-in with "removed" (security review H2).
      state.warnings = [{ kind: "removalReported", id: "w-removal", since: now - 2 * fx.HOUR }];
      break;
    case "treeLimit":
      // The server's newest version of a folder is too large to be one (security review M3).
      state.warnings = [
        { kind: "treeLimit", id: "w-tree", folderId: "f-main", folderName: "Hangar Drive" },
      ];
      setFolderStatus(state, "f-main", { kind: "stopped", reason: "treeLimit" });
      state.notices = [{ kind: "olderAccountState" }];
      break;
    case "updateRequired":
      state.warnings = [{ kind: "updateRequired", id: "w-update" }];
      break;
    case "updateOff":
      state.warnings = [{ kind: "updateRequired", id: "w-update" }];
      state.updates = false;
      break;
    case "refused":
      state.warnings = [{ kind: "refused", id: "w-refused" }];
      break;
    case "recoveryOldSheet":
      state.recoveryCreated = now - 400 * fx.DAY;
      state.recoveryReminder = { due: true, reason: "oldSheet" };
      break;
    case "recoveryPeriodic":
      state.recoveryCreated = now - 200 * fx.DAY;
      state.recoveryReminder = { due: true, reason: "periodic" };
      break;
    case "noRecoveryCode":
      // The app ended between a recovery's join and its new code (security review "recovery" L1).
      state.warnings = [{ kind: "noRecoveryCode", id: "noRecoveryCode" }];
      break;
    case "renewKeyNotSaved":
      state.warnings = [{ kind: "renewKey", id: "renewKey", reason: "notSaved" }];
      break;
    case "renewKeyServerChanged":
      state.warnings = [{ kind: "renewKey", id: "renewKey", reason: "serverChanged" }];
      break;
    case "foldersUnreadable":
      // After this device's recovery two folder keys could not be read yet (follow-up review
      // LOW 2); they come back by themselves.
      state.warnings = [
        {
          kind: "foldersUnreadable",
          id: "foldersUnreadable",
          folders: ["Fotos", "Musik"],
          folderList: false,
        },
      ];
      break;
    case "folderListUnreadable":
      // The folder list itself could not be read and was started empty; this one can be hidden.
      state.warnings = [
        { kind: "foldersUnreadable", id: "foldersUnreadable", folders: [], folderList: true },
      ];
      break;
    case "recoveryPending":
      // A recovery sent its change, but this device has not joined yet (review "recovery" H1).
      setupState(state);
      state.warnings = [{ kind: "recoveryPending", id: "recoveryPending" }];
      break;
    case "suspect":
      state.warnings = [warn.suspect(now)];
      break;
    case "suspectElsewhere":
      // A folder not synced here, its pin lapsed under the pin cap: the device is unknown.
      state.warnings = [
        {
          ...warn.suspect(now),
          deviceId: "",
          deviceName: "",
          folderId: "f-elsewhere",
          folderName: "Fotos",
          lapsed: true,
        },
      ];
      break;
    case "suspectUnopened":
      // The folder is listed but did not open here (stopped by a newer version): its history
      // is not on this device, so the steps point to another device instead.
      setFolderStatus(state, "f-photos", { kind: "stopped", reason: "unknown" });
      state.warnings = [
        {
          ...warn.suspect(now),
          deviceId: "",
          deviceName: "",
          folderId: "f-photos",
          folderName: "Fotos",
        },
      ];
      break;
    case "suspicious":
      // Ransomware on this device: the folder stopped before anything went out.
      setFolderStatus(state, "f-main", { kind: "stopped", reason: "suspicious" });
      state.warnings = [
        {
          kind: "suspiciousChanges",
          id: "w-suspicious",
          folderId: "f-main",
          folderName: "Hangar Drive",
          count: 214,
        },
      ];
      break;
    case "suspiciousHeld":
      // Below the threshold: two files wait on their own, the folder syncs on.
      state.folders = state.folders.map((folder) =>
        folder.id === "f-main" ? { ...folder, notSyncedCount: 2, heldCount: 2 } : folder,
      );
      break;
    case "removedHeads":
      removedHeadsState(state, [fx.REMOVED_DEVICE]);
      break;
    case "removedHeadsMany":
      removedHeadsState(state, [fx.REMOVED_DEVICE, ""]);
      break;
    case "deepLinkInvite":
      setupState(state);
      state.startLink = START_LINKS.invite;
      break;
    case "deepLinkPair":
      setupState(state);
      state.startLink = START_LINKS.pair;
      break;
    case "deepLinkRecover":
      setupState(state);
      state.startLink = START_LINKS.recover;
      break;
    case "deepLinkDone":
      state.startLink = START_LINKS.invite;
      break;
    case "many":
      state.warnings = [conflictsBanner, warn.missing(), warn.massDelete(), namesBanner];
      setFolderStatus(state, "f-photos", { kind: "stopped", reason: "missing" });
      break;
    case "manyFolders":
      state.folders = [...state.folders, ...manyFolders()];
      break;
  }
  return state;
}
