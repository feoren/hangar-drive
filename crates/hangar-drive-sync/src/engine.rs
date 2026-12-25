//! The engine the app talks to: one control thread that owns the account, every folder, the
//! server connection and the local index, runs the control loop and answers commands.
//!
//! - [`Engine::spawn`] starts the thread and returns an [`EngineHandle`] and the event
//!   receiver. The ports are built inside the thread by the factory, so the engine owns them
//!   alone and nothing is shared between threads but the channels.
//! - [`EngineHandle::call`] runs one command on the thread ([`EngineCore`] methods) and waits for
//!   its answer. The Tauri commands of the app map one to one onto these methods (see the
//!   table in the crate docs); `Backend` methods that belong to the OS shell (clipboard, tray,
//!   window, autostart, file dialogs, printing, QR drawing) are the app's, not the engine's.
//! - Between commands the thread runs [`EngineCore::tick`]: account refresh, pending removal
//!   steps (N1), watcher events, the hourly full scan, one round per folder, open pairing offers.
//!   Every change of the snapshot is sent as [`BackendEvent::Snapshot`], and the stored state
//!   once when the thread starts, before the first pass.
//! - A pass works for about [`WORK_BUDGET_MS`]: the walk of a scan, hashing, uploads and
//!   downloads stop at a clean point once it is spent or a command waits (nothing committed
//!   half, nothing uploaded twice; a scan stopped part way goes on in the next pass), and the
//!   loop then runs every waiting command and the next pass without its pause. A single file
//!   or object (hashed, sealed or written whole) and a single network call with its timeout
//!   can run longer; the identification of a scan's items, the end of a scan (building the
//!   local tree), the plan and encoding of a publish, the pull of the server's commits and
//!   trees, re-anchoring and a person's restores are not split (ADR 0001, amendments "the
//!   engine stays responsive" and "the window never waits for the engine").
//! - A folder with nothing to do is skipped ([`FolderSync::wants_round`]): its commits are pulled
//!   only when the change feed names a new head, at start, after an error and hourly. A local
//!   change wakes the loop through the watcher ([`crate::watch::Waker`]) after
//!   [`WAKE_DEBOUNCE_MS`], instead of waiting for the loop's pause.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use hangar_drive_crypto::devicelog::LogDevice;
use hangar_drive_crypto::folder_keys::{FolderEntry, FolderList};
use hangar_drive_crypto::identity::{
    folder_safety_number, safety_number, server_key_number, DeviceIdentity,
};
use hangar_drive_crypto::pairing::{
    OfferContent, PairingError, PairingOffer, PairingSecret, ServerAddress,
};
use hangar_drive_crypto::recovery::RecoveryCode;
use hangar_drive_crypto::Entropy;
use hangar_drive_protocol::api::{ErrorCode, Notice, RecoveryFindRequest, RecoveryTagPut};
use hangar_drive_protocol::ids::{
    base64url, AccountId, CommitId, DeviceId, FolderId, InviteToken, ItemId, LogHash, LogHead,
    RecoveryTag, ServerId,
};
use hangar_drive_protocol::name::{check_display_name, windows_problem, WindowsNameProblem};
use serde::{Deserialize, Serialize};

use crate::account::{Account, Genesis, ProfileHold};
use crate::api::*;
use crate::chunker::DynEntropy;
use crate::error::SyncError;
use crate::exclusions::{CountStop, FileCountJob};
use crate::folder::{
    Ctx, FolderSettings, FolderState, FolderSync, ReanchorOutcome, StopReason, UndoState,
};
use crate::http::{HttpServer, ServerConfig, SessionIdentity};
use crate::interrupt::Interrupt;
use crate::names::LabelWords;
use crate::ports::{
    Clock, FileSystem, FsError, Keychain, NetError, RecoveryLookup, ServerApi, Store,
};
use crate::progress::Live;
use crate::removal::{accept_removed_heads, complete_pending, remove_devices_later, JobCtx};
use crate::traffic::TrafficCounter;
use crate::tree::{FileVersion, NodeKind, Tree, ROOT};
use crate::watch::{ChangeSource, FolderWatcher, Waker};

mod notes;
pub use notes::{NotesLook, NotesLookState, NotesRefusalInfo, NOTES_FOLDER_NAME};

const ENGINE_KEY: &str = "engine";
/// A full scan of every folder at least this often (ADR 0001, section 3).
pub const FULL_SCAN_INTERVAL_MS: i64 = 60 * 60 * 1000;
/// The server counts as silent after this long without an answer.
const SILENT_AFTER_MS: i64 = 2 * 60 * 1000;
/// The feed is polled at least this often while the event stream is down.
pub const POLL_INTERVAL_MS: i64 = 60 * 1000;
const MAX_ACTIVITY: usize = 50;
/// Undo tokens kept: the window offers "Undo" only right after an action.
const MAX_UNDO: usize = 20;
/// How long one call of [`EngineCore::settle_conflicts`] works before it answers with what is
/// left; the window calls again, and other commands get their turn in between.
const SETTLE_BUDGET_MS: i64 = 1_000;
/// Copies with the same content a folder may have for them to go by themselves; more are asked
/// about like every conflict, so this never reaches the mass delete guard on its own.
const TIDY_COPIES: usize = 10;
/// Hidden warnings kept (follow-up check N-3): warning IDs are per folder and kind, so a device
/// collects only a few; the bound keeps a window that hides in a loop from growing the
/// settings file, and the oldest ones fall out first.
pub const MAX_DISMISSED: usize = 64;
/// How often a restore that waits for the upload budget is tried again (UX 9.1: it runs by
/// itself once the budget allows, at the latest within a day).
pub const RESTORE_RETRY_MS: i64 = 15 * 60 * 1000;
/// The retention window a deleted folder can be brought back in, while the server does not
/// say it (ADR 0001, section 5: 30 days by default).
const RETENTION_DAYS: i64 = 30;
const DAY_MS: i64 = 24 * 60 * 60 * 1000;
/// A device the server has not seen for this many days is named for the hint in the window
/// ([`DeviceList::not_seen_for_long`]): the retention window, at most 30 days. A device away
/// longer than the window has missed versions and deleted items the server no longer keeps,
/// and a lost device keeps its keys until it is removed; the person decides.
const NOT_SEEN_DAYS: i64 = if RETENTION_DAYS < 30 {
    RETENTION_DAYS
} else {
    30
};
/// The server's last seen times are read again after this long: they are hours anyway
/// (`LAST_SEEN_PRECISION_MS`).
const SEEN_REFRESH_MS: i64 = 60 * 60 * 1000;
/// After a failed read of the times the next one waits this long.
const SEEN_RETRY_MS: i64 = 5 * 60 * 1000;
/// After a failed upload of a recovery tag the next one waits this long.
const TAG_RETRY_MS: i64 = 15 * 60 * 1000;
/// A server that does not take recovery tags (an older one) is asked again after this long.
const TAG_REFUSED_MS: i64 = 24 * 60 * 60 * 1000;
/// The server's storage report is read again after this long: the overview opened twice in a
/// row reads it once, and the server's own limit stays far away.
const USAGE_REFRESH_MS: i64 = 60 * 1000;
/// After a failed read of the report the next one waits this long.
const USAGE_RETRY_MS: i64 = 15 * 1000;
/// While the server does not answer, its last report is shown for this long after it was read;
/// older numbers would name a free space and days that may have passed.
const USAGE_STALE_MS: i64 = 10 * 60 * 1000;
/// Anomaly pins kept (ADR 0001, section 5): the server pins at most one commit per folder in its
/// cooldown, so a device sees few; the bound keeps a server that floods the feed with made up
/// pins from growing the settings file. The oldest fall out first.
const MAX_PINS: usize = 32;
/// A pin notice that ends within this much of this device's clock is a pin that lapsed (the
/// server sends the notice again with the end set to its own now when the pin cap lets it go);
/// the margin covers clock skew between server and device. A fresh pin lasts far longer.
const PIN_LAPSE_MARGIN_MS: i64 = 60 * 60 * 1000;
/// While the server reports this device as removed (security review H2), it signs in again
/// this often, each time with a fresh challenge and proof, instead of at every pass.
pub const REMOVAL_PROBE_MS: i64 = 60 * 60 * 1000;
/// While the server refuses this app as older than its minimum version, it asks again this
/// often (the operator may lower the minimum), instead of at every pass.
pub const UPDATE_PROBE_MS: i64 = 60 * 60 * 1000;
/// The server CLI command that prints the server key number (`server/src/main.rs`), shown in
/// the comparison dialog (UX 8.3).
pub const SERVER_NUMBER_COMMAND: &str = "hangar-drive-server server-key-number";
/// The work budget of one loop pass, shared by the folders' rounds: hashing, uploads and
/// downloads stop at a clean point once it is spent, and the next pass carries on right after
/// the commands that came in meanwhile, so the window never waits long for an answer.
pub const WORK_BUDGET_MS: i64 = 1000;
/// A pass that only carries on the work of the last one ([`EngineCore::note_continuation`])
/// reads the account's feed again only after this long: during a long upload the loop runs its
/// passes back to back, and a feed request per pass added a server round trip on the engine
/// thread to every slice of work. 5 s is the app's pause between passes when idle, so other
/// devices' changes are seen as soon as then; a command or a change on disk reads it at once.
pub const CONTINUATION_REFRESH_MS: i64 = 5_000;
/// The least budget one folder's round gets when several folders share a pass.
const MIN_FOLDER_BUDGET_MS: i64 = 250;
/// How long the loop waits after a watcher event before its pass, so a burst of events (a file
/// written in parts, a folder copied in) becomes one pass.
pub const WAKE_DEBOUNCE_MS: u64 = 400;
/// Commits the device's rounds send per minute at most, over all folders: safely below the
/// server's limit of 30 per device and minute, whose wait would otherwise hold the engine
/// thread for every folder (security review of the client changes, MEDIUM 1).
pub const DEVICE_COMMITS_PER_MINUTE: u32 = 20;
const MINUTE_MS: i64 = 60 * 1000;

thread_local! {
    /// Counts [`EngineCore::sums`] computations on this thread ([`EngineCore::folder_sums_computed`]).
    static SUMS_COMPUTED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Builds the sync root (and its watcher) for a local path.
pub type FsFactory =
    Box<dyn Fn(&Path) -> Result<(Box<dyn FileSystem>, Option<Box<dyn ChangeSource>>), FsError>>;
/// Builds the server connection.
pub type ServerFactory =
    Box<dyn Fn(&ServerConfig, Option<SessionIdentity>) -> Result<Box<dyn ServerApi>, NetError>>;

/// The real sync roots: [`crate::localfs::LocalFs`] with its watcher.
pub fn real_fs_factory() -> FsFactory {
    Box::new(|path| {
        let fs = crate::localfs::LocalFs::new(path)?;
        let watcher = FolderWatcher::start(&fs)
            .ok()
            .map(|w| Box::new(w) as Box<dyn ChangeSource>);
        Ok((Box::new(fs) as Box<dyn FileSystem>, watcher))
    })
}

/// Checks a folder as a sync root next to the existing roots and returns its canonical form.
pub type RootCheck = Box<dyn Fn(&Path, &[PathBuf]) -> Result<PathBuf, crate::roots::RootError>>;

/// The real root check: [`crate::roots::check_planned_root`], which is
/// [`crate::roots::check_root`] (security review M4) for an existing folder and checks a folder
/// that does not exist yet before the app creates it (security review L4).
pub fn real_root_check() -> RootCheck {
    Box::new(crate::roots::check_planned_root)
}

/// The real server: [`HttpServer`].
pub fn real_server_factory() -> ServerFactory {
    counted_server_factory(Arc::default())
}

/// The real server, with every connection's payload bytes counted on `traffic`, which the app
/// reads for its traffic line without the engine thread ([`crate::traffic`]).
pub fn counted_server_factory(traffic: Arc<TrafficCounter>) -> ServerFactory {
    Box::new(move |config, identity| {
        let server = HttpServer::new(config.clone(), identity)?.with_traffic(Arc::clone(&traffic));
        Ok(Box::new(server) as Box<dyn ServerApi>)
    })
}

/// A prover that signs session challenges with `identity`.
pub fn prover(identity: DeviceIdentity) -> crate::http::Prover {
    Box::new(move |server, url, account, device, challenge| {
        identity.prove_session(server, url, account, device, challenge)
    })
}

/// What the engine needs from the platform.
pub struct EnginePorts {
    /// The local index.
    pub store: Box<dyn Store>,
    /// The OS keychain.
    pub keychain: Box<dyn Keychain>,
    /// The clock.
    pub clock: Box<dyn Clock>,
    /// Randomness.
    pub entropy: Box<dyn Entropy>,
    /// Sync roots.
    pub fs: FsFactory,
    /// Server connections.
    pub server: ServerFactory,
    /// Which folders may become sync roots ([`real_root_check`]).
    pub roots: RootCheck,
}

/// The engine's settings from the app.
#[derive(Debug, Clone, Default)]
pub struct EngineSettings {
    /// Conflict and restore labels in the UI language.
    pub words: LabelWords,
    /// The local time zone offset in minutes.
    pub tz_offset_minutes: i32,
    /// The device has a camera.
    pub camera: bool,
    /// Generated directories are excluded on this device without a question
    /// ([`FolderSettings::auto_exclude_generated`]); the app turns it on by default.
    pub auto_exclude_generated: bool,
    /// The global ignore list of this device ([`FolderSettings::global_ignore`]); the app hands
    /// in the file in its configuration folder.
    pub global_ignore: Arc<crate::global_ignore::GlobalIgnore>,
    /// The person agreed to sync the notes folder on this device (ADR 0003, section 4): only
    /// then the notes root opens at start. Later changes go through
    /// [`EngineCore::attach_notes_folder`] and [`EngineCore::detach_notes_folder`].
    pub notes_granted: bool,
    /// Another place for the notes folder than Hangar's own, for builds with debug assertions
    /// only (a release build ignores it, ADR 0003, I6): the app's development build keeps clear
    /// of Hangar's real notes, tests work below `tests/.tmp/`.
    pub notes_base: Option<crate::roots::notes::NotesBase>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Persisted {
    /// The account's notes folder (profile `hangar-note-1`) this device syncs at Hangar's notes
    /// folder (ADR 0003, section 5): its root is checked by the exception at every start and
    /// is never moved.
    #[serde(default)]
    notes_root: Option<FolderId>,
    server_url: Option<String>,
    pin: Option<[u8; 32]>,
    folders: Vec<(FolderId, String)>,
    paused_until: Option<Option<i64>>,
    ignored_names: BTreeSet<String>,
    /// Warnings hidden on this device, oldest first, at most [`MAX_DISMISSED`].
    dismissed: Vec<String>,
    /// This device was removed from its account, by the device named here (empty when the name
    /// is not known); its secrets and its account are forgotten (security review L1). Cleared
    /// once the device belongs to an account again.
    removed_by: Option<String>,
    /// Restores that wait for the upload budget (UX 9.1), tried again by the loop.
    #[serde(default)]
    restore_jobs: Vec<RestoreJob>,
    /// The server answered this device's own proof with `device_removed` (security review H2).
    /// Kept across restarts; cleared by the first call the server accepts again.
    #[serde(default)]
    removal_report: Option<RemovalReport>,
    /// The account's folders as this device last saw them, to notice one that left the list.
    #[serde(default)]
    known_folders: Vec<(FolderId, String)>,
    /// Folders deleted everywhere with the time this device noticed it, while they can still be
    /// brought back (UX 6, "Gelöschte Ordner").
    #[serde(default)]
    deleted_folders: Vec<(FolderId, String, i64)>,
    /// Anomaly pins the server told this device about, oldest first, at most [`MAX_PINS`]
    /// (ADR 0001, section 5; UX 9.4). Kept across restarts: the feed tells each pin only once.
    #[serde(default)]
    pins: Vec<PinNotice>,
    /// The recovery code whose sheet this device issued in version 4 (ADR 0001, amendment
    /// "recovery sheet version 4"): set at the setup, at a confirmed renewal and at the end of
    /// a recovery. A code this device issued without it was printed on a version 3 sheet
    /// ([`crate::reminder::SheetKnown::Old`]).
    #[serde(default)]
    sheet_v4: Option<IssuedCode>,
    /// The sheet tag of this device's newest code, until the server has it
    /// ([`EngineCore::upload_recovery_tag`]). The tag is no secret.
    #[serde(default)]
    recovery_tag: Option<PendingTag>,
    /// The code a recovery of this device puts into the log before the person confirmed having
    /// saved it; written before the append, so an end of the app right after it is covered.
    /// Names the code, never holds it. Counts only while the log's newest code is this one.
    #[serde(default)]
    unconfirmed_code: Option<IssuedCode>,
    /// The code that was the newest when this device took another server address or pin: its
    /// tag and its sheet's link name the old one. Counts as [`Self::unconfirmed_code`].
    #[serde(default)]
    outdated_code: Option<IssuedCode>,
    /// This device made its account through the setup (`confirm_recovery_group`) and has not
    /// added a folder since: the setup ends with the first folder, so the window keeps showing
    /// its last step, across restarts too ([`SetupState::Folder`]). Pairing and a recovery have
    /// steps of their own and never set it; a device of an earlier version reads `false`, so
    /// an older account without a folder stays set up instead of landing in the setup again.
    /// Cleared by the first folder this device adds ([`EngineCore::attach`]) and with the
    /// account.
    #[serde(default)]
    first_folder_pending: bool,
}

/// A recovery code without its secret: the account and the code's recovery device.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct IssuedCode {
    account: AccountId,
    recovery: DeviceId,
}

/// The tag of a recovery device's sheet that the server does not have yet (ADR 0001, amendment
/// 2026-12-15).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct PendingTag {
    account: AccountId,
    put: RecoveryTagPut,
}

/// An anomaly pin from the change feed: the server pinned `commit`, the last commit of `folder`
/// before a burst of replaced or dropped objects, until `until_ms` (server time, Unix ms). The
/// device that wrote the burst is read from this device's verified history, never from the
/// server ([`EngineCore::suspect_warnings`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct PinNotice {
    folder: FolderId,
    commit: CommitId,
    until_ms: i64,
    /// The pin ended before its time (the account's pin cap was full); the version then stays
    /// only for the normal retention window.
    lapsed: bool,
}

/// Takes a pin notice in: a new pin is added, a known one updated. A pin that ends at once, or
/// earlier than this device knew, lapsed.
fn note_pin(
    pins: &mut Vec<PinNotice>,
    folder: FolderId,
    commit: CommitId,
    until_ms: i64,
    now: i64,
) {
    let ends_now = until_ms <= now.saturating_add(PIN_LAPSE_MARGIN_MS);
    if let Some(known) = pins
        .iter_mut()
        .find(|p| p.folder == folder && p.commit == commit)
    {
        known.lapsed |= ends_now || until_ms < known.until_ms;
        known.until_ms = until_ms;
        return;
    }
    pins.push(PinNotice {
        folder,
        commit,
        until_ms,
        lapsed: ends_now,
    });
    let over = pins.len().saturating_sub(MAX_PINS);
    pins.drain(..over);
}

/// The server's reports that this device was removed that came without a removal this device
/// could verify (security review H2, `Persisted`): the first and the last one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct RemovalReport {
    first_ms: i64,
    last_ms: i64,
}

/// A restore that waits for the upload budget. It is computed again when it runs, on the then
/// current state, so whatever changed meanwhile stays as a version too (UX 9.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct RestoreJob {
    id: String,
    folder: FolderId,
    kind: RestoreKind,
    next_try_ms: i64,
}

/// What a restore brings back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
enum RestoreKind {
    /// One file or directory of a timeline entry (`restoreFile`).
    File { entry: CommitId, path: Vec<String> },
    /// The whole folder at a timeline entry (`resetFolder`).
    Folder { entry: CommitId },
    /// Items of the trash, each with the entry that still had it (`restoreTrash`).
    Trash { items: Vec<(CommitId, ItemId)> },
}

/// What a restore did: the files, the name a file came back under when its own was taken, and
/// what it changed, for its undo token.
type Restored = (u64, Option<String>, Option<UndoState>);

/// The files another device deleted in one round, for "Wiederherstellen" in the activity list
/// (UX 8.1): the head before the round still holds them.
#[derive(Debug, Clone)]
struct RemoteDelete {
    folder: FolderId,
    commit: CommitId,
    items: Vec<ItemId>,
}

struct LocalFolder {
    sync: FolderSync,
    fs: Box<dyn FileSystem>,
    watcher: Option<Box<dyn ChangeSource>>,
    path: String,
    last_full_scan: i64,
    /// Rounds in a row that failed with an error other than "offline", and the last one: the
    /// window shows it once it persists ([`FAILED_ROUNDS_SHOWN`]), instead of the folder
    /// silently staying at "uploading" (finding E2E-2).
    failed_rounds: u32,
    last_error: Option<crate::error::ErrorKind>,
    /// Files the last rounds could not write for lack of space, with their sizes: the window
    /// shows "disk full" with what they need until they are written or the folder is in sync.
    disk_full: BTreeMap<ItemId, u64>,
    /// Conflict copies an answer or the tidying removed from the disk. They stay in the local
    /// tree until the next scan ends, and are no question meanwhile; emptied by a round in sync.
    settled: BTreeSet<ItemId>,
    /// Originals of conflict groups the last answer could not settle (a file another program
    /// holds open). The next answer tries them last, so they do not use up its time at the
    /// front every time while the groups behind them wait.
    stuck: BTreeSet<ItemId>,
    /// Copies the tidying removed since the start: one that comes back (the person refused the
    /// delete, or restored it) is wanted and becomes a file of its own.
    tidied: BTreeSet<ItemId>,
    /// The window's numbers of the folder with the key they were computed for
    /// ([`EngineCore::sums`]): a snapshot walks the trees only after they changed.
    sums: std::cell::RefCell<Option<(crate::folder::SummaryKey, FolderSums)>>,
    /// Ends the file counts handed out for the folder ([`EngineCore::generated_count`]) once it
    /// goes with this value or moves to another place.
    counts: CountStop,
}

/// A folder of the stored list that did not open ([`EngineCore::open`]).
struct UnopenedFolder {
    name: String,
    path: String,
    /// [`StopReasonApi::Unknown`] for a stop reason of a newer version,
    /// [`StopReasonApi::Unreadable`] for metadata that does not read.
    reason: StopReasonApi,
}

/// The window's numbers of one folder, all from one walk of its trees.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct FolderSums {
    /// Files to upload (with new files that wait for their hash).
    up: u64,
    /// Files to download.
    down: u64,
    /// Bytes still to transfer ([`EngineCore::bytes_left`]).
    bytes_left: u64,
    /// Files and bytes on this disk ([`FolderSync::local_stats`]).
    stats: Option<(u64, u64)>,
    /// Bytes of the old `.git` entries of the server's tree ([`crate::old_git`]).
    old_git_bytes: u64,
}

/// Failed rounds in a row after which a folder's error is shown: a single failure (a head that
/// moved between pull and commit, say) heals in the next round and is not worth a banner.
const FAILED_ROUNDS_SHOWN: u32 = 3;

struct PendingAccount {
    url: String,
    invite: InviteToken,
    pin: Option<[u8; 32]>,
    server: ServerId,
    /// Entry 1, made before the code is shown so the sheet names its hash (N1).
    genesis: Genesis,
    name: String,
    code: RecoveryCode,
    check_group: u32,
}

/// A new recovery code shown to the person, waiting for the typed group (ux-concept 10.3).
struct Renewal {
    code: RecoveryCode,
    check_group: u32,
    /// Already in the log (after a recovery); otherwise the group check adds it and removes the
    /// old recovery device, so closing the dialog midway leaves the old code valid.
    added: bool,
    /// The server's address or pin changed since the code was shown: its sheet names the old one.
    outdated: bool,
}

/// A recovery between `recover_account` or `recover_with_key` and `finish_recovery_cleanup`.
struct Recovering {
    /// The server address of the sheet, for the new code's sheet.
    url: String,
    /// The version of the sheet the recovery started from, checked against the code: a
    /// version 3 sheet does not bind the server address and the pin, and the window asks for a
    /// new one ([`EngineCore::recovery_sheet_needs_reprint`]).
    sheet_version: crate::links::SheetVersion,
    /// The recovery session before its one append (ADR 0001, amendment "recovery in one
    /// piece, adds per day, delta check on a growing log", H1): the device list is read, and the
    /// new device joins only with the person's choice. Only in memory, so an end of the app in
    /// between leaves nothing in the account and the code unused.
    before_join: Option<RecoveryChoice>,
}

/// The recovery session waiting for the person's choice of devices to remove.
struct RecoveryChoice {
    sheet: crate::links::VersionedSheet,
    code: RecoveryCode,
    server: Box<dyn ServerApi>,
    identity_export: zeroize::Zeroizing<Vec<u8>>,
    device: DeviceId,
    name: String,
    devices: Vec<crate::recovery::LogDeviceInfo>,
    /// The head of the log `devices` was read from: the append is refused when the log moved
    /// on in between (security review "recovery" M1).
    shown: LogHead,
}

/// The stored marker of a recovery whose one append was sent (security review "recovery" H1).
/// Written, with the new device's identity in the keychain, right before the append goes out,
/// so that no failure after it (a lost answer, a head the server made up, the end of the app, a
/// failed join) can lose the only key the account may have left. It holds nothing secret. It
/// goes once the new device joined and wrote the barriers, or once the recovery device's own
/// verified log shows that the append did not go through.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct PendingRecovery {
    account: AccountId,
    device: DeviceId,
    name: String,
    server_url: String,
    pin: Option<[u8; 32]>,
    server: ServerId,
    genesis: LogHash,
    /// The log head after the batch, computed by this device: the anchor the join checks.
    head: LogHead,
    /// Every device the batch removes, for the barriers.
    removed: Vec<DeviceId>,
}

/// The exported identity of a pending recovery's device.
type PendingKey = zeroize::Zeroizing<Vec<u8>>;

/// The store key of [`PendingRecovery`].
const RECOVERY_PENDING_KEY: &str = "recovery-pending";
/// The keychain entry of the new device's identity while a recovery is pending, with the
/// SHA-256 of the marker (follow-up review LOW 3: the local index is not protected, the
/// keychain is): format byte [`RECOVERY_KEY_FORMAT`], the 32 byte digest, the exported
/// identity. The join stores its own copy of the identity under the device identity's entry.
const RECOVERY_IDENTITY_KEY: &str = "recovery-identity";
/// The format of [`RECOVERY_IDENTITY_KEY`].
const RECOVERY_KEY_FORMAT: u8 = 1;

/// The SHA-256 of a stored marker.
fn marker_digest(marker: &[u8]) -> [u8; 32] {
    use sha2::Digest;
    sha2::Sha256::digest(marker).into()
}

/// How an append of a recovery failed.
enum RecoveryAttempt {
    /// Nothing was sent: the account and the code are as they were.
    NotSent(SyncError),
    /// The append was sent, and the new device could not join (yet).
    Sent(SyncError),
}

/// The engine's error for a refusal of the recovery module.
fn recovery_error(error: crate::recovery::RecoveryError) -> SyncError {
    match error {
        crate::recovery::RecoveryError::Used => SyncError::RecoveryCodeUsed,
        crate::recovery::RecoveryError::Unknown | crate::recovery::RecoveryError::WrongSheet => {
            SyncError::RecoveryCodeUnknown
        }
        crate::recovery::RecoveryError::ListChanged => SyncError::RecoveryListChanged,
        crate::recovery::RecoveryError::Sync(e) => e,
    }
}

struct OpenOffer {
    secret: PairingSecret,
    expires_at: i64,
    request: Option<hangar_drive_protocol::api::PairingRequest>,
}

struct Joining {
    identity_export: zeroize::Zeroizing<Vec<u8>>,
    account: AccountId,
    device: DeviceId,
    name: String,
    offer: PairingOffer,
    server: Box<dyn ServerApi>,
    config: ServerConfig,
}

/// The engine's state on its thread (module docs).
pub struct EngineCore {
    ports: EnginePorts,
    settings: EngineSettings,
    folder_settings: FolderSettings,
    persisted: Persisted,
    /// The person agreed to sync the notes folder on this device; only then the root exception
    /// applies when the notes root opens (ADR 0003, section 5).
    notes_granted: bool,
    account: Option<Account>,
    server: Option<Box<dyn ServerApi>>,
    folders: BTreeMap<FolderId, LocalFolder>,
    /// Folders of the stored list that did not open at start: their metadata does not read, or
    /// a newer version stopped them for a reason this one does not know. They show as stopped
    /// with an unknown reason; nothing works on them and nothing of their stored state is
    /// written, so the newer version finds it as it left it.
    unopened: BTreeMap<FolderId, UnopenedFolder>,
    activity: VecDeque<ActivityEntry>,
    notices: Vec<ServerNotice>,
    /// Use and quota from the server's last quota notice; the storage line shows it.
    storage: Option<Storage>,
    connection: Connection,
    last_ok_ms: i64,
    last_sync: Option<i64>,
    last_file: Option<LastFile>,
    pin_mismatch: bool,
    /// When the server last refused this app as older than its minimum version
    /// (`client_outdated`): sync then stays still and asks the server again only every
    /// [`UPDATE_PROBE_MS`], instead of at every pass. Kept in memory only: an update restarts
    /// the app, and a start without one asks once and stops again.
    outdated_since: Option<i64>,
    pending: Option<PendingAccount>,
    recovering: Option<Recovering>,
    renewal: Option<Renewal>,
    offers: BTreeMap<String, OpenOffer>,
    joining: Option<Joining>,
    events: Vec<BackendEvent>,
    last_snapshot: Option<Snapshot>,
    counter: u64,
    /// Undo tokens of the last actions, oldest first (`undo`).
    undo: VecDeque<(String, FolderId, UndoState)>,
    /// The "deleted on another device" entries of the activity list, by entry ID.
    remote_deletes: BTreeMap<String, RemoteDelete>,
    /// The pin of the key whose server number was shown last (`getServerNumber`), the only one
    /// `confirmServerNumber` takes.
    server_candidate: Option<[u8; 32]>,
    /// A [`PendingRecovery`] is stored.
    recovery_pending: bool,
    /// The loop tries a pending recovery again from this time on.
    recovery_retry_at: i64,
    /// The work budget of one loop pass ([`WORK_BUDGET_MS`]); `None` lets every round run to
    /// its end.
    work_budget_ms: Option<i64>,
    /// The last pass stopped a round at its budget: the loop runs the next one right away.
    more_work: bool,
    /// The next pass only carries on the work of the last one ([`Self::note_continuation`]).
    continuation: bool,
    /// When the account's feed was last read with success, in clock time.
    last_refresh_ms: Option<i64>,
    /// Live snapshots while a pass works ([`crate::progress`]).
    live: Live,
    /// Rung by the folders' watchers to wake the engine thread ([`Engine::spawn`]).
    waker: Option<Waker>,
    /// Every folder pulls in the next pass that reaches the server: at start and after a pass
    /// that failed (the change feed may have been missed meanwhile).
    pull_all: bool,
    /// When the rounds of the last minute sent their commits ([`DEVICE_COMMITS_PER_MINUTE`]).
    commit_times: VecDeque<i64>,
    /// The server's last answer of `GET /account/devices`, for the display only.
    seen: Option<SeenTimes>,
    /// The times are read again from this clock time on.
    seen_next_ms: i64,
    /// A waiting recovery tag is sent from this clock time on.
    tag_next_ms: i64,
    /// The server's last storage report ([`Self::storage_overview`]), for the display only.
    usage: UsageState,
    /// The report is read again from this clock time on.
    usage_next_ms: i64,
    /// The clock time of the last answer in [`Self::usage`].
    usage_read_ms: i64,
    /// What the last read of the report found; it stands until the next read is due.
    usage_reach: UsageReach,
    /// Each folder's files as the overview last walked its current tree, with the tree's
    /// edition and the fingerprint of the exclusion rule it was walked for
    /// ([`crate::exclusions::Excluded::fingerprint`]): walked again only after a change.
    storage_files: BTreeMap<FolderId, ((u64, u64), crate::storage::FolderFiles)>,
}

/// How the server answered the last read of its storage report.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum UsageReach {
    /// With a report, or that it has none.
    #[default]
    Answered,
    /// It refused for now (`rate_limited`): it is there, but busy with other reports.
    Busy,
    /// It could not be asked or did not answer.
    Away,
}

/// What the engine knows of the server's storage report.
#[derive(Debug, Clone, Default)]
enum UsageState {
    /// Not read yet, or the last read failed without an earlier answer.
    #[default]
    Unknown,
    /// The server's answer.
    Report(hangar_drive_protocol::api::AccountUsage),
    /// The server has no report (older than the route).
    Unsupported,
}

/// When the server last saw each device of `account` (ADR 0001, amendment "last seen per
/// device"): the server's word. No sync, retention, removal or recovery rule reads it.
struct SeenTimes {
    account: AccountId,
    by_device: BTreeMap<DeviceId, u64>,
}

fn hex_id<T: std::fmt::Display>(id: &T) -> String {
    id.to_string()
}

fn name_error(name: &str) -> Option<NameError> {
    match check_display_name(name, hangar_drive_protocol::api::MAX_DEVICE_NAME_LEN) {
        Ok(()) => None,
        Err(hangar_drive_protocol::name::DisplayNameError::EdgeWhitespace) => {
            Some(NameError::EdgeWhitespace)
        }
        Err(_) => Some(NameError::Blank),
    }
}

/// The recovery code as the person typed it.
fn typed_recovery_code(text: &str) -> Result<RecoveryCode, RecoverError> {
    RecoveryCode::parse(text).map_err(|e| match e {
        hangar_drive_crypto::recovery::CodeError::Version(_) => RecoverError::OtherApp,
        _ => RecoverError::Typo,
    })
}

/// The server address as the person typed it: space around it is dropped and an address without
/// a scheme means `https`. Plain `http` is refused as everywhere, except on this computer
/// ([`hangar_drive_crypto::pairing::parse_server_url`]).
fn typed_server_address(text: &str) -> Result<reqwest::Url, RecoverError> {
    let text = text.trim();
    let full = if text.contains("://") {
        text.to_owned()
    } else {
        format!("https://{text}")
    };
    hangar_drive_crypto::pairing::parse_server_url(&full).map_err(|_| {
        // A readable address that is only not secure is told apart from a typing mistake.
        let secure = full
            .split_once("://")
            .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("http"))
            .map(|(_, rest)| format!("https://{rest}"));
        match secure.map(|url| hangar_drive_crypto::pairing::parse_server_url(&url)) {
            Some(Ok(_)) => RecoverError::Insecure,
            _ => RecoverError::BadAddress,
        }
    })
}

/// The sheet view of a recovery code's account: its server, its genesis anchor, the pin this
/// device trusts (N1) and, in the link, the code's version 4 tag over every one of them.
fn sheet_view(
    url: &str,
    server: ServerId,
    account: AccountId,
    genesis: LogHash,
    pin: Option<[u8; 32]>,
    code: &RecoveryCode,
) -> Result<RecoverySheetView, SyncError> {
    let versioned = crate::links::VersionedSheet::new(
        hangar_drive_crypto::pairing::parse_server_url(url)
            .map_err(|_| SyncError::Invalid("server url"))?,
        server,
        account,
        genesis,
        pin,
        code,
    )
    .map_err(|_| SyncError::Invalid("recovery anchor tag"))?;
    let sheet = versioned.sheet();
    Ok(RecoverySheetView {
        server_url: sheet.server_url.to_string(),
        server_id: server.to_hex(),
        account_id: account.to_hex(),
        genesis_anchor: genesis.to_hex(),
        pin: pin.map(|p| hangar_drive_protocol::ids::base64url(&p)),
        link: crate::links::recovery_link(&versioned),
    })
}

/// The check group of a new code: one-based, never 1 (people copy the first group from memory).
fn pick_check_group(entropy: &mut dyn Entropy) -> Result<u32, SyncError> {
    let mut pick = [0u8; 1];
    entropy.fill(&mut pick)?;
    Ok(2 + u32::from(pick[0]) % 7)
}

/// Whether the typed group is the code's check group (case and surrounding space forgiven; the
/// window maps Crockford's look-alike letters before it sends).
fn group_matches(code: &RecoveryCode, check_group: u32, typed: &str) -> bool {
    let groups = group(&code.reveal(), 4);
    let index = usize::try_from(check_group.saturating_sub(1)).unwrap_or(0);
    let expected = groups.get(index).cloned().unwrap_or_default();
    !expected.is_empty() && typed.trim().to_ascii_uppercase() == expected
}

/// Whether a host label is punycode, which can hide a look-alike name (N3).
fn has_punycode(host: &str) -> bool {
    host.split(['.', ':'])
        .any(|label| label.len() >= 4 && label[..4].eq_ignore_ascii_case("xn--"))
}

fn random_id<const N: usize>(entropy: &mut dyn Entropy) -> Result<[u8; N], SyncError> {
    let mut bytes = [0u8; N];
    entropy.fill(&mut bytes)?;
    Ok(bytes)
}

fn group(text: &str, size: usize) -> Vec<String> {
    let chars: Vec<char> = text.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
    chars.chunks(size).map(|c| c.iter().collect()).collect()
}

impl EngineCore {
    /// The engine with the stored state (account, folders, settings).
    pub fn open(ports: EnginePorts, settings: EngineSettings) -> Result<Self, SyncError> {
        let persisted: Persisted = match ports.store.account_value(ENGINE_KEY)? {
            Some(bytes) => {
                serde_json::from_slice(&bytes).map_err(|e| SyncError::Corrupt(e.to_string()))?
            }
            None => Persisted::default(),
        };
        let account = Account::load(&*ports.store, &*ports.keychain)?;
        let live = Live::default();
        let folder_settings = FolderSettings {
            words: settings.words.clone(),
            tz_offset_minutes: settings.tz_offset_minutes,
            progress: live.progress(),
            auto_exclude_generated: settings.auto_exclude_generated,
            global_ignore: settings.global_ignore.clone(),
            ..FolderSettings::default()
        };
        let now = ports.clock.now_ms();
        let mut core = Self {
            ports,
            notes_granted: settings.notes_granted,
            settings,
            folder_settings,
            persisted,
            account,
            server: None,
            folders: BTreeMap::new(),
            unopened: BTreeMap::new(),
            activity: VecDeque::new(),
            notices: Vec::new(),
            storage: None,
            connection: Connection::Online,
            last_ok_ms: now,
            last_sync: None,
            last_file: None,
            pin_mismatch: false,
            outdated_since: None,
            pending: None,
            recovering: None,
            renewal: None,
            offers: BTreeMap::new(),
            joining: None,
            events: Vec::new(),
            last_snapshot: None,
            counter: 0,
            undo: VecDeque::new(),
            remote_deletes: BTreeMap::new(),
            server_candidate: None,
            recovery_pending: false,
            recovery_retry_at: 0,
            work_budget_ms: Some(WORK_BUDGET_MS),
            more_work: false,
            continuation: false,
            last_refresh_ms: None,
            live,
            waker: None,
            pull_all: true,
            commit_times: VecDeque::new(),
            seen: None,
            seen_next_ms: 0,
            tag_next_ms: 0,
            usage: UsageState::Unknown,
            usage_next_ms: 0,
            usage_read_ms: 0,
            usage_reach: UsageReach::Answered,
            storage_files: BTreeMap::new(),
        };
        core.folder_settings.pull_on_demand = true;
        core.folder_settings.publish_interval_ms = crate::folder::PUBLISH_INTERVAL_MS;
        // A marker that does not read cannot be finished; it must not keep the app from
        // starting either (the key stays in the keychain).
        core.recovery_pending = core.pending_recovery().ok().flatten().is_some();
        // A key without its marker: the app ended between the two writes of `mark_recovery`,
        // before the append went out, or after the marker of a finished recovery was removed.
        // Either way no append waits for it.
        if !core.recovery_pending {
            if let Ok(Some(_)) = core.ports.keychain.load(RECOVERY_IDENTITY_KEY) {
                let _ = core.ports.keychain.delete(RECOVERY_IDENTITY_KEY);
            }
        }
        core.connect()?;
        // A folder that does not open keeps no other folder from syncing
        // ([`Self::open_stored_folder`]).
        for (id, path) in core.persisted.folders.clone() {
            core.open_stored_folder(id, &path);
        }
        Ok(core)
    }

