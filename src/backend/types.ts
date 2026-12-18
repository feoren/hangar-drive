// The contract between the window and the Rust backend. The window only renders and calls these
// methods; every file, network and system access happens behind them. Two implementations exist:
// the mock (mock/mockBackend.ts) for the dev server and tests, and the Tauri bridge
// (tauri/tauriBackend.ts) that calls the real commands.
//
// Conventions:
// - Times are milliseconds since the epoch (UTC), sizes are bytes.
// - Expected outcomes that the person has to see (a used invite, a typo in a code, a restore that
//   waits) are part of the return type. Only unexpected failures reject, with a BackendError.
// - Nothing here carries keys or secrets except the recovery code and the pairing link, which the
//   person has to see to write down or pass on.
// - The window never sends a path of its own choosing (security review L2). A place on disk is
//   one the backend proposed or the person picked in a native dialog, and the backend names it
//   with an opaque `token`; later commands take the token, the path is only shown.
// - Hosts are always the ASCII form the client connects to: an internationalized name arrives in
//   punycode (`xn--...`), so letters that look alike cannot hide another server (N2).

import type { Language } from "../i18n";
import type { TrayModel } from "../tray/trayModel";

export type Millis = number;
export type Bytes = number;
export type FolderId = string;
export type DeviceId = string;

/** A result the window shows in words; `error` is one of a closed list of codes. */
export type Result<T, E extends string> =
  { readonly ok: true; readonly value: T } | { readonly ok: false; readonly error: E };

/** Six groups of five digits (safety number, folder number, server number). */
export interface NumberRows {
  readonly groups: readonly string[];
}

/** A QR code as a square of modules, row by row, "1" dark and "0" light. */
export interface QrMatrix {
  readonly size: number;
  readonly modules: string;
}

// ---------------------------------------------------------------------------------------------
// Snapshot: everything the main window and the tray show, pushed whenever it changes.

export type Connection =
  | { readonly kind: "online" }
  /** The OS reports no network. */
  | { readonly kind: "noNetwork" }
  /** The server has not answered for at least two minutes. */
  | { readonly kind: "serverSilent"; readonly since: Millis };

/** Why large files (above 50 MiB) wait before they go up or come down. */
export type HoldReason = "meteredNetwork" | "energySaver";

/**
 * A pause or resume the person asked for and the engine has not confirmed yet. Never sent by the
 * backend: the window lays it over the snapshot (src/ui/intents.ts), so it says "Wird angehalten …"
 * instead of claiming a pause that does not hold yet, or "up to date" for a folder that resumes.
 */
export type Changing = "pausing" | "resuming";

export interface SyncSummary {
  readonly connection: Connection;
  /** Set while the person paused syncing; `until` null means "until I resume". */
  readonly pause: { readonly until: Millis | null } | null;
  /** The window's own: a pause or resume of all syncing the engine has not confirmed yet. */
  readonly changing?: Changing;
  /** Files with real work left (waiting files below are not counted). */
  readonly pendingFiles: number;
  readonly bytesLeft: Bytes;
  readonly lastSync: Millis | null;
  readonly lastFile: { readonly name: string; readonly at: Millis } | null;
  /** Large files held back by a metered network or the energy saver (see `waitingReason`). */
  readonly waitingMetered: number;
  /** Why the files of `waitingMetered` wait; null while none does. */
  readonly waitingReason: HoldReason | null;
  /** Files held back by the server's daily upload budget. */
  readonly waitingBudget: number;
}

export type FolderStatus =
  | { readonly kind: "upToDate" }
  | { readonly kind: "uploading"; readonly count: number }
  | { readonly kind: "downloading"; readonly count: number }
  | { readonly kind: "paused" }
  | { readonly kind: "stopped"; readonly reason: StopReason };

/**
 * A folder's local work before its files can go up (ADR 0001, amendment "preparation progress and
 * folder status icon"); the transfers themselves stay in `FolderStatus`. "scanning": the first walk
 * lists the folder, its size is not known yet. "preparing": files are read and hashed over several
 * rounds, counted against what is left. "waiting": nothing else to do, but large files wait for the
 * device's conditions.
 */
export type FolderPhase =
  | { readonly kind: "idle" }
  | { readonly kind: "scanning" }
  | {
      readonly kind: "preparing";
      readonly filesDone: number;
      readonly filesTotal: number;
      readonly bytesDone: Bytes;
      readonly bytesTotal: Bytes;
    }
  | { readonly kind: "waiting"; readonly reason: HoldReason };

/**
 * Why a folder stopped: its folder is missing, the server shows an older state (UX 8.6),
 * changes of a removed device wait for the person's decision (UX 8.9, security review H1), or
 * the server's newest version of the folder is too deep or too large to be one (security review
 * M3), which a restore replaces.
 */
/**
 * `tooLarge`: the folder on this disk is beyond the limits of a folder; nothing is published.
 * `suspicious`: many files on this disk suddenly look encrypted; nothing goes out until the person
 * decides (the `suspiciousChanges` warning).
 * `unknown`: a newer version of the app stopped the folder for a reason this one does not know;
 * it stays stopped until the app is updated. `unreadable`: the folder's stored state on this
 * device does not read. Neither takes a command.
 * `profileMismatch`: the folder's key ring contradicts the profile this device saw first or the
 * folder list names (ADR 0003, section 6); nothing goes out, and the person cannot resolve it here.
 * `secondNotesFolder`: the account has a notes folder of Hangar Note already; this one stays stopped.
 */
export type StopReason =
  | "missing"
  | "olderState"
  | "removedHeads"
  | "treeLimit"
  | "tooLarge"
  | "suspicious"
  | "unknown"
  | "unreadable"
  | "profileMismatch"
  | "secondNotesFolder";

export interface Folder {
  readonly id: FolderId;
  readonly name: string;
  readonly path: string;
  readonly status: FolderStatus;
  readonly phase: FolderPhase;
  /** Days without news from the other devices (section 8.7), null below the threshold. */
  readonly freezeDays: number | null;
  /**
   * Entries that are never synced (links, system files), shown as a quiet line, with the files of
   * `heldCount`.
   */
  readonly notSyncedCount: number;
  /**
   * Files of an active folder held back for looking encrypted (ADR 0001, amendment "suspicious
   * local changes"); the row says so instead of "up to date", and `listNotSynced` names them.
   */
  readonly heldCount: number;
  /** The bytes of its files on this disk; null before the first scan, then nothing is shown. */
  readonly bytes: Bytes | null;
  /** The number of its files; null before the first scan (and from an older shell). */
  readonly fileCount: number | null;
  /** Directories this device leaves out of the folder (generated ones the person excluded). */
  readonly excludedCount: number;
  /**
   * Bytes of the `.git` data devices of version 0.1.0 left in the folder on the server; 0 when
   * there is none (and from an older shell). The folder menu offers to remove it.
   */
  readonly oldGitBytes: number;
  /** The window's own: a pause or resume of this folder the engine has not confirmed yet. */
  readonly changing?: Changing;
}

/** Why a directory counts as generated (ADR 0001, "generated directories excluded per device"). */
export type GeneratedKind = "cacheTag" | "nodeModules" | "pythonEnv";

/** A generated directory of a folder: one the scan found, or one this device excludes. */
export interface GeneratedEntry {
  /** What the answer or "sync again" passes back. */
  readonly id: string;
  /** Its path in the folder, "/" separated. */
  readonly path: string;
  readonly kind: GeneratedKind;
  /** Null in the warning and the list of exclusions; `countGenerated` counts the files. */
  readonly files: number | null;
}

/** The files below one open generated directory on this disk (`countGenerated`). */
export interface GeneratedFiles {
  /** The entry's id, as in the `generated` warning. */
  readonly id: string;
  /** At most 100,000; null where the count did not reach it. */
  readonly files: number | null;
}

/** How an answer to generated directories ended: answered, or the folder's list is full. */
export type GeneratedAnswer =
  { readonly kind: "done"; readonly count: number } | { readonly kind: "full" };

/** Files counted below a generated directory at most; a larger one shows "more than". */
export const GENERATED_COUNT_LIMIT = 100_000;

export type FileAction =
  "changed" | "added" | "deleted" | "renamed" | "fromDevice" | "restored" | "twoVersions";

export type ActivityEntry =
  | {
      readonly kind: "file";
      readonly id: string;
      readonly folderId: FolderId;
      readonly folderName: string;
      readonly name: string;
      readonly path: string;
      readonly action: FileAction;
      /** The other device for "fromDevice". */
      readonly device: string | null;
      readonly at: Millis;
    }
  | {
      readonly kind: "group";
      readonly id: string;
      readonly folderId: FolderId;
      readonly folderName: string;
      readonly count: number;
      readonly at: Millis;
    }
  | {
      readonly kind: "remoteDeleted";
      readonly id: string;
      readonly folderId: FolderId;
      readonly folderName: string;
      readonly count: number;
      readonly device: string;
      readonly at: Millis;
    }
  | {
      readonly kind: "cameBack";
      readonly id: string;
      readonly folderId: FolderId;
      readonly folderName: string;
      readonly name: string;
      readonly path: string;
      readonly device: string;
      readonly at: Millis;
    };

/** Everything the window shows as a banner. Order of urgency: domain/warnings.ts. */
export type Warning =
  | {
      readonly kind: "massDelete";
      readonly id: string;
      readonly folderId: FolderId;
      readonly folderName: string;
      readonly count: number;
      /** The first few names, for the sentence "a, b, c and 339 more". */
      readonly sample: readonly string[];
    }
  /**
   * Many files another device deleted wait here for the person's decision (ADR 0001, amendment
   * "incoming mass deletes"); they are still on this disk. `device` names the device that
   * deleted them when the verified history names exactly one, otherwise null.
   */
  | {
      readonly kind: "incomingDelete";
      readonly id: string;
      readonly folderId: FolderId;
      readonly folderName: string;
      readonly device: string | null;
      /**
       * When `device` was added to the account, from the verified device log: a device can
       * take another one's name, not this date (security review L5). Null without a device.
       */
      readonly deviceAdded: Millis | null;
      readonly count: number;
      readonly sample: readonly string[];
    }
  | {
      readonly kind: "missingFolder";
      readonly id: string;
      readonly folderId: FolderId;
      readonly folderName: string;
    }
  | { readonly kind: "serverIdentity"; readonly id: string; readonly hasOtherDevice: boolean }
  | { readonly kind: "quota"; readonly id: string }
  | { readonly kind: "quotaFull"; readonly id: string }
  | { readonly kind: "serverDisk"; readonly id: string }
  | { readonly kind: "diskFull"; readonly id: string; readonly needed: Bytes }
  | {
      readonly kind: "olderState";
      readonly id: string;
      readonly folderId: FolderId;
      readonly folderName: string;
    }
  /**
   * Changes of a device that was removed from the account arrived without the removal's
   * confirmation. The folder stays stopped until the person takes them in
   * (`acceptRemovedHeads`) and then usually undoes them (UX 8.9).
   */
  | {
      readonly kind: "removedHeads";
      readonly id: string;
      readonly folderId: FolderId;
      readonly folderName: string;
      /** The removed devices' names as far as this device still knows them; "" when unknown. */
      readonly devices: readonly string[];
      /** How many saved states (commits) of them wait; for the error report, never shown. */
      readonly count: number;
    }
  /**
   * This device was removed from the account. `by` names the device that removed it, "" when
   * that is unknown (the server only answered `deviceRemoved` at sign-in).
   */
  | { readonly kind: "removed"; readonly id: string; readonly by: string }
  /**
   * The server answered this device's sign-in with "removed", which this device cannot check
   * (security review H2). Sync stops; the account is forgotten here only once the person
   * confirms (`confirmDeviceRemoved`) or the server has said so for a day. `since` is when the
   * server said it first.
   */
  | { readonly kind: "removalReported"; readonly id: string; readonly since: Millis }
  /**
   * The server's newest version of a folder is too deep or too large to be a folder (security
   * review M3): it was not taken in, and the folder waits for a restore of an earlier version.
   */
  | {
      readonly kind: "treeLimit";
      readonly id: string;
      readonly folderId: FolderId;
      readonly folderName: string;
    }
  | { readonly kind: "updateRequired"; readonly id: string }
  | { readonly kind: "refused"; readonly id: string }
  /**
   * The account has no valid recovery code (the app ended between a recovery's join and its new
   * code). Cannot be dismissed; it goes once a new code is confirmed (`renewRecoveryCode`, then
   * `confirmRecoveryGroup`).
   */
  | { readonly kind: "noRecoveryCode"; readonly id: string }
  /**
   * The account has a recovery code, but the person needs a new one: the newest was never confirmed
   * as kept (`notSaved`), or it belongs to the server as it was before (`serverChanged`). Cannot be
   * dismissed; it goes like `noRecoveryCode`.
   */
  | {
      readonly kind: "renewKey";
      readonly id: string;
      readonly reason: "notSaved" | "serverChanged";
    }
  /**
   * A recovery sent its one change, but this device could not join the account yet (setup is
   * still "needed"). The engine tries again about every minute; typing the code again finishes
   * it too. Resetting the device now would throw away this device's new key.
   */
  | { readonly kind: "recoveryPending"; readonly id: string }
  /**
   * After this device's own recovery the key of each folder in `folders` (by name) could not be
   * read yet; they come back by themselves once the server or a remaining device provides them.
   * `folderList`: the list of folders itself could not be read and was started empty. Can be
   * dismissed (`dismissSuspect`) only while `folders` is empty.
   */
  | {
      readonly kind: "foldersUnreadable";
      readonly id: string;
      readonly folders: readonly string[];
      readonly folderList: boolean;
    }
  /**
   * Folders (by name, never empty) that another device set up with a newer version of the app:
   * this one cannot open them yet. They stay stopped on this device (their status says
   * `stopped`/`unknown`), every other folder syncs. Cannot be dismissed; it goes once the app is
   * updated.
   */
  | {
      readonly kind: "foldersNeedUpdate";
      readonly id: string;
      readonly folders: readonly string[];
    }
  /**
   * Scopes of Hangar Note's notes folder whose lock another program (Hangar, Hangar Note) held
   * for about 10 minutes without a break (ADR 0003, section 7): their changes wait, the folder's
   * other scopes sync. `scopes` holds `general` or a project's 32 hex digits, a key with no
   * readable name, so the window only counts project scopes and never shows the key. Cannot be
   * dismissed; it goes by itself once the locks are free.
   */
  | {
      readonly kind: "scopeLocked";
      readonly id: string;
      readonly folderId: FolderId;
      readonly folderName: string;
      readonly scopes: readonly string[];
    }
  | {
      readonly kind: "suspect";
      readonly id: string;
      readonly deviceId: DeviceId;
      readonly deviceName: string;
      readonly folderId: FolderId;
      readonly folderName: string;
      /** The timeline entry before the first commit of that device in the burst. */
      readonly entryId: string;
      /** Retention days the server guarantees at least. */
      readonly days: number;
      /** When the server's pin of that entry ends (server time). */
      readonly until: Millis;
      /**
       * The pin ended early because the account's pin cap was full: the entry stays only for
       * the retention window.
       */
      readonly lapsed: boolean;
    }
  /**
   * Many files of a folder on this disk suddenly look encrypted, and the folder stopped before any
   * of them went out (ADR 0001, amendment "suspicious local changes"). Cannot be dismissed, only
   * decided (`resolveSuspicious`).
   */
  | {
      readonly kind: "suspiciousChanges";
      readonly id: string;
      readonly folderId: FolderId;
      readonly folderName: string;
      readonly count: number;
    }
  | { readonly kind: "conflicts"; readonly id: string; readonly count: number }
  | { readonly kind: "names"; readonly id: string; readonly count: number }
  /**
   * Generated directories found in a folder (`node_modules`, a Cargo `target`, a Python
   * environment), waiting for one answer: leave them out on this device or keep syncing them.
   * Nothing is lost either way; new ones wait for the answer before they go up.
   */
  | {
      readonly kind: "generated";
      readonly id: string;
      readonly folderId: FolderId;
      readonly folderName: string;
      readonly entries: readonly GeneratedEntry[];
    }
  /**
   * Generated directories this device excluded without a question (the setting "exclude generated
   * folders automatically"), named once with "sync again"; `dismissSuspect` acknowledges them.
   * Information only: nothing is deleted anywhere.
   */
  | {
      readonly kind: "generatedExcluded";
      readonly id: string;
      readonly folderId: FolderId;
      readonly folderName: string;
      readonly entries: readonly GeneratedEntry[];
    }
  /**
   * The folder's ignore list changed (security review M1): `ignored` files that synced are no
   * longer synced, `freed` ignored ones sync again; both 0 for a change of another device that
   * decides only about files to come. `device` names the device that wrote it when exactly one
   * other device did. Named until `dismissSuspect` acknowledges it.
   */
  | {
      readonly kind: "ignoreChanged";
      readonly id: string;
      readonly folderId: FolderId;
      readonly folderName: string;
      readonly device: string | null;
      readonly ignored: number;
      readonly freed: number;
      /** The change is the global list of the settings, not the folder's own list. */
      readonly global: boolean;
    }
  /**
   * A change of the ignore list another device made waits here: it would stop syncing `count`
   * files, or practically everything. The previous list applies until `resolveIgnoreChange`.
   */
  | {
      readonly kind: "ignoreHeld";
      readonly id: string;
      readonly folderId: FolderId;
      readonly folderName: string;
      readonly device: string | null;
      /** When `device` was added to the account (security review L5); null without a device. */
      readonly deviceAdded: Millis | null;
      readonly count: number;
      readonly everything: boolean;
    };