    fn connect(&mut self) -> Result<(), SyncError> {
        let (Some(account), Some(url)) = (&self.account, &self.persisted.server_url) else {
            return Ok(());
        };
        let mut config = ServerConfig::new(url, self.persisted.pin)?;
        // Every sign-in checks the server ID this device learnt at account creation or from a
        // verified pairing offer (security review L6).
        config.server = account.server_id();
        let identity = DeviceIdentity::import(&account.identity().export())
            .map_err(|_| SyncError::Corrupt("device identity".into()))?;
        let session = SessionIdentity {
            account: *account.id(),
            device: *account.device(),
            prover: prover(identity),
        };
        self.server = Some((self.ports.server)(&config, Some(session))?);
        Ok(())
    }

    fn save(&mut self) -> Result<(), SyncError> {
        if self.account.is_some() {
            self.persisted.removed_by = None;
        }
        let bytes =
            serde_json::to_vec(&self.persisted).map_err(|e| SyncError::Corrupt(e.to_string()))?;
        self.ports.store.put_account_value(ENGINE_KEY, &bytes)?;
        Ok(())
    }

    fn open_folder_at(&mut self, id: FolderId, path: &str) -> Result<(), SyncError> {
        let sync = self.load_folder_sync(id)?;
        let (fs, watcher) = (self.ports.fs)(Path::new(path))?;
        self.insert_folder(id, path, sync, fs, watcher);
        Ok(())
    }

    /// A folder's stored state, or a new one; refused for a folder a newer version stopped for
    /// a reason this one does not know ([`StopReason::Unknown`]).
    fn load_folder_sync(&self, id: FolderId) -> Result<FolderSync, SyncError> {
        let Some(account) = &self.account else {
            return Err(SyncError::NotSetUp("no account"));
        };
        let sync = match FolderSync::load(account, id, &*self.ports.store)? {
            Some(s) => s,
            None => FolderSync::new(account, id, &self.account_folder_name(&id)),
        };
        if sync.state() == FolderState::Stopped(StopReason::Unknown) {
            return Err(SyncError::Invalid(
                "a newer version of the app stopped the folder",
            ));
        }
        Ok(sync)
    }

    /// The folder's name in the account, empty when the account does not list it.
    fn account_folder_name(&self, id: &FolderId) -> String {
        self.account
            .as_ref()
            .and_then(|a| a.folders().into_iter().find(|f| f.folder == *id))
            .map(|f| f.name)
            .unwrap_or_default()
    }

    /// A folder of the stored list at start. A place that does not open (the folder or its
    /// drive is gone, or it is no directory) stops the folder as missing, so the window offers
    /// to find it or download it again, on a root that refuses every call
    /// ([`crate::ports::NoLocalRoot`]). Metadata that does not read, or a stop reason of a newer
    /// version, leaves the folder in [`Self::unopened`]. Either way the other folders sync, and
    /// the stored state stays as it is. Nothing is logged: a path or a name would be personal.
    fn open_stored_folder(&mut self, id: FolderId, path: &str) {
        let mut sync = match self.load_folder_sync(id) {
            Ok(sync) => sync,
            Err(e) => {
                let reason = if matches!(e, SyncError::Invalid(_)) {
                    StopReasonApi::Unknown
                } else {
                    StopReasonApi::Unreadable
                };
                let name = self.account_folder_name(&id);
                self.unopened.insert(
                    id,
                    UnopenedFolder {
                        name,
                        path: path.to_owned(),
                        reason,
                    },
                );
                return;
            }
        };
        // The notes folder is opened at the path its own check returns, and only with the
        // person's consent (ADR 0003, section 5, step 7); anything else stops it as missing.
        let opened = if self.persisted.notes_root == Some(id) {
            self.open_notes_root_checked()
        } else {
            (self.ports.fs)(Path::new(path))
        };
        match opened {
            Ok((fs, watcher)) => self.insert_folder(id, path, sync, fs, watcher),
            Err(_) => {
                sync.stop_missing();
                self.insert_folder(id, path, sync, Box::new(crate::ports::NoLocalRoot), None);
            }
        }
    }

    fn insert_folder(
        &mut self,
        id: FolderId,
        path: &str,
        sync: FolderSync,
        fs: Box<dyn FileSystem>,
        watcher: Option<Box<dyn ChangeSource>>,
    ) {
        if let (Some(watcher), Some(waker)) = (&watcher, &self.waker) {
            watcher.set_waker(waker.clone());
        }
        self.folders.insert(
            id,
            LocalFolder {
                sync,
                fs,
                watcher,
                path: path.to_owned(),
                last_full_scan: 0,
                failed_rounds: 0,
                last_error: None,
                disk_full: BTreeMap::new(),
                settled: BTreeSet::new(),
                stuck: BTreeSet::new(),
                tidied: BTreeSet::new(),
                sums: std::cell::RefCell::new(None),
                counts: CountStop::default(),
            },
        );
        self.unopened.remove(&id);
        self.write_later_barrier(id);
    }

    /// The barrier a device removal left for this folder because it did not open then
    /// ([`crate::removal::write_later_barrier`]). Without a connection, or when it fails, the
    /// folder stays on the job's list and the next opening tries again; a delta with heads of
    /// the removed device stops the folder in its round meanwhile (security review H1).
    fn write_later_barrier(&mut self, id: FolderId) {
        let (Some(account), Some(server)) = (self.account.as_mut(), self.server.as_mut()) else {
            return;
        };
        // Held for a newer app: the barrier waits until the ring reads
        // ([`Self::after_newer_rings_opened`]).
        if account.needs_newer_app(&id) {
            return;
        }
        let Some(f) = self.folders.get_mut(&id) else {
            return;
        };
        let mut jx = JobCtx {
            account,
            server: server.as_mut(),
            keychain: &mut *self.ports.keychain,
            store: &mut *self.ports.store,
            clock: &*self.ports.clock,
            entropy: &mut *self.ports.entropy,
            settings: &self.folder_settings,
        };
        let _ = crate::removal::write_later_barrier(&mut jx, &mut f.sync, &*f.fs);
    }

    fn now(&self) -> i64 {
        self.ports.clock.now_ms()
    }

    /// How long until a folder's held publish ([`FolderSync::hold_until`]) or a change of its
    /// ignore file that waits for its minute ([`FolderSync::ignore_due`]) is due, so the loop
    /// wakes for it instead of waiting for its whole pause.
    pub fn next_due_in(&self) -> Option<Duration> {
        let now = self.now();
        self.folders
            .values()
            .flat_map(|f| [f.sync.hold_until(), f.sync.ignore_due()])
            .flatten()
            // A time already passed is taken by the next pass; counting it would spin the loop
            // for a folder that does not run (a paused one).
            .filter(|at| *at > now)
            .min()
            .map(|at| Duration::from_millis(u64::try_from(at.saturating_sub(now)).unwrap_or(0)))
    }

    /// Lets every folder's watcher, also of folders added later, wake the engine thread.
    pub fn set_waker(&mut self, waker: Waker) {
        for folder in self.folders.values() {
            if let Some(watcher) = &folder.watcher {
                watcher.set_waker(waker.clone());
            }
        }
        self.waker = Some(waker);
    }

    /// Takes the events collected since the last call.
    pub fn take_events(&mut self) -> Vec<BackendEvent> {
        std::mem::take(&mut self.events)
    }

    /// The snapshot as an event when it differs from the last one sent; the engine thread
    /// calls it after commands, before the next pass.
    pub fn changed_snapshot(&mut self) -> Option<BackendEvent> {
        let snapshot = self.snapshot();
        if self.last_snapshot.as_ref() == Some(&snapshot) {
            return None;
        }
        self.last_snapshot = Some(snapshot.clone());
        self.live.start(self.last_snapshot.clone());
        Some(BackendEvent::Snapshot {
            snapshot: Box::new(snapshot),
        })
    }

    /// The snapshot of the stored state as an event, sent once when the engine thread starts,
    /// before the first pass; later passes send only a changed snapshot.
    pub fn first_snapshot(&mut self) -> BackendEvent {
        let snapshot = self.snapshot();
        self.last_snapshot = Some(snapshot.clone());
        self.live.start(self.last_snapshot.clone());
        BackendEvent::Snapshot {
            snapshot: Box::new(snapshot),
        }
    }

    // -- The loop ---------------------------------------------------------------------------

    /// Whether the server refused this app as too old for it (its minimum version, or another
    /// protocol version).
    fn needs_update(error: &SyncError) -> bool {
        error.code() == crate::error::ErrorKind::UpdateRequired
    }

    fn note_net(&mut self, error: &SyncError) {
        // A call that gave way to a waiting command says nothing about the connection: no
        // silent server, and the next pass follows once the command ran.
        if error.is_interrupted() {
            self.more_work = true;
            return;
        }
        if let SyncError::Net(NetError::PinMismatch) = error {
            self.pin_mismatch = true;
        }
        if error.is_offline() {
            let since = self.last_ok_ms;
            if self.now() - since >= SILENT_AFTER_MS {
                self.connection = Connection::ServerSilent { since };
            }
        }
    }

    /// One pass of the control loop (module docs). Returns the events for the window.
    pub fn tick(&mut self) -> Vec<BackendEvent> {
        self.more_work = false;
        let continuation = std::mem::take(&mut self.continuation);
        // The window shows the last snapshot; live progress counts down from it.
        self.live.start(self.last_snapshot.clone());
        self.tick_recovery();
        // While the server reports this device as removed, sync stays stopped and the device
        // only signs in again now and then (security review H2).
        let report = self.persisted.removal_report;
        // A clock set back since the last report makes the probe due as well, or the device
        // would stay stopped until the clock caught up again, even once the server accepts it.
        let probe_due = report.is_none_or(|r| {
            let since = self.now() - r.last_ms;
            !(0..REMOVAL_PROBE_MS).contains(&since)
        });
        // An app below the server's minimum version waits for its update the same way: one
        // question an hour, never a call at every pass (ADR 0001, amendment "minimum app
        // version").
        let update_due = self.outdated_since.is_none_or(|at| {
            let since = self.now() - at;
            !(0..UPDATE_PROBE_MS).contains(&since)
        });
        if probe_due && update_due {
            match self.tick_inner(continuation) {
                // "Sync now" lets held files go until a pass ends with nothing left to do
                // ([`Self::release_held_transfers`]).
                Ok(()) => {
                    if !self.more_work {
                        self.folder_settings.transfers.hold_again();
                    }
                }
                // The server answered this device's own proof with "removed" (finding E2E-3).
                // A server can say that of any device, so the device forgets the account only
                // when the log the server sent with it continues its own verified log with a
                // valid removal of itself; otherwise it waits for the person (H2).
                Err(e) if e.is_device_removed() && self.account.is_some() => {
                    match self.verified_removal(&e) {
                        Some(by) => {
                            let _ = self.forget_device(Some(by));
                        }
                        None => self.note_removal_report(),
                    }
                }
                // A call that gave way to a waiting command: the next pass carries on, without
                // the full pull of a lost connection.
                Err(SyncError::Net(NetError::Interrupted)) => self.more_work = true,
                // The server serves this app no more until it is updated: the window says so,
                // and the next question goes out in an hour.
                Err(e) if Self::needs_update(&e) => {
                    self.outdated_since = Some(self.now());
                    self.pull_all = true;
                }
                Err(e) => {
                    self.pull_all = true;
                    self.note_net(&e);
                }
            }
            if self.account.is_some() && self.persisted.removal_report != report {
                let _ = self.save();
            }
        }
        self.after_recovery_join();
        self.after_newer_rings_opened();
        self.upload_recovery_tag();
        self.poll_joining();
        let snapshot = self.snapshot();
        if self.last_snapshot.as_ref() != Some(&snapshot) {
            self.last_snapshot = Some(snapshot.clone());
            self.events.push(BackendEvent::Snapshot {
                snapshot: Box::new(snapshot),
            });
        }
        // Progress reported outside a pass (a command that uploads, such as a restore) counts
        // down from what the window shows now, never from an older snapshot whose warnings or
        // states would come back for a moment.
        self.live.start(self.last_snapshot.clone());
        self.take_events()
    }

    /// A pending recovery ([`PendingRecovery`]) is tried again now and then, until its device
    /// joined, also after the app ended in between (security review "recovery" H1). Not while
    /// the person chooses the devices of a new attempt.
    fn tick_recovery(&mut self) {
        let now = self.now();
        if !self.recovery_pending
            || now < self.recovery_retry_at
            || self
                .recovering
                .as_ref()
                .is_some_and(|r| r.before_join.is_some())
        {
            return;
        }
        if let Err(e) = self.resume_recovery() {
            // A call that gave way to a waiting command is tried again in the next pass, not in
            // a minute.
            if !e.is_interrupted() {
                self.recovery_retry_at = now.saturating_add(POLL_INTERVAL_MS);
            }
            self.note_net(&e);
        }
    }

    /// What the join after this device's recovery left for later: the barriers of the
    /// recovery's removals in a folder whose key ring opened only now (follow-up review LOW 2;
    /// without them the folder would stop at the removed devices' heads), and this device's
    /// name once a remaining device re-sealed the names (follow-up review LOW 5).
    fn after_recovery_join(&mut self) {
        if self.recovery_pending {
            return;
        }
        let Some(account) = self.account.as_mut() else {
            return;
        };
        if account.take_recovered_rings() {
            // The flag stays set, in memory and in every save the barrier job makes, until the
            // barriers are written; only then is the account saved without it, so an end of the
            // app in between writes them at the next start.
            account.keep_recovered_rings();
            let removed = account.removed_by_own_recovery();
            let written = if removed.is_empty() {
                Ok(0)
            } else {
                self.remove_with_barriers(&removed)
            };
            let saved = written.and_then(|_| match self.account.as_mut() {
                Some(account) => {
                    account.take_recovered_rings();
                    account.save(&mut *self.ports.store)
                }
                None => Ok(()),
            });
            if let Err(e) = saved {
                if let Some(account) = self.account.as_mut() {
                    account.keep_recovered_rings();
                }
                self.note_net(&e);
            }
        }
        let name_due = self.account.as_ref().is_some_and(|a| {
            a.device_names().is_some() && a.device_display_name(a.device()).is_none()
        });
        if name_due {
            if let Err(e) = self.write_own_name_if_missing() {
                self.note_net(&e);
            }
        }
    }

    /// Folders whose key ring only a newer app read until now and that read in this run: the
    /// barriers a device removal left for them meanwhile are written now. A failure leaves the
    /// folder on the removal job's list, and its next opening tries again (as for any barrier
    /// left for later).
    fn after_newer_rings_opened(&mut self) {
        let opened = match self.account.as_mut() {
            Some(account) => account.take_opened_newer_rings(),
            None => return,
        };
        for id in opened {
            self.write_later_barrier(id);
        }
    }

    /// The name of the device that removed this one, when the "removed" answer of the server
    /// carries device log entries that continue this device's own verified log (from the entry
    /// after its head, chained to its hash) and hold a valid removal of this device, checked by
    /// the device log verifier (security review H2). `None` for a bare code, forged or invalid
    /// entries and a chain that does not start at the own head: then nothing is forgotten
    /// without the person.
    fn verified_removal(&self, error: &SyncError) -> Option<String> {
        let SyncError::Net(NetError::DeviceRemoved(Some(log))) = error else {
            return None;
        };
        let account = self.account.as_ref()?;
        let by = account.state().removal_in(
            log.first_index,
            log.entries.iter().map(|e| e.as_bytes()),
            account.device(),
        )?;
        Some(account.device_display_name(&by).unwrap_or_default())
    }

    /// One more "removed" from the server without a removal this device could verify (security
    /// review H2). The account is never forgotten on it alone: only when the person confirms
    /// ([`Self::confirm_device_removed`]), or when a later answer carries a verified removal.
    fn note_removal_report(&mut self) {
        let now = self.now();
        let report = self.persisted.removal_report.get_or_insert(RemovalReport {
            first_ms: now,
            last_ms: now,
        });
        report.first_ms = report.first_ms.min(now);
        report.last_ms = now;
    }

    /// The person confirmed the server's "this device was removed" (`confirmDeviceRemoved`,
    /// security review H2): the account is forgotten as when the log shows the removal (L1),
    /// and the window keeps the "removed" warning until the device is set up again. Refused
    /// while the server reported nothing.
    pub fn confirm_device_removed(&mut self) -> Result<(), SyncError> {
        if self.persisted.removal_report.is_none() || self.account.is_none() {
            return Err(SyncError::Invalid("the server did not report a removal"));
        }
        self.forget_device(Some(String::new()))
    }

    fn paused(&self) -> bool {
        match self.persisted.paused_until {
            Some(Some(until)) => self.now() < until,
            Some(None) => true,
            None => false,
        }
    }

    fn tick_inner(&mut self, continuation: bool) -> Result<(), SyncError> {
        let now = self.now();
        let (Some(account), Some(server)) = (self.account.as_mut(), self.server.as_mut()) else {
            return Ok(());
        };
        // Named in the next sign-in proof, so a "removed" answer brings the log from here (H2).
        server.set_known_log_length(account.state().len());
        // Waits between attempts and a renewed sign-in give way to waiting commands.
        server.set_interrupt(self.folder_settings.interrupt.clone());
        // A new account whose first epoch or device names did not make it yet (finding E2E-1):
        // carried on here, also after a restart, before anything else uses the account.
        if account.setup_pending() {
            account.finish_setup(
                server.as_mut(),
                &mut *self.ports.keychain,
                &mut *self.ports.store,
                &mut *self.ports.entropy,
                u64::try_from(now).unwrap_or(0),
            )?;
        }
        // A pass that only carries on the last one's work skips the feed while it is fresh
        // ([`CONTINUATION_REFRESH_MS`]); a pull the last failure asked for reads it at once.
        let fresh = self
            .last_refresh_ms
            .is_some_and(|at| (0..CONTINUATION_REFRESH_MS).contains(&(now - at)));
        let refresh = if continuation && fresh && !self.pull_all {
            crate::account::Refresh::default()
        } else {
            let refresh = account.refresh(
                server.as_mut(),
                &mut *self.ports.keychain,
                &mut *self.ports.store,
            )?;
            // The server accepted this device's proof again: whatever it said before was not a
            // removal (security review H2), and it serves this app's version again.
            self.persisted.removal_report = None;
            self.outdated_since = None;
            self.last_ok_ms = now;
            self.last_refresh_ms = Some(now);
            self.connection = Connection::Online;
            self.pin_mismatch = false;
            refresh
        };
        if refresh.removed {
            let by = account
                .state()
                .last_removal_issuer()
                .and_then(|issuer| account.device_display_name(issuer))
                .unwrap_or_default();
            return self.forget_device(Some(by));
        }
        let mut quiet = Vec::new();
        if refresh.feed_reset {
            quiet.push(ServerNotice::OlderAccountState);
        }
        let pins_before = self.persisted.pins.clone();
        for notice in &refresh.notices {
            match notice {
                // ADR 0001, section 5: every device is told; the warning is built from the
                // stored pin in every snapshot (`suspect_warnings`).
                Notice::AnomalyPin {
                    folder,
                    commit,
                    until_ms,
                } => note_pin(
                    &mut self.persisted.pins,
                    *folder,
                    *commit,
                    i64::try_from(*until_ms).unwrap_or(i64::MAX),
                    now,
                ),
                Notice::QuotaWarning {
                    live_bytes,
                    quota_bytes,
                } => {
                    self.storage = Some(Storage {
                        used: *live_bytes,
                        quota: *quota_bytes,
                    });
                    quiet.push(ServerNotice::Quota);
                }
                Notice::RetainedOverQuota { .. } => quiet.push(ServerNotice::Retained),
                Notice::DeviceBudget { device } => quiet.push(ServerNotice::BudgetDevice {
                    device: account.device_display_name(device).unwrap_or_default(),
                }),
                Notice::AccountBudget => quiet.push(ServerNotice::BudgetAccount),
                Notice::DiskReserve => quiet.push(ServerNotice::ServerDisk),
                // The text names the retention window that still holds (UX 6.3).
                Notice::MinimumCountCap { .. } => quiet.push(ServerNotice::MinCount {
                    days: RETENTION_DAYS as u32,
                }),
                Notice::Unknown => {}
            }
        }
        // Each notice once: the feed repeats a condition that is raised again, and the list
        // lives as long as the app runs.
        for notice in quiet {
            if !self.notices.contains(&notice) {
                self.notices.push(notice);
            }
        }
        // Ended pins go once their version is past the retention window as well.
        self.persisted
            .pins
            .retain(|p| now <= p.until_ms.saturating_add(RETENTION_DAYS * DAY_MS));
        if self.persisted.pins != pins_before {
            self.save()?;
        }
        // Open offers: a new device may have answered.
        let offers: Vec<String> = self.offers.keys().cloned().collect();
        for id in offers {
            self.poll_offer(&id);
        }
        self.note_folder_list();
        // Which folders pull in this pass: those whose head the feed reports, or every one
        // after a start, a failed pass, a feed read again from its start or a changed log.
        let pull_all =
            std::mem::take(&mut self.pull_all) || refresh.feed_reset || refresh.log_changed;
        for (id, folder) in self.folders.iter_mut() {
            if pull_all {
                folder.sync.request_pull();
            } else if let Some(sequence) = refresh.folder_heads.get(id) {
                folder.sync.note_remote_head(*sequence);
            }
        }
        if self.paused() {
            // Nothing runs while paused: no transfer thread waits idle meanwhile.
            for folder in self.folders.values_mut() {
                folder.sync.release_transfers();
            }
            return Ok(());
        }
        let (Some(account), Some(server)) = (self.account.as_mut(), self.server.as_mut()) else {
            return Ok(());
        };
        // A removal step another device left open (N1).
        {
            let mut list: Vec<(&mut FolderSync, &dyn FileSystem)> = self
                .folders
                .values_mut()
                .map(|f| (&mut f.sync, &*f.fs))
                .collect();
            let mut jx = JobCtx {
                account,
                server: server.as_mut(),
                keychain: &mut *self.ports.keychain,
                store: &mut *self.ports.store,
                clock: &*self.ports.clock,
                entropy: &mut *self.ports.entropy,
                settings: &self.folder_settings,
            };
            if let Err(e) = complete_pending(&mut jx, &mut list) {
                if e.is_offline() || e.is_device_removed() || Self::needs_update(&e) {
                    return Err(e);
                }
            }
        }
        let mut all_in_sync = true;
        let mut hourly_folders: BTreeSet<FolderId> = BTreeSet::new();
        let mut running: Vec<FolderId> = Vec::new();
        let mut agreed: Vec<FolderId> = Vec::new();
        for (id, folder) in self.folders.iter_mut() {
            if let Some(watcher) = &folder.watcher {
                let changes = watcher.drain(Duration::ZERO);
                if changes.rescan {
                    folder.sync.request_full_scan();
                } else {
                    folder.sync.note_changes(changes.paths);
                }
            }
            // The global ignore list is a file of the app, not of the folder: no watcher reports
            // it, and a quiet folder would skip its rounds, so each pass looks at it.
            folder
                .sync
                .note_global_ignore(&self.folder_settings.global_ignore);
            if now - folder.last_full_scan >= FULL_SCAN_INTERVAL_MS {
                // The hourly full scan and pull: they find a change the watcher or the change
                // feed did not report.
                folder.sync.request_full_scan();
                folder.sync.request_pull();
                folder.last_full_scan = now;
                // The quarantine is cleaned with every hourly scan, not only when the app
                // starts (security review, info), so an app that runs for weeks keeps no file
                // past its 30 days.
                folder.fs.housekeeping(now);
                hourly_folders.insert(*id);
            }
            if folder.sync.wants_round(&*folder.fs, now) {
                running.push(*id);
            } else {
                // A paused, stopped or idle folder keeps no transfer thread waiting.
                folder.sync.release_transfers();
                // Nothing to do: no scan, no pull, no save (finding F of the second
                // performance review). A paused or stopped folder is not in sync.
                all_in_sync &= folder.sync.quiet();
            }
        }
        // The pass's budget is shared by the folders that run a round, each with a floor, so
        // one pass stays near the budget however many folders there are; an idle folder takes
        // no share from one that uploads.
        let sharing = running.len().max(1) as i64;
        self.folder_settings.work_budget_ms = self
            .work_budget_ms
            .map(|b| (b / sharing).max(b.min(MIN_FOLDER_BUDGET_MS)));
        for id in running {
            // A command waits: the rest of the pass yields to it and the next pass goes on
            // (a pass without a budget, as in tests that expect whole rounds, runs every round).
            if self.work_budget_ms.is_some() && self.folder_settings.interrupt.pending() {
                self.more_work = true;
                all_in_sync = false;
                break;
            }
            let (Some(account), Some(server)) = (self.account.as_mut(), self.server.as_mut())
            else {
                return Ok(());
            };
            let Some(folder) = self.folders.get_mut(&id) else {
                continue;
            };
            let hourly = hourly_folders.contains(&id);
            // The device's commits of the last minute leave this round its allowance.
            let clock_now = self.ports.clock.now_ms();
            self.commit_times
                .retain(|at| (0..MINUTE_MS).contains(&(clock_now - at)));
            let used = u32::try_from(self.commit_times.len()).unwrap_or(u32::MAX);
            self.folder_settings.commit_allowance =
                Some(DEVICE_COMMITS_PER_MINUTE.saturating_sub(used));
            // The head before the round still holds what another device deletes in it.
            let head_before = folder.sync.view().frontier().map(|e| e.commit);
            let mut cx = Ctx {
                account,
                server: server.as_mut(),
                keychain: &mut *self.ports.keychain,
                fs: &*folder.fs,
                store: &mut *self.ports.store,
                clock: &*self.ports.clock,
                entropy: &mut *self.ports.entropy,
                settings: &self.folder_settings,
            };
            let result = folder.sync.round(&mut cx);
            let sent_at = self.ports.clock.now_ms();
            for _ in 0..folder.sync.round_commits() {
                self.commit_times.push_back(sent_at);
            }
            let report = match result {
                Ok(r) => {
                    folder.failed_rounds = 0;
                    folder.last_error = None;
                    // The caches of the index shrink with the hourly scan (security review,
                    // MEDIUM 3). A failure here costs only space and is tried again in an hour.
                    if hourly {
                        let _ = folder.sync.prune_cache(&mut cx);
                    }
                    r
                }
                // Below the server's minimum version every folder fails alike: the pass ends,
                // and the app waits for its update ([`Self::tick`]).
                Err(e) if e.is_offline() || e.is_device_removed() || Self::needs_update(&e) => {
                    return Err(e)
                }
                Err(e) => {
                    // Not swallowed (finding E2E-2): the folder tries again from a full scan,
                    // and an error that persists is shown ([`Self::snapshot`]).
                    folder.sync.request_full_scan();
                    folder.failed_rounds = folder.failed_rounds.saturating_add(1);
                    folder.last_error = Some(e.code());
                    all_in_sync = false;
                    continue;
                }
            };
            all_in_sync &= report.in_sync;
            if report.in_sync {
                folder.settled.clear();
                agreed.push(id);
            }
            self.more_work |= report.more;
            Self::note_disk_full(folder, &report);
            let name = folder.sync.meta().name.clone();
            let folder_id = hex_id(&id);
            if !report.removed_heads.is_empty() {
                let heads = report
                    .removed_heads
                    .iter()
                    .map(|h| RemovedHeadView {
                        commit: h.commit.to_hex(),
                        device_id: hex_id(&h.device),
                        device_name: self
                            .account
                            .as_ref()
                            .and_then(|a| a.device_display_name(&h.device))
                            .unwrap_or_default(),
                        sequence: h.sequence,
                    })
                    .collect();
                self.events.push(BackendEvent::RemovedHeads {
                    folder_id: folder_id.clone(),
                    heads,
                });
            }
            // Deletes another device made are one entry with "Wiederherstellen" (UX 8.1); those
            // of this device's own restores stay single entries.
            let deleter = folder
                .sync
                .meta()
                .timeline
                .iter()
                .rev()
                .find(|t| !t.side)
                .map(|t| t.device)
                .filter(|d| self.account.as_ref().is_some_and(|a| a.device() != d));
            let remote_deleted: Vec<&crate::folder::ItemChange> = match (deleter, head_before) {
                (Some(_), Some(_)) => report
                    .changes
                    .iter()
                    .filter(|c| c.incoming && c.action == crate::folder::ChangeAction::Deleted)
                    .collect(),
                _ => Vec::new(),
            };
            if let (Some(device), Some(commit), false) =
                (deleter, head_before, remote_deleted.is_empty())
            {
                self.counter += 1;
                let entry = format!("a-{}", self.counter);
                let count = remote_deleted.iter().filter(|c| !c.dir).count() as u64;
                self.remote_deletes.insert(
                    entry.clone(),
                    RemoteDelete {
                        folder: id,
                        commit,
                        items: remote_deleted.iter().map(|c| c.item).collect(),
                    },
                );
                self.activity.push_front(ActivityEntry::RemoteDeleted {
                    id: entry,
                    folder_id: folder_id.clone(),
                    folder_name: name.clone(),
                    count,
                    device: self
                        .account
                        .as_ref()
                        .and_then(|a| a.device_display_name(&device))
                        .unwrap_or_default(),
                    at: now,
                });
            }
            // One set, not a pass over the deletes per change (security review, LOW 2: a
            // round that deletes a million items made 10^12 comparisons here).
            let grouped: BTreeSet<ItemId> = remote_deleted.iter().map(|c| c.item).collect();
            for change in &report.changes {
                if grouped.contains(&change.item) {
                    continue;
                }
                let file_name = change.path.rsplit('/').next().unwrap_or("").to_owned();
                self.last_file = Some(LastFile {
                    name: file_name.clone(),
                    at: now,
                });
                self.counter += 1;
                let action = match change.action {
                    crate::folder::ChangeAction::Added | crate::folder::ChangeAction::Changed => {
                        FileAction::FromDevice
                    }
                    crate::folder::ChangeAction::Deleted => FileAction::Deleted,
                    crate::folder::ChangeAction::Moved => FileAction::Renamed,
                };
                self.activity.push_front(ActivityEntry::File {
                    id: format!("a-{}", self.counter),
                    folder_id: folder_id.clone(),
                    folder_name: name.clone(),
                    name: file_name,
                    path: change.path.clone(),
                    action,
                    device: None,
                    at: now,
                });
            }
            for copy in &report.copies {
                let path = folder
                    .sync
                    .remote()
                    .path_string(&copy.copy)
                    .unwrap_or_default();
                self.counter += 1;
                self.activity.push_front(ActivityEntry::File {
                    id: format!("a-{}", self.counter),
                    folder_id: folder_id.clone(),
                    folder_name: name.clone(),
                    name: path.rsplit('/').next().unwrap_or("").to_owned(),
                    path,
                    action: FileAction::TwoVersions,
                    device: None,
                    at: now,
                });
            }
            self.activity.truncate(MAX_ACTIVITY);
            let shown: BTreeSet<&str> = self.activity.iter().map(activity_id).collect();
            self.remote_deletes
                .retain(|id, _| shown.contains(id.as_str()));
        }
        // A pass cut at its budget is not a full sync, even when every finished part agrees.
        if all_in_sync && !self.more_work {
            self.last_sync = Some(now);
        }
        self.tidy_equal_copies(&agreed)?;
        self.fill_content_macs();
        self.run_restore_jobs();
        Ok(())
    }

    /// The background pass of the content MACs in notes folders that are due
    /// ([`FolderSync::fill_content_macs`]): a few files each, never while a command waits.
    fn fill_content_macs(&mut self) {
        let now = self.ports.clock.now_ms();
        let due: Vec<FolderId> = self
            .folders
            .iter()
            .filter(|(_, f)| f.sync.mac_fill_due(now))
            .map(|(id, _)| *id)
            .collect();
        for id in due {
            if self.folder_settings.interrupt.pending() {
                return;
            }
            let (Some(account), Some(server)) = (self.account.as_mut(), self.server.as_mut())
            else {
                return;
            };
            let Some(folder) = self.folders.get_mut(&id) else {
                continue;
            };
            let mut cx = Ctx {
                account,
                server: server.as_mut(),
                keychain: &mut *self.ports.keychain,
                fs: &*folder.fs,
                store: &mut *self.ports.store,
                clock: &*self.ports.clock,
                entropy: &mut *self.ports.entropy,
                settings: &self.folder_settings,
            };
            folder.sync.fill_content_macs(&mut cx);
        }
    }

    /// The state of each of `items` in the folder `folder` (the local contract's
    /// `items/status`, ADR 0003, section 8; [`crate::item_status`]): answered from what the
    /// engine holds and a look at each path on the disk, never from a content read. Paused and
    /// offline come from the engine, the rest from the folder.
    pub fn items_status(
        &self,
        folder: &FolderId,
        items: &[crate::item_status::ItemQuery],
    ) -> Result<Vec<crate::item_status::ItemStatus>, crate::item_status::ItemStatusError> {
        let f = self
            .folders
            .get(folder)
            .ok_or(crate::item_status::ItemStatusError::UnknownFolder)?;
        // Before a round of the folder took the key, the keychain's (never made here).
        let key = match f.sync.mac_key() {
            Some(_) => None,
            None => crate::content_mac::MacKey::load(&*self.ports.keychain)
                .ok()
                .flatten(),
        };
        let conditions = crate::item_status::Conditions {
            paused: self.paused(),
            online: matches!(self.connection, Connection::Online),
        };
        f.sync.items_status(
            &*f.fs,
            &*self.ports.store,
            key.as_ref(),
            conditions,
            self.now(),
            items,
        )
    }

    /// Notices folders that left the account's folder list (deleted everywhere, here or on
    /// another device) and keeps them under "Gelöschte Ordner" while they can be brought back;
    /// a folder stopped as retired here syncs again once it is back in the list.
    fn note_folder_list(&mut self) {
        let Some(account) = self.account.as_ref().filter(|a| a.has_folder_list()) else {
            return;
        };
        let listed: Vec<(FolderId, String)> = account
            .folders()
            .into_iter()
            .map(|f| (f.folder, f.name))
            .collect();
        let now = self.now();
        let before = (
            self.persisted.known_folders.clone(),
            self.persisted.deleted_folders.clone(),
        );
        for (id, name) in &self.persisted.known_folders {
            let gone = !listed.iter().any(|(f, _)| f == id);
            if gone && !self.persisted.deleted_folders.iter().any(|(f, ..)| f == id) {
                self.persisted
                    .deleted_folders
                    .push((*id, name.clone(), now));
            }
        }
        self.persisted.deleted_folders.retain(|(id, _, at)| {
            !listed.iter().any(|(f, _)| f == id) && now - at < RETENTION_DAYS * DAY_MS
        });
        self.persisted.known_folders = listed.clone();
        if before
            != (
                self.persisted.known_folders.clone(),
                self.persisted.deleted_folders.clone(),
            )
        {
            let _ = self.save();
        }
        for (id, folder) in self.folders.iter_mut() {
            if listed.iter().any(|(f, _)| f == id) {
                let _ = folder.sync.clear_retired(&mut *self.ports.store);
            }
        }
    }

    // -- Snapshot ---------------------------------------------------------------------------

    fn folder_status(f: &LocalFolder) -> FolderStatus {
        match f.sync.state() {
            FolderState::Paused => FolderStatus::Paused,
            FolderState::Stopped(StopReason::OlderState) => FolderStatus::Stopped {
                reason: StopReasonApi::OlderState,
            },
            FolderState::Stopped(StopReason::RemovedHeads) => FolderStatus::Stopped {
                reason: StopReasonApi::RemovedHeads,
            },
            FolderState::Stopped(StopReason::TreeLimit) => FolderStatus::Stopped {
                reason: StopReasonApi::TreeLimit,
            },
            FolderState::Stopped(StopReason::LocalTooLarge) => FolderStatus::Stopped {
                reason: StopReasonApi::TooLarge,
            },
            FolderState::Stopped(StopReason::Suspicious) => FolderStatus::Stopped {
                reason: StopReasonApi::Suspicious,
            },
            FolderState::Stopped(StopReason::Unknown) => FolderStatus::Stopped {
                reason: StopReasonApi::Unknown,
            },
            FolderState::Stopped(_) => FolderStatus::Stopped {
                reason: StopReasonApi::Missing,
            },
            FolderState::Active => {
                let FolderSums { up, down, .. } = Self::sums(f);
                if up > 0 {
                    FolderStatus::Uploading { count: up }
                } else if down > 0 {
                    FolderStatus::Downloading { count: down }
                } else {
                    FolderStatus::UpToDate
                }
            }
        }
    }

    /// A folder's local work ([`FolderSync::phase`]); a folder with nothing else to do whose
    /// large files wait for the device's conditions shows as waiting, so its row does not read
    /// as up to date.
    fn folder_phase(f: &LocalFolder) -> FolderPhase {
        match (f.sync.phase(), Self::folder_status(f)) {
            (FolderPhase::Idle, FolderStatus::UpToDate) => match f.sync.held_transfers() {
                (count, Some(reason)) if count > 0 => FolderPhase::Waiting { reason },
                _ => FolderPhase::Idle,
            },
            (phase, _) => phase,
        }
    }

    /// The window's numbers of a folder: kept with the folder's [`crate::folder::SummaryKey`]
    /// and computed again only when it changed, so a snapshot of an unchanged folder of 100,000
    /// files does not walk its trees.
    fn sums(f: &LocalFolder) -> FolderSums {
        let key = f.sync.summary_key();
        if let Some((cached, sums)) = &*f.sums.borrow() {
            if *cached == key {
                return *sums;
            }
        }
        let (up, down) = Self::pending(f);
        let sums = FolderSums {
            up,
            down,
            bytes_left: Self::bytes_left(f),
            stats: f.sync.local_stats(),
            // Offered only where the removal may run ([`old_git_removable`]); the key holds
            // the folder's state, so a stop or its end computes this again.
            old_git_bytes: if old_git_removable(f.sync.state()) {
                crate::old_git::old_git_stats(f.sync.remote()).bytes
            } else {
                0
            },
        };
        SUMS_COMPUTED.with(|n| n.set(n.get().saturating_add(1)));
        *f.sums.borrow_mut() = Some((key, sums));
        sums
    }

    /// How often this thread computed the numbers of a folder anew ([`Self::sums`]), for tests
    /// that check a snapshot of an unchanged folder walks no tree.
    pub fn folder_sums_computed() -> u64 {
        SUMS_COMPUTED.with(|n| n.get())
    }

    fn pending(f: &LocalFolder) -> (u64, u64) {
        let (local, synced, remote) = (f.sync.local(), f.sync.synced(), f.sync.remote());
        // Ignored entries of the server's tree (a `.git` an older device synced) and the
        // directories this device excludes never come to this disk, so they are nothing to
        // wait for.
        let rule = f.sync.excluded();
        // Files held back for looking encrypted (ADR 0001, amendment "suspicious local
        // changes") wait a day without a transfer either way; counted, the folder would show
        // an upload that never moves.
        let held = &f.sync.meta().suspicious;
        // What a link or the like on this disk keeps as it is waits for nothing either.
        let left_alone = f.sync.left_alone();
        let files = |t: &Tree, other: &Tree| {
            let ignored = crate::ignored::ignored_items(t, &rule);
            t.iter()
                .filter(|(id, n)| {
                    !n.is_dir()
                        && other.get(id) != Some(*n)
                        && !ignored.contains(id)
                        && !held.contains_key(id)
                        && !left_alone.contains(id)
                })
                .count() as u64
        };
        let skip = f
            .sync
            .cannot_sync()
            .keys()
            .filter(|id| !left_alone.contains(id))
            .count() as u64;
        // Large files held back for the device's conditions wait; they count as waiting
        // ([`SyncSummary::waiting_metered`]), not as work under way.
        let (waiting, _) = f.sync.deferred();
        let (held_up, _) = f.sync.held_new_uploads();
        let held_down = remote
            .iter()
            .filter(|(id, n)| {
                !n.is_dir()
                    && synced.get(id) != Some(*n)
                    && !left_alone.contains(id)
                    && f.sync.holds_download(id)
            })
            .count() as u64;
        (
            files(local, synced).saturating_add(waiting.saturating_sub(held_up)),
            files(remote, synced)
                .saturating_sub(skip)
                .saturating_sub(held_down),
        )
    }

    /// Bytes still to transfer for a folder: what the current upload has left
    /// ([`FolderSync::upload_left`], exact once the server said what it lacks), else the size of
    /// the local files whose content the synced tree does not have yet, plus the size of the
    /// remote files whose content is not on this disk yet. A rename or a new time alone moves no
    /// content and counts nothing.
    fn bytes_left(f: &LocalFolder) -> u64 {
        if f.sync.state() != FolderState::Active {
            return 0;
        }
        let skip = f.sync.cannot_sync();
        let held = &f.sync.meta().suspicious;
        // Large files held back for the device's conditions wait and move no bytes now, and so
        // do files held back for looking encrypted.
        let rule = f.sync.excluded();
        let left_alone = f.sync.left_alone();
        let new_content = |t: &Tree, other: &Tree| -> u64 {
            let ignored = crate::ignored::ignored_items(t, &rule);
            t.iter()
                .filter(|(id, _)| {
                    !skip.contains_key(id)
                        && !left_alone.contains(id)
                        && !ignored.contains(id)
                        && !held.contains_key(id)
                        && !f.sync.holds_download(id)
                })
                .filter_map(|(id, n)| {
                    let v = n.kind.file()?;
                    let known = other.get(id).and_then(|o| o.kind.file()).map(|o| o.content);
                    (known != Some(v.content)).then_some(v.size)
                })
                .fold(0u64, u64::saturating_add)
        };
        let (local, synced, remote) = (f.sync.local(), f.sync.synced(), f.sync.remote());
        let (_, waiting) = f.sync.deferred();
        let (_, held_up) = f.sync.held_new_uploads();
        let waiting = waiting.saturating_sub(held_up);
        let up = f
            .sync
            .upload_left()
            .unwrap_or_else(|| new_content(local, synced))
            .saturating_add(waiting);
        up.saturating_add(new_content(remote, synced))
    }

    /// The banner of a folder whose rounds keep failing: the full quota, the server's full disk
    /// and a server that needs a newer app have their own (one per account); anything else is
    /// "the server refused", per folder.
    fn folder_error_warning(folder: &FolderId, kind: crate::error::ErrorKind) -> Warning {
        use crate::error::ErrorKind;
        match kind {
            ErrorKind::QuotaFull => Warning::QuotaFull {
                id: "quotaFull".into(),
            },
            ErrorKind::ServerDisk => Warning::ServerDisk {
                id: "serverDisk".into(),
            },
            ErrorKind::UpdateRequired => Warning::UpdateRequired {
                id: "updateRequired".into(),
            },
            _ => Warning::Refused {
                id: format!("refused-{folder}"),
            },
        }
    }

    /// Files of an active folder held back for looking encrypted (ADR 0001, amendment
    /// "suspicious local changes"). A stopped folder asks for them in its warning instead.
    fn held_count(f: &LocalFolder) -> u64 {
        if f.sync.state() == FolderState::Active {
            f.sync.suspicious_files() as u64
        } else {
            0
        }
    }

    /// Everything the window shows.
    pub fn snapshot(&self) -> Snapshot {
        let mut warnings = Vec::new();
        let mut folders = Vec::new();
        let mut pending_files = 0;
        let mut bytes_left = 0u64;
        let mut conflicts = 0u64;
        let mut names = 0u64;
        for (id, f) in &self.folders {
            let meta = f.sync.meta();
            let sums = Self::sums(f);
            pending_files += sums.up + sums.down;
            bytes_left = bytes_left.saturating_add(sums.bytes_left);
            let held = Self::held_count(f);
            // A ring only a newer app reads holds the folder whatever its own state says
            // (`Account::needs_newer_app`); nothing of it is stored, so an update ends it.
            // So does the folder's profile (`Account::profile_hold`, ADR 0003, section 6).
            let for_update = self.account.as_ref().is_some_and(|a| a.needs_newer_app(id));
            let profile_hold = self.account.as_ref().and_then(|a| a.profile_hold(id));
            let held_reason = match (for_update, profile_hold) {
                (true, _) | (false, Some(ProfileHold::Unknown(_))) => Some(StopReasonApi::Unknown),
                (false, Some(ProfileHold::MirrorMismatch | ProfileHold::Changed)) => {
                    Some(StopReasonApi::ProfileMismatch)
                }
                (false, Some(ProfileHold::SecondNotesFolder)) => {
                    Some(StopReasonApi::SecondNotesFolder)
                }
                (false, None) => None,
            };
            folders.push(Folder {
                id: hex_id(id),
                name: meta.name.clone(),
                path: f.path.clone(),
                status: match held_reason {
                    Some(reason) => FolderStatus::Stopped { reason },
                    None => Self::folder_status(f),
                },
                phase: if held_reason.is_some() {
                    FolderPhase::Idle
                } else {
                    Self::folder_phase(f)
                },
                freeze_days: None,
                not_synced_count: (meta.not_synced.len() as u64).saturating_add(held),
                held_count: held,
                bytes: sums.stats.map(|(_, bytes)| bytes),
                file_count: sums.stats.map(|(files, _)| files),
                excluded_count: meta.exclusions.excluded.len() as u64,
                old_git_bytes: sums.old_git_bytes,
            });
            let unseen: Vec<GeneratedEntry> = meta
                .exclusions
                .excluded
                .iter()
                .filter(|e| e.notice)
                .map(|e| generated_entry(&f.sync, &e.place, e.kind))
                .collect();
            if !unseen.is_empty() {
                warnings.push(Warning::GeneratedExcluded {
                    id: format!("generatedExcluded-{id}"),
                    folder_id: hex_id(id),
                    folder_name: meta.name.clone(),
                    entries: unseen,
                });
            }
            if let Some(n) = f.sync.ignore_notice() {
                warnings.push(Warning::IgnoreChanged {
                    id: format!("ignoreChanged-{id}"),
                    folder_id: hex_id(id),
                    folder_name: meta.name.clone(),
                    device: n
                        .device
                        .map(|d| self.device_name_of(&d))
                        .filter(|n| !n.trim().is_empty()),
                    ignored: n.ignored,
                    freed: n.freed,
                    global: n.global,
                });
            }
            if let Some((held, _)) = f.sync.ignore_held() {
                let device = held
                    .device
                    .map(|d| self.device_name_of(&d))
                    .filter(|n| !n.trim().is_empty());
                let device_added = held.device.filter(|_| device.is_some()).and_then(|d| {
                    self.account
                        .as_ref()
                        .and_then(|a| a.device_added_ms(&d))
                        .and_then(|ms| i64::try_from(ms).ok())
                });
                warnings.push(Warning::IgnoreHeld {
                    id: format!("ignoreHeld-{id}"),
                    folder_id: hex_id(id),
                    folder_name: meta.name.clone(),
                    device,
                    device_added,
                    count: held.files,
                    everything: held.everything,
                });
            }
            let scopes = f.sync.locked_scopes(self.now());
            if !scopes.is_empty() {
                warnings.push(Warning::ScopeLocked {
                    id: format!("scopeLocked-{id}"),
                    folder_id: hex_id(id),
                    folder_name: meta.name.clone(),
                    scopes,
                });
            }
            if !meta.exclusions.open.is_empty() {
                warnings.push(Warning::Generated {
                    id: format!("generated-{id}"),
                    folder_id: hex_id(id),
                    folder_name: meta.name.clone(),
                    entries: meta
                        .exclusions
                        .open
                        .iter()
                        .map(|o| generated_entry(&f.sync, &o.place, o.kind))
                        .collect(),
                });
            }
            match f.sync.state() {
                FolderState::Stopped(StopReason::MarkerMissing) => {
                    warnings.push(Warning::MissingFolder {
                        id: format!("missing-{id}"),
                        folder_id: hex_id(id),
                        folder_name: meta.name.clone(),
                    })
                }
                FolderState::Stopped(StopReason::OlderState) => {
                    warnings.push(Warning::OlderState {
                        id: format!("older-{id}"),
                        folder_id: hex_id(id),
                        folder_name: meta.name.clone(),
                    })
                }
                FolderState::Stopped(StopReason::TreeLimit) => warnings.push(Warning::TreeLimit {
                    id: format!("treeLimit-{id}"),
                    folder_id: hex_id(id),
                    folder_name: meta.name.clone(),
                }),
                FolderState::Stopped(StopReason::Suspicious) => {
                    warnings.push(Warning::SuspiciousChanges {
                        id: format!("suspicious-{id}-{}", meta.suspicious_revision),
                        folder_id: hex_id(id),
                        folder_name: meta.name.clone(),
                        count: f.sync.suspicious_files() as u64,
                    })
                }
                FolderState::Stopped(StopReason::RemovedHeads) => {
                    let mut devices: Vec<String> = meta
                        .removed_heads
                        .iter()
                        .map(|h| self.device_name_of(&h.device))
                        .collect();
                    devices.sort();
                    devices.dedup();
                    warnings.push(Warning::RemovedHeads {
                        id: format!("removedHeads-{id}"),
                        folder_id: hex_id(id),
                        folder_name: meta.name.clone(),
                        devices,
                        count: meta.removed_heads.len() as u64,
                    })
                }
                _ => {}
            }
            if let (true, Some(kind)) = (f.failed_rounds >= FAILED_ROUNDS_SHOWN, f.last_error) {
                let warning = Self::folder_error_warning(id, kind);
                if !warnings
                    .iter()
                    .any(|w| warning_id(w) == warning_id(&warning))
                {
                    warnings.push(warning);
                }
            }
            if !meta.held.is_empty() {
                let sample = meta
                    .held
                    .iter()
                    .take(3)
                    .filter_map(|i| f.sync.synced().get(i).map(|n| n.name.clone()))
                    .collect();
                warnings.push(Warning::MassDelete {
                    id: format!("massDelete-{id}"),
                    folder_id: hex_id(id),
                    folder_name: meta.name.clone(),
                    count: meta.held.len() as u64,
                    sample,
                });
            }
            let incoming = f.sync.incoming_held_files() as u64;
            if incoming > 0 {
                let synced = f.sync.synced();
                let sample = meta
                    .incoming_held
                    .iter()
                    .filter_map(|i| synced.get(i).filter(|n| !n.is_dir()))
                    .take(3)
                    .map(|n| n.name.clone())
                    .collect();
                // Named only when one device wrote every commit the deletes came with, with the
                // day the verified log added it, which a renamed device cannot change (L5).
                let writer = match meta.incoming_devices.iter().collect::<Vec<_>>()[..] {
                    [one] => Some(*one),
                    _ => None,
                };
                let device = writer
                    .map(|d| self.device_name_of(&d))
                    .filter(|n| !n.trim().is_empty());
                let device_added = writer.filter(|_| device.is_some()).and_then(|d| {
                    self.account
                        .as_ref()
                        .and_then(|a| a.device_added_ms(&d))
                        .and_then(|ms| i64::try_from(ms).ok())
                });
                warnings.push(Warning::IncomingDelete {
                    id: format!("incomingDelete-{id}"),
                    folder_id: hex_id(id),
                    folder_name: meta.name.clone(),
                    device,
                    device_added,
                    count: incoming,
                    sample,
                });
            }
            if Self::refuse_stopped(f).is_ok() {
                // Copies, not groups: the number says how many files the answer is about.
                conflicts += copies_in(&Self::conflict_groups(f));
            }
            names += self.name_issue_items(id, f).len() as u64;
        }
        for (id, u) in &self.unopened {
            folders.push(Folder {
                id: hex_id(id),
                name: u.name.clone(),
                path: u.path.clone(),
                status: FolderStatus::Stopped { reason: u.reason },
                phase: FolderPhase::Idle,
                freeze_days: None,
                not_synced_count: 0,
                held_count: 0,
                bytes: None,
                file_count: None,
                excluded_count: 0,
                old_git_bytes: 0,
            });
        }
        let needed: u64 = self
            .folders
            .values()
            .flat_map(|f| f.disk_full.values())
            .fold(0u64, |sum, size| sum.saturating_add(*size));
        if self.folders.values().any(|f| !f.disk_full.is_empty()) {
            warnings.push(Warning::DiskFull {
                id: "diskFull".into(),
                needed,
            });
        }
        warnings.extend(self.suspect_warnings());
        if self.pin_mismatch {
            warnings.push(Warning::ServerIdentity {
                id: "serverIdentity".into(),
                has_other_device: self.account.as_ref().is_some_and(|a| {
                    a.state().current_devices().filter(|d| !d.recovery).count() > 1
                }),
            });
        }
        let update = Warning::UpdateRequired {
            id: "updateRequired".into(),
        };
        if self.outdated_since.is_some()
            && !warnings
                .iter()
                .any(|w| warning_id(w) == warning_id(&update))
        {
            warnings.push(update);
        }
        if let (Some(report), Some(_)) = (&self.persisted.removal_report, &self.account) {
            warnings.push(Warning::RemovalReported {
                id: "removalReported".into(),
                since: report.first_ms,
            });
        }
        if let (Some(by), None) = (&self.persisted.removed_by, &self.account) {
            warnings.push(Warning::Removed {
                id: "removed".into(),
                by: by.clone(),
            });
        }
        if self.recovery_pending && self.account.is_none() {
            warnings.push(Warning::RecoveryPending {
                id: "recoveryPending".into(),
            });
        }
        // Folder data the join after this device's recovery could not read (follow-up review
        // LOW 2).
        if let Some(account) = &self.account {
            let folders: Vec<String> = account
                .unreadable_folders()
                .into_iter()
                .map(|f| f.name)
                .collect();
            let folder_list = account.folder_list_unreadable();
            if !folders.is_empty() || folder_list {
                warnings.push(Warning::FoldersUnreadable {
                    id: "foldersUnreadable".into(),
                    folders,
                    folder_list,
                });
            }
        }
        // Folders whose key ring only a newer app reads (`Account::needs_newer_app`).
        if let Some(account) = &self.account {
            let folders: Vec<String> = account
                .folders_needing_update()
                .into_iter()
                .map(|f| f.name)
                .collect();
            if !folders.is_empty() {
                warnings.push(Warning::FoldersNeedUpdate {
                    id: "foldersNeedUpdate".into(),
                    folders,
                });
            }
        }
        // No code would work for this account (security review "recovery" L1).
        if self
            .account
            .as_ref()
            .is_some_and(|a| !a.setup_pending() && !a.state().current_devices().any(|d| d.recovery))
        {
            warnings.push(Warning::NoRecoveryCode {
                id: "noRecoveryCode".into(),
            });
        } else if let Some(reason) = self.renew_key_reason() {
            warnings.push(Warning::RenewKey {
                id: "renewKey".into(),
                reason,
            });
        }
        if conflicts > 0 {
            warnings.push(Warning::Conflicts {
                id: "conflicts".into(),
                count: conflicts,
            });
        }
        if names > 0 {
            warnings.push(Warning::Names {
                id: "names".into(),
                count: names,
            });
        }
        warnings.retain(|w| !dismissible(w) || !self.persisted.dismissed.contains(&warning_id(w)));
        let remote_folders = self
            .account
            .as_ref()
            .map(|a| {
                a.folders()
                    .into_iter()
                    // A folder of this device that did not open at start shows as its row, and
                    // is not offered to join ([`Self::joinable_folder`] refuses it).
                    .filter(|f| !self.listed_here(f.folder))
                    .map(|f| RemoteFolder {
                        id: hex_id(&f.folder),
                        name: f.name,
                        size: 0,
                    })
                    .collect()
            })
            .unwrap_or_default();
        let (waiting_metered, waiting_reason) = self.held_transfers();
        Snapshot {
            setup: match &self.account {
                None => SetupState::Needed,
                Some(_)
                    if self.persisted.first_folder_pending && self.persisted.folders.is_empty() =>
                {
                    SetupState::Folder
                }
                Some(_) => SetupState::Done,
            },
            sync: SyncSummary {
                connection: self.connection,
                pause: self.persisted.paused_until.map(|until| Pause { until }),
                pending_files,
                bytes_left,
                last_sync: self.last_sync,
                last_file: self.last_file.clone(),
                waiting_metered,
                waiting_reason,
                waiting_budget: 0,
            },
            folders,
            activity: self.activity.iter().cloned().collect(),
            warnings,
            notices: self.notices.clone(),
            storage: self.storage,
            account: self.account.as_ref().map(|a| AccountInfo {
                host: self
                    .persisted
                    .server_url
                    .as_deref()
                    .and_then(url_host)
                    .unwrap_or_default(),
                // The server's word once its storage report was read, else the default.
                retention_days: match &self.usage {
                    UsageState::Report(report) => report.retention_days,
                    _ => 30,
                },
                has_other_devices: a.state().current_devices().filter(|d| !d.recovery).count() > 1,
            }),
            remote_folders,
            deleted_folders: self
                .persisted
                .deleted_folders
                .iter()
                .filter_map(|(id, name, at)| {
                    let left = self.deleted_days_left(id, *at, self.now());
                    (left > 0).then(|| DeletedFolder {
                        id: hex_id(id),
                        name: name.clone(),
                        days_left: u32::try_from(left).unwrap_or(0),
                    })
                })
                .collect(),
            env: Environment {
                camera: self.settings.camera,
            },
        }
    }

    // -- Setup ------------------------------------------------------------------------------

    /// Checks an invite link (`checkInvite`): the host in its ASCII form and whether the link
    /// pins a key, so the window can warn before anything is sent (N3).
    pub fn check_invite(&mut self, link: &str) -> ApiResult<InviteCheck, InviteError> {
        match crate::links::parse_invite(link) {
            Ok(invite) => match url_host(invite.server_url.as_str()) {
                Some(host) => ApiResult::Ok(InviteCheck {
                    punycode: has_punycode(&host),
                    pinned: invite.pin.is_some(),
                    host,
                }),
                None => ApiResult::Err(InviteError::NotALink),
            },
            Err(crate::links::LinkError::Insecure) => ApiResult::Err(InviteError::Insecure),
            Err(_) => ApiResult::Err(InviteError::NotALink),
        }
    }

    /// Starts a new account (`beginAccount`): makes the recovery code; nothing is sent yet.
    pub fn begin_account(
        &mut self,
        link: &str,
        device_name: &str,
    ) -> Result<ApiResult<RecoveryCodeView, BeginError>, SyncError> {
        self.drop_unsent_choice();
        if self.account.is_some() {
            return Err(SyncError::Invalid(
                "this device already belongs to an account",
            ));
        }
        if let Some(e) = name_error(device_name) {
            return Ok(ApiResult::Err(match e {
                NameError::Blank => BeginError::Blank,
                NameError::EdgeWhitespace => BeginError::EdgeWhitespace,
            }));
        }
        let invite = match crate::links::parse_invite(link) {
            Ok(invite) => invite,
            Err(crate::links::LinkError::Insecure) => {
                return Ok(ApiResult::Err(BeginError::Insecure))
            }
            Err(_) => return Ok(ApiResult::Err(BeginError::NotALink)),
        };
        let url = invite.server_url.to_string();
        let account = AccountId::from_bytes(random_id(&mut *self.ports.entropy)?);
        // The sheet names the server ID, so it is learnt now, before the code is shown: the
        // challenge answers for any account and writes nothing on the server.
        let mut config = ServerConfig::new(&url, invite.pin)?;
        config.server = invite.server;
        let mut server = match (self.ports.server)(&config, None) {
            Ok(s) => s,
            Err(NetError::Tls(_)) | Err(NetError::PinMismatch) => {
                return Ok(ApiResult::Err(BeginError::Insecure))
            }
            Err(_) => return Ok(ApiResult::Err(BeginError::Unreachable)),
        };
        let probe = DeviceId::from_bytes(random_id(&mut *self.ports.entropy)?);
        let server_id = match server.challenge(&account, &probe) {
            Ok(c) => c.server,
            Err(NetError::Tls(_)) | Err(NetError::PinMismatch) => {
                return Ok(ApiResult::Err(BeginError::Insecure))
            }
            Err(_) => return Ok(ApiResult::Err(BeginError::Unreachable)),
        };
        if invite.server.is_some_and(|s| s != server_id) {
            return Ok(ApiResult::Err(BeginError::Insecure));
        }
        let code = RecoveryCode::generate(&mut DynEntropy(&mut *self.ports.entropy))?;
        let check_group = pick_check_group(&mut *self.ports.entropy)?;
        let groups = group(&code.reveal(), 4);
        // Entry 1 is made now, so the sheet can name its hash (N1); the recovery device it
        // lists is derived from the code alone. Nothing reaches the server before the group
        // check (ux-concept 4.2.1).
        let device = DeviceId::from_bytes(random_id(&mut *self.ports.entropy)?);
        let recovery_identity = code
            .identity()
            .map_err(|_| SyncError::Invalid("recovery identity"))?;
        let recovery_id = code
            .device_id()
            .map_err(|_| SyncError::Invalid("recovery identity"))?;
        let now = u64::try_from(self.now()).unwrap_or(0);
        let genesis = Genesis::new(
            &mut *self.ports.entropy,
            now,
            account,
            device,
            Some((&recovery_identity, recovery_id)),
        )?;
        let sheet = sheet_view(&url, server_id, account, genesis.hash()?, invite.pin, &code)?;
        self.pending = Some(PendingAccount {
            url,
            invite: invite.token,
            pin: invite.pin,
            server: server_id,
            genesis,
            name: device_name.to_owned(),
            code,
            check_group,
        });
        Ok(ApiResult::Ok(RecoveryCodeView {
            groups,
            check_group,
            sheet,
        }))
    }

    /// Checks the typed group of the recovery code (`confirmRecoveryGroup`): creates the account
    /// of a new setup, or, for a renewed code, makes the new code the account's only one.
    ///
    /// A new account is made in two steps (finding E2E-1): the invite is redeemed without a
    /// session, then this device signs in with its new identity for the first epoch and the
    /// device names. Should the second step fail, the account is stored already and the setup
    /// is carried on by calling this again or by the next tick, also after a restart; a failure
    /// before the server took the invite keeps the code, so the same group can be confirmed
    /// again.
    pub fn confirm_recovery_group(&mut self, typed: &str) -> Result<bool, SyncError> {
        if self.pending.is_none() && self.account.as_ref().is_some_and(Account::setup_pending) {
            self.finish_account_setup()?;
            return Ok(true);
        }
        let Some(pending) = &self.pending else {
            return self.confirm_renewal(typed);
        };
        if !group_matches(&pending.code, pending.check_group, typed) {
            return Ok(false);
        }
        let Some(pending) = self.pending.take() else {
            return Ok(false);
        };
        let mut config = ServerConfig::new(&pending.url, pending.pin)?;
        config.server = Some(pending.server);
        let created = (self.ports.server)(&config, None)
            .map_err(SyncError::from)
            .and_then(|mut server| {
                Account::create_from(
                    server.as_mut(),
                    &mut *self.ports.keychain,
                    &mut *self.ports.store,
                    pending.invite.clone(),
                    &pending.genesis,
                    &pending.name,
                )
            });
        let account = match created {
            Ok(account) => account,
            Err(e) => {
                // Nothing is stored; the server repeats a creation that went through as the same
                // success, so a confirmation after a lost answer carries on.
                self.pending = Some(pending);
                return Err(e);
            }
        };
        if account.server_id() != Some(pending.server) {
            // Another server than the one the code was made for: nothing of it may stay.
            drop(account);
            let _ = crate::account::forget(&mut *self.ports.store, &mut *self.ports.keychain);
            return Err(SyncError::Net(NetError::Protocol(
                "the server ID changed".into(),
            )));
        }
        // The account exists on the server now, so nothing may fail before it is kept: without
        // the recovery device only the note of the sheet is missing (one reminder too many).
        self.persisted.sheet_v4 = pending.code.device_id().ok().map(|recovery| IssuedCode {
            account: *account.id(),
            recovery,
        });
        self.account = Some(account);
        self.persisted.server_url = Some(pending.url);
        self.persisted.pin = pending.pin;
        self.hold_recovery_tag(&pending.code);
        // The setup goes on with its last step, the first folder (ux-concept 4.2 step 3).
        self.persisted.first_folder_pending = self.persisted.folders.is_empty();
        self.save()?;
        self.connect()?;
        self.finish_account_setup()?;
        Ok(true)
    }

    /// The second step of a new account ([`Account::finish_setup`]) with this device's session.
    fn finish_account_setup(&mut self) -> Result<(), SyncError> {
        let now = u64::try_from(self.now()).unwrap_or(0);
        let (Some(account), Some(server)) = (self.account.as_mut(), self.server.as_mut()) else {
            return Err(SyncError::NotSetUp("no account"));
        };
        account.finish_setup(
            server.as_mut(),
            &mut *self.ports.keychain,
            &mut *self.ports.store,
            &mut *self.ports.entropy,
            now,
        )
    }

    /// The group check of a renewed code (ux-concept 10.3). The person may have saved the code
    /// already, so a failure keeps it and the same group can be confirmed again.
    fn confirm_renewal(&mut self, typed: &str) -> Result<bool, SyncError> {
        let Some(renewal) = &self.renewal else {
            return Ok(false);
        };
        if !group_matches(&renewal.code, renewal.check_group, typed) {
            return Ok(false);
        }
        let Some(renewal) = self.renewal.take() else {
            return Ok(false);
        };
        if renewal.added {
            self.persisted.unconfirmed_code = None;
            // A failed write costs one question too many after a restart, not the confirmation.
            let _ = self.save();
            return Ok(true);
        }
        if let Err(e) = self.take_renewed_code(&renewal) {
            self.renewal = Some(renewal);
            return Err(e);
        }
        Ok(true)
    }

    /// Makes the renewed code the account's only one. Repeating it after a failure carries on
    /// where the last try stopped.
    fn take_renewed_code(&mut self, renewal: &Renewal) -> Result<(), SyncError> {
        let (Some(account), Some(server)) = (self.account.as_mut(), self.server.as_mut()) else {
            return Err(SyncError::NotSetUp("no account"));
        };
        // Shows whether an earlier try reached the log although its answer was lost.
        account.refresh(
            server.as_mut(),
            &mut *self.ports.keychain,
            &mut *self.ports.store,
        )?;
        let recovery_identity = renewal
            .code
            .identity()
            .map_err(|_| SyncError::Invalid("recovery identity"))?;
        let recovery_id = renewal
            .code
            .device_id()
            .map_err(|_| SyncError::Invalid("recovery identity"))?;
        let old: Vec<DeviceId> = account
            .state()
            .current_devices()
            .filter(|d| d.recovery && d.id != recovery_id)
            .map(|d| d.id)
            .collect();
        let now = u64::try_from(self.ports.clock.now_ms()).unwrap_or(0);
        // The new code first: should the removal fail after this, both codes work, never none.
        let added = account
            .state()
            .current_devices()
            .any(|d| d.recovery && d.id == recovery_id);
        if !added {
            account.add_recovery_device(
                server.as_mut(),
                &mut *self.ports.store,
                LogDevice::of(&recovery_identity, account.id(), recovery_id, true),
                now,
                &mut *self.ports.entropy,
            )?;
        }
        self.persisted.unconfirmed_code = None;
        self.persisted.outdated_code = None;
        if renewal.outdated {
            self.persisted.outdated_code = self.newest_code();
        }
        self.note_new_code(&renewal.code, recovery_id);
        if !old.is_empty() {
            self.remove_with_barriers(&old)?;
        }
        Ok(())
    }

    /// Notes that `code`, whose recovery device is `recovery`, came with a version 4 sheet and
    /// that the server needs its tag. The code is in the log already, so a failed write is not
    /// the caller's error: it costs at most one reminder of an old sheet too many, and the tag
    /// is written with the next save.
    fn note_new_code(&mut self, code: &RecoveryCode, recovery: DeviceId) {
        let Some(account) = self.account.as_ref() else {
            return;
        };
        self.persisted.sheet_v4 = Some(IssuedCode {
            account: *account.id(),
            recovery,
        });
        self.hold_recovery_tag(code);
        let _ = self.save();
    }

    /// Keeps the sheet tag of `code` until the server has it. A server this device pins gets
    /// none: a recovery with the address and the code knows no pin, so it could never check the
    /// tag, and without one the window asks for the sheet's link right away.
    fn hold_recovery_tag(&mut self, code: &RecoveryCode) {
        self.persisted.recovery_tag = self.recovery_tag(code);
        self.tag_next_ms = 0;
    }

    /// The tag of [`Self::hold_recovery_tag`]. None where any part of it is missing: the code's
    /// sheet works without it.
    fn recovery_tag(&self, code: &RecoveryCode) -> Option<PendingTag> {
        if self.persisted.pin.is_some() {
            return None;
        }
        let account = self.account.as_ref()?;
        let url = self.persisted.server_url.as_deref()?;
        let url = hangar_drive_crypto::pairing::parse_server_url(url).ok()?;
        let tag = code
            .sheet_tag(
                account.id(),
                account.state().hash_at(1)?,
                &account.server_id()?,
                &url,
                None,
            )
            .ok()?;
        Some(PendingTag {
            account: *account.id(),
            put: RecoveryTagPut {
                device: code.device_id().ok()?,
                tag: RecoveryTag::from_bytes(tag),
            },
        })
    }

    /// Sends a waiting recovery tag when it is due. Only the loop does this, with one attempt
    /// and never as an error: neither the setup nor the sync may wait for it or fail with it.
    fn upload_recovery_tag(&mut self) {
        let Some(waiting) = self.persisted.recovery_tag.clone() else {
            return;
        };
        let now = self.now();
        let busy = self.recovering.is_some() || self.recovery_pending || self.pending.is_some();
        // A clock set back after an attempt must not postpone the next one by the jump.
        let later =
            now < self.tag_next_ms && self.tag_next_ms.saturating_sub(now) <= TAG_REFUSED_MS;
        if later || busy || self.connection != Connection::Online {
            return;
        }
        let (Some(account), Some(server)) = (self.account.as_ref(), self.server.as_mut()) else {
            return;
        };
        if account.setup_pending() {
            return;
        }
        // A code replaced meanwhile needs no tag any more.
        let current = waiting.account == *account.id()
            && account
                .state()
                .device(&waiting.put.device)
                .is_some_and(|d| d.recovery && d.is_current());
        let done = !current
            || match server.put_recovery_tag(&waiting.put) {
                Ok(true) => true,
                Ok(false) => {
                    self.tag_next_ms = now.saturating_add(TAG_REFUSED_MS);
                    false
                }
                // No honest server answers this: it takes a tag only from the device that issued
                // the code, which is this one, and a code has one tag (it is dropped here when
                // the address changes). So it is no success, and it needs no hint of its own: the
                // tag stays and the server is asked again as rarely as an older one.
                Err(e) if e.code() == Some(ErrorCode::AlreadyExists) => {
                    self.tag_next_ms = now.saturating_add(TAG_REFUSED_MS);
                    false
                }
                // A waiting command goes first; the next pass sends the tag.
                Err(NetError::Interrupted) => {
                    self.more_work = true;
                    false
                }
                Err(_) => {
                    self.tag_next_ms = now.saturating_add(TAG_RETRY_MS);
                    false
                }
            };
        if done {
            self.persisted.recovery_tag = None;
            // Should this write fail, the same tag is sent once more after a restart, which the
            // server takes as the same success.
            let _ = self.save();
        }
    }

    /// Whether the window reminds the person of the recovery sheet (`getRecoveryReminder`,
    /// [`crate::reminder`]), with the shell's time of the last "I still have it".
    pub fn recovery_reminder(&self, last_reminded_ms: Option<i64>) -> RecoveryReminder {
        crate::reminder::recovery_reminder(self.sheet_facts(), last_reminded_ms, self.now())
    }

    /// The newest current recovery code of the verified log.
    fn newest_code(&self) -> Option<IssuedCode> {
        let account = self.account.as_ref()?;
        let recovery = account
            .state()
            .current_devices()
            .filter(|d| d.recovery)
            .max_by_key(|d| d.added_at)?
            .id;
        Some(IssuedCode {
            account: *account.id(),
            recovery,
        })
    }

    /// Why the person should make a new code ([`Warning::RenewKey`]). The notes count only for
    /// the log's newest code: a newer one, from any device, settles both. A code nobody saved
    /// goes first, since nothing would recover the account.
    fn renew_key_reason(&self) -> Option<RenewKeyReason> {
        let newest = self.newest_code()?;
        // Also while the window still asks for it: the engine cannot tell when a reload or an end
        // of the window took that step off the screen.
        if self.persisted.unconfirmed_code == Some(newest) {
            Some(RenewKeyReason::NotSaved)
        } else if self.persisted.outdated_code == Some(newest) {
            Some(RenewKeyReason::ServerChanged)
        } else {
            None
        }
    }

    /// Takes the server address and pin the device connects with from now on; the caller saves.
    /// Another address or pin outdates the account's code, and a tag still waiting for the old
    /// address is not sent any more; the same ones change nothing.
    fn take_server(&mut self, url: &str, pin: Option<[u8; 32]>) {
        // Compared as the tag binds them, so another spelling of one address is no change.
        let parsed = |url: &str| hangar_drive_crypto::pairing::parse_server_url(url).ok();
        let same_url =
            self.persisted.server_url.as_deref().is_some_and(|old| {
                old == url || (parsed(old).is_some() && parsed(old) == parsed(url))
            });
        if !same_url || self.persisted.pin != pin {
            self.persisted.recovery_tag = None;
            self.persisted.outdated_code = self.newest_code();
            if let Some(renewal) = self.renewal.as_mut() {
                renewal.outdated = true;
            }
        }
        self.persisted.server_url = Some(url.to_owned());
        self.persisted.pin = pin;
    }

    /// What the rule of [`crate::reminder`] reads: the newest recovery device of the verified
    /// log, who issued it, and when this device joined. None without an account, during its
    /// setup or a recovery, and without a recovery code.
    fn sheet_facts(&self) -> Option<crate::reminder::SheetFacts> {
        use crate::reminder::{SheetFacts, SheetKnown};
        let account = self.account.as_ref()?;
        if account.setup_pending() || self.recovering.is_some() || self.recovery_pending {
            return None;
        }
        let code = account
            .state()
            .current_devices()
            .filter(|d| d.recovery)
            .max_by_key(|d| d.added_at)?;
        let noted = self
            .persisted
            .sheet_v4
            .is_some_and(|issued| issued.account == *account.id() && issued.recovery == code.id);
        let sheet = if noted {
            SheetKnown::Current
        } else if account.device_added_by(&code.id) == Some(*account.device()) {
            SheetKnown::Old
        } else {
            SheetKnown::Unknown
        };
        let ms = |device: &DeviceId| {
            account
                .device_added_ms(device)
                .and_then(|ms| i64::try_from(ms).ok())
        };
        Some(SheetFacts {
            sheet,
            code_created_ms: ms(&code.id)?,
            joined_ms: ms(account.device())?,
        })
    }

    /// A new recovery code for this account (`renewRecoveryCode`, ux-concept 10.3). Nothing
    /// changes until the person types the check group back ([`Self::confirm_recovery_group`]);
    /// the old code stays valid until then.
    pub fn renew_recovery_code(&mut self) -> Result<RecoveryCodeView, SyncError> {
        let choosing = self
            .recovering
            .as_ref()
            .is_some_and(|r| r.before_join.is_some());
        if self.pending.is_some() || choosing {
            return Err(SyncError::Invalid("the setup is not finished"));
        }
        let url = self
            .persisted
            .server_url
            .clone()
            .ok_or(SyncError::NotSetUp("no server"))?;
        let account = self
            .account
            .as_ref()
            .ok_or(SyncError::NotSetUp("no account"))?;
        let code = RecoveryCode::generate(&mut DynEntropy(&mut *self.ports.entropy))?;
        let sheet = self.own_sheet(account, &url, &code)?;
        let check_group = pick_check_group(&mut *self.ports.entropy)?;
        let groups = group(&code.reveal(), 4);
        // A recovery that joined but stopped before its new code ends here: this code replaces
        // it (security review "recovery" L1).
        self.recovering = None;
        self.renewal = Some(Renewal {
            code,
            check_group,
            added: false,
            outdated: false,
        });
        Ok(RecoveryCodeView {
            groups,
            check_group,
            sheet,
        })
    }

    /// The sheet of `code` for this device's account: its server, genesis anchor and the pin it
    /// trusts.
    fn own_sheet(
        &self,
        account: &Account,
        url: &str,
        code: &RecoveryCode,
    ) -> Result<RecoverySheetView, SyncError> {
        let server_id = account
            .server_id()
            .ok_or(SyncError::NotSetUp("the server ID is not known yet"))?;
        let genesis = account
            .state()
            .hash_at(1)
            .copied()
            .ok_or(SyncError::NotSetUp("the account log is empty"))?;
        sheet_view(
            url,
            server_id,
            *account.id(),
            genesis,
            self.persisted.pin,
            code,
        )
    }