export type WarningKind = Warning["kind"];

/** Quiet notices from the server's change feed: a closed list, the text is the app's own. */
export type ServerNotice =
  /** Live bytes are near the quota; the storage line shows them. */
  | { readonly kind: "quota" }
  | { readonly kind: "retained" }
  | { readonly kind: "budgetDevice"; readonly device: string }
  /** The account reached its upload budget for the last 24 hours. */
  | { readonly kind: "budgetAccount" }
  /** The server is below its free disk reserve and refuses uploads. */
  | { readonly kind: "serverDisk" }
  | { readonly kind: "minCount"; readonly days: number }
  /**
   * The server's change list was behind this device (an older backup of the server): the device
   * read the whole account again (security review M2). Nothing is lost.
   */
  | { readonly kind: "olderAccountState" };

export interface Account {
  readonly host: string;
  readonly retentionDays: number;
  readonly hasOtherDevices: boolean;
}

export interface Storage {
  readonly used: Bytes;
  readonly quota: Bytes;
}

/** A folder of the account that is not on this device yet. */
export interface RemoteFolder {
  readonly id: FolderId;
  readonly name: string;
  readonly size: Bytes;
}

/** A folder deleted on all devices that can still be brought back. */
export interface DeletedFolder {
  readonly id: FolderId;
  readonly name: string;
  readonly daysLeft: number;
}

export interface Environment {
  readonly camera: boolean;
}

export interface Snapshot {
  /**
   * "needed": no account yet. "folder": this device made a new account through the setup and has
   * no folder yet, so the setup goes on with its last step (UX 4.2 step 3), also after a restart.
   * "done": set up.
   */
  readonly setup: "needed" | "folder" | "done";
  readonly sync: SyncSummary;
  readonly folders: readonly Folder[];
  /** Newest first, at most 50. */
  readonly activity: readonly ActivityEntry[];
  readonly warnings: readonly Warning[];
  readonly notices: readonly ServerNotice[];
  /** Null when the server does not report a quota. */
  readonly storage: Storage | null;
  readonly account: Account | null;
  readonly remoteFolders: readonly RemoteFolder[];
  readonly deletedFolders: readonly DeletedFolder[];
  readonly env: Environment;
}

// ---------------------------------------------------------------------------------------------
// Setup

export type InviteError = "notALink" | "used" | "expired" | "unreachable" | "insecure";

/** What `checkInvite` learnt from a valid invite. */
export interface InviteCheck {
  /** The server's host, ASCII (punycode for an internationalized name). */
  readonly host: string;
  /**
   * The link carries a pin: the server has no certificate from a public authority, and this
   * device will trust the key the link names (N3). The window warns calmly before going on.
   */
  readonly pinned: boolean;
}

/** The kinds of link the app reads (UX 4.2 to 4.4); `domain/links.ts` tells them apart. */
export type LinkKind = "invite" | "pair" | "recover";

/** Why a link could not be read offline: not a link of the app, damaged, or not encrypted. */
export type LinkError = "notALink" | "damaged" | "insecure";

/**
 * What a link says before anything is sent (`inspectLink`): read offline, nothing leaves the
 * device. The window shows host and account and asks before it connects (N2).
 */
export type InspectedLink =
  | { readonly kind: "invite"; readonly host: string; readonly pinned: boolean }
  | {
      readonly kind: "pair" | "recover";
      readonly host: string;
      /** The account ID in lowercase hex (32 characters), as the recovery sheet prints it. */
      readonly account: string;
      readonly pinned: boolean;
    };

/**
 * Why a device name was refused (rule N5): empty or only filler characters after trimming, or
 * whitespace at the edges. The window trims before sending; the backend checks again.
 */
export type NameError = "blank" | "edgeWhitespace";

/**
 * Why naming or renaming a device was refused: the name rule, or `looksLike`, a name that looks
 * the same as another device's of the account and was not confirmed in the native question.
 */
export type DeviceNameError = NameError | "looksLike";

export interface RecoveryCode {
  /** Eight groups of four characters. */
  readonly groups: readonly string[];
  /** One-based group the person types back; never 1. */
  readonly checkGroup: number;
  /** What the recovery sheet prints next to the code (version 2 of the sheet). */
  readonly sheet: RecoverySheet;
}

/**
 * The public part of the recovery sheet, printed in the clear and carried by its link. None of it
 * is secret; the code is never part of it.
 */
export interface RecoverySheet {
  /** The server address as the client connects to it (`https://drive.example.org/`). */
  readonly serverUrl: string;
  /** The server ID, lowercase hex. */
  readonly serverId: string;
  /** The account ID, lowercase hex. */
  readonly accountId: string;
  /** The genesis anchor: the hash of the account log's first entry, lowercase hex. */
  readonly genesisAnchor: string;
  /** The server's pin for a server without a public certificate, null otherwise. */
  readonly pin: string | null;
  /** `hangar-drive://recover#...`, which the person pastes or scans during a recovery. */
  readonly link: string;
}

/**
 * The recovery sheet as the person reads it, in the window's language: the window writes the
 * words, the backend lays them out for printing (with a QR code of `qrLink`) or writes them as
 * a text file. The code is one of the fields; nothing else secret is in it.
 */
export interface RecoverySheetDocument {
  /** BCP 47 tag of the texts, for the printed page. */
  readonly language: string;
  readonly title: string;
  /** Label and value, in print order: code, server, IDs, anchor, pin, link, date, device. */
  readonly fields: readonly { readonly label: string; readonly value: string }[];
  /** The plain sentences under the fields (UX 4.2 step 2). */
  readonly notes: readonly string[];
  /** The sheet's link, for the QR code; never the code. */
  readonly qrLink: string;
  /** The proposed file name for "Save as file", without a folder. */
  readonly fileName: string;
}

export type SaveResult =
  | { readonly kind: "saved"; readonly path: string }
  | { readonly kind: "cancelled" }
  /** The chosen place lies in a synced folder (recovery file only). */
  | { readonly kind: "inSyncFolder" }
  /**
   * The chosen place lies in another sync client's or a cloud folder (OneDrive, Dropbox, Google
   * Drive, iCloud Drive; security review M2); recovery file only.
   */
  | { readonly kind: "inCloudFolder" };

export type FolderRefusal = "network" | "root" | "system" | "nested" | "noAccess" | "wrongFolder";

export type PickResult =
  | ({ readonly kind: "picked" } & FolderPlace)
  | { readonly kind: "cancelled" }
  | {
      readonly kind: "refused";
      readonly reason: FolderRefusal;
      /** The synced folder it collides with, for "nested". */
      readonly folder: string | null;
    };

/**
 * What a folder from `pickFolder` is for. Its token keeps it, and the backend uses the folder for
 * nothing else: "new" only in `addFolder`, "setup" only in `finishSetup`, "account" only in
 * `addAccountFolder` and `joinFolders` for that very folder.
 */
export type PickPurpose =
  /** Another folder of this device. */
  | { readonly kind: "new" }
  /** The first folder of a new account (setup step 3). */
  | { readonly kind: "setup" }
  /** A place for an account folder that comes to this device. */
  | { readonly kind: "account"; readonly folderId: FolderId }
  /** The new place of a missing folder; the marker must match. */
  | { readonly kind: "find"; readonly folderId: FolderId };

/**
 * A place on disk the backend handed out. `token` names it in `countLocalFiles`, `finishSetup`,
 * `addFolder`, `addAccountFolder` and `joinFolders`; `path` and `name` are only shown. The token
 * from `findMissingFolder` is empty: the folder has moved already, there is nothing to name.
 * `addFolder` takes only a folder from `pickFolder` picked as "new"; a proposed place
 * (`defaultFolderPlace`, `listAccountFolders`) is created as a new folder by `finishSetup` or
 * `addAccountFolder`.
 */
export interface FolderPlace {
  readonly path: string;
  readonly name: string;
  readonly token: string;
}

export type PairError =
  | "notALink"
  | "expired"
  | "typo"
  | "declined"
  | "tooMany"
  | "otherAccount"
  | "unreachable"
  | "insecure";