    /// Account recovery with the recovery sheet (`recoverAccount`, open point A): `sheet` is
    /// the sheet's link `hangar-drive://recover#...` (the app builds it from the printed fields
    /// or a scan), `code` the typed code. The recovery session reads and checks the account's
    /// log (`crate::recovery::prepare`) and nothing is written yet; `recovery_devices` lists the
    /// devices, and `finish_recovery_cleanup` adds this installation, removes the chosen
    /// devices and the used recovery device and rotates in one append, then joins.
    ///
    /// With an earlier attempt of this account pending ([`PendingRecovery`]), its new device
    /// tries to join first; when that works the recovery goes on at `finish_recovery_cleanup`
    /// without a second append. Otherwise the recovery device's verified log tells: while it
    /// still lists the recovery device, the earlier append did not go through, the earlier
    /// attempt is dropped and this one starts afresh with the same code.
    pub fn recover_account(
        &mut self,
        sheet: &str,
        code: &str,
        device_name: &str,
    ) -> Result<ApiResult<(), RecoverError>, SyncError> {
        self.drop_unsent_choice();
        if let Some(refused) = self.recovery_refused(device_name)? {
            return Ok(ApiResult::Err(refused));
        }
        let sheet = match crate::links::parse_recovery_link(sheet) {
            Ok(s) => s,
            Err(crate::links::LinkError::Insecure) => {
                return Ok(ApiResult::Err(RecoverError::Insecure))
            }
            Err(_) => return Ok(ApiResult::Err(RecoverError::Unknown)),
        };
        let code = match typed_recovery_code(code) {
            Ok(code) => code,
            Err(e) => return Ok(ApiResult::Err(e)),
        };
        self.recover_with_sheet(sheet, code, device_name)
    }

    /// Account recovery with the server address and the code alone (`recoverWithKey`, ADR 0001,
    /// amendment 2026-12-15), for a person who lost every device and has no link of the sheet.
    ///
    /// The server names the account of the code's recovery device; neither the code nor a secret
    /// of it is sent. Its answer is trusted only as far as the code proves it: the tag covers
    /// the account, its genesis anchor, the server and the address **as typed here**. A version
    /// 2 code goes no further without it; for a version 1 code, made before servers kept tags,
    /// the recovery goes on and [`KeyRecovery::verified`] is false. From there on it is
    /// [`Self::recover_account`].
    pub fn recover_with_key(
        &mut self,
        server_address: &str,
        code: &str,
        device_name: &str,
    ) -> Result<ApiResult<KeyRecovery, RecoverError>, SyncError> {
        self.drop_unsent_choice();
        if let Some(refused) = self.recovery_refused(device_name)? {
            return Ok(ApiResult::Err(refused));
        }
        let url = match typed_server_address(server_address) {
            Ok(url) => url,
            Err(e) => return Ok(ApiResult::Err(e)),
        };
        let code = match typed_recovery_code(code) {
            Ok(code) => code,
            Err(e) => return Ok(ApiResult::Err(e)),
        };
        let device = RecoveryFindRequest {
            device: code
                .device_id()
                .map_err(|_| SyncError::Invalid("recovery identity"))?,
            key: code
                .identity()
                .map_err(|_| SyncError::Invalid("recovery identity"))?
                .public_keys()
                .sign,
        };
        let config = ServerConfig::new(url.as_str(), None)?;
        let found = match (self.ports.server)(&config, None)
            .and_then(|mut server| server.find_recovery(&device))
        {
            Ok(RecoveryLookup::Found(found)) => found,
            Ok(RecoveryLookup::Unknown) => return Ok(ApiResult::Err(RecoverError::Unknown)),
            Ok(RecoveryLookup::Unsupported) => {
                return Ok(ApiResult::Err(RecoverError::ServerTooOld))
            }
            // Only the sheet carries the pin such a server is trusted with.
            Err(NetError::Tls(_) | NetError::PinMismatch) => {
                return Ok(ApiResult::Err(RecoverError::NeedsFile))
            }
            // Nothing here says anything about the code: no server, a busy one, or a page that
            // is no Hangar Drive server.
            Err(_) => return Ok(ApiResult::Err(RecoverError::Unreachable)),
        };
        // The sheet the code makes itself for what the server says; the server's tag fits when it
        // is this sheet's.
        let sheet = crate::links::VersionedSheet::new(
            url,
            found.server,
            found.account,
            found.genesis,
            None,
            &code,
        )
        .map_err(|_| SyncError::Invalid("recovery anchor tag"))?;
        let verified = found
            .tag
            .is_some_and(|tag| *tag.as_bytes() == sheet.sheet().anchor_tag);
        // A version 1 code was never promised a tag: one that does not fit says no more than a
        // missing one, and whoever stored it must not take the code out of use.
        if !verified && code.version().needs_tag() {
            return Ok(ApiResult::Err(match found.tag {
                Some(_) => RecoverError::WrongSheet,
                None => RecoverError::NeedsFile,
            }));
        }
        Ok(match self.recover_with_sheet(sheet, code, device_name)? {
            ApiResult::Ok(()) => ApiResult::Ok(KeyRecovery { verified }),
            ApiResult::Err(e) => ApiResult::Err(e),
        })
    }

    /// Drops a recovery whose devices the person has not chosen yet, at the start of every other
    /// way into an account: stepping back in the window leaves it here, and it must not be
    /// finished at an address the person declined (security review M1). Nothing of it was sent.
    /// One that was sent has no choice any more and stays.
    fn drop_unsent_choice(&mut self) {
        if self
            .recovering
            .as_ref()
            .is_some_and(|r| r.before_join.is_some())
        {
            self.recovering = None;
        }
    }

    /// What refuses a recovery before anything else is read: this device has an account
    /// already, or the new device's name does not fit.
    fn recovery_refused(&self, device_name: &str) -> Result<Option<RecoverError>, SyncError> {
        if self.account.is_some() {
            return Err(SyncError::Invalid(
                "this device already belongs to an account",
            ));
        }
        Ok(name_error(device_name).map(|e| match e {
            NameError::Blank => RecoverError::Blank,
            NameError::EdgeWhitespace => RecoverError::EdgeWhitespace,
        }))
    }

    /// The recovery both ways share: `sheet` from its link or from the server's answer.
    fn recover_with_sheet(
        &mut self,
        sheet: crate::links::VersionedSheet,
        code: RecoveryCode,
        device_name: &str,
    ) -> Result<ApiResult<(), RecoverError>, SyncError> {
        // A sheet the code was not made for is refused before this device signs in anywhere: a
        // link can come from anyone (security review "recovery link as phishing"), and so can a
        // server's answer. A version 4 sheet binds the server address, server ID and pin as
        // well, so a link to a mirror or with a foreign pin is refused here too. Only the
        // checked fields are read below.
        let Ok(sheet_version) = sheet.verify(&code) else {
            return Ok(ApiResult::Err(RecoverError::WrongSheet));
        };
        let fields = sheet.sheet();
        let url = fields.server_url.to_string();
        let pending = self.load_pending()?.map(|(marker, _)| marker);
        let mut resume_error = None;
        if let Some(marker) = &pending {
            if marker.account != fields.account {
                return Err(SyncError::Invalid(
                    "a recovery of another account is not finished",
                ));
            }
            // Another first entry is another account under the same ID; nothing is finished or
            // given up for it (security review N2).
            if marker.genesis != fields.genesis {
                return Ok(ApiResult::Err(RecoverError::WrongSheet));
            }
            match self.resume_recovery() {
                Ok(_) => {
                    self.recovering = Some(Recovering {
                        // The server the append went to, not the one typed now: the new code's
                        // sheet names it.
                        url: marker.server_url.clone(),
                        sheet_version,
                        before_join: None,
                    });
                    return Ok(ApiResult::Ok(()));
                }
                Err(e) => resume_error = Some(e),
            }
        }
        let recovery_identity = code
            .identity()
            .map_err(|_| SyncError::Invalid("recovery identity"))?;
        let recovery_id = code
            .device_id()
            .map_err(|_| SyncError::Invalid("recovery identity"))?;
        let mut config = ServerConfig::new(&url, fields.pin)?;
        config.server = Some(fields.server);
        let net = |e: &NetError| match e {
            NetError::Tls(_) | NetError::PinMismatch => RecoverError::Insecure,
            NetError::Server(_) => RecoverError::Unknown,
            NetError::Protocol(_) => RecoverError::Unknown,
            _ => RecoverError::Unreachable,
        };
        let session = SessionIdentity {
            account: fields.account,
            device: recovery_id,
            prover: prover(recovery_identity),
        };
        let mut recovery_server = match (self.ports.server)(&config, Some(session)) {
            Ok(s) => s,
            Err(e) => return Ok(ApiResult::Err(net(&e))),
        };
        // Steps 0 to 3: the log is read and checked, nothing is written. The new device joins
        // with the one append of `finish_recovery_cleanup`, once the person chose the devices
        // to remove.
        let prepared = match crate::recovery::prepare(recovery_server.as_mut(), &sheet, &code) {
            Ok(prepared) => prepared,
            // The earlier append went through (it removed the recovery device), and its device
            // cannot join yet: the account waits for it, never for a second append.
            Err(_) if pending.is_some() => {
                return Err(resume_error.unwrap_or(SyncError::Invalid("recovery pending")));
            }
            Err(crate::recovery::RecoveryError::Unknown) => {
                return Ok(ApiResult::Err(RecoverError::Unknown))
            }
            Err(crate::recovery::RecoveryError::Used) => {
                return Ok(ApiResult::Err(RecoverError::Used))
            }
            Err(crate::recovery::RecoveryError::WrongSheet) => {
                return Ok(ApiResult::Err(RecoverError::WrongSheet))
            }
            Err(crate::recovery::RecoveryError::Sync(SyncError::Net(e))) => {
                return Ok(ApiResult::Err(net(&e)))
            }
            Err(e) => return Err(recovery_error(e)),
        };
        if let Some(marker) = &pending {
            // The log still lists the recovery device, so the batch that removes it is not in;
            // the earlier attempt's device must not be in it either.
            if prepared.state.device(&marker.device).is_some() {
                return Err(resume_error.unwrap_or(SyncError::Invalid("recovery pending")));
            }
            self.clear_pending_recovery()?;
        }
        let shown = prepared
            .state
            .head()
            .ok_or(SyncError::Invalid("the account log is empty"))?;
        let identity = DeviceIdentity::generate(&mut DynEntropy(&mut *self.ports.entropy))
            .map_err(|_| SyncError::Invalid("identity"))?;
        let device = DeviceId::from_bytes(random_id(&mut *self.ports.entropy)?);
        self.recovering = Some(Recovering {
            url,
            sheet_version,
            before_join: Some(RecoveryChoice {
                sheet,
                code,
                server: recovery_server,
                identity_export: identity.export(),
                device,
                name: device_name.to_owned(),
                devices: prepared.devices,
                shown,
            }),
        });
        Ok(ApiResult::Ok(()))
    }

    /// Whether a [`PendingRecovery`] is stored.
    fn pending_recovery(&self) -> Result<Option<()>, SyncError> {
        Ok(self
            .ports
            .store
            .account_value(RECOVERY_PENDING_KEY)?
            .map(|_| ()))
    }

    /// The stored [`PendingRecovery`] with the new device's identity. The marker must be the
    /// one whose digest the keychain entry holds (follow-up review LOW 3): a changed marker, or
    /// one without its key, is refused, and nothing is acted on.
    fn load_pending(&self) -> Result<Option<(PendingRecovery, PendingKey)>, SyncError> {
        let Some(bytes) = self.ports.store.account_value(RECOVERY_PENDING_KEY)? else {
            return Ok(None);
        };
        let Some(entry) = self.ports.keychain.load(RECOVERY_IDENTITY_KEY)? else {
            return Err(SyncError::Corrupt(
                "the pending recovery's device key is missing".into(),
            ));
        };
        let (format, rest) = entry.split_first().unwrap_or((&0, &[]));
        if *format != RECOVERY_KEY_FORMAT || rest.len() <= 32 {
            return Err(SyncError::Corrupt(
                "the pending recovery's device key is malformed".into(),
            ));
        }
        let (digest, identity) = rest.split_at(32);
        if digest != marker_digest(&bytes).as_slice() {
            return Err(SyncError::Corrupt(
                "the pending recovery's marker was changed".into(),
            ));
        }
        let marker =
            serde_json::from_slice(&bytes).map_err(|e| SyncError::Corrupt(e.to_string()))?;
        Ok(Some((marker, zeroize::Zeroizing::new(identity.to_vec()))))
    }

    /// Records a recovery before its append goes out: the identity with the marker's digest
    /// into the keychain first, so a marker never points to a key that is not there.
    fn mark_recovery(
        &mut self,
        marker: &PendingRecovery,
        identity: &[u8],
    ) -> Result<(), SyncError> {
        let bytes = serde_json::to_vec(marker).map_err(|e| SyncError::Corrupt(e.to_string()))?;
        let mut entry = zeroize::Zeroizing::new(Vec::with_capacity(33 + identity.len()));
        entry.push(RECOVERY_KEY_FORMAT);
        entry.extend_from_slice(&marker_digest(&bytes));
        entry.extend_from_slice(identity);
        self.ports.keychain.store(RECOVERY_IDENTITY_KEY, &entry)?;
        if let Err(e) = self
            .ports
            .store
            .put_account_value(RECOVERY_PENDING_KEY, &bytes)
        {
            let _ = self.ports.keychain.delete(RECOVERY_IDENTITY_KEY);
            return Err(e.into());
        }
        self.recovery_pending = true;
        Ok(())
    }

    /// Drops the pending recovery: the marker first, then the key it points to. The recovery
    /// counts as pending until the marker is gone (follow-up review LOW 4); a key left behind
    /// without its marker is removed at the next start (`EngineCore::open`). The first failure
    /// is returned.
    fn clear_pending_recovery(&mut self) -> Result<(), SyncError> {
        self.ports
            .store
            .delete_account_value(RECOVERY_PENDING_KEY)?;
        self.recovery_pending = false;
        self.ports.keychain.delete(RECOVERY_IDENTITY_KEY)?;
        Ok(())
    }

    /// Finishes a recovery whose one append was sent ([`PendingRecovery`]): the new device signs
    /// in and joins at the head this device computed for the batch, so its own verified log,
    /// not the server's answer, tells whether the batch is in (security review "recovery" H1);
    /// a join that the app's end cut short is completed. Then the barriers with the batch's
    /// removals and this device's name. Returns whether a pending recovery was finished.
    /// Nothing is deleted on a failure: the marker stays for the next try.
    fn resume_recovery(&mut self) -> Result<bool, SyncError> {
        let Some((marker, bytes)) = self.load_pending()? else {
            self.recovery_pending = false;
            return Ok(false);
        };
        match &self.account {
            // Another account was set up since; its marker is not this device's business.
            Some(account) if *account.device() != marker.device => return Ok(false),
            Some(_) => {
                let (Some(account), Some(server)) = (self.account.as_mut(), self.server.as_mut())
                else {
                    return Err(SyncError::NotSetUp("no connection"));
                };
                account.complete_recovery_join(
                    server.as_mut(),
                    &mut *self.ports.keychain,
                    &mut *self.ports.store,
                    &mut *self.ports.entropy,
                )?;
            }
            None => {
                let import = || {
                    DeviceIdentity::import(&bytes)
                        .map_err(|_| SyncError::Corrupt("device identity".into()))
                };
                let mut config = ServerConfig::new(&marker.server_url, marker.pin)?;
                config.server = Some(marker.server);
                let session = SessionIdentity {
                    account: marker.account,
                    device: marker.device,
                    prover: prover(import()?),
                };
                Account::drop_unfinished_join(
                    &mut *self.ports.keychain,
                    &*self.ports.store,
                    &import()?,
                )?;
                let mut server = (self.ports.server)(&config, Some(session))?;
                let mut account = Account::join_recovered(
                    server.as_mut(),
                    &mut *self.ports.keychain,
                    &mut *self.ports.store,
                    &mut *self.ports.entropy,
                    import()?,
                    marker.account,
                    marker.device,
                    &marker.name,
                    // The new device's own view of the log must start with the sheet's entry 1
                    // too, and contain the head the recovery batch made (N1, N6, I1).
                    &[
                        LogHead {
                            index: 1,
                            hash: marker.genesis,
                        },
                        marker.head,
                    ],
                )?;
                account.set_server_id(marker.server);
                account.save(&mut *self.ports.store)?;
                self.account = Some(account);
                self.server = Some(server);
                self.persisted.server_url = Some(marker.server_url.clone());
                self.persisted.pin = marker.pin;
                self.save()?;
            }
        }
        // The batch made the removals; the job finds them in the log and re-seals and writes
        // the barriers with this device's own removal.
        self.remove_with_barriers(&marker.removed)?;
        self.write_own_name_if_missing()?;
        self.clear_pending_recovery()?;
        Ok(true)
    }

    /// This device's name into the sealed device names, if it is not there yet (finding
    /// E2E-4: the recovery device cannot write it). Not while this device could not read the
    /// names and another regular device is left (follow-up review LOW 5): a list of this device
    /// alone would drop every other name; that device re-seals the names under the new epoch,
    /// and the name follows at a later call.
    fn write_own_name_if_missing(&mut self) -> Result<(), SyncError> {
        let (Some(account), Some(server)) = (self.account.as_mut(), self.server.as_mut()) else {
            return Err(SyncError::NotSetUp("no account"));
        };
        let me = *account.device();
        let others = account
            .state()
            .current_devices()
            .any(|d| !d.recovery && d.id != me);
        if account.device_names().is_none() && others {
            return Ok(());
        }
        if account.device_display_name(&me).is_none() {
            let name = account.device_name().to_owned();
            account.set_device_name(
                server.as_mut(),
                &mut *self.ports.store,
                &me,
                &name,
                &mut *self.ports.entropy,
            )?;
        }
        Ok(())
    }

    /// The one append of a recovery and the join of the new device (steps 4 and 5 of
    /// `crate::recovery`): removes `remove` and every recovery device. The batch is built, the
    /// recovery is marked as pending, the batch goes out, and whatever the server answers, the
    /// new device tries to join at the head this device computed (security review "recovery"
    /// H1).
    fn append_recovery(
        &mut self,
        choice: &mut RecoveryChoice,
        url: &str,
        remove: &[DeviceId],
    ) -> Result<(), RecoveryAttempt> {
        let identity = DeviceIdentity::import(&choice.identity_export)
            .map_err(|_| RecoveryAttempt::NotSent(SyncError::Invalid("identity")))?;
        let account = choice.sheet.sheet().account;
        let entry = LogDevice::of(&identity, &account, choice.device, false);
        let now = u64::try_from(self.now()).unwrap_or(0);
        let batch = crate::recovery::build_recovery(
            choice.server.as_mut(),
            &choice.sheet,
            &choice.code,
            &identity,
            entry,
            remove,
            &choice.shown,
            now,
            &mut *self.ports.entropy,
        )
        .map_err(|e| RecoveryAttempt::NotSent(recovery_error(e)))?;
        let fields = choice.sheet.sheet();
        let marker = PendingRecovery {
            account: fields.account,
            device: choice.device,
            name: choice.name.clone(),
            server_url: url.to_owned(),
            pin: fields.pin,
            server: fields.server,
            genesis: fields.genesis,
            head: batch.head,
            removed: batch.removed.clone(),
        };
        self.mark_recovery(&marker, &choice.identity_export)
            .map_err(RecoveryAttempt::NotSent)?;
        let sent = crate::recovery::send_recovery(choice.server.as_mut(), &batch);
        match self.resume_recovery() {
            Ok(_) => Ok(()),
            Err(join_error) => Err(RecoveryAttempt::Sent(sent.err().unwrap_or(join_error))),
        }
    }

    /// After an append whose device could not join: whether the recovery device's verified log
    /// shows that the batch is not in (it still lists the recovery device, which the batch
    /// removes, and not the new device). Then the pending recovery is dropped, so the person
    /// can try again with the same code. When that log ends elsewhere than the one the person
    /// chose from (follow-up review M1: a device was added in between, and the batch built on
    /// the shorter log was refused), `choice` takes the new list and `Some(true)` asks the
    /// caller to answer [`SyncError::RecoveryListChanged`]; a retry with the old choice would
    /// leave the new device in the account unseen. `Some(false)`: not in, same log. `None`: in,
    /// or not known (a failure to read counts as "maybe in"), and the marker stays.
    fn settle_unsent(&mut self, choice: &mut RecoveryChoice) -> Option<bool> {
        if self.account.is_some() {
            return None;
        }
        let prepared =
            crate::recovery::prepare(choice.server.as_mut(), &choice.sheet, &choice.code).ok()?;
        let shown = prepared.state.head()?;
        if prepared.state.device(&choice.device).is_some() || self.clear_pending_recovery().is_err()
        {
            return None;
        }
        let changed = shown != choice.shown;
        if changed {
            choice.devices = prepared.devices;
            choice.shown = shown;
        }
        Some(changed)
    }

    /// The device's conditions for large transfers (UX 9, point 6): while they ask for it,
    /// files larger than [`crate::ports::LARGE_TRANSFER_BYTES`] wait before they start to go up
    /// or come down, and count in [`SyncSummary::waiting_metered`] with the reason in
    /// [`Self::transfer_hold`]. Transfers under way go on; small files and metadata always go.
    /// The default holds nothing.
    pub fn set_transfer_conditions(
        &mut self,
        conditions: std::sync::Arc<dyn crate::ports::TransferConditions>,
    ) {
        let released = self.folder_settings.transfers.released();
        self.folder_settings.transfers = crate::ports::TransferGate::new(conditions);
        if released {
            self.folder_settings.transfers.release();
        }
    }

    /// A person's "sync now" or "try again": the next pass asks the server at once, also while
    /// it refused this app as older than its minimum version. Who just updated the app or whose
    /// operator just lowered the minimum does not wait for the hourly question
    /// ([`UPDATE_PROBE_MS`]); a server that still refuses sets the wait again in that pass.
    pub fn ask_server_now(&mut self) {
        self.outdated_since = None;
    }

    /// "Sync now": every large file held back goes in the next full pass, whatever the
    /// conditions say; after it they hold again.
    pub fn release_held_transfers(&mut self) {
        self.folder_settings.transfers.release();
    }

    /// Why large files wait now, if any does: the reason of the first held file of any folder.
    pub fn transfer_hold(&self) -> Option<crate::ports::HoldReason> {
        self.held_transfers().1
    }

    /// The large files every folder holds back, and the reason of the first.
    fn held_transfers(&self) -> (u64, Option<crate::ports::HoldReason>) {
        self.folders
            .values()
            .map(|f| f.sync.held_transfers())
            .fold((0, None), |(n, r), (m, s)| (n.saturating_add(m), r.or(s)))
    }

    /// During a recovery, whether the sheet it started from should be printed again: `Some(true)`
    /// for a version 3 sheet, whose link does not bind the server address and the pin;
    /// `Some(false)` for a current one; `None` without a recovery in progress. The new code
    /// [`EngineCore::finish_recovery_cleanup`] returns always comes with a version 4 sheet.
    pub fn recovery_sheet_needs_reprint(&self) -> Option<bool> {
        self.recovering
            .as_ref()
            .map(|r| r.sheet_version.needs_reprint())
    }

    /// The devices of the account besides this one during a recovery (`recoveryDevices`): every
    /// one is offered for removal. Before the join they come from the verified log, without
    /// names (the recovery session cannot open the sealed device names), with the time each was
    /// added. After [`SyncError::RecoveryListChanged`] the list is the new one.
    pub fn recovery_devices(&self) -> Result<Vec<Device>, SyncError> {
        if let Some(choice) = self
            .recovering
            .as_ref()
            .and_then(|r| r.before_join.as_ref())
        {
            return Ok(choice
                .devices
                .iter()
                .map(|d| Device {
                    id: hex_id(&d.id),
                    name: String::new(),
                    kind: DeviceKind::Laptop,
                    is_this: false,
                    last_seen: None,
                    added: i64::try_from(d.added_ms).unwrap_or(0),
                })
                .collect());
        }
        let list = self.device_list()?;
        Ok(list.devices.into_iter().filter(|d| !d.is_this).collect())
    }

    /// Ends a recovery (`finishRecoveryCleanup`): removes the chosen old devices and every
    /// recovery device, so the used code stops working, rotates and writes the barriers, and
    /// adds the recovery device of a new code, which it returns with its sheet. A recovery
    /// before its join appends here, in one batch with the add of this device.
    ///
    /// Errors: [`SyncError::RecoveryListChanged`] when the account's devices changed since
    /// `recovery_devices` listed them (nothing written; the list is the new one). Any other
    /// error before the append leaves the choice, so the call can be repeated. After the append
    /// the recovery is pending until this device joined: repeating the call, typing the code
    /// again or the loop finishes it, and the device's key is kept until then.
    pub fn finish_recovery_cleanup(
        &mut self,
        remove: &[String],
    ) -> Result<RecoveryCodeView, SyncError> {
        let url = self
            .recovering
            .as_ref()
            .map(|r| r.url.clone())
            .ok_or(SyncError::Invalid("no recovery in progress"))?;
        let mut chosen = Vec::new();
        for text in remove {
            chosen.push(DeviceId::from_hex(text).map_err(|_| SyncError::Invalid("device"))?);
        }
        if let Some(mut choice) = self.recovering.as_mut().and_then(|r| r.before_join.take()) {
            let failed = match self.append_recovery(&mut choice, &url, &chosen) {
                Ok(()) => None,
                Err(RecoveryAttempt::NotSent(SyncError::RecoveryListChanged)) => {
                    // The person chooses again from the log as it is now.
                    if let Ok(prepared) = crate::recovery::prepare(
                        choice.server.as_mut(),
                        &choice.sheet,
                        &choice.code,
                    ) {
                        if let Some(shown) = prepared.state.head() {
                            choice.devices = prepared.devices;
                            choice.shown = shown;
                        }
                    }
                    Some((SyncError::RecoveryListChanged, true))
                }
                Err(RecoveryAttempt::NotSent(e)) => Some((e, true)),
                Err(RecoveryAttempt::Sent(e)) => match self.settle_unsent(&mut choice) {
                    Some(true) => Some((SyncError::RecoveryListChanged, true)),
                    Some(false) => Some((e, true)),
                    None => Some((e, false)),
                },
            };
            if let Some((error, keep)) = failed {
                if let (true, Some(recovering)) = (keep, self.recovering.as_mut()) {
                    recovering.before_join = Some(choice);
                }
                return Err(error);
            }
        } else if self.recovery_pending {
            self.resume_recovery()?;
        }
        // An earlier attempt may have put a code into the log whose answer was lost. Read first,
        // it is among the devices removed below; unread, the note of this attempt's code would
        // replace its note while it stays the account's code.
        if self.persisted.unconfirmed_code.is_some() {
            let (Some(account), Some(server)) = (self.account.as_mut(), self.server.as_mut())
            else {
                return Err(SyncError::NotSetUp("no account"));
            };
            account.refresh(
                server.as_mut(),
                &mut *self.ports.keychain,
                &mut *self.ports.store,
            )?;
        }
        let account = self
            .account
            .as_ref()
            .ok_or(SyncError::NotSetUp("no account"))?;
        let me = *account.device();
        let mut targets: Vec<DeviceId> = chosen
            .iter()
            .copied()
            .filter(|id| *id != me && account.state().device(id).is_some_and(|d| d.is_current()))
            .collect();
        targets.extend(
            account
                .state()
                .current_devices()
                .filter(|d| d.recovery)
                .map(|d| d.id),
        );
        targets.sort();
        targets.dedup();
        if !targets.is_empty() {
            self.remove_with_barriers(&targets)?;
        }
        self.write_own_name_if_missing()?;
        let code = RecoveryCode::generate(&mut DynEntropy(&mut *self.ports.entropy))?;
        let recovery_identity = code
            .identity()
            .map_err(|_| SyncError::Invalid("recovery identity"))?;
        let recovery_id = code
            .device_id()
            .map_err(|_| SyncError::Invalid("recovery identity"))?;
        // Noted before the append: the code is valid from then on, and only this memory has it.
        self.persisted.unconfirmed_code = self.account.as_ref().map(|account| IssuedCode {
            account: *account.id(),
            recovery: recovery_id,
        });
        self.save()?;
        let (Some(account), Some(server)) = (self.account.as_mut(), self.server.as_mut()) else {
            return Err(SyncError::NotSetUp("no account"));
        };
        let now = u64::try_from(self.ports.clock.now_ms()).unwrap_or(0);
        account.add_recovery_device(
            server.as_mut(),
            &mut *self.ports.store,
            LogDevice::of(&recovery_identity, account.id(), recovery_id, true),
            now,
            &mut *self.ports.entropy,
        )?;
        // The new code always comes with a version 4 sheet.
        self.note_new_code(&code, recovery_id);
        let account = self
            .account
            .as_ref()
            .ok_or(SyncError::NotSetUp("no account"))?;
        let sheet = self.own_sheet(account, &url, &code)?;
        let check_group = pick_check_group(&mut *self.ports.entropy)?;
        self.recovering = None;
        let groups = group(&code.reveal(), 4);
        // The code is in the log already; the group check only confirms it was written down.
        self.renewal = Some(Renewal {
            code,
            check_group,
            added: true,
            outdated: false,
        });
        Ok(RecoveryCodeView {
            groups,
            check_group,
            sheet,
        })
    }

    // -- Pairing ----------------------------------------------------------------------------

    /// Creates a pairing offer of this device (`createPairingOffer`).
    pub fn create_pairing_offer(&mut self) -> Result<PairingOfferView, SyncError> {
        let (Some(account), Some(server), Some(url)) = (
            self.account.as_ref(),
            self.server.as_mut(),
            self.persisted.server_url.as_deref(),
        ) else {
            return Err(SyncError::NotSetUp("no account"));
        };
        // The slot is reserved before the offer is shown (server security review M2). A slot
        // another account holds (`AlreadyExists`) is skipped with a new secret; `RateLimited`
        // means this account has `MAX_OPEN_PAIRINGS` open slots, which the caller reports.
        let mut reserved = None;
        for _ in 0..3 {
            let secret = PairingSecret::generate(&mut DynEntropy(&mut *self.ports.entropy))?;
            let pairing_id = secret
                .pairing_id()
                .map_err(|_| SyncError::Invalid("pairing id"))?;
            match server.reserve_pairing(&pairing_id) {
                Ok(_) => {
                    reserved = Some((secret, pairing_id));
                    break;
                }
                Err(e) if e.code() == Some(ErrorCode::AlreadyExists) => continue,
                Err(e) => return Err(e.into()),
            }
        }
        let (secret, pairing_id) =
            reserved.ok_or(SyncError::Invalid("no free pairing slot on the server"))?;
        let expires_at = self.ports.clock.now_ms()
            + i64::try_from(hangar_drive_crypto::pairing::OFFER_LIFETIME_MS).unwrap_or(600_000);
        let code = group(&secret.reveal(), 4);
        let content = OfferContent {
            server_url: hangar_drive_crypto::pairing::parse_server_url(url)
                .map_err(|_| SyncError::Invalid("server url"))?,
            spki_pin: self.persisted.pin,
            server: account
                .server_id()
                .ok_or(SyncError::NotSetUp("the server ID is not known yet"))?,
            account: *account.id(),
            inviter: *account.device(),
            head: account.log_head()?,
            secret: PairingSecret::parse(&secret.reveal())
                .map_err(|_| SyncError::Invalid("pairing secret"))?,
            expires_at_ms: u64::try_from(expires_at).unwrap_or(0),
        };
        let offer = content
            .sign(account.identity())
            .map_err(|_| SyncError::Invalid("offer"))?;
        let bytes = offer.encode().map_err(|_| SyncError::Invalid("offer"))?;
        let id = pairing_id.to_string();
        self.offers.insert(
            id.clone(),
            OpenOffer {
                secret,
                expires_at,
                request: None,
            },
        );
        Ok(PairingOfferView {
            id,
            link: crate::links::pairing_link(&bytes),
            code,
            host: url_host(url).unwrap_or_default(),
            account: account.id().to_hex(),
            qr: None,
            expires_at,
        })
    }

    fn poll_offer(&mut self, id: &str) {
        let now = self.now();
        let (Some(account), Some(server)) = (self.account.as_ref(), self.server.as_mut()) else {
            return;
        };
        let Some(offer) = self.offers.get_mut(id) else {
            return;
        };
        if now > offer.expires_at {
            self.offers.remove(id);
            self.events.push(BackendEvent::PairRequestGone {
                offer_id: id.to_owned(),
            });
            return;
        }
        if offer.request.is_some() {
            return;
        }
        let Ok(pairing_id) = offer.secret.pairing_id() else {
            return;
        };
        let Ok(Some(request)) = server.get_pairing(&pairing_id) else {
            return;
        };
        let Ok(verified) = offer.secret.verify_request(account.id(), &request) else {
            return;
        };
        let safety = NumberRows::of(&safety_number(
            account.id(),
            &request.device,
            &verified.keys,
        ));
        offer.request = Some(request);
        let similar_to = self.similar_device_name(&verified.name, None);
        self.events.push(BackendEvent::PairRequest {
            request: PairRequestView {
                offer_id: id.to_owned(),
                device_name: verified.name,
                path: PairPath::Link,
                safety,
                similar_to,
            },
        });
    }

    /// The new device that answered an open offer, with its safety number, as the window was
    /// told it; `None` while nobody answered or for an unknown offer. The shell names both in
    /// its own confirmation before it accepts (security review L2).
    pub fn pair_request(&self, offer_id: &str) -> Option<PairRequestView> {
        let account = self.account.as_ref()?;
        let offer = self.offers.get(offer_id)?;
        let request = offer.request.as_ref()?;
        let verified = offer.secret.verify_request(account.id(), request).ok()?;
        Some(PairRequestView {
            offer_id: offer_id.to_owned(),
            similar_to: self.similar_device_name(&verified.name, None),
            device_name: verified.name,
            path: PairPath::Link,
            safety: NumberRows::of(&safety_number(
                account.id(),
                &request.device,
                &verified.keys,
            )),
        })
    }

    /// The person's answer to a new device (`answerPairRequest`). Accepted or declined, the
    /// slot is closed on the server afterwards, so the request does not wait there until it
    /// expires (finding E2E-6); a slot that could not be closed goes when it expires.
    pub fn answer_pair_request(&mut self, offer_id: &str, accept: bool) -> Result<(), SyncError> {
        let Some(offer) = self.offers.remove(offer_id) else {
            return Ok(());
        };
        let Some(request) = offer.request else {
            return Ok(());
        };
        let (Some(account), Some(server)) = (self.account.as_mut(), self.server.as_mut()) else {
            return Err(SyncError::NotSetUp("no account"));
        };
        let added = if accept {
            match offer.secret.verify_request(account.id(), &request) {
                Ok(verified) => {
                    let device = LogDevice {
                        id: request.device,
                        keys: verified.keys,
                        recovery: false,
                        proof: request.proof,
                    };
                    let now = u64::try_from(self.ports.clock.now_ms()).unwrap_or(0);
                    account.add_device(
                        server.as_mut(),
                        &mut *self.ports.store,
                        device,
                        &verified.name,
                        now,
                        &mut *self.ports.entropy,
                    )
                }
                Err(_) => Err(SyncError::Invalid("pairing request")),
            }
        } else {
            Ok(())
        };
        if let Ok(pairing_id) = offer.secret.pairing_id() {
            let _ = server.close_pairing(&pairing_id);
        }
        added
    }

    /// What a link names, read offline before anything is sent (`inspectLink`, N2): an
    /// invite, a pairing offer or a recovery sheet, with its host and account. The window shows
    /// them and connects only after the person confirmed. Nothing is checked against a server
    /// and nothing is kept; an expired offer is reported by `startPairing`.
    pub fn inspect_link(&self, link: &str) -> ApiResult<InspectedLink, LinkProblem> {
        use crate::links::LinkError;
        let problem = |e: LinkError| match e {
            LinkError::NotALink => LinkProblem::NotALink,
            LinkError::Malformed => LinkProblem::Damaged,
            LinkError::Insecure => LinkProblem::Insecure,
        };
        let host_of = |url: &str| url_host(url).ok_or(LinkProblem::Damaged);
        let inspected = match crate::links::parse_invite(link) {
            Ok(invite) => host_of(invite.server_url.as_str()).map(|host| InspectedLink::Invite {
                punycode: has_punycode(&host),
                host,
                pinned: invite.pin.is_some(),
            }),
            Err(LinkError::NotALink) => match crate::links::parse_pairing_link(link) {
                Ok(bytes) => match PairingOffer::decode(&bytes) {
                    Ok(offer) => {
                        host_of(offer.content.server_url.as_str()).map(|host| InspectedLink::Pair {
                            punycode: has_punycode(&host),
                            host,
                            account: offer.content.account.to_hex(),
                            pinned: offer.content.spki_pin.is_some(),
                        })
                    }
                    Err(_) => Err(LinkProblem::Damaged),
                },
                Err(LinkError::NotALink) => match crate::links::parse_recovery_link(link) {
                    Ok(versioned) => {
                        // The tag is not checked here (only the code can): the host is shown
                        // so the person can tell a strange one before typing the code.
                        let sheet = versioned.sheet();
                        host_of(sheet.server_url.as_str()).map(|host| InspectedLink::Recover {
                            punycode: has_punycode(&host),
                            host,
                            account: sheet.account.to_hex(),
                            pinned: sheet.pin.is_some(),
                        })
                    }
                    Err(e) => Err(problem(e)),
                },
                Err(e) => Err(problem(e)),
            },
            Err(e) => Err(problem(e)),
        };
        match inspected {
            Ok(link) => ApiResult::Ok(link),
            Err(e) => ApiResult::Err(e),
        }
    }