export type PairInput =
  | { readonly kind: "link"; readonly link: string }
  | { readonly kind: "typed"; readonly server: string; readonly code: string };

export interface PairWaiting {
  readonly path: "link" | "typed";
  readonly safety: NumberRows;
}

export interface AccountFolder {
  readonly id: FolderId;
  readonly name: string;
  readonly size: Bytes;
  /** Where the folder would go, for display; `proposedToken` names that place. */
  readonly proposedPath: string;
  readonly proposedToken: string;
}

/** An account folder and the token of its place (`proposedToken` or a picked place). */
export interface FolderChoice {
  readonly folderId: FolderId;
  readonly token: string;
}

/**
 * Why a recovery did not start. `badAddress`: the typed server address is none. `serverTooOld`:
 * the server cannot find an account by its key yet. `needsFile`: the key alone is not enough here
 * (a server with a certificate of its own), the saved file or its link is needed.
 */
export type RecoverError =
  | "typo"
  | "unknown"
  | "used"
  | "otherApp"
  | "wrongSheet"
  | "unreachable"
  | "insecure"
  | "badAddress"
  | "serverTooOld"
  | "needsFile";

/**
 * Why the last step of a recovery did not add this device. `listChanged`: the account's devices
 * changed since they were shown and nothing was written; the person chooses again from the new
 * list. `unreachable`: the same step is tried again. `RecoveryEnded`: the step cannot succeed
 * with this sheet; the person starts again.
 */
export type RecoveryCleanupError = "listChanged" | "unreachable" | RecoveryEnded;

/**
 * The reasons of `RecoveryCleanupError` that end the recovery: the code stopped working between
 * the steps, it does not belong to the account, or the server is not the one of the sheet.
 */
export type RecoveryEnded = "used" | "unknown" | "insecure";

// ---------------------------------------------------------------------------------------------
// Conflicts and names

/** The one answer to every file in two versions: the version changed last, or all of them. */
export type ConflictChoice = "newest" | "both";

export interface ConflictsSettled {
  /** Copies whose conflict this call ended. */
  readonly settled: number;
  /** Copies still open (not reached yet, not synced yet, or open in another program). */
  readonly left: number;
}

export interface ConflictVersion {
  readonly id: string;
  readonly name: string;
  readonly device: string;
  readonly modified: Millis;
  readonly size: Bytes;
  /** The version that kept the name. */
  readonly original: boolean;
}

export interface ConflictGroup {
  readonly id: string;
  readonly folderId: FolderId;
  readonly folderName: string;
  readonly path: string;
  readonly kind: "content" | "caseOnly";
  readonly versions: readonly ConflictVersion[];
  /**
   * The side by side comparison every version allows by its first bytes and size (UX 7.1):
   * text, images (PNG, JPEG, GIF, WebP), or none for other contents and versions over the limit.
   */
  readonly compare: "text" | "image" | null;
}

/**
 * Both versions of a conflict for the side by side view (`compareConflict`), the original's
 * first. Images come as data URLs; texts are shown as text, never as markup.
 */
export type ConflictComparison =
  | {
      readonly kind: "text";
      /** Exactly as on the disk, a byte order mark included. */
      readonly original: string;
      readonly other: string;
      readonly stamps: ShownStamps;
    }
  | {
      readonly kind: "image";
      readonly original: string;
      readonly other: string;
      readonly stamps: ShownStamps;
    }
  | {
      readonly kind: "unavailable";
      /** A version went away, grew past the limit, or is no longer text or an image. */
      readonly reason: "gone" | "tooLarge" | "unsupported";
    };

/** The SHA-256 of both versions' bytes as read, in hex; equal stamps mean equal bytes. */
export interface ShownStamps {
  readonly original: string;
  readonly other: string;
}

/**
 * What the window showed when "Keep this one" was pressed: the backend deletes only the copies
 * listed. From the comparison it also keeps only the bytes shown and answers `changed` when a
 * version differs on the disk now.
 */
export interface ShownVersions {
  /** Every copy the window listed; one added since is not deleted. */
  readonly copies: readonly string[];
  /** From the comparison only: the stamps it showed. */
  readonly compared?: ComparedVersions;
}

/** The two versions a comparison showed, by their stamps. */
export interface ComparedVersions {
  /** The original's stamp. */
  readonly original: string;
  /** The copy shown next to it. */
  readonly other: { readonly id: string; readonly stamp: string };
}

export type NameReason =
  | { readonly kind: "char"; readonly char: string }
  | { readonly kind: "reserved"; readonly name: string }
  | { readonly kind: "trailing" }
  | { readonly kind: "control" }
  | { readonly kind: "cannotCreate" };

export interface NameIssue {
  readonly id: string;
  readonly folderId: FolderId;
  readonly folderName: string;
  /** Path of the parent inside the folder, empty at the root. */
  readonly dir: string;
  readonly name: string;
  readonly reason: NameReason;
  readonly device: string;
}

export type RenameError = "invalid" | "exists";

export interface NotSyncedEntry {
  readonly path: string;
  /**
   * `suspicious`: a file held back for looking encrypted, until `until`. `tooLargeForNotes`: an
   * entry of the notes folder beyond a limit of its profile, by size or by count (ADR 0003).
   */
  readonly reason: "link" | "system" | "suspicious" | "tooLargeForNotes";
  /** Until when a `suspicious` file is held back; null for the others. */
  readonly until: Millis | null;
}

// ---------------------------------------------------------------------------------------------
// Restore

export interface TimelineEntry {
  readonly id: string;
  /** Time of the last commit of the session. */
  readonly at: Millis;
  readonly device: string;
  readonly changed: number;
  readonly added: number;
  readonly deleted: number;
  /** Written by a re-anchor (section 8.6); shows the marker line. */
  readonly reanchored: boolean;
}

export interface Timeline {
  readonly entries: readonly TimelineEntry[];
  readonly expiredCount: number;
  readonly retentionDays: number;
}

export type FileDiff = "same" | "different" | "missing" | "newer";

export interface TreeNode {
  /** Path inside the folder, "/" separated. */
  readonly path: string;
  readonly name: string;
  readonly depth: number;
  readonly kind: "file" | "dir";
  readonly diff: FileDiff;
}

export interface VersionTree {
  readonly nodes: readonly TreeNode[];
  readonly changed: number;
  readonly missing: number;
}

export type RestoreOutcome =
  | {
      readonly kind: "done";
      readonly count: number;
      /** Set when the name was taken and the file came back under another name. */
      readonly renamedTo: string | null;
      readonly undoToken: string | null;
    }
  | { readonly kind: "waitBudget"; readonly jobId: string }
  | { readonly kind: "noSpace" }
  | { readonly kind: "expired" }
  | { readonly kind: "failed" };

export interface TrashItem {
  readonly id: string;
  readonly name: string;
  /** Last parent path inside the folder, empty at the root. */
  readonly dir: string;
  readonly deletedAt: Millis;
  readonly device: string;
}

export type ChangeKind = "added" | "changed" | "deleted" | "renamed" | "moved";

/** One row of a folder's recent changes (UX 9.5). */
export interface ChangeEntry {
  readonly id: string;
  /** Path inside the folder, "/" separated; a deleted item's last path. */
  readonly path: string;
  readonly name: string;
  readonly kind: "file" | "dir";
  readonly change: ChangeKind;
  /** The old name of a renamed item, the old parent path of a moved one ("" for the top). */
  readonly from: string | null;
  /** The old name of a moved item that was renamed in the same step, else null. */
  readonly fromName: string | null;
  /** From the verified device list; "" for a device no longer in the account. */
  readonly device: string;
  readonly at: Millis;
  /** The timeline entry before the change, for "earlier version". */
  readonly beforeId: string;
  /** A deleted file that is still gone: its trash item, for `restoreTrash`. */
  readonly trashId: string | null;
}

export interface ChangePage {
  readonly entries: readonly ChangeEntry[];
  /** The cursor of the next page, null at the end. */
  readonly next: string | null;
  /** Versions on this page whose trees the server no longer holds. */
  readonly expiredCount: number;
}

// ---------------------------------------------------------------------------------------------
// Devices

export interface Device {
  readonly id: DeviceId;
  readonly name: string;
  readonly kind: "laptop" | "desktop";
  readonly isThis: boolean;
  readonly lastSeen: Millis | null;
  readonly added: Millis;
}

export interface DeviceList {
  readonly devices: readonly Device[];
  readonly recoveryCreated: Millis;
  /**
   * The other devices whose `lastSeen` is at least `notSeenDays` days ago, for a calm hint. A
   * device the server has no time for is not in it; the server's word, for the display only.
   */
  readonly notSeenForLong: readonly DeviceId[];
  readonly notSeenDays: number;
}

/**
 * The account on the server, from its storage report (ADR 0001, amendment "storage overview").
 * The quota limits current files only; older versions and deleted files do not count against it
 * and come free by themselves once the server's window has passed.
 */
export interface StorageServer {
  readonly quota: number;
  readonly current: number;
  /** What is left of the quota. */
  readonly free: number;
  /** Older versions and deleted files together: the server cannot tell them apart. */
  readonly older: number;
  /** Of `older`, what comes free within a week. */
  readonly olderSoon: number;
  /** When the last of `older` with a date comes free; null when none has one. */
  readonly olderAllBy: Millis | null;
  /** Of `older`, what the server keeps without a date (the newest states, held states). */
  readonly olderKept: number;
  readonly retentionDays: number;
  /** The newest states of each folder the server keeps regardless of age. */
  readonly keptStates: number;
}

export type StoragePlace = "here" | "elsewhere" | "deleted";

export interface StorageFolder {
  readonly id: FolderId;
  readonly name: string;
  readonly place: StoragePlace;
  readonly current: number;
  /** Older versions and deleted files on the server; null without the server's numbers. */
  readonly older: number | null;
  /** Days a deleted folder can still come back. */
  readonly daysLeft: number | null;
}

export interface LargeFile {
  readonly folderId: FolderId;
  readonly folderName: string;
  /** Path in the folder, "/" separated. */
  readonly path: string;
  readonly name: string;
  readonly size: number;
}

/** What takes space (`getStorageOverview`). Reading it changes nothing. */
export interface StorageOverview {
  readonly server: StorageServer | null;
  /** Whether the server's numbers are there, and if not, why. */
  readonly reach: "server" | "offline" | "busy" | "unsupported";
  /** The largest folders first, at most ten. */
  readonly folders: readonly StorageFolder[];
  /** Folders beyond the list. */
  readonly moreFolders: number;
  /** The largest files of the folders on this device, largest first, at most ten. */
  readonly largest: readonly LargeFile[];
}

/**
 * Whether to remind the person of the recovery sheet (UX 10.3): `oldSheet` for a sheet printed
 * before version 4 (it does not bind the server address; after "I still have it" it comes back
 * in 30 days, until a new sheet is printed), `periodic` every six months since the last reminder
 * or new code. Never in the first seven days after this device joined the account.
 */
export interface RecoveryReminder {
  readonly due: boolean;
  readonly reason: "oldSheet" | "periodic" | null;
}

export interface PairingOffer {
  readonly id: string;
  readonly link: string;
  /** The code to type, 26 characters, already grouped for reading. */
  readonly code: readonly string[];
  readonly host: string;
  /** The account ID in lowercase hex, so the new device's question can be compared (N2). */
  readonly account: string;
  readonly qr: QrMatrix;
  /**
   * The same code as a complete SVG document (black on white, with its quiet zone). The window
   * shows it only as an image (`<img>` with a `data:` URL), never as markup, so nothing the
   * backend sends becomes part of the page.
   */
  readonly qrSvg: string;
  readonly expiresAt: Millis;
}

export interface PairRequest {
  readonly offerId: string;
  readonly deviceName: string;
  readonly path: "link" | "typed";
  readonly safety: NumberRows;
  /** A device of the account whose name looks the same, or null. */
  readonly similarTo: string | null;
}

/** One saved state of a removed device that stopped a folder (`removedHeads` event). */
export interface RemovedHead {
  /** The commit; its timeline entry ID once taken in. */
  readonly commit: string;
  readonly deviceId: DeviceId;
  /** "" when this device no longer knows the name. */
  readonly deviceName: string;
  /** The folder sequence. */
  readonly sequence: number;
}

/** What `acceptRemovedHeads` did. */
export interface AcceptedHeads {
  /** Saved states the barrier now covers. */
  readonly count: number;
  /**
   * The timeline entry right before the first of them, for "Undo a device" (UX 9.4); null when
   * the folder has no earlier version.
   */
  readonly beforeEntryId: string | null;
}

// ---------------------------------------------------------------------------------------------
// Settings

/** How the main window lists the folders (UX 6.3). */
export type FolderView = "list" | "grid";

/**
 * One of the person's own folder groups, a tab above the folders (UX 6.3). Per device; a folder
 * is in at most one group. The shell keeps only sound groups (`settings::sanitize_groups`).
 */
export interface FolderGroup {
  readonly id: string;
  readonly name: string;
  readonly folders: readonly FolderId[];
}

export interface Settings {
  readonly autostart: boolean;
  readonly language: Language | "system";
  readonly folderView: FolderView;
  /** The network tiles in the main window's header (UX 6.3). */
  readonly showTraffic: boolean;
  readonly folderGroups: readonly FolderGroup[];
  /** The window looks for a new version on its own; installing always asks first. */
  readonly autoUpdateCheck: boolean;
  /**
   * Generated directories (`node_modules`, a Python environment) are excluded on this device
   * without a question and named in a quiet notice; off asks every time.
   */
  readonly autoExcludeGenerated: boolean;
}

/**
 * Where new folders go (UX 11): the first folder of a new account and the account folders this
 * device takes in. "standard" is `Hangar Drive` in the home folder; "chosen" a place the person
 * picked in the native folder dialog; "unreachable" a chosen `path` that is not there now (a
 * drive that is not attached), so new folders go to `fallback` until it is back; "refused" a
 * chosen `path` the shell's checks refuse now (it lies in a folder that syncs since), so new
 * folders go to `fallback` until another place is chosen. Folders that already sync never move.
 */
export type FolderLocation =
  | { readonly kind: "standard"; readonly path: string }
  | { readonly kind: "chosen"; readonly path: string }
  | { readonly kind: "unreachable"; readonly path: string; readonly fallback: string }
  | { readonly kind: "refused"; readonly path: string; readonly fallback: string };

/** Why a place cannot take new folders: the rules of a picked folder, plus "not inside one". */
export type FolderLocationRefusal = "root" | "system" | "nested" | "noAccess";

export type FolderLocationChoice =
  | { readonly kind: "chosen"; readonly location: FolderLocation }
  | { readonly kind: "cancelled" }
  | {
      readonly kind: "refused";
      readonly reason: FolderLocationRefusal;
      /** The synced folder the place lies in, for "nested". */
      readonly folder: string | null;
    };

export interface About {
  readonly version: string;
  readonly build: number | null;
  /**
   * Whether in-app updates are set up (an updater key and endpoint in this build). While false,
   * the window hides "Update now"; `installUpdate` would reject with "updatesOff".
   */
  readonly updates: boolean;
}

/** A sister app of the Hangar family, as the window names it to the shell. */
export type FamilyApp = "hangar" | "hangar-note" | "hangar-backup";

/** Whether a sister is installed for this user; the shell never tells where. */
export interface FamilyMember {
  readonly app: FamilyApp;
  readonly installed: boolean;
}

// ---------------------------------------------------------------------------------------------
// Hangar's notes folder (ADR 0003, sections 4 and 5)

/** This device's consent to sync Hangar's notes folder. */
export type NotesConsent = "none" | "requested" | "granted" | "declined";

/**
 * The notes folder as the shell found it, consent taken into account: `hangarTooOld` is a folder
 * that passed every check while Hangar on this device does not yet take the scope lock.
 */
export type NotesFolderState = "ok" | "missing" | "refused" | "hangarTooOld";

/** Which part of a refused notes folder the person can fix; `other` names no folder. */
export type NotesRefusalKind = "openToOthers" | "foreignOwner" | "link" | "other";

/**
 * Why the last notes action did not apply. `syncedElsewhere`: the account's notes folder already
 * syncs at another place on this device, where the person stops it first. `inProgress`: a second
 * "Synchronisieren" while the first one still attaches the folder (a double click); the window
 * passes over it.
 */
export type NotesProblem =
  "serverAdmitsOldApps" | "folderNotUsable" | "syncedElsewhere" | "inProgress" | "failed";

/** The card that asks for the person's consent (ADR 0003, section 4, "The card"). */
export interface NotesCard {
  /** The folder path as the shell computed it, shown in full. */
  readonly path: string;
  /** The account has the notes folder already, so the card says what joining it does. */
  readonly joinsExisting: boolean;
}

/** Why the folder is refused, with the folder on the way that caused it (never opened). */
export interface NotesRefusal {
  readonly kind: NotesRefusalKind;
  readonly level: string | null;
}