    /// Starts pairing on a new device with the link of an offer (`startPairing`).
    pub fn start_pairing(
        &mut self,
        link: &str,
        device_name: &str,
    ) -> Result<ApiResult<NumberRows, PairError>, SyncError> {
        self.drop_unsent_choice();
        // Only a device without an account pairs (security review H1). A set-up device that
        // joined another account would overwrite its own identity in the keychain, and the
        // clean-up of a failed join would delete its epoch secrets; a window that called this
        // on a set-up device could so move it, and the folders the person then adds, into a
        // stranger's account. A second pairing while one is open is refused for the same reason.
        if self.account.is_some() || self.joining.is_some() {
            return Err(SyncError::Invalid(
                "this device already belongs to an account or is pairing",
            ));
        }
        let Ok(bytes) = crate::links::parse_pairing_link(link) else {
            return Ok(ApiResult::Err(PairError::NotALink));
        };
        let Ok(offer) = PairingOffer::decode(&bytes) else {
            return Ok(ApiResult::Err(PairError::NotALink));
        };
        if offer
            .check_fresh(u64::try_from(self.now()).unwrap_or(0))
            .is_err()
        {
            return Ok(ApiResult::Err(PairError::Expired));
        }
        let identity = DeviceIdentity::generate(&mut DynEntropy(&mut *self.ports.entropy))
            .map_err(|_| SyncError::Invalid("identity"))?;
        let mut device_bytes = [0u8; 16];
        self.ports.entropy.fill(&mut device_bytes)?;
        let device = DeviceId::from_bytes(device_bytes);
        let account = offer.content.account;
        let request = offer
            .content
            .secret
            .request(
                &identity,
                &account,
                device,
                device_name,
                &mut DynEntropy(&mut *self.ports.entropy),
            )
            .map_err(|_| SyncError::Invalid("pairing request"))?;
        let mut config =
            ServerConfig::new(offer.content.server_url.as_str(), offer.content.spki_pin)?;
        config.server = Some(offer.content.server);
        let session = SessionIdentity {
            account,
            device,
            prover: prover(
                DeviceIdentity::import(&identity.export())
                    .map_err(|_| SyncError::Invalid("identity"))?,
            ),
        };
        let mut server = match (self.ports.server)(&config, Some(session)) {
            Ok(s) => s,
            Err(NetError::Tls(_)) => return Ok(ApiResult::Err(PairError::Insecure)),
            Err(_) => return Ok(ApiResult::Err(PairError::Unreachable)),
        };
        let pairing_id = offer
            .content
            .secret
            .pairing_id()
            .map_err(|_| SyncError::Invalid("pairing id"))?;
        match server.post_pairing(&pairing_id, &request) {
            Ok(()) => {}
            Err(e) if e.code() == Some(ErrorCode::NotFound) => {
                return Ok(ApiResult::Err(PairError::Expired))
            }
            Err(_) => return Ok(ApiResult::Err(PairError::Unreachable)),
        }
        let safety = NumberRows::of(&safety_number(&account, &device, &identity.public_keys()));
        self.joining = Some(Joining {
            identity_export: identity.export(),
            account,
            device,
            name: device_name.to_owned(),
            offer,
            server,
            config,
        });
        Ok(ApiResult::Ok(safety))
    }

    /// Forgets the account on this device (security review L1): the device identity and every
    /// epoch secret leave the keychain, the stored account and the folders' sync state leave the
    /// index, and the engine is back at the setup. The files in the folders stay where they are.
    /// `removed_by` keeps the "this device was removed" warning until the device is set up
    /// again. Every step is tried; the first failure is returned.
    fn forget_device(&mut self, removed_by: Option<String>) -> Result<(), SyncError> {
        let mut first =
            crate::account::forget(&mut *self.ports.store, &mut *self.ports.keychain).err();
        // A pending recovery's key goes too: forgetting is the person's choice, or the device
        // was removed.
        if self.recovery_pending {
            if let Err(e) = self.clear_pending_recovery() {
                first.get_or_insert(e);
            }
        }
        for (id, _) in &self.persisted.folders {
            if let Err(e) = self.ports.store.delete_folder(id) {
                first.get_or_insert(e.into());
            }
        }
        self.account = None;
        self.server = None;
        // No plaintext of a download in parts stays behind (security review N1).
        for folder in self.folders.values_mut() {
            folder.sync.discard_partials(&*folder.fs);
        }
        self.folders.clear();
        self.activity.clear();
        self.notices.clear();
        self.storage = None;
        self.pin_mismatch = false;
        self.pending = None;
        self.recovering = None;
        self.renewal = None;
        self.offers.clear();
        self.joining = None;
        self.last_sync = None;
        self.last_file = None;
        self.undo.clear();
        self.remote_deletes.clear();
        self.server_candidate = None;
        self.seen = None;
        self.seen_next_ms = 0;
        self.tag_next_ms = 0;
        self.usage = UsageState::Unknown;
        self.usage_next_ms = 0;
        self.usage_read_ms = 0;
        self.usage_reach = UsageReach::Answered;
        self.storage_files.clear();
        self.persisted = Persisted {
            removed_by,
            ..Persisted::default()
        };
        if let Err(e) = self.save() {
            first.get_or_insert(e);
        }
        first.map_or(Ok(()), Err)
    }

    /// Resets this device (`resetDevice`): the account is forgotten as when the device is
    /// removed ([`Self::forget_device`]), without the warning. For "pair again" after a removal
    /// and for starting over.
    ///
    /// Refused with [`SyncError::RecoveryPending`] while a recovery sent its append and this
    /// device has not joined yet (follow-up review LOW 7): its key may be the account's only
    /// one. [`Self::reset_device_discarding_recovery`] resets anyway.
    pub fn reset_device(&mut self) -> Result<(), SyncError> {
        if self.recovery_pending && self.account.is_none() {
            return Err(SyncError::RecoveryPending);
        }
        self.forget_device(None)
    }

    /// Resets this device also while a recovery is pending (`resetDeviceDiscardingRecovery`):
    /// the pending recovery's key leaves the keychain with every other secret. Only after the
    /// person confirmed that the account may then be lost for good.
    pub fn reset_device_discarding_recovery(&mut self) -> Result<(), SyncError> {
        self.forget_device(None)
    }

    /// Disconnects this device from its account (`disconnectThisDevice`): after "these are not
    /// my devices" right after joining (N2), and from the device list. A device never removes
    /// itself from the account log (ADR 0001, section 4), and the server has no call that ends a
    /// session, so the device forgets the account here at once, as a reset does: its identity
    /// and every epoch secret leave the keychain, the account and the folders' sync state leave
    /// the index, and the session token, which lives only in memory, goes with the server
    /// connection and runs out on the server within the hour. The device stays in the
    /// account's log until a device of that account removes it; without its keys it can
    /// neither sign in nor open anything (ADR 0001, section 4, "Disconnecting this device").
    /// Files in the folders stay where they are.
    pub fn disconnect_this_device(&mut self) -> Result<(), SyncError> {
        self.forget_device(None)
    }

    /// Stops a pairing of this new device (`cancelPairing`).
    pub fn cancel_pairing(&mut self) {
        self.joining = None;
    }

    fn poll_joining(&mut self) {
        let Some(joining) = self.joining.as_mut() else {
            return;
        };
        if joining
            .offer
            .check_fresh(u64::try_from(self.ports.clock.now_ms()).unwrap_or(0))
            .is_err()
        {
            self.joining = None;
            self.events.push(BackendEvent::PairResult {
                result: PairResult::Failed {
                    error: PairError::Expired,
                },
            });
            return;
        }
        let Ok(identity) = DeviceIdentity::import(&joining.identity_export) else {
            return;
        };
        let keys = identity.public_keys();
        let joined = Account::join(
            joining.server.as_mut(),
            &mut *self.ports.keychain,
            &mut *self.ports.store,
            identity,
            joining.account,
            joining.device,
            &joining.name,
            &[joining.offer.content.head],
        );
        let mut account = match joined {
            Ok(account) => account,
            Err(SyncError::AlreadySetUp) => {
                // An identity or account is already stored here (security review H1): the join
                // touched nothing and never will, so the pairing ends instead of retrying.
                self.joining = None;
                self.events.push(BackendEvent::PairResult {
                    result: PairResult::Failed {
                        error: PairError::OtherAccount,
                    },
                });
                return;
            }
            // Not added yet (or the server is down): try again at the next tick.
            Err(_) => return,
        };
        if hangar_drive_crypto::pairing::check_joined(
            account.state(),
            &joining.offer,
            &joining.device,
            &keys,
        )
        .is_err()
        {
            // The join stored the other account and its secrets; none of it may stay (security
            // review L1).
            drop(account);
            let _ = crate::account::forget(&mut *self.ports.store, &mut *self.ports.keychain);
            self.joining = None;
            self.events.push(BackendEvent::PairResult {
                result: PairResult::Failed {
                    error: PairError::OtherAccount,
                },
            });
            return;
        }
        account.set_server_id(joining.offer.content.server);
        let _ = account.save(&mut *self.ports.store);
        let Some(joining) = self.joining.take() else {
            return;
        };
        self.persisted.server_url = Some(joining.config.url.to_string());
        self.persisted.pin = joining.config.pin;
        self.account = Some(account);
        self.server = Some(joining.server);
        let _ = self.save();
        // The account's devices, for the person to confirm these are their own (N2).
        let devices = self
            .device_list()
            .map(|list| list.devices)
            .unwrap_or_default();
        self.events.push(BackendEvent::PairResult {
            result: PairResult::Joined { devices },
        });
    }

    // -- Folders ----------------------------------------------------------------------------

    /// Adds a new folder of the account at `path` (`addFolder`, `finishSetup`).
    pub fn add_folder(&mut self, path: &str, name: &str) -> Result<String, SyncError> {
        self.check_root(path, None)?;
        let (Some(account), Some(server)) = (self.account.as_mut(), self.server.as_mut()) else {
            return Err(SyncError::NotSetUp("no account"));
        };
        let mut bytes = [0u8; 16];
        self.ports.entropy.fill(&mut bytes)?;
        let id = FolderId::from_bytes(bytes);
        account.create_folder(
            server.as_mut(),
            &mut *self.ports.store,
            id,
            name,
            &mut *self.ports.entropy,
        )?;
        self.attach(id, path)?;
        Ok(hex_id(&id))
    }

    /// Syncs an existing folder of the account at `path` (`addAccountFolder`, `joinFolders`).
    /// A place that already holds files is joined (ADR 0001, section 3).
    ///
    /// Refused for the folder of this device's notes root: joined at another place it would be
    /// moved, which it never is (ADR 0003, section 5, step 7). The account's notes folder itself
    /// may be joined anywhere while this device does not sync it as its notes root (section 6,
    /// devices without Hangar Note).
    pub fn add_account_folder(&mut self, folder: &str, path: &str) -> Result<(), SyncError> {
        let id = self.joinable_folder(folder)?;
        self.check_root(path, Some(id))?;
        self.attach(id, path)
    }

    /// Whether `folder` may be joined at a place of the person's choice
    /// ([`Self::add_account_folder`]); the app asks before it creates the place.
    pub fn check_join(&self, folder: &str) -> Result<(), SyncError> {
        self.joinable_folder(folder).map(drop)
    }

    /// Refused as well for a folder this device syncs already, also one that did not open at
    /// start: its stored state belongs to its place, and taken over at another one every file
    /// only at the old place would look deleted. The window offers no such join, but a list it
    /// shows may be older than the folder's join.
    fn joinable_folder(&self, folder: &str) -> Result<FolderId, SyncError> {
        let id = parse_folder(folder)?;
        if self.persisted.notes_root == Some(id) {
            return Err(SyncError::Invalid(
                "the notes folder is joined only at the notes path",
            ));
        }
        if self.listed_here(id) {
            return Err(SyncError::Invalid(
                "the folder already syncs on this device",
            ));
        }
        Ok(id)
    }

    /// Whether this device lists `id` as one of its folders: opened, not opened at start, or
    /// in the stored list.
    fn listed_here(&self, id: FolderId) -> bool {
        self.persisted.folders.iter().any(|(f, _)| *f == id)
            || self.folders.contains_key(&id)
            || self.unopened.contains_key(&id)
    }

    fn attach(&mut self, id: FolderId, path: &str) -> Result<(), SyncError> {
        self.open_folder_at(id, path)?;
        self.finish_attach(id, path)
    }

    /// What follows opening an attached folder: its root marker, its place in the stored list
    /// and the end of the setup.
    fn finish_attach(&mut self, id: FolderId, path: &str) -> Result<(), SyncError> {
        if let Some(f) = self.folders.get(&id) {
            f.sync.write_marker(&*f.fs)?;
        }
        self.persisted.folders.retain(|(f, _)| *f != id);
        self.persisted.folders.push((id, path.to_owned()));
        // Whichever way the first folder came (the setup, "Ordner hinzufügen", an account
        // folder), the setup is finished.
        self.persisted.first_folder_pending = false;
        self.save()
    }

    /// Stops syncing a folder on this device; its files stay (`stopFolder`).
    pub fn stop_folder(&mut self, folder: &str) -> Result<(), SyncError> {
        let id = parse_folder(folder)?;
        if let Some(mut gone) = self.folders.remove(&id) {
            gone.sync.discard_partials(&*gone.fs);
        }
        self.ports.store.delete_folder(&id)?;
        self.persisted.folders.retain(|(f, _)| *f != id);
        // The notes folder stops with it: no root, no consent, so a start never opens it again
        // and nothing but a new "Synchronisieren" brings it back.
        if self.persisted.notes_root == Some(id) {
            self.persisted.notes_root = None;
            self.notes_granted = false;
        }
        self.save()
    }

    /// Removes a folder for all devices (`deleteFolderEverywhere`): the folder list without it,
    /// then the retire call. Its versions stay restorable for the window.
    pub fn delete_folder_everywhere(&mut self, folder: &str) -> Result<(), SyncError> {
        let id = parse_folder(folder)?;
        let (Some(account), Some(server)) = (self.account.as_mut(), self.server.as_mut()) else {
            return Err(SyncError::NotSetUp("no account"));
        };
        let mut list = account.folders();
        list.retain(|f| f.folder != id);
        account.put_folder_list(
            server.as_mut(),
            hangar_drive_crypto::folder_keys::FolderList::new(list)?,
            &mut *self.ports.entropy,
        )?;
        server.retire(&id)?;
        let name = self.folders.get(&id).map(|f| f.sync.meta().name.clone());
        if let Some(name) = name.or_else(|| {
            self.persisted
                .known_folders
                .iter()
                .find(|(f, _)| *f == id)
                .map(|(_, n)| n.clone())
        }) {
            if !self
                .persisted
                .deleted_folders
                .iter()
                .any(|(f, ..)| *f == id)
            {
                let now = self.now();
                self.persisted.deleted_folders.push((id, name, now));
            }
        }
        self.persisted.known_folders.retain(|(f, _)| *f != id);
        self.stop_folder(folder)
    }

    /// Brings a folder deleted everywhere back within the retention window
    /// (`restoreDeletedFolder`, ADR 0001, section 3, "Folder list"): the server's retire call is
    /// undone, then the folder list names it again. It shows under "Ordner hinzufügen" on every
    /// device; a device that still syncs it carries on. Both steps may be repeated: a folder that
    /// is no longer retired is fine.
    pub fn restore_deleted_folder(&mut self, folder: &str) -> Result<(), SyncError> {
        let id = parse_folder(folder)?;
        let name = self
            .persisted
            .deleted_folders
            .iter()
            .find(|(f, ..)| *f == id)
            .map(|(_, name, _)| name.clone())
            .ok_or(SyncError::Invalid("unknown deleted folder"))?;
        let (Some(account), Some(server)) = (self.account.as_mut(), self.server.as_mut()) else {
            return Err(SyncError::NotSetUp("no account"));
        };
        account.refresh(
            server.as_mut(),
            &mut *self.ports.keychain,
            &mut *self.ports.store,
        )?;
        // The list entry mirrors the ring, which keeps the profile the folder was created with.
        // Without a ring this build reads there is nothing to mirror (guessing a plain folder
        // would contradict the ring of a notes folder once it opens), so nothing is undone on
        // the server either: the folder stays deleted and can be restored again later.
        let profile = account
            .ring(&id)
            .filter(|_| !account.needs_newer_app(&id))
            .map(|r| r.ring.profile());
        let listed = account.folders().iter().any(|f| f.folder == id);
        if !listed && profile.is_none() {
            return Err(SyncError::NotSetUp("the folder's key ring is not readable"));
        }
        match server.bring_back(&id) {
            Ok(()) => {}
            // The server answers so for a folder that is not retired (any more).
            Err(e) if e.code() == Some(ErrorCode::BadRequest) => {}
            Err(e) if e.code() == Some(ErrorCode::NotFound) => {
                // The window passed meanwhile; the folder cannot come back.
                self.persisted.deleted_folders.retain(|(f, ..)| *f != id);
                self.save()?;
                return Err(e.into());
            }
            Err(e) => return Err(e.into()),
        }
        account.refresh(
            server.as_mut(),
            &mut *self.ports.keychain,
            &mut *self.ports.store,
        )?;
        let mut list = account.folders();
        if !list.iter().any(|f| f.folder == id) {
            let profile =
                profile.ok_or(SyncError::NotSetUp("the folder's key ring is not readable"))?;
            list.push(FolderEntry {
                folder: id,
                name: name.clone(),
                profile,
            });
            account.put_folder_list(
                server.as_mut(),
                FolderList::new(list)?,
                &mut *self.ports.entropy,
            )?;
        }
        self.persisted.deleted_folders.retain(|(f, ..)| *f != id);
        if !self.persisted.known_folders.iter().any(|(f, _)| *f == id) {
            self.persisted.known_folders.push((id, name));
        }
        self.save()
    }

    /// Pauses all syncing (`pause`); `until` for "tomorrow" comes from the app (local midnight).
    pub fn pause(&mut self, duration: PauseDuration, until: Option<i64>) -> Result<(), SyncError> {
        self.persisted.paused_until = Some(match duration {
            PauseDuration::Hour => Some(self.now() + 3_600_000),
            PauseDuration::Tomorrow => until.or(Some(self.now() + 12 * 3_600_000)),
            PauseDuration::Manual => None,
        });
        self.save()
    }

    /// Resumes (`resume`).
    pub fn resume(&mut self) -> Result<(), SyncError> {
        self.persisted.paused_until = None;
        self.save()
    }

    /// Pauses or resumes one folder (`pauseFolder`, `resumeFolder`).
    pub fn set_folder_paused(&mut self, folder: &str, paused: bool) -> Result<(), SyncError> {
        let id = parse_folder(folder)?;
        // The stop of a held folder overrides its state, so a pause would show nothing and a
        // resume would end nothing; refused, so the person is not misled.
        self.refuse_held(&id)?;
        let f = self
            .folders
            .get_mut(&id)
            .ok_or(SyncError::Invalid("unknown folder"))?;
        f.sync.set_paused(paused, &mut *self.ports.store)
    }

    /// Whether generated directories are excluded without a question (`setAutoExcludeGenerated`,
    /// the app's setting). Turned on, every question open now is answered the same way, each
    /// entry named in the quiet notice instead; turned off, the next finding is a question
    /// again, and what is excluded stays excluded.
    pub fn set_auto_exclude_generated(&mut self, on: bool) -> Result<(), SyncError> {
        self.settings.auto_exclude_generated = on;
        self.folder_settings.auto_exclude_generated = on;
        if on {
            let now = self.now();
            for f in self.folders.values_mut() {
                f.sync.exclude_findings(now, &mut *self.ports.store)?;
            }
        }
        Ok(())
    }

    /// The directories this device excludes from a folder (`listExclusions`), in the order
    /// they were excluded.
    pub fn list_exclusions(&self, folder: &str) -> Result<Vec<GeneratedEntry>, SyncError> {
        let f = self.folder(folder)?;
        Ok(f.sync
            .exclusions()
            .excluded
            .iter()
            .map(|e| {
                let mut entry = generated_entry(&f.sync, &e.place, e.kind);
                // No tree holds the directory above it any more: its last path.
                if f.sync.place_path(&e.place).is_none() && !e.path.is_empty() {
                    entry.path = e.path.join("/");
                }
                entry
            })
            .collect())
    }

    /// What counting the files below a folder's open findings needs (`countGenerated`): the
    /// counts the tree knows and the paths to list, with a read-only view of the root. The
    /// caller runs the job on a thread of its own ([`FileCountJob::run`]), so the walk of a
    /// large directory neither waits for this thread nor holds it up.
    pub fn generated_count(&self, folder: &str) -> Result<FileCountJob, SyncError> {
        let f = self.folder(folder)?;
        let entries = f
            .sync
            .exclusions()
            .open
            .iter()
            .map(|o| (o.place.key(), f.sync.count_step(&o.place)))
            .collect();
        Ok(FileCountJob::new(f.fs.lister(), entries, f.counts.flag()))
    }

    /// The person's answer to a folder's generated directories (`answerGenerated`): `ids` are
    /// the entries the window showed; ids the folder does not hold open change nothing.
    pub fn answer_generated(
        &mut self,
        folder: &str,
        ids: &[String],
        exclude: bool,
    ) -> Result<GeneratedAnswer, SyncError> {
        let now = self.now();
        let id = parse_folder(folder)?;
        let f = self
            .folders
            .get_mut(&id)
            .ok_or(SyncError::Invalid("unknown folder"))?;
        f.sync
            .answer_generated(ids, exclude, now, &mut *self.ports.store)
    }

    /// What an excluded directory's "sync again" names: its path, the entries the server and this
    /// disk both hold there ([`FolderSync::include_conflicts`], the most conflict copies that can
    /// come of it, which the window says afterwards) and the server's head the count is of. No
    /// question is asked on it any more; the call is still bound to it ([`Self::include_excluded`]).
    pub fn include_preview(&self, folder: &str, entry: &str) -> Result<IncludePreview, SyncError> {
        let f = self.folder(folder)?;
        let exclusion = f
            .sync
            .exclusions()
            .excluded
            .iter()
            .find(|e| e.place.is(entry))
            .ok_or(SyncError::Invalid("exclusion"))?;
        let path = generated_entry(&f.sync, &exclusion.place, exclusion.kind).path;
        let copies = f
            .sync
            .include_conflicts(&*f.fs, entry)
            .ok_or(SyncError::Invalid("exclusion"))?;
        Ok(IncludePreview {
            path,
            copies,
            head: f.sync.meta().remote_root.map(|r| r.to_hex()),
        })
    }

    /// Syncs an excluded directory again (`includeExcluded`), bound to the preview taken a moment
    /// before it (`answered`): refused when the server's head moved since, or when more entries
    /// would now meet on both sides than the preview named (security re-check N-new-2). Nothing
    /// asks the person in between; where the versions differ both stay, the local one as a
    /// conflict copy.
    pub fn include_excluded(
        &mut self,
        folder: &str,
        entry: &str,
        answered: &IncludePreview,
    ) -> Result<(), SyncError> {
        let now = self.include_preview(folder, entry)?;
        if !preview_still_holds(&now, answered) {
            return Err(SyncError::Invalid("the folder changed since the question"));
        }
        let id = parse_folder(folder)?;
        let f = self
            .folders
            .get_mut(&id)
            .ok_or(SyncError::Invalid("unknown folder"))?;
        if !f.sync.include_excluded(entry, &mut *self.ports.store)? {
            return Err(SyncError::Invalid("exclusion"));
        }
        Ok(())
    }

    /// What the shell's question names before the old `.git` entries of a folder leave the
    /// server ([`crate::old_git`]): the folder's name, their files and bytes, and the server's
    /// head the numbers are of. The answer is bound to it ([`Self::remove_old_git`]).
    /// Refused in a state that stops the folder for a reason of its own
    /// ([`old_git_removable`]).
    pub fn old_git_preview(&self, folder: &str) -> Result<OldGitPreview, SyncError> {
        let f = self.folder(folder)?;
        if !old_git_removable(f.sync.state()) {
            return Err(SyncError::Invalid("the folder is stopped"));
        }
        let stats = crate::old_git::old_git_stats(f.sync.remote());
        Ok(OldGitPreview {
            folder_name: f.sync.meta().name.clone(),
            files: stats.files,
            bytes: stats.bytes,
            head: f.sync.meta().remote_root.map(|r| r.to_hex()),
        })
    }

    /// Removes the old `.git` entries of a folder from the server (`removeOldGit`): one
    /// ordinary commit of the server's tree without them, which no disk of version 0.2 or newer
    /// acts on, and whose dropped versions expire with the retention. Bound to the preview the
    /// person answered: refused when the server's head moved since or the entries grew, and in
    /// a state that stops the folder for a reason of its own ([`old_git_removable`]); with
    /// nothing left to remove it does nothing.
    pub fn remove_old_git(
        &mut self,
        folder: &str,
        answered: &OldGitPreview,
    ) -> Result<(), SyncError> {
        self.refuse_held(&parse_folder(folder)?)?;
        let now = self.old_git_preview(folder)?;
        if now.files == 0 && now.bytes == 0 {
            return Ok(());
        }
        if !old_git_preview_holds(&now, answered) {
            return Err(SyncError::Invalid("the folder changed since the question"));
        }
        self.with_ctx_writing(folder, |sync, cx| sync.remove_old_git(cx))
    }

    /// The account's notes folder (ADR 0003, section 6): of its folders of profile
    /// `hangar-note-1`, the one with the smallest folder ID ([`Account::notes_folder`]); `None`
    /// without an account or without such a folder. It may be held all the same (a profile
    /// contradiction); the snapshot's folder status says so.
    pub fn notes_folder(&self) -> Option<FolderId> {
        self.account.as_ref().and_then(Account::notes_folder)
    }

    /// Entries never synced (`listNotSynced`), and first the files an active folder holds back
    /// for looking encrypted, with the time they go out by themselves (ADR 0001, amendment
    /// "suspicious local changes").
    pub fn list_not_synced(&self, folder: &str) -> Result<Vec<NotSyncedEntry>, SyncError> {
        let f = self.folder(folder)?;
        let meta = f.sync.meta();
        let mut entries: Vec<NotSyncedEntry> = Vec::new();
        if Self::held_count(f) > 0 {
            let local = f.sync.local();
            for (id, at) in &meta.suspicious {
                let Some(path) = local.path(id).or_else(|| f.sync.synced().path(id)) else {
                    continue;
                };
                entries.push(NotSyncedEntry {
                    path: path.join("/"),
                    reason: "suspicious".into(),
                    until: Some(at.saturating_add(crate::folder::SUSPICIOUS_WINDOW_MS)),
                });
            }
            entries.sort_by(|a, b| a.path.cmp(&b.path));
        }
        entries.extend(meta.not_synced.iter().map(|(path, reason)| {
            NotSyncedEntry {
                path: path.clone(),
                reason: match reason.as_str() {
                    "link" => "link",
                    crate::profiled::NOT_SYNCED_TOO_LARGE => crate::profiled::NOT_SYNCED_TOO_LARGE,
                    _ => "system",
                }
                .into(),
                until: None,
            }
        }));
        Ok(entries)
    }

    /// The folder safety number of the current head (`getFolderNumber`), after one pull so it
    /// is never an outdated frontier; `None` without a connection.
    pub fn get_folder_number(&mut self, folder: &str) -> Result<Option<NumberRows>, SyncError> {
        let id = parse_folder(folder)?;
        if let Err(e) = self.tick_inner(false) {
            if e.is_offline() {
                return Ok(None);
            }
        }
        let account = self
            .account
            .as_ref()
            .ok_or(SyncError::NotSetUp("no account"))?;
        let f = self
            .folders
            .get(&id)
            .ok_or(SyncError::Invalid("unknown folder"))?;
        Ok(f.sync.view().frontier().map(|e| {
            NumberRows::of(&folder_safety_number(
                account.id(),
                &id,
                &e.commit,
                e.height,
            ))
        }))
    }

    /// The new place of a missing folder (`findMissingFolder`): the marker there must name the
    /// folder.
    pub fn relocate_folder(&mut self, folder: &str, path: &str) -> Result<bool, SyncError> {
        let id = parse_folder(folder)?;
        if self.persisted.notes_root == Some(id) {
            return Err(SyncError::Invalid("the notes folder is never moved"));
        }
        self.check_root(path, Some(id))?;
        let (fs, watcher) = (self.ports.fs)(Path::new(path))?;
        let mut buf = [0u8; 64];
        let n = fs
            .read_at(&crate::folder::marker_path(), 0, &mut buf)
            .unwrap_or(0);
        if &buf[..n] != id.to_hex().as_bytes() {
            return Ok(false);
        }
        let f = self
            .folders
            .get_mut(&id)
            .ok_or(SyncError::Invalid("unknown folder"))?;
        f.sync.discard_partials(&*f.fs);
        // A count of the old place lists nothing more there.
        f.counts.renew();
        f.fs = fs;
        f.watcher = watcher;
        f.path = path.to_owned();
        f.sync.clear_stop(&mut *self.ports.store)?;
        f.sync.request_full_scan();
        self.persisted.folders.retain(|(x, _)| *x != id);
        self.persisted.folders.push((id, path.to_owned()));
        self.save()?;
        Ok(true)
    }

    /// "Download again" for a missing folder (`redownloadFolder`, UX 8.2): the folder's old
    /// place, which the app created again, is filled from the server's tree. Nothing is deleted
    /// anywhere; files that are at the place already are joined as at a first sync (ADR 0001,
    /// section 3). Only for a folder that stopped because its place went missing.
    pub fn redownload_folder(&mut self, folder: &str) -> Result<(), SyncError> {
        let path = self.redownload_path(folder)?;
        let id = parse_folder(folder)?;
        self.check_root(&path, Some(id))?;
        let (fs, watcher) = (self.ports.fs)(Path::new(&path))?;
        let f = self
            .folders
            .get_mut(&id)
            .ok_or(SyncError::Invalid("unknown folder"))?;
        f.fs = fs;
        f.watcher = watcher;
        f.last_full_scan = 0;
        f.failed_rounds = 0;
        f.last_error = None;
        f.sync.forget_disk(&mut *self.ports.store)?;
        f.sync.write_marker(&*f.fs)
    }

    /// The place whose ignore file the app opens (`editIgnoreFile`): the path of a synced
    /// folder. Refused for the notes root: the app would make `.hangarignore` there, a file in
    /// Hangar's folder that Drive never writes (ADR 0003, section 5), and the profile's layout
    /// leaves it out anyway.
    pub fn ignore_file_root(&self, folder: &str) -> Result<String, SyncError> {
        if self.persisted.notes_root == Some(parse_folder(folder)?) {
            return Err(SyncError::Invalid(
                "the notes folder has no ignore list of its own",
            ));
        }
        Ok(self.folder(folder)?.path.clone())
    }

    /// The old place of a missing folder, for the app to create again before
    /// [`Self::redownload_folder`] (`redownloadFolder`); refused, before anything is created,
    /// for every folder "download again" is not for. The notes folder is one of them: Drive
    /// never creates its place and opens it only through the check of ADR 0003, section 5
    /// ([`Self::attach_notes_folder`], or a start with the consent).
    pub fn redownload_path(&self, folder: &str) -> Result<String, SyncError> {
        let id = parse_folder(folder)?;
        if self.persisted.notes_root == Some(id) {
            return Err(SyncError::Invalid(
                "the notes folder is never downloaded again",
            ));
        }
        self.refuse_held(&id)?;
        let f = self
            .folders
            .get(&id)
            .ok_or(SyncError::Invalid("unknown folder"))?;
        if f.sync.state() != FolderState::Stopped(StopReason::MarkerMissing) {
            return Err(SyncError::Invalid("the folder is not missing"));
        }
        // Before the app creates the place again ([`FolderSync::forget_disk`] refuses as well).
        if !f.sync.meta().suspicious.is_empty() {
            return Err(SyncError::Invalid(
                "files that look encrypted wait for a decision",
            ));
        }
        Ok(f.path.clone())
    }

    /// Checks `path` as a sync root against every other folder's root (security review M4);
    /// `except` is the folder that moves there.
    fn check_root(&self, path: &str, except: Option<FolderId>) -> Result<PathBuf, SyncError> {
        let existing: Vec<PathBuf> = self
            .persisted
            .folders
            .iter()
            .filter(|(id, _)| Some(*id) != except)
            .map(|(_, p)| PathBuf::from(p))
            .collect();
        Ok((self.ports.roots)(Path::new(path), &existing)?)
    }

    /// Whether `path` may become a sync root (`pickFolder`), with `except` the folder that would
    /// move there; `None` when it may. The window shows the reason before anything is created.
    pub fn check_folder(&self, path: &str, except: Option<&str>) -> Option<FolderRefusalView> {
        use crate::roots::RootError;
        let except = except.and_then(|f| FolderId::from_hex(f).ok());
        let error = match self.check_root(path, except) {
            Ok(_) => return None,
            Err(SyncError::Root(e)) => e,
            Err(_) => {
                return Some(FolderRefusalView {
                    reason: FolderRefusal::NoAccess,
                    folder: None,
                })
            }
        };
        let reason = match error {
            RootError::Unresolved(_) => FolderRefusal::NoAccess,
            RootError::Overlaps => FolderRefusal::Nested,
            RootError::DriveRoot => FolderRefusal::Root,
            // A shell junction is a system object to Windows Explorer, so the window says the
            // folder belongs to the system.
            RootError::HoldsIndex
            | RootError::System
            | RootError::OtherCloud(_)
            | RootError::ShellJunction => FolderRefusal::System,
        };
        let folder = if reason == FolderRefusal::Nested {
            self.overlapping_folder(path, except)
        } else {
            None
        };
        Some(FolderRefusalView { reason, folder })
    }

    /// The name of the synced folder `path` lies in or around.
    fn overlapping_folder(&self, path: &str, except: Option<FolderId>) -> Option<String> {
        let canonical = |p: &str| {
            std::fs::canonicalize(p)
                .map(|c| crate::roots::key(&c))
                .unwrap_or_else(|_| crate::roots::key(Path::new(p)))
        };
        let wanted = canonical(path);
        self.folders
            .iter()
            .filter(|(id, _)| Some(**id) != except)
            .find(|(_, f)| crate::roots::overlap(&wanted, &canonical(&f.path)))
            .map(|(_, f)| f.sync.meta().name.clone())
    }

    fn folder(&self, folder: &str) -> Result<&LocalFolder, SyncError> {
        let id = parse_folder(folder)?;
        self.folders
            .get(&id)
            .ok_or(SyncError::Invalid("unknown folder"))
    }

    // -- Problems ---------------------------------------------------------------------------

    /// The names of the held deletes (`listMassDelete`).
    pub fn list_mass_delete(&self, folder: &str) -> Result<Vec<String>, SyncError> {
        let f = self.folder(folder)?;
        Ok(f.sync
            .meta()
            .held
            .iter()
            .filter_map(|i| f.sync.synced().path_string(i))
            .collect())
    }

    /// The person's decision on held deletes (`resolveMassDelete`).
    pub fn resolve_mass_delete(&mut self, folder: &str, restore: bool) -> Result<u64, SyncError> {
        let id = parse_folder(folder)?;
        let f = self
            .folders
            .get_mut(&id)
            .ok_or(SyncError::Invalid("unknown folder"))?;
        Ok(f.sync.resolve_held(restore, &mut *self.ports.store)? as u64)
    }

    /// The paths of the held incoming file deletes (`listIncomingDelete`).
    pub fn list_incoming_delete(&self, folder: &str) -> Result<Vec<String>, SyncError> {
        let f = self.folder(folder)?;
        let synced = f.sync.synced();
        Ok(f.sync
            .meta()
            .incoming_held
            .iter()
            .filter(|i| synced.get(i).is_some_and(|n| !n.is_dir()))
            .filter_map(|i| synced.path_string(i))
            .collect())
    }

    /// The state of the held incoming deletes, for binding an approval to what the person saw
    /// ([`FolderSync::approve_incoming`]).
    pub fn incoming_delete_revision(&self, folder: &str) -> Result<u64, SyncError> {
        Ok(self.folder(folder)?.sync.meta().incoming_revision)
    }

    /// The person's decision on held incoming deletes (`resolveIncomingDelete`): `restore`
    /// brings the files back on every device with a new commit; otherwise exactly the deletes
    /// of `revision` are carried out here. Returns the files.
    pub fn resolve_incoming_delete(
        &mut self,
        folder: &str,
        restore: bool,
        revision: u64,
    ) -> Result<u64, SyncError> {
        if restore {
            return self.with_ctx_writing(folder, |sync, cx| sync.restore_incoming(cx));
        }
        let id = parse_folder(folder)?;
        let f = self
            .folders
            .get_mut(&id)
            .ok_or(SyncError::Invalid("unknown folder"))?;
        Ok(f.sync.approve_incoming(revision, &mut *self.ports.store)? as u64)
    }

    /// The held change of the ignore file the folder waits on, for binding a decision to what
    /// the person saw ([`FolderSync::resolve_ignore_held`]); `None` when none waits.
    pub fn ignore_held_revision(&self, folder: &str) -> Result<Option<u64>, SyncError> {
        Ok(self.folder(folder)?.sync.ignore_held().map(|(_, r)| r))
    }

    /// The person's decision on a held change of the ignore file (`resolveIgnoreChange`):
    /// `accept` puts it in effect here; otherwise the rules in effect go back into the file, for
    /// every device. Returns whether the decision applied to `revision`.
    pub fn resolve_ignore_change(
        &mut self,
        folder: &str,
        accept: bool,
        revision: u64,
    ) -> Result<bool, SyncError> {
        let id = parse_folder(folder)?;
        let now = self.now();
        let f = self
            .folders
            .get_mut(&id)
            .ok_or(SyncError::Invalid("unknown folder"))?;
        f.sync
            .resolve_ignore_held(&*f.fs, accept, revision, now, &mut *self.ports.store)
    }

    /// The stop for suspicious changes the folder waits on, for binding a decision to what the
    /// person saw ([`FolderSync::approve_suspicious`]).
    pub fn suspicious_revision(&self, folder: &str) -> Result<u64, SyncError> {
        Ok(self.folder(folder)?.sync.meta().suspicious_revision)
    }

    /// The person's decision after the folder stopped for changes that look encrypted
    /// (`resolveSuspicious`; ADR 0001, amendment "suspicious local changes"): `revert` puts the
    /// changed files in the recycle bin and brings the server's versions back; otherwise exactly
    /// the changes of `revision` go out. Returns the files restored or let go.
    pub fn resolve_suspicious(
        &mut self,
        folder: &str,
        revert: bool,
        revision: u64,
    ) -> Result<u64, SyncError> {
        if revert {
            return self.with_ctx_writing(folder, |sync, cx| {
                sync.revert_suspicious(revision, cx).map(|n| n as u64)
            });
        }
        let id = parse_folder(folder)?;
        let f = self
            .folders
            .get_mut(&id)
            .ok_or(SyncError::Invalid("unknown folder"))?;
        Ok(f.sync
            .approve_suspicious(revision, &mut *self.ports.store)? as u64)
    }

    /// Whether the server still shows an older state (`checkOlderState`).
    pub fn check_older_state(&mut self, folder: &str) -> Result<bool, SyncError> {
        let id = parse_folder(folder)?;
        let f = self
            .folders
            .get(&id)
            .ok_or(SyncError::Invalid("unknown folder"))?;
        Ok(matches!(
            f.sync.state(),
            FolderState::Stopped(StopReason::OlderState)
        ))
    }

    /// The re-anchor after the person confirmed (`reanchor`), with how it ended.
    pub fn reanchor(&mut self, folder: &str) -> Result<ReanchorOutcome, SyncError> {
        let id = parse_folder(folder)?;
        let (Some(account), Some(server)) = (self.account.as_mut(), self.server.as_mut()) else {
            return Err(SyncError::NotSetUp("no account"));
        };
        let f = self
            .folders
            .get_mut(&id)
            .ok_or(SyncError::Invalid("unknown folder"))?;
        let mut cx = Ctx {
            account,
            server: server.as_mut(),
            keychain: &mut *self.ports.keychain,
            fs: &*f.fs,
            store: &mut *self.ports.store,
            clock: &*self.ports.clock,
            entropy: &mut *self.ports.entropy,
            settings: &self.folder_settings,
        };
        f.sync.reanchor(&mut cx)
    }

    /// The server key number of the key the server presents instead of the pinned one
    /// (`getServerNumber`, ADR 0001, section 6, "Pin rotation"), with the server CLI command
    /// that prints the number of the server's own key. The key comes from the aborted handshake
    /// and is trusted only once the person confirmed that both numbers match
    /// ([`Self::confirm_server_number`]).
    pub fn server_number(&mut self) -> Result<ServerNumberView, SyncError> {
        let server = self
            .account
            .as_ref()
            .and_then(Account::server_id)
            .ok_or(SyncError::NotSetUp("no account"))?;
        let mut seen = self.server.as_ref().and_then(|s| s.seen_pin());
        if seen.is_none() {
            // One more attempt shows the server's key again.
            if let Err(e) = self.tick_inner(false) {
                self.note_net(&e);
            }
            seen = self.server.as_ref().and_then(|s| s.seen_pin());
        }
        let pin = seen.ok_or(SyncError::Invalid("the server presents no other key"))?;
        self.server_candidate = Some(pin);
        Ok(ServerNumberView {
            number: NumberRows::of(&server_key_number(&server, &pin)),
            command: SERVER_NUMBER_COMMAND.to_owned(),
            pin,
        })
    }

    /// The person confirmed that the server number matches the server CLI's
    /// (`confirmServerNumber`): the key whose number was shown becomes the pin, and the device
    /// connects with it. Never any other key: `expected_pin` is the pin of the number the
    /// person compared ([`ServerNumberView::pin`]), and it is taken only while it is still the
    /// candidate of the last shown number (security review N7). A number shown again for
    /// another key in between, by another window call or because the server presented another
    /// key, makes this fail and keeps the old pin.
    pub fn confirm_server_number(&mut self, expected_pin: &[u8; 32]) -> Result<(), SyncError> {
        let candidate = self
            .server_candidate
            .ok_or(SyncError::Invalid("no server number was shown"))?;
        // A pin is a public key hash, not a secret: a plain comparison is enough.
        if candidate != *expected_pin {
            return Err(SyncError::Invalid(
                "the server number shown is not the one confirmed",
            ));
        }
        self.server_candidate = None;
        let url = self
            .persisted
            .server_url
            .clone()
            .ok_or(SyncError::NotSetUp("no server"))?;
        self.take_server(&url, Some(candidate));
        self.save()?;
        self.connect()?;
        self.pin_mismatch = false;
        Ok(())
    }

    /// The new server identity from a pairing offer of a device that still connects
    /// (`fixServerWithOffer`, ADR 0001, section 6, "Pin rotation"): only the server URL and the
    /// pin are taken, and only from an offer of this account and server whose signature verifies
    /// against a current, regular device of the verified log. This device does not pair again.
    pub fn fix_server_with_offer(
        &mut self,
        link: &str,
    ) -> Result<ApiResult<(), FixServerError>, SyncError> {
        let Some(offer) = crate::links::parse_pairing_link(link)
            .ok()
            .and_then(|bytes| PairingOffer::decode(&bytes).ok())
        else {
            return Ok(ApiResult::Err(FixServerError::NotALink));
        };
        if offer
            .check_fresh(u64::try_from(self.now()).unwrap_or(0))
            .is_err()
        {
            return Ok(ApiResult::Err(FixServerError::Expired));
        }
        let account = self
            .account
            .as_ref()
            .ok_or(SyncError::NotSetUp("no account"))?;
        let server = account
            .server_id()
            .ok_or(SyncError::NotSetUp("the server ID is not known yet"))?;
        let address = match offer.server_address(account.state(), &server) {
            Ok(address) => address,
            Err(PairingError::AheadOfLog { .. }) => {
                match self.address_after_log_check(&offer, &server)? {
                    Some(address) => address,
                    None => return Ok(ApiResult::Err(FixServerError::OtherAccount)),
                }
            }
            Err(_) => return Ok(ApiResult::Err(FixServerError::OtherAccount)),
        };
        self.take_server(address.url.as_str(), address.spki_pin);
        self.save()?;
        self.connect()?;
        self.pin_mismatch = false;
        self.server_candidate = None;
        Ok(ApiResult::Ok(()))
    }

    /// An offer whose log head is newer than this device's verified log (ADR 0001, section 6).
    /// The offer's signature is checked before anything of the offered server is used
    /// (security review M2): the log is read through a temporary connection to the offered
    /// address into a fresh `AccountState`, which must contain this device's own verified head,
    /// and the offer is checked against that state. Nothing is stored and the account is not
    /// refreshed, so a forged offer that points at a server of the attacker's changes no feed
    /// cursor, record or log of this device; the old address stays on any failure. Only once
    /// the address is taken does the normal refresh read the log through it.
    fn address_after_log_check(
        &mut self,
        offer: &PairingOffer,
        server: &ServerId,
    ) -> Result<Option<ServerAddress>, SyncError> {
        let account = self
            .account
            .as_ref()
            .ok_or(SyncError::NotSetUp("no account"))?;
        let own_head = account.log_head()?;
        let mut config =
            ServerConfig::new(offer.content.server_url.as_str(), offer.content.spki_pin)?;
        config.server = Some(*server);
        let identity = DeviceIdentity::import(&account.identity().export())
            .map_err(|_| SyncError::Corrupt("device identity".into()))?;
        let session = SessionIdentity {
            account: *account.id(),
            device: *account.device(),
            prover: prover(identity),
        };
        let checked = (self.ports.server)(&config, Some(session))
            .map_err(SyncError::from)
            .and_then(|mut temporary| {
                let state = crate::recovery::fetch_log(temporary.as_mut(), *account.id())?;
                // Verified from this device's own anchor: the log it already verified.
                state.check_anchor(&own_head)?;
                Ok(offer.server_address(&state, server).ok())
            });
        match checked {
            Ok(address) => Ok(address),
            Err(e) if e.is_offline() => Err(e),
            Err(_) => Ok(None),
        }
    }

    /// Hides a warning on this device only (`dismissSuspect`; ADR 0001, section 5: no shared
    /// dismissal). Only a warning the engine shows right now and that may be hidden (follow-up
    /// check N-3): an ID the window makes up would otherwise hide a warning before it appears,
    /// and "removed, the server says" is only ever confirmed, never hidden. The list keeps the
    /// newest [`MAX_DISMISSED`] IDs.
    pub fn dismiss_warning(&mut self, warning_id: &str) -> Result<(), SyncError> {
        let shown = self.snapshot().warnings;
        let warning = shown
            .iter()
            .find(|w| self::warning_id(w) == warning_id)
            .ok_or(SyncError::Invalid("no such warning is shown"))?;
        // Acknowledged, not hidden: the folder forgets the entries it named, and the next
        // directory excluded without a question shows the notice again.
        if let Warning::GeneratedExcluded { folder_id, .. } = warning {
            let id = parse_folder(folder_id)?;
            let f = self
                .folders
                .get_mut(&id)
                .ok_or(SyncError::Invalid("unknown folder"))?;
            return f.sync.acknowledge_excluded(&mut *self.ports.store);
        }
        // Seen, not hidden: the next change of the ignore file is named again.
        if let Warning::IgnoreChanged { folder_id, .. } = warning {
            let id = parse_folder(folder_id)?;
            let f = self
                .folders
                .get_mut(&id)
                .ok_or(SyncError::Invalid("unknown folder"))?;
            return f.sync.acknowledge_ignore_change(&mut *self.ports.store);
        }
        if !dismissible(warning) {
            return Err(SyncError::Invalid("this warning cannot be hidden"));
        }
        remember_dismissed(&mut self.persisted.dismissed, warning_id);
        self.save()
    }

    // -- Conflicts and names ----------------------------------------------------------------

    /// The conflicts still open, without the copies an answer removed already.
    fn conflict_groups(f: &LocalFolder) -> Vec<(ItemId, Vec<ItemId>)> {
        let mut groups = conflict_groups_in(f.sync.local(), &f.sync.excluded());
        for (_, copies) in &mut groups {
            copies.retain(|c| !f.settled.contains(c));
        }
        groups.retain(|(_, copies)| !copies.is_empty());
        groups
    }

    /// Refuses an action that deletes on the word that the server holds the content: a stopped
    /// folder knows only what the server once held (security review of the one answer, H2).
    fn refuse_stopped(f: &LocalFolder) -> Result<(), SyncError> {
        match f.sync.state() {
            FolderState::Active | FolderState::Paused => Ok(()),
            FolderState::Stopped(_) => Err(SyncError::NotSetUp("the folder is stopped")),
        }
    }

    /// Every conflict group (`listConflicts`).
    pub fn list_conflicts(&self) -> Vec<ConflictGroup> {
        let mut out = Vec::new();
        for (fid, f) in &self.folders {
            let tree = f.sync.local();
            for (original, copies) in Self::conflict_groups(f) {
                let Some(orig) = tree.get(&original) else {
                    continue;
                };
                let version = |id: &ItemId, is_original: bool| {
                    let node = tree.get(id)?;
                    let (modified, size) =
                        node.kind.file().map_or((0, 0), |v| (v.mtime_ms, v.size));
                    Some(ConflictVersion {
                        id: hex_id(id),
                        name: node.name.clone(),
                        device: String::new(),
                        modified,
                        size,
                        original: is_original,
                    })
                };
                let case_only = copies.iter().all(|c| {
                    tree.get(c).is_some_and(|n| {
                        n.kind == orig.kind
                            && hangar_drive_protocol::name::collision(&n.name, &orig.name).is_some()
                    })
                });
                let mut versions: Vec<ConflictVersion> =
                    version(&original, true).into_iter().collect();
                versions.extend(copies.iter().filter_map(|c| version(c, false)));
                let compare = Self::comparable(f, std::iter::once(&original).chain(&copies));
                out.push(ConflictGroup {
                    id: format!("{fid}:{original}"),
                    folder_id: hex_id(fid),
                    folder_name: f.sync.meta().name.clone(),
                    path: tree.path_string(&original).unwrap_or_default(),
                    kind: if case_only {
                        ConflictKind::CaseOnly
                    } else {
                        ConflictKind::Content
                    },
                    versions,
                    compare,
                });
            }
        }
        out
    }