/** What the window renders for Hangar's notes folder (`get_notes` and the four actions). */
export interface NotesView {
  /** The shell's notes service is up (the engine has opened). */
  readonly available: boolean;
  readonly consent: NotesConsent;
  readonly folder: NotesFolderState;
  /** Only while a request waits for the person and the folder is `ok`. */
  readonly card: NotesCard | null;
  readonly refusal: NotesRefusal | null;
  /** The notes folder this device syncs: no other place can be chosen for it. */
  readonly notesFolderId: FolderId | null;
  readonly problem: NotesProblem | null;
}

/** What `checkUpdate` found; nothing is downloaded yet. */
export type UpdateCheck =
  | { readonly kind: "upToDate" }
  /** `version` is the announced one, internally X.Y.Z+Build (version.ts). */
  | { readonly kind: "available"; readonly version: string };

/** What `installUpdate` did. */
export type UpdateOutcome =
  | { readonly kind: "upToDate" }
  /**
   * The signed update is installed; on Windows the installer ends the app, elsewhere the app
   * restarts itself.
   */
  | { readonly kind: "installed"; readonly version: string }
  /** An update was found, and the person said no in the native dialog. */
  | { readonly kind: "declined" };

/**
 * The answer of the native confirmation behind `deleteFolderEverywhere`, an accepted
 * `answerPairRequest` and `confirmServerNumber` (security review L2). "No" there is not an
 * error: the folder stays, the device is declined, or the server key is not trusted.
 */
export type DeleteOutcome = "deleted" | "kept";
export type PairAnswer = "added" | "declined";
export type ServerConfirm = Confirmation;

/**
 * The answer of the native confirmation behind removing a device, resetting or disconnecting
 * this device, re-anchoring a folder and turning autostart off (security review M4). The window
 * asks nothing before these; "declined" means the person said no there, which is not an error.
 */
export type Confirmation = "confirmed" | "declined";

/**
 * How "Reset this device" ended. `recoveryPending`: a recovery sent its change and this device
 * has not joined yet; nothing was asked and nothing changed. Its key may be the account's only
 * one, so the window explains first and offers `resetDeviceDiscardingRecovery`.
 */
export type ResetOutcome = Confirmation | "recoveryPending";

/**
 * How continuing with the server's older state ended. `held`: the person confirmed, and the
 * folder stopped before anything went out, because many files on this disk look encrypted; it
 * waits for the decision on them (the `suspiciousChanges` warning), it does not run again.
 */
export type ReanchorOutcome = Confirmation | "held";

/**
 * How the group check ended: "wrong" for a group that does not match, "declined" when the
 * person said no to taking a renewed code in the native dialog (the old code stays valid).
 */
export type RecoveryCheck = "confirmed" | "wrong" | "declined";

/** How `resolveMassDelete` ended; "declined" when "delete" was declined natively. */
export type MassDeleteOutcome =
  { readonly kind: "resolved"; readonly count: number } | { readonly kind: "declined" };

/**
 * How `resolveIgnoreChange` ended: "declined" when "apply" was declined natively, "stale" when
 * the change moved on since the banner showed it (nothing changed).
 */
export type IgnoreAnswer = {
  readonly kind: "accepted" | "kept" | "declined" | "stale";
};

/** How `acceptRemovedHeads` ended; "declined" leaves the folder stopped. */
export type HeadsAnswer =
  ({ readonly kind: "accepted" } & AcceptedHeads) | { readonly kind: "declined" };

/**
 * How joining an account folder at a place ended. A place that already holds files asks
 * natively with the place, the number of files and the server (security review H1, UX 6.5);
 * "declined" means "choose another folder" there, and nothing was joined.
 */
export type JoinOutcome = "joined" | "declined";

export type PauseDuration = "hour" | "tomorrow" | "manual";

// ---------------------------------------------------------------------------------------------
// Events

export type BackendEvent =
  | { readonly type: "snapshot"; readonly snapshot: Snapshot }
  /** A new device answered an offer of this device and waits for the person's decision. */
  | { readonly type: "pairRequest"; readonly request: PairRequest }
  /** The new device gave up or the offer expired while the question was open. */
  | { readonly type: "pairRequestGone"; readonly offerId: string }
  /** The outcome of a pairing started on this (new) device. */
  | {
      readonly type: "pairResult";
      readonly result:
        { readonly kind: "joined" } | { readonly kind: "failed"; readonly error: PairError };
    }
  /** A notification was clicked: show the window with this banner. */
  | { readonly type: "focusWarning"; readonly warningId: string }
  /** An item of the native tray menu was chosen; the id comes from `TrayMenuItem.id`. */
  | { readonly type: "trayAction"; readonly actionId: string }
  /**
   * Changes of a removed device stopped a folder (UX 8.9). The matching `removedHeads` warning
   * comes with the snapshot; this event asks the window to put the question in front.
   */
  | {
      readonly type: "removedHeads";
      readonly folderId: FolderId;
      readonly heads: readonly RemovedHead[];
    }
  /**
   * The OS handed the app a `hangar-drive://` link (join, pair, recover), at start or while it
   * runs. The text is passed on as it came; the window never acts on it without the person.
   */
  | { readonly type: "openLink"; readonly link: string }
  /**
   * Another program proposed a folder (`hangar-drive://add-folder`) and the shell did not ask
   * about it natively; the window says why. The path never comes to the window.
   */
  | { readonly type: "folderHandover"; readonly notice: HandoverNotice }
  /**
   * A verb of the Explorer's context menu (Windows) asked for a synced item. The shell checked
   * that it lies in the folder; the window only shows the folder or opens the file's history.
   */
  | { readonly type: "explorerRequest"; readonly request: ExplorerRequest }
  /**
   * How far the download of the update `installUpdate` installs is: a whole percent, null while
   * the size is unknown. Sent once per new percent.
   */
  | { readonly type: "updateProgress"; readonly percent: number | null };

/**
 * What a verb of the Explorer's context menu asked for. `path` is relative to the folder, "/"
 * separated, and null for the folder itself.
 */
export type ExplorerRequest =
  /** "Show in Hangar Drive": the folder in the list; an item inside it named. */
  | {
      readonly kind: "show";
      readonly folderId: FolderId;
      readonly path: string | null;
      readonly file: boolean;
    }
  /** "Earlier versions" of a file. */
  | { readonly kind: "versions"; readonly folderId: FolderId; readonly path: string };

/** Why a proposed folder ended without a question (ADR 0004). */
export type HandoverNotice =
  /** The device has no account yet. */
  | { readonly kind: "notSetUp" }
  /** No folder exists at the proposed path (any more), or the path names a file. */
  | { readonly kind: "missing" }
  /** The folder syncs already, or lies in the synced folder `folder`. */
  | { readonly kind: "alreadySynced"; readonly folder: string }
  /** The folder may not be synced, for the same reasons as a picked one. */
  | { readonly kind: "refused"; readonly reason: FolderRefusal; readonly folder: string | null }
  /**
   * A hidden folder or a folder right in the home folder: the person may add it in the app, but
   * no other program may propose it.
   */
  | { readonly kind: "guarded" }
  /** The person said yes and adding the folder failed. */
  | { readonly kind: "failed" };

export type Unsubscribe = () => void;

/**
 * One reading of the network traffic to the server, once a second while the main window is on
 * screen and the last minute had traffic. Payload bytes only, never contents or paths.
 */
export interface TrafficSample {
  /** Readings taken so far; a gap means readings were missed (fetch `getTraffic`). */
  readonly tick: number;
  /** Bytes per second sent. */
  readonly up: number;
  /** Bytes per second received. */
  readonly down: number;
  /** Bytes sent since the app started. */
  readonly sent: Bytes;
  /** Bytes received since the app started. */
  readonly received: Bytes;
}

/** The last minute of readings, oldest first, at most 60 per direction. */
export interface TrafficHistory {
  /** The tick of the newest reading, 0 before the first. */
  readonly tick: number;
  readonly up: readonly number[];
  readonly down: readonly number[];
  readonly sent: Bytes;
  readonly received: Bytes;
}

// ---------------------------------------------------------------------------------------------
// The interface

export interface Backend {
  /** "mock" or "tauri", for the dev tools only. */
  readonly kind: "mock" | "tauri";

  getSnapshot(): Promise<Snapshot>;
  subscribe(listener: (event: BackendEvent) => void): Unsubscribe;

  /** The last minute of network traffic, for the traffic line when it missed readings. */
  getTraffic(): Promise<TrafficHistory>;
  /** Traffic readings, on their own channel so only the traffic line renders for them. */
  subscribeTraffic(listener: (sample: TrafficSample) => void): Unsubscribe;