    /// The comparison every one of `items` allows by its first bytes on the disk
    /// ([`crate::compare::sniff`]); `None` when one is of another kind, over its limit, or
    /// cannot be read.
    fn comparable<'a>(
        f: &LocalFolder,
        mut items: impl Iterator<Item = &'a ItemId>,
    ) -> Option<crate::compare::CompareKind> {
        let tree = f.sync.local();
        items.try_fold(None, |kind, id| {
            let path = tree.path(id)?;
            let (head, size) = crate::compare::read_head(&*f.fs, &path).ok()??;
            let this = crate::compare::sniff(&head, size)?;
            match kind {
                Some(seen) if seen != this => None,
                _ => Some(Some(this)),
            }
        })?
    }

    /// Both versions' contents for the side by side view (`compareConflict`): the original of
    /// `group_id` and its copy `version`. Only a group [`Self::list_conflicts`] shows and one of
    /// its copies can be named, never a path, and nothing on or below an ignored or excluded
    /// entry is read (the rule of [`Self::keep_conflict_version`]). Reads at most the limits of
    /// [`crate::compare`]; a version that went away or changed past them since the list is an
    /// [`crate::compare::Comparison::Unavailable`].
    pub fn compare_conflict(
        &self,
        group_id: &str,
        version: &str,
    ) -> Result<crate::compare::Comparison, SyncError> {
        use crate::compare::{read_version, Comparison, Content, Stamps, Unavailable};
        let (fid, original) = Self::split_group(group_id)?;
        let copy = ItemId::from_hex(version).map_err(|_| SyncError::Invalid("item id"))?;
        let f = self
            .folders
            .get(&fid)
            .ok_or(SyncError::Invalid("unknown folder"))?;
        let copies = Self::conflict_groups(f)
            .into_iter()
            .find_map(|(o, copies)| (o == original).then_some(copies))
            .ok_or(SyncError::Invalid("unknown conflict"))?;
        if !copies.contains(&copy) {
            return Err(SyncError::Invalid("version"));
        }
        let tree = f.sync.local();
        let excluded = f.sync.excluded().paths_in(tree);
        let path = |id: &ItemId| -> Result<Vec<String>, SyncError> {
            let path = tree.path(id).ok_or(SyncError::Invalid("version"))?;
            if hangar_drive_protocol::name::is_ignored_path(&path) || excluded.covers(&path) {
                return Err(SyncError::Invalid("version"));
            }
            Ok(path)
        };
        let (original_path, copy_path) = (path(&original)?, path(&copy)?);
        let first = match read_version(&*f.fs, &original_path)? {
            Ok(version) => version,
            Err(reason) => return Ok(Comparison::Unavailable(reason)),
        };
        let second = match read_version(&*f.fs, &copy_path)? {
            Ok(version) => version,
            Err(reason) => return Ok(Comparison::Unavailable(reason)),
        };
        let stamps = Stamps {
            original: first.stamp,
            other: second.stamp,
        };
        Ok(match (first.content, second.content) {
            (Content::Text(original), Content::Text(other)) => Comparison::Text {
                original,
                other,
                stamps,
            },
            (Content::Image(original), Content::Image(other)) => Comparison::Image {
                original,
                other,
                stamps,
            },
            _ => Comparison::Unavailable(Unavailable::Unsupported),
        })
    }

    /// The folder and the path of a listed conflict's original, for showing it in the file
    /// manager (`openConflict`): no file is read, unlike [`Self::list_conflicts`].
    pub fn conflict_location(&self, group_id: &str) -> Result<(String, String), SyncError> {
        let (fid, original) = Self::split_group(group_id)?;
        let f = self
            .folders
            .get(&fid)
            .ok_or(SyncError::Invalid("unknown folder"))?;
        if !Self::conflict_groups(f).iter().any(|(o, _)| *o == original) {
            return Err(SyncError::Invalid("unknown conflict"));
        }
        let path = f
            .sync
            .local()
            .path_string(&original)
            .ok_or(SyncError::Invalid("unknown conflict"))?;
        Ok((hex_id(&fid), path))
    }

    fn split_group(group_id: &str) -> Result<(FolderId, ItemId), SyncError> {
        let (f, i) = group_id
            .split_once(':')
            .ok_or(SyncError::Invalid("group id"))?;
        Ok((
            parse_folder(f)?,
            ItemId::from_hex(i).map_err(|_| SyncError::Invalid("item id"))?,
        ))
    }

    /// "Keep both" (`keepBothConflict`): every copy of the group drops its link.
    pub fn keep_both_conflict(&mut self, group_id: &str) -> Result<(), SyncError> {
        let (fid, original) = Self::split_group(group_id)?;
        self.refuse_held(&fid)?;
        let f = self
            .folders
            .get_mut(&fid)
            .ok_or(SyncError::Invalid("unknown folder"))?;
        let copies: Vec<ItemId> = f
            .sync
            .local()
            .iter()
            .filter(|(_, n)| n.conflict_of == Some(original))
            .map(|(id, _)| *id)
            .collect();
        for copy in copies {
            f.sync.drop_conflict_link(&copy, &mut *self.ports.store)?;
        }
        Ok(())
    }

    /// One answer for every conflict of every folder (`settleConflicts`), so nobody has to go
    /// through a list. Works for at most [`SETTLE_BUDGET_MS`] and says what is left. `shown` is
    /// the number the window showed: "Newest" never removes more copies than that, so conflicts
    /// added since are asked about first.
    ///
    /// "Newest" decides only between versions the server holds exactly as they are on this disk,
    /// so whatever it removes stays restorable through the history; a group with a version that
    /// is not synced yet, changed since the scan or cannot be deleted is left for the next call.
    /// What is no copy by its place and name ([`Self::decidable`]) is never decided by its time:
    /// those files stay, each on its own. Stopped folders are left alone.
    pub fn settle_conflicts(
        &mut self,
        choice: ConflictChoice,
        shown: u64,
    ) -> Result<ConflictsSettled, SyncError> {
        let until = self.ports.clock.now_ms().saturating_add(SETTLE_BUDGET_MS);
        let mut total = ConflictsSettled::default();
        let mut may_remove = shown;
        let folders: Vec<FolderId> = self.folders.keys().copied().collect();
        for fid in folders {
            let held = self.refuse_held(&fid).is_err();
            let Some(f) = self.folders.get_mut(&fid) else {
                continue;
            };
            let groups = Self::conflict_groups(f);
            if Self::refuse_stopped(f).is_err() {
                continue;
            }
            if held {
                total.left += copies_in(&groups);
                continue;
            }
            let mut removed: Vec<ItemId> = Vec::new();
            let mut unlinked = false;
            let mut touched = false;
            let mut groups = groups;
            groups.sort_by_key(|(original, _)| f.stuck.contains(original));
            for (original, copies) in groups {
                let count = copies.len() as u64;
                if self.ports.clock.now_ms() > until {
                    total.left += count;
                    continue;
                }
                let decided = match choice {
                    ConflictChoice::Both => None,
                    ConflictChoice::Newest => Self::decidable(f, &original, &copies),
                };
                let Some(versions) = decided else {
                    for copy in &copies {
                        unlinked |= f.sync.unlink_conflict(copy);
                    }
                    total.settled += count;
                    continue;
                };
                if count > may_remove {
                    total.left += count;
                    continue;
                }
                touched = true;
                let gone = settle_versions(f, &versions, &*self.ports.clock);
                let done = gone.len() as u64;
                if gone.is_empty() {
                    f.stuck.insert(original);
                } else {
                    f.stuck.remove(&original);
                }
                may_remove -= done;
                total.settled += done;
                total.left += count - done;
                removed.extend(gone);
            }
            if touched {
                // Also where only the original was written and no copy could go.
                f.sync.request_full_scan();
            }
            if !removed.is_empty() {
                f.settled.extend(removed.iter().copied());
                f.sync.approve_settled(removed, &mut *self.ports.store)?;
            } else if unlinked {
                f.sync.save_state(&mut *self.ports.store)?;
            }
        }
        Ok(total)
    }

    /// Ends the conflicts of `folders` whose versions all have the same content: there is
    /// nothing to decide, so nobody is asked and only the original stays. Nobody approved these
    /// deletes, so they go through the mass delete guard like any other; at most
    /// [`TIDY_COPIES`] of a folder go this way, each once, and none in a folder with a profile,
    /// whose files another app has its own rules for.
    fn tidy_equal_copies(&mut self, folders: &[FolderId]) -> Result<(), SyncError> {
        for fid in folders {
            if self.refuse_held(fid).is_err() {
                continue;
            }
            let Some(f) = self.folders.get_mut(fid) else {
                continue;
            };
            if f.sync.excluded().profile() != hangar_drive_protocol::profile::FolderProfile::Plain {
                continue;
            }
            let mut equal: Vec<Vec<DiskVersion>> = Self::conflict_groups(f)
                .into_iter()
                .filter_map(|(original, copies)| Self::decidable(f, &original, &copies))
                .filter(|versions| {
                    versions
                        .windows(2)
                        .all(|v| v[0].file.same_content(&v[1].file))
                })
                .collect();
            let mut kept = false;
            equal.retain(|versions| {
                let back = versions.iter().any(|v| f.tidied.contains(&v.item));
                if back {
                    for v in versions {
                        kept |= f.sync.unlink_conflict(&v.item);
                    }
                }
                !back
            });
            if kept {
                f.sync.save_state(&mut *self.ports.store)?;
            }
            if equal.iter().map(|v| v.len() - 1).sum::<usize>() > TIDY_COPIES {
                continue;
            }
            for versions in equal {
                let gone = settle_versions(f, &versions, &*self.ports.clock);
                if !gone.is_empty() {
                    f.settled.extend(gone.iter().copied());
                    f.tidied.extend(gone);
                    f.sync.request_full_scan();
                }
            }
        }
        Ok(())
    }

    /// The versions of a group as this device last read them, the original first; `None` unless
    /// every copy is a file next to the original with the name of a conflict copy of it. A link
    /// alone proves nothing: another device can set it on any file (security review of the one
    /// answer, H1 and M1).
    fn decidable(
        f: &LocalFolder,
        original: &ItemId,
        copies: &[ItemId],
    ) -> Option<Vec<DiskVersion>> {
        let tree = f.sync.local();
        let first = tree.get(original)?;
        let genuine = copies.iter().all(|c| {
            tree.get(c).is_some_and(|n| {
                n.parent == first.parent
                    && crate::names::is_conflict_copy_name(&n.name, &first.name)
            })
        });
        if !genuine {
            return None;
        }
        std::iter::once(original)
            .chain(copies)
            .map(|id| {
                Some(DiskVersion {
                    item: *id,
                    path: tree.path(id)?,
                    file: *tree.get(id)?.kind.file()?,
                    file_id: f.sync.file_id(id),
                })
            })
            .collect()
    }

    /// Publishes conflict links from `copies` to `original`, whatever they are: a compromised
    /// device that sets them on files of its choice.
    #[cfg(any(test, feature = "test-support"))]
    pub fn forge_conflicts(
        &mut self,
        folder: &str,
        original: &[String],
        copies: &[Vec<String>],
    ) -> Result<(), SyncError> {
        self.with_ctx(folder, |f, cx| {
            let mut tree = f.remote().clone();
            let first = tree
                .lookup(original)
                .ok_or(SyncError::Invalid("original"))?;
            for copy in copies {
                let id = tree.lookup(copy).ok_or(SyncError::Invalid("copy"))?;
                let mut node = tree.get(&id).cloned().ok_or(SyncError::Invalid("copy"))?;
                node.conflict_of = Some(first);
                tree.insert(id, node);
            }
            f.publish_tree(cx, tree)
        })
    }

    /// "Keep this" (`keepConflictVersion`): the original's file takes the chosen content and
    /// the copies are deleted; the other contents stay restorable through the history. Returns
    /// an undo token ([`Self::undo`]), empty when the server holds nothing of the group yet.
    ///
    /// `version` is the original or one of the group's copies, never any other item of the
    /// folder. `shown` is what the window showed: only the copies it listed are deleted, never
    /// one added since (security review of the comparison, H1). From the comparison it also
    /// names the stamps of both versions (N1): they must still be the bytes on the disk, and the
    /// original must not change after its stamp was read (R2); otherwise nothing is written or
    /// deleted and the answer is [`KeepRefused::Changed`](crate::compare::KeepRefused::Changed).
    ///
    /// Once anything changed on the disk, a copy that cannot be deleted (open in another program)
    /// stays in the group and the undo token still comes back: the list shows that copy again,
    /// and failing here would withhold the undo of a change already made. Only when nothing
    /// changed at all is the error returned.
    pub fn keep_conflict_version(
        &mut self,
        group_id: &str,
        version: &str,
        shown: Option<&crate::compare::ShownVersions>,
    ) -> Result<ApiResult<String, crate::compare::KeepRefused>, SyncError> {
        use crate::compare::{read_stamp, KeepRefused, Stamp, Stamper};
        let (fid, original) = Self::split_group(group_id)?;
        self.refuse_held(&fid)?;
        let chosen = ItemId::from_hex(version).map_err(|_| SyncError::Invalid("item id"))?;
        let id = |hex: &str| ItemId::from_hex(hex).map_err(|_| SyncError::Invalid("shown item id"));
        let stamp = |hex: &str| Stamp::parse(hex).ok_or(SyncError::Invalid("shown stamp"));
        let listed = shown
            .map(|s| {
                s.copies
                    .iter()
                    .map(|c| id(c))
                    .collect::<Result<BTreeSet<_>, _>>()
            })
            .transpose()?;
        let compared = shown
            .and_then(|s| s.compared.as_ref())
            .map(|c| -> Result<_, SyncError> {
                Ok((
                    stamp(&c.original)?,
                    id(&c.other.id)?,
                    stamp(&c.other.stamp)?,
                ))
            })
            .transpose()?;
        let f = self
            .folders
            .get_mut(&fid)
            .ok_or(SyncError::Invalid("unknown folder"))?;
        Self::refuse_stopped(f)?;
        let tree = f.sync.local().clone();
        // The group as the server holds it now, for the undo: the original and every copy.
        let before = UndoState::of(
            f.sync.remote(),
            std::iter::once(original).chain(
                tree.iter()
                    .filter(|(_, n)| n.conflict_of == Some(original))
                    .map(|(id, _)| *id),
            ),
        );
        let orig_path = tree.path(&original).ok_or(SyncError::Invalid("original"))?;
        // This writes and deletes on the disk directly, past the executor's guard, so it checks
        // the same rule itself: nothing on or below an ignored entry (a `.git` hook that a
        // crafted conflict link names) or a directory this device excludes is ever written or
        // deleted (security review of the `.git` exclusion, N1).
        let excluded = f.sync.excluded().paths_in(&tree);
        let refused = |path: &[String]| {
            hangar_drive_protocol::name::is_ignored_path(path) || excluded.covers(path)
        };
        if refused(&orig_path) {
            return Err(SyncError::Invalid("original"));
        }
        let mut copies: Vec<(ItemId, Vec<String>, FileVersion)> = tree
            .iter()
            .filter(|(_, n)| n.conflict_of == Some(original))
            .filter_map(|(id, n)| Some((*id, tree.path(id)?, *n.kind.file()?)))
            .collect();
        if copies.iter().any(|(_, path, _)| refused(path)) {
            return Err(SyncError::Invalid("version"));
        }
        // A stale or made-up ID would otherwise copy any file of the folder over the original,
        // and a copy the window did not list was never offered.
        let offered = |id: &ItemId| listed.as_ref().is_none_or(|l| l.contains(id));
        if chosen != original
            && !(copies.iter().any(|(id, _, _)| *id == chosen) && offered(&chosen))
        {
            return Err(SyncError::Invalid("version"));
        }
        // From the comparison: the original's metadata from the handle its stamp was read
        // through, which the write expects, and the stamp of the copy written over it.
        let mut orig_seen = None;
        let mut chosen_stamp = None;
        if let Some((original_stamp, other, other_stamp)) = compared {
            if (chosen != original && chosen != other) || !offered(&other) {
                return Err(SyncError::Invalid("version"));
            }
            let Some((_, other_path, _)) = copies.iter().find(|(id, _, _)| *id == other) else {
                return Ok(ApiResult::Err(KeepRefused::Changed));
            };
            match read_stamp(&*f.fs, &orig_path)? {
                Some((now, stat)) if now == original_stamp => orig_seen = Some(stat),
                _ => return Ok(ApiResult::Err(KeepRefused::Changed)),
            }
            if read_stamp(&*f.fs, other_path)?.map(|(now, _)| now) != Some(other_stamp) {
                return Ok(ApiResult::Err(KeepRefused::Changed));
            }
            if chosen == other {
                chosen_stamp = Some(other_stamp);
            }
        }
        copies.retain(|(id, _, _)| offered(id));
        if chosen != original {
            let chosen_path = tree.path(&chosen).ok_or(SyncError::Invalid("version"))?;
            if refused(&chosen_path) {
                return Err(SyncError::Invalid("version"));
            }
            let orig_stat = match orig_seen {
                Some(stat) => stat,
                None => {
                    f.fs.stat(&orig_path)?
                        .ok_or(SyncError::Invalid("original"))?
                }
            };
            let size = f.fs.stat(&chosen_path)?.map_or(0, |s| s.size);
            let fs = &*f.fs;
            let mut buf = vec![0u8; usize::try_from(size.clamp(1, 64 * 1024 * 1024)).unwrap_or(1)];
            let mut offset = 0u64;
            // The stamp is taken of the very bytes written, so a copy changed after the check
            // above is caught too; the failed fill leaves the original as it was.
            let mut stamper = chosen_stamp.map(|_| Stamper::default());
            let mut differs = false;
            let mut fill = |w: &mut dyn std::io::Write| -> Result<(), FsError> {
                loop {
                    let n = fs.read_at(&chosen_path, offset, &mut buf)?;
                    if n == 0 {
                        if let (Some(stamper), Some(want)) = (stamper.take(), chosen_stamp) {
                            if stamper.finish() != want {
                                differs = true;
                                return Err(FsError::Changed);
                            }
                        }
                        return Ok(());
                    }
                    if let Some(stamper) = stamper.as_mut() {
                        stamper.update(&buf[..n]);
                    }
                    w.write_all(&buf[..n])
                        .map_err(|e| FsError::Io(e.to_string()))?;
                    offset += n as u64;
                }
            };
            let written = fs.write_atomic(
                &orig_path,
                &mut fill,
                orig_stat.mtime_ms.max(self.ports.clock.now_ms()),
                orig_stat.executable,
                Some(crate::ports::Expect {
                    size: orig_stat.size,
                    mtime_ms: orig_stat.mtime_ms,
                    file_id: orig_stat.file_id,
                }),
            );
            match written {
                Ok(_) => {}
                // From the comparison, an original that changed since its stamp is a change too.
                Err(FsError::Changed) if differs || compared.is_some() => {
                    return Ok(ApiResult::Err(KeepRefused::Changed));
                }
                Err(e) => return Err(e.into()),
            }
        }
        let mut changed_disk = chosen != original;
        let mut first_error = None;
        for (_, path, v) in &copies {
            let removed = f.fs.remove_file(
                path,
                crate::ports::Expect {
                    size: v.size,
                    mtime_ms: v.mtime_ms,
                    file_id: None,
                },
            );
            match removed {
                Ok(()) => changed_disk = true,
                Err(e) => {
                    first_error.get_or_insert(e);
                }
            }
        }
        if let (false, Some(error)) = (changed_disk, first_error) {
            return Err(error.into());
        }
        f.sync.request_full_scan();
        Ok(ApiResult::Ok(
            self.remember_undo(fid, Some(before)).unwrap_or_default(),
        ))
    }

    /// The items of `f` this device cannot hold and the person is asked about: not one hidden
    /// with "Ignore", and not one an ignore list covers (the folder's own file, the global
    /// list), which is not synced here whatever its name is. An entry that could not be stored
    /// before a list named it leaves the notice with the rule.
    fn name_issue_items(&self, fid: &FolderId, f: &LocalFolder) -> Vec<ItemId> {
        f.sync
            .unlisted_cannot_sync()
            .into_iter()
            .filter(|i| !self.persisted.ignored_names.contains(&format!("{fid}:{i}")))
            .collect()
    }

    /// Items this device cannot hold (`listNameIssues`).
    pub fn list_name_issues(&self) -> Vec<NameIssue> {
        let mut out = Vec::new();
        for (fid, f) in &self.folders {
            let remote = f.sync.remote();
            for item in &self.name_issue_items(fid, f) {
                let id = format!("{fid}:{item}");
                let Some(node) = remote.get(item) else {
                    continue;
                };
                let dir = if node.parent == ROOT {
                    String::new()
                } else {
                    remote.path_string(&node.parent).unwrap_or_default()
                };
                let reason = name_reason(&node.name);
                out.push(NameIssue {
                    id,
                    folder_id: hex_id(fid),
                    folder_name: f.sync.meta().name.clone(),
                    dir,
                    name: node.name.clone(),
                    reason,
                    device: String::new(),
                });
            }
        }
        out
    }

    /// Renames an item this device cannot hold, on the server, for every device
    /// (`renameNameIssue`).
    pub fn rename_name_issue(
        &mut self,
        issue_id: &str,
        name: &str,
    ) -> Result<ApiResult<(), RenameError>, SyncError> {
        // A name on the ignore list (`.git` above all) would vanish from every disk and sync
        // nothing; it is refused like a name no device can hold.
        if hangar_drive_protocol::name::check_name(name).is_err()
            || windows_problem(name).is_some()
            || hangar_drive_protocol::name::is_ignored(name, true)
        {
            return Ok(ApiResult::Err(RenameError::Invalid));
        }
        let (fid, item) = Self::split_group(issue_id)?;
        self.refuse_held(&fid)?;
        let (Some(account), Some(server)) = (self.account.as_mut(), self.server.as_mut()) else {
            return Err(SyncError::NotSetUp("no account"));
        };
        let f = self
            .folders
            .get_mut(&fid)
            .ok_or(SyncError::Invalid("unknown folder"))?;
        let mut tree = f.sync.remote().clone();
        let mut node = tree.get(&item).cloned().ok_or(SyncError::Invalid("item"))?;
        if !tree
            .colliding_children(&node.parent, name, &item)
            .is_empty()
        {
            return Ok(ApiResult::Err(RenameError::Exists));
        }
        node.name = name.to_owned();
        node.conflict_of = None;
        tree.insert(item, node);
        let mut cx = Ctx {
            account,
            server: server.as_mut(),
            keychain: &mut *self.ports.keychain,
            fs: &*f.fs,
            store: &mut *self.ports.store,
            clock: &*self.ports.clock,
            entropy: &mut *self.ports.entropy,
            settings: &self.folder_settings,
        };
        f.sync.publish_tree(&mut cx, tree)?;
        f.sync.clear_cannot_sync(&item, &mut *self.ports.store)?;
        Ok(ApiResult::Ok(()))
    }

    /// Hides a name issue on this device (`ignoreNameIssue`).
    pub fn ignore_name_issue(&mut self, issue_id: &str) -> Result<(), SyncError> {
        self.persisted.ignored_names.insert(issue_id.to_owned());
        self.save()
    }

    // -- Restore ----------------------------------------------------------------------------

    /// Refuses a person's action that writes (a restore, an undo, a conflict decision, a
    /// rename, a download again, a pause or a resume) on a folder that is held whatever its own
    /// state says: by its profile ([`Account::profile_hold`], ADR 0003, section 6), where it
    /// would commit or write without the folder's rules, or by a ring only a newer app reads
    /// ([`Account::needs_newer_app`]). Reading the history stays possible, and so do stopping
    /// the folder on this device, moving it and deleting it everywhere, which commit nothing to
    /// it; the folder's own rounds are held already.
    fn refuse_held(&self, folder: &FolderId) -> Result<(), SyncError> {
        let Some(account) = self.account.as_ref() else {
            return Ok(());
        };
        if account.needs_newer_app(folder) {
            return Err(SyncError::NotSetUp(crate::account::NEEDS_NEWER_APP));
        }
        if account.profile_hold(folder).is_some() {
            return Err(SyncError::NotSetUp(crate::account::PROFILE_HELD));
        }
        Ok(())
    }

    /// [`Self::with_ctx`] for an action that writes: refused on a folder its profile holds
    /// ([`Self::refuse_held`]).
    fn with_ctx_writing<T>(
        &mut self,
        folder: &str,
        f: impl FnOnce(&mut FolderSync, &mut Ctx<'_>) -> Result<T, SyncError>,
    ) -> Result<T, SyncError> {
        self.refuse_held(&parse_folder(folder)?)?;
        self.with_ctx(folder, f)
    }

    fn with_ctx<T>(
        &mut self,
        folder: &str,
        f: impl FnOnce(&mut FolderSync, &mut Ctx<'_>) -> Result<T, SyncError>,
    ) -> Result<T, SyncError> {
        let id = parse_folder(folder)?;
        let (Some(account), Some(server)) = (self.account.as_mut(), self.server.as_mut()) else {
            return Err(SyncError::NotSetUp("no account"));
        };
        let lf = self
            .folders
            .get_mut(&id)
            .ok_or(SyncError::Invalid("unknown folder"))?;
        let mut cx = Ctx {
            account,
            server: server.as_mut(),
            keychain: &mut *self.ports.keychain,
            fs: &*lf.fs,
            store: &mut *self.ports.store,
            clock: &*self.ports.clock,
            entropy: &mut *self.ports.entropy,
            settings: &self.folder_settings,
        };
        f(&mut lf.sync, &mut cx)
    }

    /// The names of the devices the verified log lists as current, for the restore views; a
    /// device no longer in it has none.
    fn current_device_names(&self) -> BTreeMap<DeviceId, String> {
        self.account
            .as_ref()
            .map(|a| {
                a.state()
                    .current_devices()
                    .map(|d| (d.id, a.device_display_name(&d.id).unwrap_or_default()))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The folder's history, newest first, at most `limit` entries (`getTimeline`).
    pub fn get_timeline(&mut self, folder: &str, limit: usize) -> Result<Timeline, SyncError> {
        self.timeline(folder, None, limit)
    }

    /// The history of the file at `path` ("All versions of this file"): of the folder's newest
    /// `limit` entries, those that hold a new state of it, newest first. An entry that changed
    /// only other files, or deleted this one, holds no version of it to restore; an entry whose
    /// tree has expired cannot tell and only counts as expired.
    pub fn get_file_timeline(
        &mut self,
        folder: &str,
        path: &str,
        limit: usize,
    ) -> Result<Timeline, SyncError> {
        let path: Vec<String> = path
            .split('/')
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        if path.is_empty() {
            return Err(SyncError::Invalid("path"));
        }
        self.timeline(folder, Some(&path), limit)
    }

    fn timeline(
        &mut self,
        folder: &str,
        file: Option<&[String]>,
        limit: usize,
    ) -> Result<Timeline, SyncError> {
        let names = self.current_device_names();
        self.with_ctx(folder, |sync, cx| {
            let heads: Vec<crate::folder::TimelineRec> = sync
                .meta()
                .timeline
                .iter()
                .filter(|t| !t.side)
                .rev()
                .take(limit.max(1) + 1)
                .cloned()
                .collect();
            let mut entries = Vec::new();
            let mut expired = 0u64;
            let mut trees: Vec<Option<Tree>> = Vec::new();
            for t in &heads {
                trees.push(sync.tree_at(cx, &t.commit).ok());
            }
            for (i, t) in heads.iter().enumerate().take(limit.max(1)) {
                let now = trees.get(i).and_then(Option::as_ref);
                let before = trees.get(i + 1).and_then(Option::as_ref);
                let (changed, added, deleted) = match entry_view(now, before, file, diff_counts) {
                    EntryView::Shown(counts) => counts,
                    EntryView::Left => continue,
                    // In the history of one file an expired entry is left out, and it counts
                    // although it may never have touched the file: its tree is gone, so nothing
                    // tells. "Older versions are gone" can thus overstate there, never hide one.
                    EntryView::Expired => {
                        expired += 1;
                        if file.is_some() {
                            continue;
                        }
                        (0, 0, 0)
                    }
                };
                entries.push(TimelineEntry {
                    id: t.commit.to_hex(),
                    at: t.seen_at_ms,
                    device: names.get(&t.device).cloned().unwrap_or_default(),
                    changed,
                    added,
                    deleted,
                    reanchored: t.reanchor,
                });
            }
            Ok(Timeline {
                entries,
                expired_count: expired,
                retention_days: 30,
            })
        })
    }

    /// The tree of a timeline entry compared with now (`getTreeAt`).
    pub fn get_tree_at(&mut self, folder: &str, entry: &str) -> Result<VersionTree, SyncError> {
        let commit = hangar_drive_protocol::ids::CommitId::from_hex(entry)
            .map_err(|_| SyncError::Invalid("entry"))?;
        self.with_ctx(folder, |sync, cx| {
            let old = sync.tree_at(cx, &commit)?;
            let now = sync.remote();
            let mut nodes = Vec::new();
            let (mut changed, mut missing) = (0, 0);
            let mut ids: Vec<ItemId> = old.ids().copied().collect();
            ids.sort_by_key(|i| old.path_string(i));
            for id in ids {
                let Some(node) = old.get(&id) else { continue };
                let diff = match (&node.kind, now.get(&id)) {
                    (_, None) => FileDiff::Missing,
                    (NodeKind::File(a), Some(n)) => match n.kind.file() {
                        Some(b) if a.same_content(b) => FileDiff::Same,
                        Some(b) if b.mtime_ms > a.mtime_ms => FileDiff::Newer,
                        _ => FileDiff::Different,
                    },
                    (NodeKind::Directory, Some(_)) => FileDiff::Same,
                };
                if !node.is_dir() {
                    match diff {
                        FileDiff::Missing => missing += 1,
                        FileDiff::Different | FileDiff::Newer => changed += 1,
                        FileDiff::Same => {}
                    }
                }
                nodes.push(TreeNode {
                    path: old.path_string(&id).unwrap_or_default(),
                    name: node.name.clone(),
                    depth: u32::try_from(old.depth(&id)).unwrap_or(u32::MAX),
                    kind: if node.is_dir() {
                        TreeNodeKind::Dir
                    } else {
                        TreeNodeKind::File
                    },
                    diff,
                });
            }
            Ok(VersionTree {
                nodes,
                changed,
                missing,
            })
        })
    }

    /// Restores one file or directory of a timeline entry (`restoreFile`). The answer carries
    /// an undo token; a restore the upload budget holds back waits as a job.
    pub fn restore_file(
        &mut self,
        folder: &str,
        entry: &str,
        path: &str,
    ) -> Result<RestoreOutcome, SyncError> {
        let id = parse_folder(folder)?;
        let kind = RestoreKind::File {
            entry: CommitId::from_hex(entry).map_err(|_| SyncError::Invalid("entry"))?,
            path: path
                .split('/')
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect(),
        };
        let result = self.run_restore(id, &kind);
        Ok(self.restore_answer(id, kind, result))
    }

    /// What [`Self::reset_folder`] to `entry` would change, for the native question asked
    /// before every reset (follow-up check N-1): the folder's name and how many files of its
    /// current state the entry does not hold, which disappear on every device.
    pub fn reset_folder_preview(
        &mut self,
        folder: &str,
        entry: &str,
    ) -> Result<ResetPreview, SyncError> {
        let commit = CommitId::from_hex(entry).map_err(|_| SyncError::Invalid("entry"))?;
        self.with_ctx(folder, |sync, cx| {
            let old = sync.tree_at(cx, &commit)?;
            // The history leaves out what this device ignores, and a reset carries it over.
            let now = crate::ignored::without_ignored(sync.remote(), &sync.excluded());
            let vanishing = now
                .iter()
                .filter(|(id, node)| !node.is_dir() && !old.contains(id))
                .count() as u64;
            Ok(ResetPreview {
                folder_name: sync.meta().name.clone(),
                vanishing,
            })
        })
    }

    /// Restores the whole folder to a timeline entry (`resetFolder`), with an undo token; a
    /// waiting reset is computed again when it runs.
    pub fn reset_folder(&mut self, folder: &str, entry: &str) -> Result<RestoreOutcome, SyncError> {
        let id = parse_folder(folder)?;
        let kind = RestoreKind::Folder {
            entry: CommitId::from_hex(entry).map_err(|_| SyncError::Invalid("entry"))?,
        };
        let result = self.run_restore(id, &kind);
        Ok(self.restore_answer(id, kind, result))
    }

    /// Runs a restore on the current state.
    fn run_restore(&mut self, folder: FolderId, kind: &RestoreKind) -> Result<Restored, SyncError> {
        let hex = hex_id(&folder);
        match kind {
            RestoreKind::File { entry, path } => self.with_ctx_writing(&hex, |sync, cx| {
                let old = sync.tree_at(cx, entry)?;
                let item = old.lookup(path).ok_or(SyncError::Invalid("path"))?;
                let original = old.get(&item).map(|n| n.name.clone()).unwrap_or_default();
                let name = sync.restore_item(cx, entry, &item)?;
                let renamed = (name != original).then_some(name);
                Ok((1, renamed, sync.take_last_action()))
            }),
            RestoreKind::Folder { entry } => self.with_ctx_writing(&hex, |sync, cx| {
                sync.restore_folder(cx, entry)?;
                let files = crate::ignored::without_ignored(sync.remote(), &sync.excluded())
                    .count_files() as u64;
                Ok((files, None, sync.take_last_action()))
            }),
            RestoreKind::Trash { items } => self.with_ctx_writing(&hex, |sync, cx| {
                let mut by_entry: BTreeMap<CommitId, Vec<ItemId>> = BTreeMap::new();
                for (entry, item) in items {
                    by_entry.entry(*entry).or_default().push(*item);
                }
                let mut count = 0;
                let mut undo: Option<UndoState> = None;
                for (entry, ids) in &by_entry {
                    count += sync.restore_items(cx, entry, ids)?;
                    if let Some(change) = sync.take_last_action() {
                        match &mut undo {
                            Some(all) => all.merge(change),
                            None => undo = Some(change),
                        }
                    }
                }
                Ok((count, None, undo))
            }),
        }
    }

    /// The window's answer to a restore: done with its undo token, a job for a restore the
    /// upload budget holds back, or why nothing changed.
    fn restore_answer(
        &mut self,
        folder: FolderId,
        kind: RestoreKind,
        result: Result<Restored, SyncError>,
    ) -> RestoreOutcome {
        match result {
            Ok((count, renamed_to, change)) => RestoreOutcome::Done {
                count,
                renamed_to,
                undo_token: self.remember_undo(folder, change),
            },
            Err(e) => match restore_refusal(e) {
                RestoreOutcome::WaitBudget { .. } => match self.add_restore_job(folder, kind) {
                    Ok(job_id) => RestoreOutcome::WaitBudget { job_id },
                    Err(_) => RestoreOutcome::Failed,
                },
                other => other,
            },
        }
    }

    fn add_restore_job(
        &mut self,
        folder: FolderId,
        kind: RestoreKind,
    ) -> Result<String, SyncError> {
        let id = base64url(&random_id::<12>(&mut *self.ports.entropy)?);
        let next_try_ms = self.now() + RESTORE_RETRY_MS;
        self.persisted.restore_jobs.push(RestoreJob {
            id: id.clone(),
            folder,
            kind,
            next_try_ms,
        });
        self.save()?;
        Ok(id)
    }

    /// Stops a restore that waits for the upload budget (`cancelRestore`); a job that ran or
    /// was stopped already is no error.
    pub fn cancel_restore(&mut self, job_id: &str) -> Result<(), SyncError> {
        let before = self.persisted.restore_jobs.len();
        self.persisted.restore_jobs.retain(|j| j.id != job_id);
        if self.persisted.restore_jobs.len() != before {
            self.save()?;
        }
        Ok(())
    }

    /// Tries the waiting restores that are due again. One the budget still holds back, or that
    /// cannot reach the server, waits on; one that ran or can no longer run (expired, no room,
    /// the folder is gone) leaves the list.
    fn run_restore_jobs(&mut self) {
        let now = self.now();
        let due: Vec<RestoreJob> = self
            .persisted
            .restore_jobs
            .iter()
            .filter(|j| j.next_try_ms <= now)
            .cloned()
            .collect();
        if due.is_empty() {
            return;
        }
        for job in due {
            let wait = match self.run_restore(job.folder, &job.kind) {
                Ok(_) => false,
                Err(e) if e.is_offline() => true,
                Err(e) => matches!(restore_refusal(e), RestoreOutcome::WaitBudget { .. }),
            };
            if wait {
                if let Some(j) = self
                    .persisted
                    .restore_jobs
                    .iter_mut()
                    .find(|j| j.id == job.id)
                {
                    j.next_try_ms = now + RESTORE_RETRY_MS;
                }
            } else {
                self.persisted.restore_jobs.retain(|j| j.id != job.id);
            }
        }
        let _ = self.save();
    }

    /// Keeps what an action changed under a new undo token; `None` when it changed nothing or
    /// no token could be drawn (the window then offers no undo).
    fn remember_undo(&mut self, folder: FolderId, change: Option<UndoState>) -> Option<String> {
        let change = change.filter(|c| !c.is_empty())?;
        let token = base64url(&random_id::<16>(&mut *self.ports.entropy).ok()?);
        self.undo.push_back((token.clone(), folder, change));
        while self.undo.len() > MAX_UNDO {
            self.undo.pop_front();
        }
        Some(token)
    }

    /// Undoes a restore, a folder reset or a "keep this" (`undo`, UX 7 and 9): a new commit puts
    /// the items the action touched back in their state before it, so the history keeps both
    /// and changes of other devices since stay. A token is used once.
    pub fn undo(&mut self, token: &str) -> Result<(), SyncError> {
        let index = self
            .undo
            .iter()
            .position(|(t, _, _)| t == token)
            .ok_or(SyncError::Invalid("unknown undo token"))?;
        let (_, folder, change) = self
            .undo
            .get(index)
            .cloned()
            .ok_or(SyncError::Invalid("unknown undo token"))?;
        self.with_ctx_writing(&hex_id(&folder), |sync, cx| sync.revert(cx, &change))?;
        self.undo.remove(index);
        Ok(())
    }

    /// Brings back the files another device deleted, from an activity entry
    /// (`restoreRemoteDeleted`, UX 8.1): one commit with every file that is still gone, at its
    /// old place; a file that is back already stays as it is. Returns the files that came back.
    pub fn restore_remote_deleted(&mut self, activity_id: &str) -> Result<u64, SyncError> {
        let delete = self
            .remote_deletes
            .get(activity_id)
            .cloned()
            .ok_or(SyncError::Invalid("unknown activity entry"))?;
        self.with_ctx_writing(&hex_id(&delete.folder), |sync, cx| {
            let back = sync.restore_items(cx, &delete.commit, &delete.items)?;
            sync.take_last_action();
            Ok(back)
        })
    }

    /// "Undo a device" (`findBeforeDevice`, ADR 0001, section 5): the last head before the first
    /// head after `from` that contains a commit by `device`, as head or side commit.
    pub fn find_before_device(
        &self,
        folder: &str,
        device: &str,
        from: i64,
    ) -> Result<Option<String>, SyncError> {
        let f = self.folder(folder)?;
        let device = DeviceId::from_hex(device).map_err(|_| SyncError::Invalid("device"))?;
        let timeline = &f.sync.meta().timeline;
        let mut previous_head: Option<String> = None;
        for (i, t) in timeline.iter().enumerate() {
            if t.side {
                continue;
            }
            let side_by_device = i > 0
                && timeline
                    .get(i - 1)
                    .is_some_and(|s| s.side && s.sequence == t.sequence && s.device == device);
            if t.seen_at_ms >= from && (t.device == device || side_by_device) {
                return Ok(previous_head);
            }
            previous_head = Some(t.commit.to_hex());
        }
        Ok(None)
    }

    /// Items deleted within the retained history (`getTrash`), at most `depth` heads back.
    pub fn get_trash(&mut self, folder: &str, depth: usize) -> Result<Vec<TrashItem>, SyncError> {
        let names = self.current_device_names();
        self.with_ctx(folder, |sync, cx| {
            let heads: Vec<crate::folder::TimelineRec> = sync
                .meta()
                .timeline
                .iter()
                .filter(|t| !t.side)
                .rev()
                .take(depth.max(1))
                .cloned()
                .collect();
            let current = sync.remote().clone();
            let mut seen = BTreeSet::new();
            let mut out = Vec::new();
            let mut newer: Option<&crate::folder::TimelineRec> = None;
            for t in &heads {
                let Ok(tree) = sync.tree_at(cx, &t.commit) else {
                    continue;
                };
                for (id, node) in tree.iter() {
                    if node.is_dir() || current.contains(id) || !seen.insert(*id) {
                        continue;
                    }
                    let dir = if node.parent == ROOT {
                        String::new()
                    } else {
                        tree.path_string(&node.parent).unwrap_or_default()
                    };
                    let deleted_by = newer.unwrap_or(t);
                    out.push(TrashItem {
                        id: format!("{}:{}", t.commit.to_hex(), id.to_hex()),
                        name: node.name.clone(),
                        dir,
                        deleted_at: deleted_by.seen_at_ms,
                        device: names.get(&deleted_by.device).cloned().unwrap_or_default(),
                    });
                }
                newer = Some(t);
            }
            Ok(out)
        })
    }

    /// A page of the folder's recent changes (`getChanges`, UX 9.5): file by file, newest
    /// first, each head compared with the head before it ([`crate::changes`]). `cursor` is the
    /// `next` of the page before; one that does not parse or whose head left the timeline is
    /// refused. A deleted file that is still gone carries its trash item ID, so it comes back
    /// through [`Self::restore_trash`] and its rules.
    pub fn get_changes(
        &mut self,
        folder: &str,
        cursor: Option<&str>,
        limits: crate::changes::Limits,
    ) -> Result<ChangePage, SyncError> {
        let names = self.current_device_names();
        self.with_ctx(folder, |sync, cx| {
            let heads: Vec<crate::folder::TimelineRec> = sync
                .meta()
                .timeline
                .iter()
                .filter(|t| !t.side)
                .rev()
                .cloned()
                .collect();
            let (start, skip) = match cursor {
                None => (0, 0),
                Some(text) => {
                    let cursor =
                        crate::changes::Cursor::parse(text).ok_or(SyncError::Invalid("cursor"))?;
                    let start = heads
                        .iter()
                        .position(|h| h.commit == cursor.head)
                        .ok_or(SyncError::Invalid("cursor"))?;
                    (start, cursor.skip)
                }
            };
            let raw = crate::changes::page(heads.len(), start, skip, limits, |i| {
                let Some(head) = heads.get(i) else {
                    return Ok(None);
                };
                match sync.tree_at(cx, &head.commit) {
                    Ok(tree) => Ok(Some(tree)),
                    Err(e) if e.is_offline() => Err(e),
                    // Expired on the server, as the timeline counts it.
                    Err(_) => Ok(None),
                }
            })?;
            let current = sync.remote();
            let entries = raw
                .rows
                .into_iter()
                .filter_map(|(i, change)| {
                    let newer = heads.get(i)?;
                    let older = heads.get(i + 1)?;
                    let gone = change.kind == ChangeKind::Deleted
                        && !change.dir
                        && !current.contains(&change.item);
                    Some(ChangeEntry {
                        id: format!("{}:{}", newer.commit.to_hex(), change.item.to_hex()),
                        trash_id: gone
                            .then(|| format!("{}:{}", older.commit.to_hex(), change.item.to_hex())),
                        path: change.path,
                        name: change.name,
                        kind: if change.dir {
                            TreeNodeKind::Dir
                        } else {
                            TreeNodeKind::File
                        },
                        change: change.kind,
                        from: change.from,
                        from_name: change.from_name,
                        device: names.get(&newer.device).cloned().unwrap_or_default(),
                        at: newer.seen_at_ms,
                        before_id: older.commit.to_hex(),
                    })
                })
                .collect();
            let next = raw.next.and_then(|(i, skip)| {
                heads.get(i).map(|h| {
                    crate::changes::Cursor {
                        head: h.commit,
                        skip,
                    }
                    .encode()
                })
            });
            Ok(ChangePage {
                entries,
                next,
                expired_count: raw.expired,
            })
        })
    }

    /// Restores trash items (`restoreTrash`): one commit per timeline entry they come from,
    /// with one undo token for all of them.
    pub fn restore_trash(
        &mut self,
        folder: &str,
        items: &[String],
    ) -> Result<RestoreOutcome, SyncError> {
        let id = parse_folder(folder)?;
        let mut picked = Vec::with_capacity(items.len());
        for item in items {
            let (commit, item) = item
                .split_once(':')
                .ok_or(SyncError::Invalid("trash item"))?;
            picked.push((
                CommitId::from_hex(commit).map_err(|_| SyncError::Invalid("trash item"))?,
                ItemId::from_hex(item).map_err(|_| SyncError::Invalid("trash item"))?,
            ));
        }
        let kind = RestoreKind::Trash { items: picked };
        let result = self.run_restore(id, &kind);
        Ok(self.restore_answer(id, kind, result))
    }

    // -- Storage ----------------------------------------------------------------------------

    /// What takes space (`getStorageOverview`, [`crate::storage`]): the server's report, read
    /// again once the last read is a minute old, and the largest files of the folders on this
    /// device, whose current trees are walked again only after they changed. Reads only; nothing
    /// on the server or on this disk changes.
    pub fn storage_overview(&mut self) -> Result<StorageOverview, SyncError> {
        let account = self
            .account
            .as_ref()
            .ok_or(SyncError::NotSetUp("no account"))?;
        let remote: Vec<(FolderId, String)> = account
            .folders()
            .into_iter()
            .filter(|f| !self.folders.contains_key(&f.folder))
            .map(|f| (f.folder, f.name))
            .collect();
        let reach = self.refresh_usage();
        let offline = reach == UsageReach::Away;
        let mut cache = std::mem::take(&mut self.storage_files);
        cache.retain(|id, _| self.folders.contains_key(id));
        for (id, f) in &self.folders {
            let tree = f.sync.remote();
            let rule = f.sync.excluded();
            let key = (tree.edition(), rule.fingerprint());
            if cache.get(id).is_some_and(|(cached, _)| *cached == key) {
                continue;
            }
            let skip = crate::ignored::ignored_items(tree, &rule);
            let files = crate::storage::folder_files(tree, &skip, crate::storage::LARGEST_FILES);
            cache.insert(*id, (key, files));
        }
        let now = self.now();
        let mut entries: Vec<crate::storage::FolderEntry<'_>> = Vec::new();
        for (id, f) in &self.folders {
            entries.push(crate::storage::FolderEntry {
                id: *id,
                name: f.sync.meta().name.clone(),
                place: StoragePlace::Here,
                files: cache.get(id).map(|(_, files)| files),
                days_left: None,
            });
        }
        for (id, u) in &self.unopened {
            entries.push(crate::storage::FolderEntry {
                id: *id,
                name: u.name.clone(),
                place: StoragePlace::Here,
                files: None,
                days_left: None,
            });
        }
        for (id, name) in &remote {
            entries.push(crate::storage::FolderEntry {
                id: *id,
                name: name.clone(),
                place: StoragePlace::Elsewhere,
                files: None,
                days_left: None,
            });
        }
        for (id, name, at) in &self.persisted.deleted_folders {
            let left = self.deleted_days_left(id, *at, now);
            if left > 0 && !self.folders.contains_key(id) {
                entries.push(crate::storage::FolderEntry {
                    id: *id,
                    name: name.clone(),
                    place: StoragePlace::Deleted,
                    files: None,
                    days_left: u32::try_from(left).ok(),
                });
            }
        }
        let numbers = match &self.usage {
            UsageState::Report(report) => crate::storage::ServerNumbers::Report(report),
            UsageState::Unsupported => crate::storage::ServerNumbers::Unsupported,
            // No report yet: a busy server answered and is not shown as away.
            UsageState::Unknown if reach == UsageReach::Busy => crate::storage::ServerNumbers::Busy,
            UsageState::Unknown => crate::storage::ServerNumbers::Offline,
        };
        // A report a few minutes old is still worth showing while the server is away; an older
        // one is not.
        let stale = offline && now.saturating_sub(self.usage_read_ms) > USAGE_STALE_MS;
        let numbers = match numbers {
            crate::storage::ServerNumbers::Unsupported if offline => {
                crate::storage::ServerNumbers::Offline
            }
            crate::storage::ServerNumbers::Report(_) if stale => {
                crate::storage::ServerNumbers::Offline
            }
            other => other,
        };
        let view = crate::storage::overview(&entries, numbers, now);
        self.storage_files = cache;
        Ok(view)
    }

    /// Days a folder deleted everywhere at `at` can still come back: by the server's report
    /// once it was read, since the operator may keep deleted data shorter or longer than
    /// [`RETENTION_DAYS`] ([`crate::storage::days_left`]).
    fn deleted_days_left(&self, id: &FolderId, at: Millis, now: Millis) -> i64 {
        let report = match &self.usage {
            UsageState::Report(report) => Some(report),
            _ => None,
        };
        crate::storage::days_left(report, id, at, now, RETENTION_DAYS)
    }

    /// Reads the server's storage report when it is due: only with this device's own session
    /// and while the server answers. A failed read keeps the last answer and is tried again
    /// soon. Returns how the server answered; until the next read is due, how it answered the
    /// last one.
    fn refresh_usage(&mut self) -> UsageReach {
        let now = self.now();
        let busy = self.recovering.is_some() || self.recovery_pending || self.pending.is_some();
        if busy || self.connection != Connection::Online {
            return UsageReach::Away;
        }
        // A clock set back after a read must not postpone the next one by the jump.
        let waiting =
            now < self.usage_next_ms && self.usage_next_ms.saturating_sub(now) <= USAGE_REFRESH_MS;
        if waiting {
            return self.usage_reach;
        }
        let Some(server) = self.server.as_mut() else {
            return UsageReach::Away;
        };
        let reach = match server.usage() {
            Ok(Some(report)) => {
                self.usage = UsageState::Report(report);
                self.usage_next_ms = now.saturating_add(USAGE_REFRESH_MS);
                self.usage_read_ms = now;
                UsageReach::Answered
            }
            Ok(None) => {
                self.usage = UsageState::Unsupported;
                self.usage_next_ms = now.saturating_add(USAGE_REFRESH_MS);
                UsageReach::Answered
            }
            // The server answered: it is busy with other reports, not away (security re-check
            // N2). The last report stays as it is and the next read waits a little.
            Err(e) if e.code() == Some(ErrorCode::RateLimited) => {
                self.usage_next_ms = now.saturating_add(USAGE_RETRY_MS);
                UsageReach::Busy
            }
            Err(_) => {
                self.usage_next_ms = now.saturating_add(USAGE_RETRY_MS);
                UsageReach::Away
            }
        };
        self.usage_reach = reach;
        reach
    }

    // -- Devices ----------------------------------------------------------------------------

    /// The devices of the account (`listDevices`), with the server's last seen times read
    /// again when the last read is an hour old ([`Self::device_list`] for the list alone).
    pub fn list_devices(&mut self) -> Result<DeviceList, SyncError> {
        self.refresh_seen();
        self.device_list()
    }

    /// Reads the server's last seen times when they are due: only with this device's own
    /// session (never during a setup or a recovery) and while the server answers. A failed
    /// read keeps the last answer and is tried again later; an older server without the route
    /// has none.
    fn refresh_seen(&mut self) {
        let now = self.now();
        let busy = self.recovering.is_some() || self.recovery_pending || self.pending.is_some();
        // A clock set back after a read must not postpone the next one by the jump.
        let waiting =
            now < self.seen_next_ms && self.seen_next_ms.saturating_sub(now) <= SEEN_REFRESH_MS;
        if waiting || busy || self.connection != Connection::Online {
            return;
        }
        let (Some(account), Some(server)) = (self.account.as_ref(), self.server.as_mut()) else {
            return;
        };
        let account = *account.id();
        match server.devices_seen() {
            Ok(times) => {
                self.seen = times.map(|times| SeenTimes {
                    account,
                    by_device: times
                        .devices
                        .into_iter()
                        .map(|d| (d.device, d.last_seen_ms))
                        .collect(),
                });
                self.seen_next_ms = now.saturating_add(SEEN_REFRESH_MS);
            }
            Err(_) => self.seen_next_ms = now.saturating_add(SEEN_RETRY_MS),
        }
    }

    /// The devices of the account as this device knows them, without a server call. The
    /// recovery device is never listed (UX 10.1). `last_seen`: this device's own clock for
    /// itself, the server's last answer for the others the verified log lists as current, never
    /// later than now.
    pub fn device_list(&self) -> Result<DeviceList, SyncError> {
        let account = self
            .account
            .as_ref()
            .ok_or(SyncError::NotSetUp("no account"))?;
        let now = self.now();
        let seen = self.seen.as_ref().filter(|s| s.account == *account.id());
        let devices: Vec<Device> = account
            .state()
            .current_devices()
            .filter(|d| !d.recovery)
            .map(|d| {
                let is_this = d.id == *account.device();
                let last_seen = if is_this {
                    Some(now)
                } else {
                    seen.and_then(|s| s.by_device.get(&d.id))
                        .map(|ms| i64::try_from(*ms).unwrap_or(i64::MAX).min(now))
                };
                Device {
                    id: hex_id(&d.id),
                    name: account.device_display_name(&d.id).unwrap_or_default(),
                    kind: DeviceKind::Laptop,
                    is_this,
                    last_seen,
                    added: account
                        .device_added_ms(&d.id)
                        .and_then(|ms| i64::try_from(ms).ok())
                        .unwrap_or(0),
                }
            })
            .collect();
        let long_ago = now.saturating_sub(NOT_SEEN_DAYS * DAY_MS);
        let not_seen_for_long = devices
            .iter()
            .filter(|d| !d.is_this && d.last_seen.is_some_and(|at| at <= long_ago))
            .map(|d| d.id.clone())
            .collect();
        let recovery_created = account
            .state()
            .current_devices()
            .find(|d| d.recovery)
            .and_then(|d| account.device_added_ms(&d.id))
            .and_then(|ms| i64::try_from(ms).ok())
            .unwrap_or(0);
        Ok(DeviceList {
            devices,
            recovery_created,
            not_seen_for_long,
            not_seen_days: NOT_SEEN_DAYS as u32,
        })
    }

    /// A device's safety number (`getSafetyNumber`).
    pub fn get_safety_number(&self, device: &str) -> Result<NumberRows, SyncError> {
        let account = self
            .account
            .as_ref()
            .ok_or(SyncError::NotSetUp("no account"))?;
        let id = DeviceId::from_hex(device).map_err(|_| SyncError::Invalid("device"))?;
        let record = account
            .state()
            .device(&id)
            .ok_or(SyncError::Invalid("unknown device"))?;
        Ok(NumberRows::of(&safety_number(
            account.id(),
            &id,
            &record.keys,
        )))
    }

    /// The name of a current device of the account (recovery devices aside, `except` aside)
    /// that looks the same as `name` (`hangar_drive_protocol::name::looks_alike`: NFKC, default
    /// ignorables dropped, case folded, Latin, Cyrillic and Greek homoglyphs), checked when a
    /// device is named, renamed or paired. `None` without an account.
    pub fn similar_device_name(&self, name: &str, except: Option<&str>) -> Option<String> {
        let account = self.account.as_ref()?;
        let except = except.and_then(|e| DeviceId::from_hex(e).ok());
        account
            .state()
            .current_devices()
            .filter(|d| !d.recovery && Some(d.id) != except)
            .filter_map(|d| account.device_display_name(&d.id))
            .find(|other| hangar_drive_protocol::name::looks_alike(other, name))
    }

    /// Renames a device (`renameDevice`, `setDeviceName`). A name that looks the same as
    /// another device's ([`Self::similar_device_name`]) is refused with
    /// [`DeviceNameError::LooksLike`] unless `allow_look_alike`, which the app passes only after
    /// the native question that names the other device.
    pub fn rename_device(
        &mut self,
        device: &str,
        name: &str,
        allow_look_alike: bool,
    ) -> Result<ApiResult<(), DeviceNameError>, SyncError> {
        if let Some(e) = name_error(name) {
            return Ok(ApiResult::Err(e.into()));
        }
        if !allow_look_alike && self.similar_device_name(name, Some(device)).is_some() {
            return Ok(ApiResult::Err(DeviceNameError::LooksLike));
        }
        let id = DeviceId::from_hex(device).map_err(|_| SyncError::Invalid("device"))?;
        let (Some(account), Some(server)) = (self.account.as_mut(), self.server.as_mut()) else {
            return Err(SyncError::NotSetUp("no account"));
        };
        account.set_device_name(
            server.as_mut(),
            &mut *self.ports.store,
            &id,
            name,
            &mut *self.ports.entropy,
        )?;
        Ok(ApiResult::Ok(()))
    }

    /// Sets the limits this device holds its own folders to (`FolderSettings::max_tree_items`,
    /// `max_tree_depth`). Only for tests that play a device which ignores them, such as a
    /// compromised one; what a device takes in from the server stays bounded by
    /// `codec::MAX_TREE_ITEMS` and `MAX_TREE_DEPTH` whatever is set here.
    #[doc(hidden)]
    pub fn set_tree_limits(&mut self, max_items: usize, max_depth: usize) {
        self.folder_settings.max_tree_items = max_items;
        self.folder_settings.max_tree_depth = max_depth;
    }

    /// Sets the work budget of one loop pass ([`WORK_BUDGET_MS`]; smaller in tests, `None`
    /// for passes that run every round to its end).
    pub fn set_work_budget(&mut self, budget_ms: Option<i64>) {
        self.work_budget_ms = budget_ms;
    }

    /// Live snapshots during a pass ([`crate::progress`]) go to `events`, the channel of the
    /// window; the engine thread sets it.
    pub fn send_live_events(&mut self, events: Sender<BackendEvent>) {
        self.live.send_to(events);
    }

    /// The next pass only carries on the work of the last one: no command ran and no change on
    /// disk came in since. It reads the account's feed only when the last read is older than
    /// [`CONTINUATION_REFRESH_MS`]. The engine thread calls it; a direct caller of
    /// [`Self::tick`] gets a full pass.
    pub fn note_continuation(&mut self) {
        self.continuation = true;
    }

    /// Sets how long a scan works in a round before it stops for a waiting command
    /// ([`crate::folder::SCAN_YIELD_MS`]), for tests that stop it at the first clean point.
    #[cfg(any(test, feature = "test-support"))]
    pub fn set_scan_yield_ms(&mut self, ms: u64) {
        self.folder_settings.scan_yield_ms = ms;
    }

    /// Holds the threads that identify a scan's items or build its new local tree behind `gate`
    /// ([`crate::plan_job::JobGate`]), for tests that need such a thread still at work.
    #[cfg(any(test, feature = "test-support"))]
    pub fn set_job_gate(&mut self, gate: crate::plan_job::JobGate) {
        self.folder_settings.job_gate = gate;
    }

    /// Holds the threads that plan a round behind `gate`, for tests that need a plan kept while
    /// scans go on.
    #[cfg(any(test, feature = "test-support"))]
    pub fn set_plan_gate(&mut self, gate: crate::plan_job::JobGate) {
        self.folder_settings.plan_gate = gate;
    }

    /// Sets from how many items a round's whole-tree work runs on a thread of its own
    /// ([`crate::folder::THREAD_ITEMS`]), for tests that need the thread with a small folder.
    #[cfg(any(test, feature = "test-support"))]
    pub fn set_thread_items(&mut self, items: usize) {
        self.folder_settings.thread_items = items;
    }

    /// Sets how many new items of a scan one transaction stores ahead of its tree
    /// ([`crate::folder::SAVE_STEP_ITEMS`]), for tests that stop between two.
    #[cfg(any(test, feature = "test-support"))]
    pub fn set_save_step_items(&mut self, items: usize) {
        self.folder_settings.save_step_items = items;
    }

    /// Where the end of a scan kept for the next round is: the new items stored ahead of the
    /// tree so far and in all, for tests.
    #[cfg(any(test, feature = "test-support"))]
    pub fn scan_end_pending(&self, folder: &str) -> Option<(usize, usize)> {
        parse_folder(folder)
            .ok()
            .and_then(|id| self.folders.get(&id))
            .and_then(|f| f.sync.scan_end_pending())
    }

    /// The failed hashes the folder counts (locked or changed while read), over all its files,
    /// for tests.
    #[cfg(any(test, feature = "test-support"))]
    pub fn hash_failures(&self, folder: &str) -> u32 {
        parse_folder(folder)
            .ok()
            .and_then(|id| self.folders.get(&id))
            .map_or(0, |f| f.sync.meta().backoff.values().map(|(n, _)| *n).sum())
    }

    /// Whether the folder's next round goes on with a scan a round stopped part way, for tests.
    #[cfg(any(test, feature = "test-support"))]
    pub fn scan_pending(&self, folder: &str) -> bool {
        parse_folder(folder)
            .ok()
            .and_then(|id| self.folders.get(&id))
            .is_some_and(|f| f.sync.scan_pending())
    }

    /// Whether the folder's next round goes on with the identification of a scan's items, for
    /// tests.
    #[cfg(any(test, feature = "test-support"))]
    pub fn identify_pending(&self, folder: &str) -> bool {
        parse_folder(folder)
            .ok()
            .and_then(|id| self.folders.get(&id))
            .is_some_and(|f| f.sync.identify_pending())
    }

    /// Whether the folder's next round goes on with a plan a round stopped part way, for tests.
    #[cfg(any(test, feature = "test-support"))]
    pub fn plan_pending(&self, folder: &str) -> bool {
        parse_folder(folder)
            .ok()
            .and_then(|id| self.folders.get(&id))
            .is_some_and(|f| f.sync.plan_pending())
    }

    /// Where the job of the folder's new upload made in steps is: whether the server was asked
    /// about every candidate, and how many items its queue looked at; for tests.
    #[cfg(any(test, feature = "test-support"))]
    pub fn job_build_progress(&self, folder: &str) -> Option<(bool, usize)> {
        parse_folder(folder)
            .ok()
            .and_then(|id| self.folders.get(&id))
            .and_then(|f| f.sync.job_build_progress())
    }

    /// Transfer lanes of every folder whose worker threads still take work, for tests that
    /// check a paused or idle folder keeps none waiting.
    pub fn open_transfer_lanes(&self) -> usize {
        self.folders
            .values()
            .map(|f| f.sync.open_transfer_lanes())
            .sum()
    }

    /// The global ignore list every folder of this core takes its first rules from
    /// ([`crate::global_ignore`]); a list that has no file is set with
    /// [`crate::global_ignore::GlobalIgnore::set`], as the tests do.
    pub fn global_ignore(&self) -> &Arc<crate::global_ignore::GlobalIgnore> {
        &self.folder_settings.global_ignore
    }

    /// The count of commands waiting for this core's thread ([`crate::interrupt`]), shared with
    /// the handles that send them.
    pub fn interrupt(&self) -> Interrupt {
        self.folder_settings.interrupt.clone()
    }

    /// Whether the last pass stopped a round at its budget, so the next pass should follow
    /// right away instead of after the loop's pause.
    pub fn has_more_work(&self) -> bool {
        self.more_work
    }

    /// Removes a device (`removeDevice`): removal and rotation, re-seal, barriers (N1), and the
    /// heads of the removed device the barriers cover (N2) as a suspect warning source.
    pub fn remove_device(&mut self, device: &str) -> Result<usize, SyncError> {
        let id = DeviceId::from_hex(device).map_err(|_| SyncError::Invalid("device"))?;
        self.remove_with_barriers(&[id])
    }

    /// The removal job for `targets` with a barrier in every folder of the account: the
    /// folders synced here, and the others through a folder state without a local root, which
    /// is stored and taken up when the folder is synced here later. Without it a folder synced
    /// later would find the removed devices' last heads without a barrier and stop to ask the
    /// person (security review H1). Returns the heads of removed devices the barriers cover.
    fn remove_with_barriers(&mut self, targets: &[DeviceId]) -> Result<usize, SyncError> {
        let (Some(account), Some(server)) = (self.account.as_mut(), self.server.as_mut()) else {
            return Err(SyncError::NotSetUp("no account"));
        };
        account.refresh(
            server.as_mut(),
            &mut *self.ports.keychain,
            &mut *self.ports.store,
        )?;
        // A folder that did not open at start ([`Self::unopened`]) is left out: its stored
        // state is a newer version's, or does not read. It shows as stopped in the window, and
        // a removed device's heads that no barrier covers stop it there once it opens again
        // (security review H1).
        let mut later: BTreeSet<FolderId> = self.unopened.keys().copied().collect();
        // A folder whose ring only a newer app reads gets no barrier with the older ring this
        // device may hold; it gets it once the ring reads ([`Self::after_newer_rings_opened`]).
        // The removal of the device goes on for every other folder.
        later.extend(
            account
                .folders()
                .into_iter()
                .map(|f| f.folder)
                .chain(self.folders.keys().copied())
                .filter(|f| account.needs_newer_app(f)),
        );
        let elsewhere: Vec<FolderId> = account
            .folders()
            .into_iter()
            .map(|f| f.folder)
            .filter(|f| {
                !self.folders.contains_key(f)
                    && !self.unopened.contains_key(f)
                    && !later.contains(f)
                    && account.ring(f).is_some()
            })
            .collect();
        let mut detached: Vec<FolderSync> = Vec::new();
        for id in elsewhere {
            let name = account
                .folders()
                .into_iter()
                .find(|f| f.folder == id)
                .map(|f| f.name)
                .unwrap_or_default();
            // A stored state that does not read, or that a newer version stopped, keeps the
            // removal from no other folder; that folder gets its barrier later, as above.
            match FolderSync::load(account, id, &*self.ports.store) {
                Ok(Some(f)) if f.state() == FolderState::Stopped(StopReason::Unknown) => {
                    later.insert(id);
                }
                Ok(Some(f)) => detached.push(f),
                Ok(None) => detached.push(FolderSync::new(account, id, &name)),
                Err(_) => {
                    later.insert(id);
                }
            }
        }
        // The barrier path reads and writes only the chain, never the disk.
        let nowhere = crate::ports::NoLocalRoot;
        let mut list: Vec<(&mut FolderSync, &dyn FileSystem)> = self
            .folders
            .iter_mut()
            .filter(|(id, _)| !later.contains(id))
            .map(|(_, f)| (&mut f.sync, &*f.fs))
            .collect();
        for f in detached.iter_mut() {
            list.push((f, &nowhere));
        }
        let mut jx = JobCtx {
            account,
            server: server.as_mut(),
            keychain: &mut *self.ports.keychain,
            store: &mut *self.ports.store,
            clock: &*self.ports.clock,
            entropy: &mut *self.ports.entropy,
            settings: &self.folder_settings,
        };
        let outcome = remove_devices_later(&mut jx, &mut list, targets, &later)?;
        Ok(outcome.removed_heads.len())
    }

    /// The person takes in the heads of a removed device that stopped a folder
    /// (`acceptRemovedHeads`, security review H1): the barrier after them is written, the folder
    /// syncs again, and the window offers "Undo a device" for them: the answer names the
    /// timeline entry right before the first of them.
    pub fn accept_removed_heads(&mut self, folder: &str) -> Result<AcceptedHeads, SyncError> {
        let id = parse_folder(folder)?;
        let (Some(account), Some(server)) = (self.account.as_mut(), self.server.as_mut()) else {
            return Err(SyncError::NotSetUp("no account"));
        };
        let lf = self
            .folders
            .get_mut(&id)
            .ok_or(SyncError::Invalid("unknown folder"))?;
        let mut jx = JobCtx {
            account,
            server: server.as_mut(),
            keychain: &mut *self.ports.keychain,
            store: &mut *self.ports.store,
            clock: &*self.ports.clock,
            entropy: &mut *self.ports.entropy,
            settings: &self.folder_settings,
        };
        let first = lf.sync.removed_heads().iter().map(|h| h.sequence).min();
        let outcome = accept_removed_heads(&mut jx, &mut lf.sync, &*lf.fs)?;
        let before_entry_id = first.and_then(|first| {
            lf.sync
                .meta()
                .timeline
                .iter()
                .rfind(|t| !t.side && t.sequence < first)
                .map(|t| t.commit.to_hex())
        });
        Ok(AcceptedHeads {
            count: outcome.removed_heads.len() as u64,
            before_entry_id,
        })
    }

    /// Keeps the files a round could not write for lack of space (with their sizes) until they
    /// are written or the folder is in sync; the snapshot shows them as "disk full".
    fn note_disk_full(folder: &mut LocalFolder, report: &crate::folder::RoundReport) {
        for (item, error) in &report.failed {
            if matches!(error, crate::apply::ActionError::DiskFull) {
                let size = match folder.sync.remote().get(item).map(|n| &n.kind) {
                    Some(NodeKind::File(v)) => v.size,
                    _ => 0,
                };
                folder.disk_full.insert(*item, size);
            }
        }
        if report.in_sync {
            folder.disk_full.clear();
        } else {
            let written: BTreeSet<ItemId> = report
                .changes
                .iter()
                .filter(|c| c.incoming)
                .map(|c| c.item)
                .collect();
            folder.disk_full.retain(|id, _| !written.contains(id));
        }
    }

    /// The "suspect device" warnings of the stored anomaly pins (ADR 0001, section 5; UX 9.4).
    /// The device is named only when this device's own verified history shows it dropping a
    /// burst after the pinned commit ([`burst_writer`]): the pin itself comes from the server,
    /// which could place it before any device's commit, so its position alone names nobody
    /// (MEDIUM 3 of the follow-up review). Otherwise, for a folder not synced here, or while its
    /// new commits have not arrived, the device stays empty and the window names the folder
    /// instead, without "Gerät entfernen".
    fn suspect_warnings(&self) -> Vec<Warning> {
        let (Some(account), false) = (&self.account, self.persisted.pins.is_empty()) else {
            return Vec::new();
        };
        let listed = account.folders();
        self.persisted
            .pins
            .iter()
            .filter_map(|pin| {
                let local = self.folders.get(&pin.folder);
                let folder_name = match local {
                    Some(f) => f.sync.meta().name.clone(),
                    None => listed.iter().find(|f| f.folder == pin.folder)?.name.clone(),
                };
                let device = local.and_then(|f| burst_writer(&f.sync.meta().timeline, &pin.commit));
                Some(Warning::Suspect {
                    id: format!("suspect-{}-{}", pin.folder, pin.commit),
                    device_id: device.map(|d| hex_id(&d)).unwrap_or_default(),
                    device_name: device.map(|d| self.device_name_of(&d)).unwrap_or_default(),
                    folder_id: hex_id(&pin.folder),
                    folder_name,
                    entry_id: pin.commit.to_hex(),
                    days: RETENTION_DAYS as u32,
                    until: pin.until_ms,
                    lapsed: pin.lapsed,
                })
            })
            .collect()
    }

    fn device_name_of(&self, device: &DeviceId) -> String {
        self.account
            .as_ref()
            .and_then(|a| a.device_display_name(device))
            .unwrap_or_default()
    }

    /// The about box's version.
    pub fn version() -> &'static str {
        env!("CARGO_PKG_VERSION")
    }
}

/// File objects a burst drops at least, at most required, and the share of the folder's file
/// objects in between: the server's default thresholds (ADR 0001, section 5, "Burst
/// threshold").
const BURST_MIN_OBJECTS: u64 = 20;
const BURST_MAX_OBJECTS: u64 = 500;
const BURST_PERCENT: u64 = 30;
/// The server's rolling window of the burst signal.
const BURST_WINDOW_MS: i64 = 60 * 60 * 1000;

/// The device whose verified heads after `pinned` in `timeline` drop a burst (MEDIUM 3 of the
/// follow-up review): within the hour after the first of them, by this device's own count of
/// each head's dropped file objects ([`crate::folder::TimelineRec::dropped_files`]), at least
/// the server's share of the folder's file objects before them and its object count (at most
/// all of them, for a small folder). A head
/// whose drop was not counted names nobody, and a full delta counts chunks only, so a barrier
/// or a repair that keeps the tree never names its writer. `None`: no device drops a burst, or
/// the pinned commit is not in this device's history.
fn burst_writer(timeline: &[crate::folder::TimelineRec], pinned: &CommitId) -> Option<DeviceId> {
    let at = timeline.iter().find(|t| t.commit == *pinned)?.sequence;
    let mut heads: Vec<&crate::folder::TimelineRec> = timeline
        .iter()
        .filter(|t| !t.side && t.sequence > at)
        .collect();
    heads.sort_by_key(|t| t.sequence);
    let first = heads.first()?;
    let before = first.files_before?;
    let count = before
        .saturating_mul(BURST_PERCENT)
        .div_ceil(100)
        .clamp(BURST_MIN_OBJECTS, BURST_MAX_OBJECTS)
        // A folder with fewer file objects than the count: all of them, as an operator count
        // below the default would allow; never zero.
        .min(before)
        .max(1);
    let until = first.seen_at_ms.saturating_add(BURST_WINDOW_MS);
    let mut dropped: BTreeMap<DeviceId, u64> = BTreeMap::new();
    for t in heads.iter().filter(|t| t.seen_at_ms <= until) {
        let Some(n) = t.dropped_files else {
            continue;
        };
        let sum = dropped.entry(t.device).or_default();
        *sum = sum.saturating_add(n);
        if *sum >= count && sum.saturating_mul(100) >= before.saturating_mul(BURST_PERCENT) {
            return Some(t.device);
        }
    }
    None
}

/// Why this device cannot hold an entry named `name`, as the window explains it. A short name
/// alias (security review N14) and a shell junction name (follow-up review of the Windows
/// handles, M1) are reserved on Windows like a device name.
fn name_reason(name: &str) -> NameReason {
    match windows_problem(name) {
        Some(WindowsNameProblem::ForbiddenCharacter(c)) => NameReason::Char {
            char: c.to_string(),
        },
        Some(WindowsNameProblem::Reserved)
        | Some(WindowsNameProblem::ShortNameAlias)
        | Some(WindowsNameProblem::ShellJunction) => NameReason::Reserved {
            name: name.to_owned(),
        },
        Some(WindowsNameProblem::TrailingDotOrSpace) => NameReason::Trailing,
        Some(WindowsNameProblem::ControlCharacter) => NameReason::Control,
        Some(WindowsNameProblem::TooLong) | None => NameReason::CannotCreate,
    }
}

/// Adds `id` as the newest hidden warning and lets the oldest fall out beyond
/// [`MAX_DISMISSED`].
fn remember_dismissed(dismissed: &mut Vec<String>, id: &str) {
    dismissed.retain(|d| d != id);
    dismissed.push(id.to_owned());
    let over = dismissed.len().saturating_sub(MAX_DISMISSED);
    dismissed.drain(..over);
}

/// Whether the person may hide `w` on this device. An allowlist: only "suspect device" has a
/// "That was me" in the window (`dismissSuspect`); every other kind stays until its cause is
/// gone or the person decides in its dialog. A removal the server reports in particular is
/// only confirmed (`confirmDeviceRemoved`): hidden, the device would stay stopped without a
/// word (follow-up check N-3). A new kind is not hideable until it is added here.
fn dismissible(w: &Warning) -> bool {
    match w {
        Warning::Suspect { .. } => true,
        // Only the empty folder list can be acknowledged; a folder that cannot be opened yet
        // stays named until it opens or leaves the list.
        Warning::FoldersUnreadable { folders, .. } => folders.is_empty(),
        _ => false,
    }
}

fn warning_id(w: &Warning) -> String {
    serde_json::to_value(w)
        .ok()
        .and_then(|v| v.get("id").and_then(|i| i.as_str()).map(str::to_owned))
        .unwrap_or_default()
}

fn url_host(url: &str) -> Option<String> {
    let parsed = reqwest::Url::parse(url).ok()?;
    let host = parsed.host_str()?.to_owned();
    Some(match parsed.port() {
        Some(port) => format!("{host}:{port}"),
        None => host,
    })
}

/// A generated directory as the window shows it: its path on this device, or its name alone
/// while no tree holds the directory above it.
fn generated_entry(
    sync: &FolderSync,
    place: &crate::exclusions::Place,
    kind: crate::exclusions::GeneratedKind,
) -> GeneratedEntry {
    GeneratedEntry {
        id: place.key(),
        path: sync
            .place_path(place)
            .map(|p| p.join("/"))
            .unwrap_or_else(|| place.name.clone()),
        kind,
        files: None,
    }
}

/// Whether the answer to the question before syncing an excluded directory again still fits
/// what is there now: the same head of the server, and no more entries on both sides than the
/// question named (fewer only means fewer copies).
fn preview_still_holds(now: &IncludePreview, answered: &IncludePreview) -> bool {
    now.head == answered.head && now.copies <= answered.copies
}

/// Whether a folder in `state` may remove its old `.git` entries from the server: only while it
/// syncs or is paused. Every stop has a reason of its own (files that look encrypted, a missing
/// folder, an older or a removed device's state on the server, a newer version's state), and the
/// commit may carry a side commit of this disk's state ([`FolderSync::publish_tree`]) past it.
/// At the tree limit the remote tree is still the last one taken in while the frontier is the
/// head beyond the limits, so a commit of that tree without `.git` would drop whatever the head
/// brought, which the question never names; the way out there is a restore.
fn old_git_removable(state: FolderState) -> bool {
    matches!(state, FolderState::Active | FolderState::Paused)
}

/// Whether the answer to the question before removing old `.git` entries still fits what is
/// there now: the same head of the server, and no more files or bytes than the question named.
fn old_git_preview_holds(now: &OldGitPreview, answered: &OldGitPreview) -> bool {
    now.head == answered.head && now.files <= answered.files && now.bytes <= answered.bytes
}

fn parse_folder(folder: &str) -> Result<FolderId, SyncError> {
    FolderId::from_hex(folder).map_err(|_| SyncError::Invalid("folder id"))
}

/// The copies of `groups`, without their originals.
fn copies_in(groups: &[(ItemId, Vec<ItemId>)]) -> u64 {
    groups.iter().map(|(_, copies)| copies.len() as u64).sum()
}

/// A version of a conflict as the last scan read it.
#[derive(Debug)]
struct DiskVersion {
    item: ItemId,
    path: Vec<String>,
    file: FileVersion,
    file_id: Option<u128>,
}

/// Leaves the version changed last of a group (`versions`, the original first) at the original's
/// place and takes the others from the disk as a delete of another device would: to the recycle
/// bin or the quarantine. Returns the copies that went. Nothing is written or removed unless the
/// server holds every version as the scan read it and the disk still has it, so the history
/// keeps what goes.
fn settle_versions(
    f: &LocalFolder,
    versions: &[DiskVersion],
    clock: &dyn crate::ports::Clock,
) -> Vec<ItemId> {
    let fs = &*f.fs;
    let mut present = Vec::with_capacity(versions.len());
    for v in versions {
        let Ok(Some(stat)) = fs.stat(&v.path) else {
            return Vec::new();
        };
        // The same rule as the scan's: another file with the same size and time is a change.
        let same_file = v.file_id.is_none() || stat.file_id.is_none() || v.file_id == stat.file_id;
        let safe = stat.kind == crate::ports::EntryType::File
            && stat.size == v.file.size
            && (stat.mtime_ms - v.file.mtime_ms).abs() <= fs.mtime_tolerance_ms()
            && same_file
            && f.sync
                .remote()
                .get(&v.item)
                .and_then(|n| n.kind.file())
                .is_some_and(|there| there.same_content(&v.file));
        if !safe {
            return Vec::new();
        }
        present.push((v, stat));
    }
    let Some((&(original, original_stat), copies)) = present.split_first() else {
        return Vec::new();
    };
    let expect = |stat: &crate::ports::Stat| crate::ports::Expect {
        size: stat.size,
        mtime_ms: stat.mtime_ms,
        file_id: stat.file_id,
    };
    let mut locks = crate::scope_lock::ScopeLocks::new(fs, clock, f.sync.excluded().profile());
    let mut newest = original;
    for (v, _) in copies {
        if v.file.mtime_ms > newest.file.mtime_ms {
            newest = v;
        }
    }
    if !newest.file.same_content(&original.file) {
        if locks.enter(&original.path).is_err() {
            return Vec::new();
        }
        let mut buf = vec![0u8; 1024 * 1024];
        let mut offset = 0u64;
        let mut fill = |w: &mut dyn std::io::Write| -> Result<(), FsError> {
            loop {
                let n = fs.read_at(&newest.path, offset, &mut buf)?;
                if n == 0 {
                    // A copy cut short meanwhile must not replace the original.
                    return if offset == newest.file.size {
                        Ok(())
                    } else {
                        Err(FsError::Changed)
                    };
                }
                w.write_all(&buf[..n])
                    .map_err(|e| FsError::Io(e.to_string()))?;
                offset += n as u64;
            }
        };
        let written = fs.write_atomic(
            &original.path,
            &mut fill,
            original_stat.mtime_ms.max(clock.now_ms()),
            original_stat.executable,
            Some(expect(&original_stat)),
        );
        if written.is_err() {
            return Vec::new();
        }
    }
    copies
        .iter()
        .filter(|(v, stat)| {
            locks.enter(&v.path).is_ok() && fs.trash_file(&v.item, &v.path, expect(stat)).is_ok()
        })
        .map(|(v, _)| v.item)
        .collect()
}

/// The conflict groups of a local tree: each original with its copies. An original or a copy on
/// or below an ignored entry (a `.git` a crafted conflict link names) is never part of one, so
/// "keep this version" never offers to write into it (security review of the `.git` exclusion,
/// N1).
fn conflict_groups_in(
    tree: &Tree,
    rule: &crate::exclusions::Excluded,
) -> Vec<(ItemId, Vec<ItemId>)> {
    let ignored = crate::ignored::ignored_items(tree, rule);
    // What is over a limit of the folder's profile is never synced, so no answer could settle it.
    let too_large = crate::folder::too_large_items(tree, rule);
    let mut groups: BTreeMap<ItemId, Vec<ItemId>> = BTreeMap::new();
    for (id, node) in tree.iter() {
        if let Some(original) = node.conflict_of {
            if tree.contains(&original)
                && ![&original, id]
                    .iter()
                    .any(|i| ignored.contains(i) || too_large.contains(i))
            {
                groups.entry(original).or_default().push(*id);
            }
        }
    }
    groups.into_iter().collect()
}

fn diff_counts(before: &Tree, now: &Tree) -> (u64, u64, u64) {
    let (mut changed, mut added, mut deleted) = (0, 0, 0);
    for (id, node) in now.iter().filter(|(_, n)| !n.is_dir()) {
        match before.get(id) {
            None => added += 1,
            Some(b) if b != node => changed += 1,
            _ => {}
        }
    }
    for (id, node) in before.iter() {
        if !node.is_dir() && !now.contains(id) {
            deleted += 1;
        }
    }
    (changed, added, deleted)
}

/// What one timeline entry shows: its counts, nothing (an entry the history of one file leaves
/// out) or that its tree has expired.
#[derive(Debug, PartialEq, Eq)]
enum EntryView {
    Shown((u64, u64, u64)),
    Left,
    Expired,
}

/// The view of the entry with tree `now` over the next older tree `before`, for the whole folder
/// or, with `file`, for the history of that path. `diff` counts the changes between two trees.
fn entry_view(
    now: Option<&Tree>,
    before: Option<&Tree>,
    file: Option<&[String]>,
    diff: impl FnOnce(&Tree, &Tree) -> (u64, u64, u64),
) -> EntryView {
    let Some(now) = now else {
        return EntryView::Expired;
    };
    // The cheap test first: of up to 500 entries the history of one file keeps few.
    if let Some(path) = file {
        if !holds_new_file_version(now, before, path) {
            return EntryView::Left;
        }
    }
    EntryView::Shown(match before {
        Some(before) => diff(before, now),
        None => (0, now.count_files() as u64, 0),
    })
}

/// True when `now` holds a file at `path` whose content `before` (the next older entry, `None`
/// for the oldest one known) does not hold there. The path decides, as in a restore, so a file
/// written anew under the same name continues its history.
fn holds_new_file_version(now: &Tree, before: Option<&Tree>, path: &[String]) -> bool {
    let file_at = |tree: &Tree| {
        tree.lookup(path)
            .and_then(|id| tree.get(&id))
            .and_then(|node| node.kind.file().copied())
    };
    match (file_at(now), before.and_then(file_at)) {
        (Some(now), Some(before)) => !now.same_content(&before),
        (Some(_), None) => true,
        (None, _) => false,
    }
}

/// Why a restore changed nothing, as the window says it; `WaitBudget` names no job yet.
fn restore_refusal(error: SyncError) -> RestoreOutcome {
    match error {
        SyncError::Net(e) => match e.code() {
            Some(ErrorCode::BudgetExceeded) => RestoreOutcome::WaitBudget {
                job_id: String::new(),
            },
            Some(ErrorCode::QuotaExceeded) => RestoreOutcome::NoSpace,
            Some(ErrorCode::MissingObjects) | Some(ErrorCode::NotFound) => RestoreOutcome::Expired,
            _ => RestoreOutcome::Failed,
        },
        _ => RestoreOutcome::Failed,
    }
}

fn activity_id(entry: &ActivityEntry) -> &str {
    match entry {
        ActivityEntry::File { id, .. }
        | ActivityEntry::Group { id, .. }
        | ActivityEntry::RemoteDeleted { id, .. }
        | ActivityEntry::CameBack { id, .. } => id,
    }
}

// ------------------------------------------------------------------------------------------
// The thread
// ------------------------------------------------------------------------------------------

type Job = Box<dyn FnOnce(&mut EngineCore) + Send>;

/// What the engine thread receives.
enum Msg {
    /// A command: a pass follows it.
    Job(Job),
    /// A read-only question ([`EngineHandle::query`]): answered between passes, none follows.
    Query(Job),
    /// A watcher saw a change: a pass after [`WAKE_DEBOUNCE_MS`].
    Wake,
    /// The last handle is gone: the thread ends.
    Stop,
}

/// The sending side shared by every clone of a handle. The watchers hold a sender too (for
/// their wake-ups), so the channel never disconnects while the engine runs; the last handle
/// ends the thread with [`Msg::Stop`] instead.
struct HandleInner {
    jobs: Sender<Msg>,
    /// Counts the commands sent and not started yet, so a running pass yields to them.
    interrupt: Interrupt,
}

impl Drop for HandleInner {
    fn drop(&mut self) {
        // The stop waits behind the pass like a command, so it ends the pass early as well.
        let waiting = self.interrupt.raise();
        let _ = self.jobs.send(Msg::Stop);
        // Kept raised: the thread ends, and nothing runs a pass after the stop.
        std::mem::forget(waiting);
    }
}

/// Sends commands to the engine thread.
#[derive(Clone)]
pub struct EngineHandle {
    inner: Arc<HandleInner>,
}

impl std::fmt::Debug for EngineHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EngineHandle").finish_non_exhaustive()
    }
}

impl EngineHandle {
    /// Runs `command` on the engine thread and returns its answer.
    pub fn call<T: Send + 'static>(
        &self,
        command: impl FnOnce(&mut EngineCore) -> T + Send + 'static,
    ) -> Result<T, SyncError> {
        self.send(command, Msg::Job)
    }

    /// Runs a read-only `question` on the engine thread and returns its answer. Unlike
    /// [`Self::call`] no pass follows it, so a caller that asks often (another app's status
    /// requests, a menu) does not make the engine ask the server once per question.
    pub fn query<T: Send + 'static>(
        &self,
        question: impl FnOnce(&EngineCore) -> T + Send + 'static,
    ) -> Result<T, SyncError> {
        self.send(|core| question(core), Msg::Query)
    }

    fn send<T: Send + 'static>(
        &self,
        command: impl FnOnce(&mut EngineCore) -> T + Send + 'static,
        wrap: fn(Job) -> Msg,
    ) -> Result<T, SyncError> {
        let (tx, rx) = channel();
        // Raised until the command starts, so a pass with a budget stops at its next clean
        // point instead of at the end of its budget; a command that is not sent drops it.
        let waiting = self.inner.interrupt.raise();
        self.inner
            .jobs
            .send(wrap(Box::new(move |core| {
                drop(waiting);
                let _ = tx.send(command(core));
            })))
            .map_err(|_| SyncError::Stopped)?;
        rx.recv().map_err(|_| SyncError::Stopped)
    }
}