  /**
   * Reads text from the clipboard, only when the person clicked "Paste" (UX 4.2 step 1). Only a
   * link or code of the app comes back; anything else, like an empty clipboard, is "".
   */
  readClipboardText(): Promise<string>;

  // Setup, new account (UX 4.2)
  checkInvite(link: string): Promise<Result<InviteCheck, InviteError>>;
  /** Reads a link offline, without contacting anyone, so the window can ask first (N2). */
  inspectLink(link: string): Promise<Result<InspectedLink, LinkError>>;
  defaultDeviceName(): Promise<string>;
  /** Checks the invite again and creates the device identity locally; redeems nothing yet. */
  beginAccount(
    link: string,
    deviceName: string,
  ): Promise<Result<RecoveryCode, InviteError | NameError>>;
  /** Prints the sheet of the current code as the window worded it. */
  printRecoverySheet(document: RecoverySheetDocument): Promise<void>;
  /** Writes the same sheet as a text file; refuses a place inside a synced folder. */
  saveRecoveryFile(document: RecoverySheetDocument): Promise<SaveResult>;
  /** Copies the code; the backend clears the clipboard after one minute. */
  copyRecoveryCode(): Promise<void>;
  /**
   * Checks the typed group (already normalized). On success the account comes into being (4.2.1),
   * or the renewed code replaces the old one (10.3).
   */
  confirmRecoveryGroup(group: string): Promise<RecoveryCheck>;
  defaultFolderPlace(): Promise<FolderPlace>;
  pickFolder(purpose: PickPurpose): Promise<PickResult>;
  /** Number of local files at a place (its token), ignoring the built-in ignore list (6.5). */
  countLocalFiles(token: string): Promise<number>;
  /**
   * Adds the first folder of a new account. A place that holds files already is added only after
   * the shell's native question; "declined" means the person said no and nothing changed.
   */
  finishSetup(token: string): Promise<Confirmation>;

  // Setup, additional device (4.3) and recovery (4.4)
  scanWithCamera(): Promise<string | null>;
  /**
   * Answers an offer of another device. `deviceName` is the name of this new device (trimmed),
   * which the other device shows in its question; refused by rule N5 like every device name.
   */
  startPairing(
    input: PairInput,
    deviceName: string,
  ): Promise<Result<PairWaiting, PairError | NameError>>;
  cancelPairing(): Promise<void>;
  listAccountFolders(): Promise<{
    readonly folders: readonly AccountFolder[];
    readonly free: Bytes;
  }>;
  /** Joins the chosen folders; answers the IDs of those declined natively (see `JoinOutcome`). */
  joinFolders(choices: readonly FolderChoice[]): Promise<readonly FolderId[]>;
  /**
   * Recovery with the sheet (UX 4.4): `sheet` is the sheet's link `hangar-drive://recover#...`
   * (pasted or scanned, white space removed), `code` the typed code (normalized), `deviceName`
   * the name of this new device (trimmed).
   */
  recoverAccount(
    sheet: string,
    code: string,
    deviceName: string,
  ): Promise<Result<null, RecoverError | NameError>>;
  /**
   * Recovery with the server address and the key alone (UX 4.4): `server` as the person typed it
   * (trimmed), `key` normalized, `deviceName` the name of this new device (trimmed).
   * `verified: false`: an older key, which cannot prove that the server is the right one; the
   * window asks the person about the address before it goes on.
   */
  recoverWithKey(
    server: string,
    key: string,
    deviceName: string,
  ): Promise<Result<{ readonly verified: boolean }, RecoverError | NameError>>;
  /** No longer called by the window (the name goes with the recovery); kept for the shell. */
  setDeviceName(name: string): Promise<Result<null, DeviceNameError>>;
  /**
   * The devices of the account during a recovery. Before this device joined, `name` is empty
   * (the recovery cannot open the sealed names); `added` tells them apart.
   */
  recoveryDevices(): Promise<readonly Device[]>;
  /**
   * Adds this device to the account, removes the chosen old devices and the used recovery
   * device in one step, and returns the new code. Before this call nothing changed in the
   * account. Removing devices asks natively first and names them; null when the person said no
   * there (nothing changed). The window asks nothing before it. `RecoveryCleanupError`: this
   * device was not added; a thrown error after the join means the same call may be tried again.
   */
  finishRecoveryCleanup(
    remove: readonly DeviceId[],
  ): Promise<Result<RecoveryCode | null, RecoveryCleanupError>>;
  /**
   * Forgets the account on this device: secrets, stored account and the folders' sync state; the
   * files stay. The next snapshot says `setup: "needed"`, so the window shows the welcome again.
   */
  resetDevice(): Promise<ResetOutcome>;
  /**
   * Resets this device although a recovery is pending: its new key is thrown away, so the account
   * may be lost for good. The shell asks natively first ("no" as the default).
   */
  resetDeviceDiscardingRecovery(): Promise<Confirmation>;

  // Everyday (6)
  openFolder(folderId: FolderId | null, path?: string): Promise<void>;
  /**
   * Opens the folder's ignore list (`.hangarignore` at its root) in the text editor; the shell
   * makes it with the defaults when it is missing and opens nothing else.
   */
  editIgnoreFile(folderId: FolderId): Promise<void>;
  /**
   * Opens the app's global ignore list in the text editor (settings, "Ignore list for all
   * folders"); the shell keeps it in its configuration folder, makes it with the defaults when
   * it is missing and opens nothing else. The window names no path.
   */
  editGlobalIgnoreFile(): Promise<void>;
  /**
   * The decision on a held change of the ignore list (`ignoreHeld`): `accept` asks natively and
   * applies it here; otherwise the previous list goes back into the file, for every device.
   */
  resolveIgnoreChange(warningId: string, accept: boolean): Promise<IgnoreAnswer>;
  pause(duration: PauseDuration): Promise<void>;
  resume(): Promise<void>;
  /** Runs a pass now and lets the large files go that wait (`waitingReason`), once. */
  syncNow(): Promise<void>;
  retryConnection(): Promise<void>;
  pauseFolder(folderId: FolderId): Promise<void>;
  resumeFolder(folderId: FolderId): Promise<void>;
  addFolder(token: string): Promise<void>;
  addAccountFolder(folderId: FolderId, token: string): Promise<JoinOutcome>;
  stopFolder(folderId: FolderId): Promise<void>;
  /** Asks once more in a native dialog that names the folder; "no" there keeps it. */
  deleteFolderEverywhere(folderId: FolderId): Promise<DeleteOutcome>;
  restoreDeletedFolder(folderId: FolderId): Promise<void>;
  listNotSynced(folderId: FolderId): Promise<readonly NotSyncedEntry[]>;
  /** The directories this device leaves out of a folder. */
  listExclusions(folderId: FolderId): Promise<readonly GeneratedEntry[]>;
  /**
   * The files below each of a folder's open generated directories. The dialog lists them from
   * the warning at once; the counts come after, from a walk that may take a while.
   */
  countGenerated(folderId: FolderId): Promise<readonly GeneratedFiles[]>;
  /** The answer for exactly the entries the window showed. */
  answerGenerated(
    folderId: FolderId,
    entryIds: readonly string[],
    exclude: boolean,
  ): Promise<GeneratedAnswer>;
  /**
   * Syncs an excluded directory again, without a question. Where files there differ from the
   * server's, both versions stay and the local one becomes a conflict copy; the answer is the
   * number of entries both sides hold there, which is the most copies that can come of it.
   */
  includeExcluded(folderId: FolderId, entryId: string): Promise<number>;
  /**
   * Removes the `.git` data devices of version 0.1.0 left in the folder on the server (its
   * `oldGitBytes`). The shell asks natively first and names the size; false: the person said no.
   */
  removeOldGit(folderId: FolderId): Promise<boolean>;
  /** Checks with the server first; "offline" without a connection (8.6). */
  getFolderNumber(
    folderId: FolderId,
  ): Promise<
    { readonly kind: "number"; readonly number: NumberRows } | { readonly kind: "offline" }
  >;
  restoreRemoteDeleted(activityId: string): Promise<number>;