/// The engine thread (module docs).
#[derive(Debug)]
pub struct Engine;

impl Engine {
    /// Starts the engine thread. `make` builds the core on the thread (so its ports never cross
    /// threads); `tick` is the pause between loop passes when no command and no change on disk
    /// arrives. A command runs a pass right after it; a watcher event runs one after
    /// [`WAKE_DEBOUNCE_MS`].
    pub fn spawn(
        make: impl FnOnce() -> Result<EngineCore, SyncError> + Send + 'static,
        tick: Duration,
    ) -> Result<(EngineHandle, Receiver<BackendEvent>), SyncError> {
        let (jobs, job_rx) = channel::<Msg>();
        let wake_tx = jobs.clone();
        let (event_tx, events) = channel();
        let (ready_tx, ready_rx) = channel();
        std::thread::Builder::new()
            .name("hangar-drive-sync".into())
            .spawn(move || {
                let mut core = match make() {
                    Ok(core) => {
                        let _ = ready_tx.send(Ok(core.interrupt()));
                        core
                    }
                    Err(e) => {
                        let _ = ready_tx.send(Err(e));
                        return;
                    }
                };
                core.set_waker(Waker::new(move || {
                    // The engine is gone once nobody receives.
                    let _ = wake_tx.send(Msg::Wake);
                }));
                // The window gets the stored state before the first pass scans or uploads
                // anything.
                if event_tx.send(core.first_snapshot()).is_err() {
                    return;
                }
                core.send_live_events(event_tx.clone());
                let debounce = Duration::from_millis(WAKE_DEBOUNCE_MS);
                // When a pass is due for a watcher event, counted from the first event of a
                // burst, so a long burst cannot hold the pass back.
                let mut wake_at: Option<Instant> = None;
                // When the next regular pass is due, fixed at the end of the last one: questions
                // run no pass, so they must not put it off either.
                let mut due_at: Option<Instant> = None;
                loop {
                    // With work left from the last pass the loop does not pause: it takes the
                    // commands that came in meanwhile and goes on.
                    let wait = if core.has_more_work() {
                        Duration::ZERO
                    } else {
                        let due = *due_at.get_or_insert_with(|| {
                            Instant::now() + core.next_due_in().map_or(tick, |d| d.min(tick))
                        });
                        wake_at
                            .map_or(due, |at| at.min(due))
                            .saturating_duration_since(Instant::now())
                    };
                    let (first, mut pass) = match job_rx.recv_timeout(wait) {
                        Ok(msg) => (Some(msg), false),
                        Err(RecvTimeoutError::Timeout) => (None, true),
                        Err(RecvTimeoutError::Disconnected) => return,
                    };
                    // Every command that is waiting runs before the next pass, not one per pass.
                    let mut ran = false;
                    for msg in first
                        .into_iter()
                        .chain(std::iter::from_fn(|| job_rx.try_recv().ok()))
                    {
                        match msg {
                            Msg::Job(job) => {
                                job(&mut core);
                                ran = true;
                            }
                            Msg::Query(job) => job(&mut core),
                            Msg::Wake => {
                                wake_at.get_or_insert_with(|| Instant::now() + debounce);
                            }
                            Msg::Stop => return,
                        }
                    }
                    // What the commands changed (a pause, a resumed folder) is shown before the
                    // pass, which may work for its whole budget.
                    if ran {
                        if let Some(event) = core.changed_snapshot() {
                            if event_tx.send(event).is_err() {
                                return;
                            }
                        }
                    }
                    // A command runs a pass at once; a wake waits for its debounce.
                    let continuing = core.has_more_work();
                    let wake_due = wake_at.is_some_and(|at| Instant::now() >= at);
                    pass |= ran
                        || continuing
                        || wake_due
                        || due_at.is_some_and(|at| Instant::now() >= at);
                    if !pass {
                        continue;
                    }
                    if continuing && !ran && !wake_due {
                        core.note_continuation();
                    }
                    wake_at = None;
                    due_at = None;
                    for event in core.tick() {
                        if event_tx.send(event).is_err() {
                            return;
                        }
                    }
                }
            })
            .map_err(|_| SyncError::Stopped)?;
        let interrupt = ready_rx.recv().map_err(|_| SyncError::Stopped)??;
        Ok((
            EngineHandle {
                inner: Arc::new(HandleInner { jobs, interrupt }),
            },
            events,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Load check after the security review: the history of one file looks at up to 500 entries
    // and keeps few of them, so the changes of an entry are counted only for the entries it
    // keeps, never for the ones it leaves out.
    #[test]
    fn the_history_of_one_file_counts_only_the_entries_it_keeps() {
        use crate::tree::tests::{file, id};
        use crate::tree::{Node, ROOT};
        let tree = |files: &[(u8, &str, u8)]| {
            let mut tree = Tree::new();
            for (n, name, version) in files {
                tree.insert(id(*n), Node::file(ROOT, *name, file(*version)));
            }
            tree
        };
        let plan = vec!["plan.txt".to_owned()];
        let before = tree(&[(1, "plan.txt", 1), (2, "other.txt", 2)]);
        let only_other = tree(&[(1, "plan.txt", 1), (2, "other.txt", 3)]);
        let new_plan = tree(&[(1, "plan.txt", 4), (2, "other.txt", 2)]);
        let counted = std::cell::Cell::new(0);
        let diff = |a: &Tree, b: &Tree| {
            counted.set(counted.get() + 1);
            diff_counts(a, b)
        };

        let left = entry_view(Some(&only_other), Some(&before), Some(&plan), diff);
        assert_eq!(left, EntryView::Left);
        assert_eq!(counted.get(), 0, "no count for an entry left out");
        let shown = entry_view(Some(&new_plan), Some(&before), Some(&plan), diff);
        assert_eq!(shown, EntryView::Shown((1, 0, 0)));
        assert_eq!(counted.get(), 1);
        // The folder's history counts every entry; an expired tree is no entry to count.
        let all = entry_view(Some(&only_other), Some(&before), None, diff);
        assert_eq!(all, EntryView::Shown((1, 0, 0)));
        assert_eq!(
            entry_view(None, Some(&before), None, diff),
            EntryView::Expired
        );
        assert_eq!(counted.get(), 2);
    }

    // Security re-check N-new-2: the answer to the question before syncing an excluded directory
    // again holds only while the server's head is the same and no more entries meet.
    #[test]
    fn an_answer_to_sync_again_is_bound_to_the_state_it_was_asked_about() {
        let asked = IncludePreview {
            path: "web/node_modules".into(),
            copies: 3,
            head: Some("aa".into()),
        };
        assert!(preview_still_holds(&asked, &asked));
        let fewer = IncludePreview {
            copies: 1,
            ..asked.clone()
        };
        assert!(preview_still_holds(&fewer, &asked));
        let more = IncludePreview {
            copies: 4,
            ..asked.clone()
        };
        assert!(!preview_still_holds(&more, &asked));
        let moved = IncludePreview {
            head: Some("bb".into()),
            ..asked.clone()
        };
        assert!(!preview_still_holds(&moved, &asked));
    }

    // The removal of old `.git` entries removes no more than the question named: the same head,
    // no more files and no more bytes.
    #[test]
    fn an_answer_to_remove_old_git_is_bound_to_the_state_it_was_asked_about() {
        let asked = OldGitPreview {
            folder_name: "Docs".into(),
            files: 40,
            bytes: 9_000,
            head: Some("aa".into()),
        };
        assert!(old_git_preview_holds(&asked, &asked));
        let fewer = OldGitPreview {
            files: 39,
            bytes: 8_000,
            ..asked.clone()
        };
        assert!(old_git_preview_holds(&fewer, &asked));
        let more_files = OldGitPreview {
            files: 41,
            ..asked.clone()
        };
        assert!(!old_git_preview_holds(&more_files, &asked));
        let more_bytes = OldGitPreview {
            bytes: 9_001,
            ..asked.clone()
        };
        assert!(!old_git_preview_holds(&more_bytes, &asked));
        let moved = OldGitPreview {
            head: Some("bb".into()),
            ..asked.clone()
        };
        assert!(!old_git_preview_holds(&moved, &asked));
    }

    // Security review of the `.git` exclusion, N1: a conflict link that names a `.git` hook (or
    // a copy below `.git`) never makes a group, so "keep this version" is never offered for it.
    // A pair with a note over the profile's limit is no question: that note is never synced,
    // so "keep the newest" could never end it and the banner would stay for good.
    #[test]
    fn a_pair_with_a_note_over_the_limit_makes_no_group() {
        use crate::tree::Node;
        use hangar_drive_protocol::profile::{FolderProfile, GENERAL_SCOPE, MAX_NOTE_BYTES};
        let id = |n: u8| ItemId::from_bytes([n; 16]);
        let version = |n: u8, size: u64| FileVersion {
            size,
            mtime_ms: 1000,
            executable: false,
            content: crate::tree::ContentKey([n; 32]),
        };
        let mut tree = Tree::new();
        tree.insert(id(1), Node::dir(ROOT, GENERAL_SCOPE));
        tree.insert(id(2), Node::file(id(1), "a.md", version(2, 10)));
        tree.insert(
            id(3),
            Node {
                conflict_of: Some(id(2)),
                ..Node::file(id(1), "a (copy).md", version(3, MAX_NOTE_BYTES + 1))
            },
        );
        tree.insert(id(4), Node::file(id(1), "b.md", version(4, 10)));
        tree.insert(
            id(5),
            Node {
                conflict_of: Some(id(4)),
                ..Node::file(id(1), "b (copy).md", version(5, 10))
            },
        );
        let rule = crate::exclusions::Excluded::none().with_profile(FolderProfile::HangarNote1);
        assert_eq!(conflict_groups_in(&tree, &rule), vec![(id(4), vec![id(5)])]);
    }

    #[test]
    fn a_conflict_link_into_git_makes_no_group() {
        use crate::tree::Node;
        let id = |n: u8| ItemId::from_bytes([n; 16]);
        let version = |n: u8| FileVersion {
            size: u64::from(n),
            mtime_ms: 1000,
            executable: false,
            content: crate::tree::ContentKey([n; 32]),
        };
        let copy = |parent: ItemId, name: &str, of: ItemId, n: u8| Node {
            conflict_of: Some(of),
            ..Node::file(parent, name, version(n))
        };
        let mut tree = Tree::new();
        tree.insert(id(1), Node::dir(ROOT, "repo"));
        tree.insert(id(2), Node::dir(id(1), ".git"));
        tree.insert(id(3), Node::dir(id(2), "hooks"));
        tree.insert(id(4), Node::file(id(3), "pre-commit", version(4)));
        // A crafted copy at the root that names the hook as its original.
        tree.insert(id(5), copy(ROOT, "evil.sh", id(4), 5));
        // A copy below `.git` that names a real file.
        tree.insert(id(6), Node::file(id(1), "plan.txt", version(6)));
        tree.insert(id(7), copy(id(2), "plan (copy).txt", id(6), 7));
        // A real conflict.
        tree.insert(id(8), Node::file(ROOT, "notes.txt", version(8)));
        tree.insert(id(9), copy(ROOT, "notes (copy).txt", id(8), 9));
        assert_eq!(
            conflict_groups_in(&tree, &crate::exclusions::Excluded::none()),
            vec![(id(8), vec![id(9)])]
        );
    }

    // The window explains each Windows name problem; a shell junction name reads as reserved,
    // not as "cannot create" (follow-up review of the Windows handles, M1).
    #[test]
    fn every_windows_name_problem_has_its_reason() {
        let reserved = |name: &str| NameReason::Reserved {
            name: name.to_owned(),
        };
        let junction = "Bilder.{0AFACED1-E828-11D1-9187-B532F1E9575D}";
        assert_eq!(name_reason(junction), reserved(junction));
        assert_eq!(name_reason("REPORT~2.DOC"), reserved("REPORT~2.DOC"));
        assert_eq!(name_reason("nul.txt"), reserved("nul.txt"));
        assert_eq!(name_reason("a:b"), NameReason::Char { char: ":".into() });
        assert_eq!(name_reason("a."), NameReason::Trailing);
        assert_eq!(name_reason("a\u{1}b"), NameReason::Control);
        assert_eq!(name_reason(&"x".repeat(300)), NameReason::CannotCreate);
        assert_eq!(name_reason("plain.txt"), NameReason::CannotCreate);
    }

    // Follow-up check N-3: the hidden warnings are bounded, the oldest fall out first, and one
    // hidden again counts as the newest.
    #[test]
    fn hidden_warnings_are_bounded_and_the_oldest_fall_out() {
        let mut list = Vec::new();
        for n in 0..(MAX_DISMISSED + 10) {
            remember_dismissed(&mut list, &format!("w{n}"));
        }
        assert_eq!(list.len(), MAX_DISMISSED);
        assert_eq!(list.first().map(String::as_str), Some("w10"));
        remember_dismissed(&mut list, "w10");
        assert_eq!(list.len(), MAX_DISMISSED);
        assert_eq!(list.last().map(String::as_str), Some("w10"));
        assert_eq!(list.first().map(String::as_str), Some("w11"));
    }

    // ADR 0001, section 5: a pin notice is kept once per folder and commit; one that ends at
    // once, or earlier than known, lapsed; a flood of made up pins stays bounded.
    #[test]
    fn pin_notices_are_kept_once_and_a_lapse_is_noticed() {
        let now = 1_795_651_200_000;
        let folder = FolderId::from_bytes([1; 16]);
        let commit = |n: u8| CommitId::from_bytes([n; 32]);
        let mut pins = Vec::new();
        note_pin(&mut pins, folder, commit(1), now + 90 * DAY_MS, now);
        note_pin(&mut pins, folder, commit(1), now + 90 * DAY_MS, now);
        assert_eq!(pins.len(), 1);
        assert!(!pins[0].lapsed);
        // The pin cap let it go: the server sends it again, ending at its own now.
        note_pin(&mut pins, folder, commit(1), now + 5_000, now);
        assert_eq!(pins.len(), 1);
        assert!(pins[0].lapsed);
        assert_eq!(pins[0].until_ms, now + 5_000);
        // A device that only sees the lapse (the feed keeps the newest entry per pin).
        note_pin(&mut pins, folder, commit(2), now - 1_000, now);
        assert!(pins[1].lapsed);
        for n in 0..(MAX_PINS as u8 + 5) {
            note_pin(&mut pins, folder, commit(10 + n), now + DAY_MS, now);
        }
        assert_eq!(pins.len(), MAX_PINS);
        assert_eq!(
            pins.last().map(|p| p.commit),
            Some(commit(10 + MAX_PINS as u8 + 4))
        );
    }

    fn burst_rec(
        commit: u8,
        sequence: u64,
        device: u8,
        side: bool,
        dropped: Option<(u64, u64)>,
    ) -> crate::folder::TimelineRec {
        crate::folder::TimelineRec {
            commit: CommitId::from_bytes([commit; 32]),
            sequence,
            device: DeviceId::from_bytes([device; 16]),
            seen_at_ms: 0,
            reanchor: false,
            side,
            root: hangar_drive_protocol::ids::ObjectId::from_bytes([0; 32]),
            dropped_files: dropped.map(|d| d.0),
            files_before: dropped.map(|d| d.1),
        }
    }

    // The device of a suspect warning is the one whose verified heads after the pinned commit
    // drop a burst by this device's own count, side commits aside.
    #[test]
    fn the_burst_writer_comes_from_the_timeline() {
        let timeline = vec![
            burst_rec(1, 1, 7, false, Some((0, 100))),
            burst_rec(2, 2, 7, false, Some((0, 100))),
            burst_rec(4, 3, 8, true, None),
            burst_rec(3, 3, 9, false, Some((20, 100))),
            burst_rec(5, 4, 9, false, Some((15, 80))),
        ];
        let pinned = CommitId::from_bytes([2; 32]);
        // 35 of 100 file objects over two heads of device 9.
        assert_eq!(
            burst_writer(&timeline, &pinned),
            Some(DeviceId::from_bytes([9; 16]))
        );
        assert_eq!(
            burst_writer(&timeline, &CommitId::from_bytes([5; 32])),
            None
        );
        assert_eq!(
            burst_writer(&timeline, &CommitId::from_bytes([6; 32])),
            None
        );
    }

    // MEDIUM 3 (a): a server that places a pin right before a commit of a device that drops
    // nothing names nobody, and a head whose drop was not counted names nobody either.
    #[test]
    fn a_pin_before_a_commit_that_drops_nothing_names_no_device() {
        let timeline = vec![
            burst_rec(1, 1, 7, false, Some((0, 100))),
            burst_rec(2, 2, 8, false, Some((0, 100))),
            burst_rec(3, 3, 8, false, Some((1, 100))),
        ];
        assert_eq!(
            burst_writer(&timeline, &CommitId::from_bytes([1; 32])),
            None
        );
        let uncounted = vec![
            burst_rec(1, 1, 7, false, Some((0, 100))),
            burst_rec(2, 2, 8, false, None),
        ];
        assert_eq!(
            burst_writer(&uncounted, &CommitId::from_bytes([1; 32])),
            None
        );
    }

    // MEDIUM 3 (b): after a removal, the barrier's full delta drops the removed device's
    // garbage from the server's live set and sets off a pin before it; the barrier keeps the
    // tree, so it drops no counted file object and its writer is not named.
    #[test]
    fn a_barrier_after_a_pin_does_not_name_its_writer() {
        let timeline = vec![
            burst_rec(1, 1, 9, false, Some((0, 40))),
            burst_rec(2, 2, 7, false, Some((0, 40))),
        ];
        assert_eq!(
            burst_writer(&timeline, &CommitId::from_bytes([1; 32])),
            None
        );
    }

    // Only "suspect device" may be hidden; every other kind is refused, the removal report
    // above all.
    #[test]
    fn only_the_suspect_warning_can_be_hidden() {
        assert!(dismissible(&Warning::Suspect {
            id: "suspect-d-f".into(),
            device_id: "d".into(),
            device_name: "Laptop".into(),
            folder_id: "f".into(),
            folder_name: "Docs".into(),
            entry_id: "e".into(),
            days: 30,
            until: 0,
            lapsed: false,
        }));
        assert!(!dismissible(&Warning::DiskFull {
            id: "diskFull".into(),
            needed: 1,
        }));
        assert!(!dismissible(&Warning::RemovalReported {
            id: "removalReported".into(),
            since: 0,
        }));
        assert!(!dismissible(&Warning::Refused {
            id: "refused".into(),
        }));
        assert!(!dismissible(&Warning::Conflicts {
            id: "conflicts".into(),
            count: 1,
        }));
        assert!(!dismissible(&Warning::Names {
            id: "names".into(),
            count: 1,
        }));
        assert!(!dismissible(&Warning::UpdateRequired {
            id: "updateRequired".into(),
        }));
    }
}