  // Problems (8)
  listMassDelete(warningId: string): Promise<readonly string[]>;
  /** "delete" asks once more natively with the folder and the number of files. */
  resolveMassDelete(warningId: string, decision: "restore" | "delete"): Promise<MassDeleteOutcome>;
  listIncomingDelete(warningId: string): Promise<readonly string[]>;
  /**
   * "restore" brings the files back on all devices; "delete" asks once more natively with the
   * folder and the number of files and deletes them here.
   */
  resolveIncomingDelete(
    warningId: string,
    decision: "restore" | "delete",
  ): Promise<MassDeleteOutcome>;
  /**
   * After the `suspiciousChanges` warning, each answer asks once more natively with the folder and
   * the number of files: "revert" then puts the changed files in the recycle bin and brings the
   * server's versions back, "continue" lets exactly those changes go out.
   */
  resolveSuspicious(warningId: string, decision: "revert" | "continue"): Promise<MassDeleteOutcome>;
  findMissingFolder(folderId: FolderId): Promise<PickResult>;
  redownloadFolder(folderId: FolderId): Promise<void>;
  getServerNumber(): Promise<{ readonly number: NumberRows; readonly command: string }>;
  /** Asks once more in a native dialog with the server number; "no" there trusts nothing. */
  confirmServerNumber(): Promise<ServerConfirm>;
  fixServerWithOffer(link: string): Promise<Result<null, "notALink" | "otherAccount" | "expired">>;
  checkOlderState(folderId: FolderId): Promise<"stillOlder" | "resolved">;
  /** Asks natively with the folder and what is lost; the window asks nothing more before it. */
  reanchor(folderId: FolderId, compared: boolean): Promise<ReanchorOutcome>;
  dismissSuspect(warningId: string): Promise<void>;
  /**
   * Takes in the changes of a removed device that stopped a folder (UX 8.9): the barrier after
   * them is written and the folder syncs again. The window then offers to undo them.
   */
  acceptRemovedHeads(folderId: FolderId): Promise<HeadsAnswer>;
  openStorageSettings(): Promise<void>;
  /**
   * Forgets the account here after the server reported this device as removed
   * (`removalReported`); the shell asks natively first. "declined" changes nothing.
   */
  confirmDeviceRemoved(): Promise<Confirmation>;
  /**
   * Looks for a newer version and downloads nothing. Rejects with "updatesOff" while this build
   * has no updater key (see `About.updates`).
   */
  checkUpdate(): Promise<UpdateCheck>;
  /**
   * Looks again and installs a newer version after a native question that names it; the
   * download comes as `updateProgress` events. Rejects with "updatesOff" while this build has no
   * updater key (see `About.updates`).
   */
  installUpdate(): Promise<UpdateOutcome>;
  copyErrorReport(): Promise<void>;
  previewErrorReport(): Promise<string>;
  saveErrorReport(): Promise<SaveResult>;

  // Conflicts and names (7)
  listConflicts(): Promise<readonly ConflictGroup[]>;
  openConflict(groupId: string): Promise<void>;
  /** "Keep this one"; from the comparison with what it showed (`expected`). */
  keepConflictVersion(
    groupId: string,
    versionId: string,
    expected?: ShownVersions,
  ): Promise<Result<{ readonly undoToken: string }, "changed">>;
  keepBothConflict(groupId: string): Promise<void>;
  /**
   * One answer for every conflict; works for about a second and says what is left. `shown` is
   * the number the person saw: "newest" never removes more copies than that.
   */
  settleConflicts(choice: ConflictChoice, shown: number): Promise<ConflictsSettled>;
  /** The original of `groupId` and its copy `versionId`, read by the backend (UX 7.1). */
  compareConflict(groupId: string, versionId: string): Promise<ConflictComparison>;
  undo(token: string): Promise<void>;
  listNameIssues(): Promise<readonly NameIssue[]>;
  renameNameIssue(issueId: string, name: string): Promise<Result<null, RenameError>>;
  ignoreNameIssue(issueId: string): Promise<void>;

  // Restore (9)
  getTimeline(folderId: FolderId, path?: string): Promise<Timeline>;
  getTreeAt(folderId: FolderId, entryId: string): Promise<VersionTree>;
  restoreFile(
    folderId: FolderId,
    entryId: string,
    path: string,
    mode: "replace" | "copy",
  ): Promise<RestoreOutcome>;
  /**
   * Asks natively every time, with the folder and the number of files that disappear on every
   * device; null when the person said no there. The window asks nothing before it.
   */
  resetFolder(folderId: FolderId, entryId: string): Promise<RestoreOutcome | null>;
  cancelRestore(jobId: string): Promise<void>;
  /** The entry for "state before changes from ..." (9.4), null when there is none. */
  findBeforeDevice(folderId: FolderId, deviceId: DeviceId, from: Millis): Promise<string | null>;
  getTrash(folderId: FolderId): Promise<readonly TrashItem[]>;
  /**
   * A page of the folder's recent changes, newest first, at most 100 rows; `cursor` is the
   * `next` of the page before, null for the first page.
   */
  getChanges(folderId: FolderId, cursor: string | null): Promise<ChangePage>;
  restoreTrash(folderId: FolderId, itemIds: readonly string[]): Promise<RestoreOutcome>;

  // Storage
  /** What takes space; the server's numbers are read at most once a minute. */
  getStorageOverview(): Promise<StorageOverview>;

  // Devices (10)
  listDevices(): Promise<DeviceList>;
  /** A name that looks like another device's is taken only after a native question. */
  renameDevice(deviceId: DeviceId, name: string): Promise<Result<null, DeviceNameError>>;
  getSafetyNumber(deviceId: DeviceId): Promise<NumberRows>;
  /** Asks natively with the device's name; the window asks nothing before it. */
  removeDevice(deviceId: DeviceId): Promise<Confirmation>;
  /** Asks natively, with the warning for the account's last device. */
  disconnectThisDevice(): Promise<Confirmation>;
  createPairingOffer(): Promise<PairingOffer>;
  copyPairingLink(offerId: string): Promise<void>;
  /**
   * Accepting asks once more in a native dialog with the device's name and safety number; "no"
   * there declines the request.
   */
  answerPairRequest(offerId: string, accept: boolean): Promise<PairAnswer>;
  /** Starts a new recovery code; the old one stays valid until the group check succeeds. */
  renewRecoveryCode(): Promise<RecoveryCode>;
  /** Whether the reminder of the recovery sheet is due; "print again" is `renewRecoveryCode`. */
  getRecoveryReminder(): Promise<RecoveryReminder>;
  /** "I still have it": the reminder counts from now (six months; 30 days for an old sheet). */
  confirmRecoveryReminder(): Promise<void>;

  // Settings (11)
  getSettings(): Promise<Settings>;
  /** Turning it off asks natively first. */
  setAutostart(on: boolean): Promise<Confirmation>;
  setLanguage(language: Language | "system"): Promise<void>;
  setFolderView(view: FolderView): Promise<void>;
  setShowTraffic(on: boolean): Promise<void>;
  setAutoUpdateCheck(on: boolean): Promise<void>;
  setAutoExcludeGenerated(on: boolean): Promise<void>;
  /** The whole list; the shell drops what breaks a rule. */
  setFolderGroups(groups: readonly FolderGroup[]): Promise<void>;
  /** Where new folders go now; a chosen place that is gone reads as "unreachable". */
  getFolderLocation(): Promise<FolderLocation>;
  /** Opens the native folder dialog; the shell checks and keeps the place. No path is sent. */
  chooseFolderLocation(): Promise<FolderLocationChoice>;
  /** New folders go to the default place again. */
  resetFolderLocation(): Promise<FolderLocation>;
  getAbout(): Promise<About>;
  /**
   * The third-party notices (THIRD_PARTY_NOTICES.md) the app ships, as plain text. Read from the
   * installed app only when the window shows them, so they cost nothing before.
   */
  getLicenses(): Promise<string>;

  // The Hangar family (11): the shell reads each sister's install.json anew; the window names an
  // app only, never a path or an address.
  getFamily(): Promise<readonly FamilyMember[]>;
  /** Starts the sister; a running one comes to the front. */
  openSibling(app: FamilyApp): Promise<void>;
  /** Opens the sister's fixed product page in the browser. */
  openSiblingPage(app: FamilyApp): Promise<void>;

  // Hangar's notes folder (ADR 0003, section 4). Every call answers the view after it.
  getNotes(): Promise<NotesView>;
  /** The switch in the settings was turned on: the card comes (or the reason it cannot). */
  notesEnable(): Promise<NotesView>;
  /**
   * "Synchronisieren" on the card. The shell asks natively first and names the folder, "Hangar
   * Note" and the server; "no" there leaves the view as it was.
   */
  notesGrant(): Promise<NotesView>;
  /** "Nicht jetzt" on the card. */
  notesDecline(): Promise<NotesView>;
  /** Stops the notes folder on this device after a native question; the files stay. */
  notesEnd(): Promise<NotesView>;

  // Tray (6.1, 6.2): the window computes icon, tooltip and menu, the backend draws them.
  updateTray(model: TrayModel): Promise<void>;
  /** Brings the window to the front (tray "open", a notification click). */
  showWindow(): Promise<void>;
  quit(): Promise<void>;
}
