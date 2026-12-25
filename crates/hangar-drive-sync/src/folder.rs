//! One synced folder: the three trees, the verified chain and the control loop of one round.
//!
//! A round ([`FolderSync::round`]) runs these steps in order, each on fixed inputs:
//!
//! 1. **Guard:** the root marker must be there, else the folder stops (it never deletes).
//! 2. **Scan:** the disk becomes the local tree; a file is hashed only when size, mtime (with
//!    the file system's tolerance) or file ID differ from the index.
//! 3. **Pull:** the folder delta after the cursor is verified as a whole
//!    (`FolderView::verify_delta`); the new head's tree becomes the remote tree.
//! 4. **Plan:** `P = merge3(synced, remote, local)` with delayed deletes and the mass delete
//!    guard ([`crate::planner`]).
//! 5. **Publish:** if `P` differs from the remote tree, the missing objects are uploaded and the
//!    commit is sent with the expected head. A failed compare-and-swap pulls again and merges
//!    again, now with a side commit of the local state on the last fully synced head, with
//!    bounded retries (ADR 0001, section 3, "Publishing").
//! 6. **Apply:** the disk is brought to `P` ([`crate::apply`]); per finished item the synced
//!    tree takes its new state.
//!
//! Everything a round changes is written to the [`Store`] in one batch at the end of each step,
//! so a restart resumes from the last step and never takes a missing file for a delete.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};

use hangar_drive_crypto::commit::{
    ChainEntry, Commit, CommitContent, DeltaDigest, FolderView, RemovedHead, SignedCommit,
};
use hangar_drive_crypto::epoch::BarrierPermit;
use hangar_drive_crypto::Entropy;
use hangar_drive_protocol::api::{CommitRequest, CommitUpload, ErrorCode, ReferenceDelta};
use hangar_drive_protocol::ids::{
    Blob, CommitId, DeviceId, FolderId, Generation, ItemId, ObjectId,
};
use hangar_drive_protocol::name::{is_ignored, is_ignored_path, RESERVED_ROOT_DIR};
use hangar_drive_protocol::object::ObjectType;
use hangar_drive_protocol::profile::FolderProfile;
use serde::{Deserialize, Serialize};

mod ignore;
pub use ignore::{matches_everything, HeldIgnore, IgnoreChange, IgnoreNotice, IGNORE_REAPPLY_MS};
mod pull;

pub use pull::MAX_PULL_COMMITS;
pub(crate) use pull::{PullMode, PullVerdict, Pulled};

use crate::account::Account;
use crate::api::FolderPhase;
use crate::apply::{apply, ActionError, DiskActions};
use crate::chunker::{hash_many, ChunkError, HashJob, PartialHash};
use crate::codec::{self, CodecError, Encoded, FolderCrypto};
use crate::download::{FetchLane, Fetched, DOWNLOAD_WORKERS, FETCH_WINDOW_BYTES};
use crate::error::SyncError;
use crate::exclusions::{CountStep, Excluded, ExcludedPaths, Exclusions, LeftOver, Place};
use crate::identify::{identify, landed_version, Identified, IdentifyRequest};
use crate::ignored::{
    carry_ignored, ignored_items, leaving_for_ignored, remove_ignored, same_without_ignored,
    synced_by_older_versions, with_ignored_of, without_ignored, without_items,
};
use crate::interrupt::Interrupt;
use crate::leftovers::Leftovers;
use crate::merge::{ConflictCopy, ItemIds, KnownIds, MergeLabels};
use crate::names::{
    case_keys, conflict_label, date_label, first_free_within, LabelWords, NameLimit,
};
use crate::plan_job::{Job, JobLane, JobState, PlanJob, PlanOutcome, PlanRequest};
use crate::planner::{hold_deletes, plan, Plan, PlanInput, MASS_DELETE_THRESHOLD};
use crate::ports::{
    random_item_id, ChunkList, Clock, EntryType, Expect, FileSystem, FsError, Keychain, NetError,
    PartialFile, SaveBatch, ServerApi, Stat, Store,
};
use crate::rebuild::{build as build_local, BuildRequest, Built, Occupied};
use crate::shape::{self, Sample};
use crate::tree::{ContentKey, FileVersion, NameIndex, Node, NodeKind, Tree, TreeDelta, ROOT};
use crate::upload::{
    draw_nonce, Done, Lane, Next, Outcome, Payload, Sealers, Work, UPLOAD_WORKERS,
};
use bytes::Bytes;

/// Name of the root marker inside the reserved directory.
pub const MARKER_NAME: &str = "marker";
/// Name of the park directory inside the reserved directory.
pub const PARK_DIR: &str = "park";
/// The window over which the mass delete guard adds up this device's local deletes (security
/// review, LOW 1): a guard per round let a slow delete through, 50 files every 10 seconds
/// never reached 100 in one round.
pub const DELETE_WINDOW_MS: i64 = 10 * 60 * 1000;
/// The long window of the mass delete guards (security review M3): deletes since the last
/// decision add up over a day, so 99 deletes every 10 minutes do not slip through, and the share
/// of the folder is taken of the fewest files it held over the day, so files added just before a
/// delete do not dilute it.
pub const LONG_DELETE_WINDOW_MS: i64 = 24 * 60 * 60 * 1000;
/// The steps in which the folder's file count is kept for the long window: the fewest per hour.
const FILE_COUNT_STEP_MS: i64 = 60 * 60 * 1000;
/// Files that looked encrypted within [`SUSPICIOUS_WINDOW_MS`] from which the folder stops and
/// asks (ADR 0001, amendment "suspicious local changes"): the floor of the server's burst
/// signal, so this device asks before the server would pin.
pub const SUSPICIOUS_THRESHOLD: usize = 20;
/// How long a file that looked encrypted is held back on its own, and the window over which
/// such files add up: a day, as the long delete window, so a slow attack below the threshold
/// per hour still adds up and none of its files goes out meanwhile.
pub const SUSPICIOUS_WINDOW_MS: i64 = LONG_DELETE_WINDOW_MS;
/// The most files remembered as having just arrived (deleting them again is ordinary work, not
/// a mass delete); past it the oldest are forgotten and then count like any other file, which
/// only makes the guard ask sooner.
pub const FRESH_FILES_CAP: usize = 20_000;
/// How long the cache of the local index keeps the nodes of the history
/// ([`FolderSync::prune_cache`]): the server's default retention of 30 days.
pub const HISTORY_CACHE_MS: i64 = 30 * 24 * 60 * 60 * 1000;
/// The reasons of [`FolderMeta::not_synced`] for an entry that is there and never syncs: a link
/// or cloud placeholder, and a system file, FIFO or the like.
const NOT_SYNCED_LINK: &str = "link";
const NOT_SYNCED_SYSTEM: &str = "system";
/// The reason in [`FolderMeta::cannot_sync`] of an item another device put where this disk has
/// such an entry, or an item that stays where it is because of one.
const CANNOT_SYNC_OCCUPIED: &str = "an entry this device leaves as it is holds the name";

/// How soon a folder stopped as too large tries again after a change in it.
const TOO_LARGE_RETRY_MS: i64 = 60 * 1000;
/// Bytes an upload sends before it commits the files that are complete so far (an intermediate
/// commit, [`FolderSettings::stage_bytes`]): other devices see a large first upload grow, and the
/// server's collection, which deletes uploads no commit names
/// (`server/src/service/retention.rs`), never takes what went up before.
pub const STAGE_BYTES: u64 = 256 * 1024 * 1024;
/// Objects an upload sends before an intermediate commit, for many small files
/// ([`FolderSettings::stage_objects`]).
pub const STAGE_OBJECTS: usize = 8192;
/// The least time between two intermediate commits of a folder
/// ([`FolderSettings::stage_interval_ms`]), well within the server's limit of commits per device
/// and minute.
pub const STAGE_INTERVAL_MS: i64 = 30_000;
/// The least time the upload phase of a round gets once it starts, also when the folder's share
/// of the pass is small (several folders share it) or its scan spent it.
const UPLOAD_FLOOR_MS: i64 = 250;
/// The least time between two publishes of the engine's rounds of one folder
/// ([`FolderSettings::publish_interval_ms`]).
pub const PUBLISH_INTERVAL_MS: i64 = 5_000;
/// Commits a folder's rounds may make at once before [`PUBLISH_INTERVAL_MS`] paces them.
pub const PUBLISH_BURST: u32 = 3;
/// Upload jobs a folder keeps across rounds: the publish's own and those of its stages.
const MAX_UPLOAD_JOBS: usize = 4;

/// The path of the root marker.
pub fn marker_path() -> Vec<String> {
    vec![RESERVED_ROOT_DIR.to_owned(), MARKER_NAME.to_owned()]
}

/// What the person and the platform set for every folder.
#[derive(Debug, Clone)]
pub struct FolderSettings {
    /// The words of conflict copy and restore labels, in the UI language.
    pub words: LabelWords,
    /// The device's offset from UTC in minutes, for the date in labels.
    pub tz_offset_minutes: i32,
    /// How long a local delete waits before it is propagated (ADR 0001, section 5).
    pub delete_delay_ms: i64,
    /// Deletes of one round from which the person is asked first.
    pub mass_delete_threshold: usize,
    /// Workers for hashing ([`crate::chunker::default_hash_threads`] by default).
    pub hash_threads: usize,
    /// Merge and publish attempts per round after a failed compare-and-swap.
    pub max_publish_attempts: u32,
    /// Object IDs one commit may declare
    /// ([`hangar_drive_protocol::api::MAX_REFERENCE_DELTA_IDS`]; smaller in tests). A publish
    /// that adds more goes out as several commits ([`stage_tree`]).
    pub max_delta_ids: usize,
    /// The most items a folder may hold ([`codec::MAX_TREE_ITEMS`]; smaller in tests).
    pub max_tree_items: usize,
    /// The deepest item a folder may hold ([`codec::MAX_TREE_DEPTH`]; smaller in tests).
    pub max_tree_depth: usize,
    /// The most commits one pull reads ([`MAX_PULL_COMMITS`]; smaller in tests).
    pub max_pull_commits: usize,
    /// The work budget of one round in milliseconds of [`Clock`] time, or `None` for a round
    /// that runs to its end. Hashing, uploads and downloads stop at a clean point once it is
    /// spent and the next round carries on ([`RoundReport::more`]), so the engine thread stays
    /// responsive during a large first upload. The engine sets it; direct callers that expect
    /// a whole round (tests, restores) leave it unset.
    pub work_budget_ms: Option<i64>,
    /// Bytes an upload sends before it commits the complete files so far ([`STAGE_BYTES`];
    /// smaller in tests).
    pub stage_bytes: u64,
    /// Objects an upload sends before it commits the complete files so far
    /// ([`STAGE_OBJECTS`]).
    pub stage_objects: usize,
    /// The least time between two intermediate commits ([`STAGE_INTERVAL_MS`]; 0 in tests).
    pub stage_interval_ms: i64,
    /// How often a round of this folder commits at most, after a burst of
    /// [`PUBLISH_BURST`] commits: one more per interval ([`PUBLISH_INTERVAL_MS`] in the engine,
    /// 0 for direct callers: no limit). A file rewritten every second (a log, a database)
    /// otherwise made a commit per change and ran into the server's commit limit per device,
    /// whose wait then held the engine thread for every folder (security review of the client
    /// changes, MEDIUM 1). Only the commit waits; the upload goes on. The first changes after a
    /// quiet spell go out at once; the person's actions (restores, undo) are not held.
    pub publish_interval_ms: i64,
    /// Commits the next round may send, the device's share of the server's limit left over all
    /// folders, intermediate and side commits included; `None`: no limit. The engine sets it
    /// per round.
    pub commit_allowance: Option<u32>,
    /// Pull the folder's commits only when asked ([`FolderSync::request_pull`],
    /// [`FolderSync::note_remote_head`]) instead of in every round. The engine sets it and asks
    /// when the change feed names a new head of the folder, at start, after a lost connection or
    /// an error, and every hour; direct callers of [`FolderSync::round`] pull in every round.
    pub pull_on_demand: bool,
    /// Objects one upload sends at once ([`UPLOAD_WORKERS`]; at most
    /// [`crate::upload::MAX_UPLOAD_WORKERS`], of them fewer large ones,
    /// [`crate::upload::LARGE_UPLOADS`]; 1 sends one at a time on the round's thread).
    pub upload_workers: usize,
    /// Commands waiting for the engine thread ([`Interrupt`]): a round with a work budget stops
    /// at its next clean point once one waits, as at the end of its budget. A round without a
    /// budget never looks at it.
    pub interrupt: Interrupt,
    /// The real time a scan works in a round before it stops part way for a waiting command
    /// ([`FolderSync::scan`], [`SCAN_YIELD_MS`]); tests set 0 to stop at the first clean point.
    pub scan_yield_ms: u64,
    /// Where the round reports the bytes it moved, for live progress in the window
    /// ([`crate::progress`]); the engine sets it.
    pub progress: crate::progress::Progress,
    /// The bytes the download lanes of every folder hold ahead together
    /// ([`crate::download::FETCH_ACCOUNT_BYTES`]); the engine's folders share it.
    pub fetch_budget: crate::download::FetchBudget,
    /// Whether files larger than [`crate::ports::LARGE_TRANSFER_BYTES`] wait (UX 9, point 6):
    /// asked by the scan before such a file is hashed for upload and by the apply step before
    /// such a file is downloaded; the engine sets it.
    pub transfers: crate::ports::TransferGate,
    /// Holds the threads that identify a scan's items or build its new local tree until it
    /// opens ([`crate::plan_job::JobGate`]); open but in tests that need such a thread still at
    /// work.
    pub job_gate: crate::plan_job::JobGate,
    /// [`Self::job_gate`] for the threads that plan a round.
    pub plan_gate: crate::plan_job::JobGate,
    /// New items of a scan stored ahead of its local tree in one transaction
    /// ([`SAVE_STEP_ITEMS`]).
    pub save_step_items: usize,
    /// The items from which a round plans, identifies a scan's items and builds its local tree
    /// on a thread of its own ([`THREAD_ITEMS`]); below, it does so at once. Tests set 0 to
    /// take the thread for any folder.
    pub thread_items: usize,
    /// Generated directories the scan finds ([`crate::exclusions`]) are excluded on this device
    /// without a question, and the window names them in a quiet notice with "sync again". Off:
    /// every finding is a question. The app turns it on by default (its settings); off here, so
    /// direct callers keep the question.
    pub auto_exclude_generated: bool,
    /// The global ignore list of this device ([`crate::global_ignore`]): the first layer of the
    /// rules of every folder. The app hands in the file in its configuration folder; none here,
    /// so tests of other behavior see only their own files.
    pub global_ignore: std::sync::Arc<crate::global_ignore::GlobalIgnore>,
}

impl Default for FolderSettings {
    fn default() -> Self {
        Self {
            words: LabelWords::default(),
            tz_offset_minutes: 0,
            delete_delay_ms: 10_000,
            mass_delete_threshold: MASS_DELETE_THRESHOLD,
            hash_threads: crate::chunker::default_hash_threads(),
            max_publish_attempts: 5,
            max_delta_ids: hangar_drive_protocol::api::MAX_REFERENCE_DELTA_IDS,
            max_tree_items: codec::MAX_TREE_ITEMS,
            max_tree_depth: codec::MAX_TREE_DEPTH,
            max_pull_commits: MAX_PULL_COMMITS,
            work_budget_ms: None,
            stage_bytes: STAGE_BYTES,
            stage_objects: STAGE_OBJECTS,
            stage_interval_ms: STAGE_INTERVAL_MS,
            publish_interval_ms: 0,
            commit_allowance: None,
            pull_on_demand: false,
            upload_workers: UPLOAD_WORKERS,
            interrupt: Interrupt::default(),
            scan_yield_ms: SCAN_YIELD_MS,
            progress: crate::progress::Progress::default(),
            fetch_budget: crate::download::FetchBudget::default(),
            transfers: crate::ports::TransferGate::default(),
            job_gate: crate::plan_job::JobGate::default(),
            plan_gate: crate::plan_job::JobGate::default(),
            save_step_items: SAVE_STEP_ITEMS,
            thread_items: THREAD_ITEMS,
            auto_exclude_generated: false,
            global_ignore: crate::global_ignore::GlobalIgnore::none(),
        }
    }
}

/// Why a folder stopped syncing until the person acts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum StopReason {
    /// The root marker is missing (the folder was moved, deleted or the drive is gone).
    MarkerMissing,
    /// The server shows an older state of the folder (ADR 0001, section 4).
    OlderState,
    /// The folder was removed on all devices.
    Retired,
    /// The server presents heads of a removed device that no barrier commit covers, and the
    /// device that removed it did not finish its barriers (ADR 0001, section 4; security review
    /// H1). The folder waits until the person decides; the heads are in
    /// [`FolderMeta::removed_heads`].
    RemovedHeads,
    /// The server's head holds a tree beyond the limits of a folder (deeper than
    /// `codec::MAX_TREE_DEPTH` or with more than `codec::MAX_TREE_ITEMS` items, security review
    /// M3). The head's commit verified and is the folder's frontier, but its tree was never
    /// taken in, so nothing of it reaches the disk. A restore ("Undo a device") publishes on
    /// that head without decoding its tree and makes the folder active again.
    TreeLimit,
    /// The folder on this disk is beyond the same limits (follow-up check N-4): more items
    /// than [`FolderSettings::max_tree_items`] or one deeper than
    /// [`FolderSettings::max_tree_depth`], found by the scan or in the tree to publish. Nothing
    /// is published, since no other device would take such a tree in. The folder tries again
    /// with a full scan once the person changed something in it, or with the hourly scan.
    LocalTooLarge,
    /// At least [`SUSPICIOUS_THRESHOLD`] files on this disk looked encrypted within
    /// [`SUSPICIOUS_WINDOW_MS`] (ADR 0001, amendment "suspicious local changes"; the items are
    /// in [`FolderMeta::suspicious`]). Nothing is pulled, published or applied until the person
    /// lets the changes go ([`FolderSync::approve_suspicious`]) or takes the server's state back
    /// ([`FolderSync::revert_suspicious`]).
    Suspicious,
    /// A stop reason this version does not know, written by a newer one. The folder stays
    /// stopped: no scan, no upload, nothing applied, and the stored state is kept for the newer
    /// version; the window asks to update the app.
    #[serde(other)]
    Unknown,
}

/// A head of a removed device the person is asked about (security review H1, N2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemovedHeadRec {
    /// The commit.
    pub commit: CommitId,
    /// The removed device that signed it.
    pub device: DeviceId,
    /// Its folder sequence.
    pub sequence: u64,
    /// The log index that removed the device.
    pub removed_at: u64,
}

impl From<&RemovedHead> for RemovedHeadRec {
    fn from(h: &RemovedHead) -> Self {
        Self {
            commit: h.commit,
            device: h.device,
            sequence: h.sequence,
            removed_at: h.removed_at,
        }
    }
}

/// The folder's explicit state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum FolderState {
    /// Syncing.
    #[default]
    Active,
    /// Paused by the person.
    Paused,
    /// Stopped until the person acts.
    Stopped(StopReason),
}

/// A head on the verified chain, as stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChainRec {
    /// The commit.
    pub commit: CommitId,
    /// Its height.
    pub height: u64,
    /// The folder sequence.
    pub sequence: u64,
    /// Its generation.
    pub generation: u32,
    /// Its log head index.
    pub log_index: u64,
}

impl From<&ChainEntry> for ChainRec {
    fn from(e: &ChainEntry) -> Self {
        Self {
            commit: e.commit,
            height: e.height,
            sequence: e.sequence,
            generation: e.generation.0,
            log_index: e.log_index,
        }
    }
}

impl From<&ChainRec> for ChainEntry {
    fn from(r: &ChainRec) -> Self {
        Self {
            commit: r.commit,
            height: r.height,
            sequence: r.sequence,
            generation: Generation(r.generation),
            log_index: r.log_index,
        }
    }
}

/// One commit of the folder's history as this device saw it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimelineRec {
    /// The commit.
    pub commit: CommitId,
    /// Its folder sequence.
    pub sequence: u64,
    /// The writing device.
    pub device: DeviceId,
    /// When this device first saw it (the protocol's delta carries no server time).
    pub seen_at_ms: i64,
    /// The re-anchor mark.
    pub reanchor: bool,
    /// A side commit.
    pub side: bool,
    /// The root directory node.
    pub root: ObjectId,
    /// File objects (manifests and chunks; of a full delta, chunks only) the commit dropped
    /// from its first parent's tree, as this device's check of its delta counted them (ADR
    /// 0001, amendment "reference deltas bound to the tree"); `None` when not counted. "Undo a
    /// device" names the writer of a burst only from these counts.
    #[serde(default)]
    pub dropped_files: Option<u64>,
    /// File objects of the first parent's tree, counted with [`Self::dropped_files`].
    #[serde(default)]
    pub files_before: Option<u64>,
}

/// The base of a side commit: the newest head whose tree the disk fully held.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncBase {
    /// The head.
    pub entry: ChainRec,
    /// Its root.
    pub root: ObjectId,
}

/// A node as the index stores it inside [`InFlightRec`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeRec {
    /// The parent's item ID.
    pub parent: ItemId,
    /// The name.
    pub name: String,
    /// The file version; `None` for a directory.
    pub file: Option<FileRec>,
    /// The conflict link.
    pub conflict_of: Option<ItemId>,
}

/// A file version inside [`NodeRec`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileRec {
    /// Bytes.
    pub size: u64,
    /// Modification time in milliseconds.
    pub mtime_ms: i64,
    /// The execute flag.
    pub executable: bool,
    /// The content key.
    pub content: [u8; 32],
}

impl From<&Node> for NodeRec {
    fn from(n: &Node) -> Self {
        Self {
            parent: n.parent,
            name: n.name.clone(),
            file: n.kind.file().map(|v| FileRec {
                size: v.size,
                mtime_ms: v.mtime_ms,
                executable: v.executable,
                content: v.content.0,
            }),
            conflict_of: n.conflict_of,
        }
    }
}

impl From<&NodeRec> for Node {
    fn from(r: &NodeRec) -> Self {
        Self {
            parent: r.parent,
            name: r.name.clone(),
            kind: match r.file {
                Some(f) => NodeKind::File(FileVersion {
                    size: f.size,
                    mtime_ms: f.mtime_ms,
                    executable: f.executable,
                    content: ContentKey(f.content),
                }),
                None => NodeKind::Directory,
            },
            conflict_of: r.conflict_of,
        }
    }
}

/// One rekey of a publish's plan: the local item `from` is item `to` of the merged tree (a
/// conflict copy of the local version, or a local item joined with the server's).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RekeyRec {
    /// The local item ID.
    pub from: ItemId,
    /// The merged item ID.
    pub to: ItemId,
    /// Whether the merged tree holds `to`.
    pub merged: bool,
    /// What the disk held under `to` when the plan was made: the synced tree takes it as the
    /// base of `to`, so the copy's move to its new name is the only change left to apply.
    pub disk: Option<NodeRec>,
}

/// How many tries of a publish keep what they bring in sync ([`InFlightRec::staged`]).
const MAX_STAGED_RECORDS: usize = 8;
/// How many items the tries before the last one keep together with it.
const MAX_STAGED_ITEMS: usize = 20_000;
/// The most items the last try keeps, about 32 MB of metadata: only a join of a huge folder the
/// server already has brings more in sync at once. A lost reply is then taken for another
/// device's commit, which brings a file deleted meanwhile back but loses nothing.
const MAX_STAGED_LAST: usize = 100_000;

/// A publish whose plan rekeyed local items, sent but not yet known to have landed: the reply
/// can be lost after the server took the commit, or the process can die before it stores the
/// answer. The rekeys are what the device must take over once its own commit is the folder's
/// history; without them, the next merge takes the local version as a change once more and
/// makes a second conflict copy of the same content (fault simulation, seed 4).
///
/// Every commit is recorded with the items it brings in sync as well: without them, the next
/// merge takes the device's own upload for another device's change, so a file deleted meanwhile
/// came back and one changed meanwhile became a conflict copy of itself.
///
/// The record is stored before the first commit call goes out. A pull settles it: one of
/// `commits` among the pulled commits takes the rekeys over; any other commit at the sequence
/// after `base_sequence`, pulled or sent by this device, means none of them can land any more
/// (compare-and-swap), and the record goes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InFlightRec {
    /// The folder sequence of the head the commits were built on, 0 for the first commit.
    pub base_sequence: u64,
    /// The head commits sent for this publish (a retry without the side commit or with a full
    /// delta signs another one).
    pub commits: Vec<CommitId>,
    /// The plan's rekeys; of an intermediate commit only those its items need
    /// ([`staged_rekeys`]).
    pub rekeys: Vec<RekeyRec>,
    /// What the commit brings in sync ([`FolderSync::staged_items`]). An index of
    /// an older version loads it empty.
    #[serde(default)]
    pub staged: Vec<StagedRec>,
}

/// An item of [`InFlightRec::staged`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StagedRec {
    /// The item ID.
    pub item: ItemId,
    /// The item as the commit holds it.
    pub node: NodeRec,
}

/// Puts `rec` last in `flying`, or an earlier try of the same publish in its place, and returns
/// how many commits that one has already. A try keeps at most `most` items it brings in sync.
fn add_in_flight(flying: &mut Vec<InFlightRec>, mut rec: InFlightRec, most: usize) -> usize {
    // Before the search: a try kept without its items is found again only like this.
    if rec.staged.len() > most {
        rec.staged = Vec::new();
    }
    let same = |a: &InFlightRec, b: &InFlightRec| {
        a.base_sequence == b.base_sequence && a.rekeys == b.rekeys && a.staged == b.staged
    };
    if let Some(at) = flying.iter().position(|r| same(r, &rec)) {
        rec = flying.remove(at);
    }
    // Every edit between two tries makes another record: the oldest ones give up what they
    // bring in sync, never their rekeys. Should one of them have landed after all, a file
    // changed since then is at worst kept twice.
    let (mut records, mut items) = (1, rec.staged.len());
    for older in flying.iter_mut().rev() {
        records += 1;
        items += older.staged.len();
        if records > MAX_STAGED_RECORDS || items > MAX_STAGED_ITEMS {
            older.staged = Vec::new();
        }
    }
    // Those often differ in nothing but their commits then: they share one record, or the rekeys
    // of a large join were stored once per try (security review 2026-12-22, second pass, M1).
    let mut kept: Vec<InFlightRec> = Vec::with_capacity(flying.len() + 1);
    for older in flying.drain(..) {
        if older.rekeys.is_empty() && older.staged.is_empty() {
            continue;
        }
        match kept.iter_mut().find(|r| same(r, &older)) {
            Some(r) => r.commits.extend(older.commits),
            None => kept.push(older),
        }
    }
    // The last one is being sent and stays even when empty: its commits go into it.
    let sent = rec.commits.len();
    kept.push(rec);
    *flying = kept;
    sent
}

/// The folder's stored metadata.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FolderMeta {
    /// The display name.
    pub name: String,
    /// The explicit state.
    pub state: FolderState,
    /// The verified chain.
    pub chain: Vec<ChainRec>,
    /// Per device counter marks.
    pub marks: Vec<(DeviceId, u64)>,
    /// Heads discarded at a re-anchor.
    pub discarded: Vec<CommitId>,
    /// The frontier commit's wire bytes (for a barrier on it).
    pub frontier_wire: Option<Blob>,
    /// The root of the remote tree.
    pub remote_root: Option<ObjectId>,
    /// The last fully synced head.
    pub sync_base: Option<SyncBase>,
    /// The history as seen.
    pub timeline: Vec<TimelineRec>,
    /// Items this device cannot hold, with the reason.
    pub cannot_sync: BTreeMap<ItemId, String>,
    /// When a local delete was first seen.
    pub deleted_seen: BTreeMap<ItemId, i64>,
    /// Local deletes held for the person's decision.
    pub held: BTreeSet<ItemId>,
    /// Held deletes the person undid.
    pub restore: BTreeSet<ItemId>,
    /// Held deletes the person let go: exactly these pass the mass delete guard, not deletes
    /// that came later (security review, LOW 1). Each leaves the set once it went out.
    #[serde(default)]
    pub approved: BTreeSet<ItemId>,
    /// Local deletes this device propagated, as (time, count), for the guard's window of
    /// [`DELETE_WINDOW_MS`]; deletes the person approved are not counted.
    #[serde(default)]
    pub recent_deletes: Vec<(i64, u64)>,
    /// Local file deletes this device propagated since the person's last decision, as (time,
    /// count), for the long window [`LONG_DELETE_WINDOW_MS`]; approved deletes and files that
    /// only just arrived are not counted.
    #[serde(default)]
    pub long_deletes: Vec<(i64, u64)>,
    /// The fewest files the synced tree held per hour, as (hour start, count), within
    /// [`LONG_DELETE_WINDOW_MS`]: the size of the folder the guards take a share of. Kept only
    /// while the folder was fully synced once (a first download is no baseline).
    #[serde(default)]
    pub file_minimums: Vec<(i64, u64)>,
    /// Files that came into the synced tree within [`LONG_DELETE_WINDOW_MS`] of a folder that
    /// was fully synced already, with the time; at most [`FRESH_FILES_CAP`].
    #[serde(default)]
    pub fresh_files: BTreeMap<ItemId, i64>,
    /// Deletes another device made that this device keeps on its disk and in its synced tree
    /// until the person decides (ADR 0001, amendment "incoming mass deletes"): files and the
    /// directories deleted with them.
    #[serde(default)]
    pub incoming_held: BTreeSet<ItemId>,
    /// Grows by one whenever [`Self::incoming_held`] gains items, so an approval names the
    /// state the person saw ([`FolderSync::approve_incoming`]).
    #[serde(default)]
    pub incoming_revision: u64,
    /// The devices that wrote the commits the held deletes came with, from the verified
    /// timeline; the question names the device when it is one.
    #[serde(default)]
    pub incoming_devices: BTreeSet<DeviceId>,
    /// Incoming deletes the person let go, or that this device's own action made: exactly these
    /// pass the guard. Each leaves the set once it is no longer an incoming delete.
    #[serde(default)]
    pub incoming_approved: BTreeSet<ItemId>,
    /// Incoming file deletes this device carried out since the person's last decision, as
    /// (time, count), for the long window [`LONG_DELETE_WINDOW_MS`] (which holds the short one);
    /// approved ones and files that only just arrived are not counted.
    #[serde(default)]
    pub recent_incoming: Vec<(i64, u64)>,
    /// Files whose version on this disk looked encrypted against what they were
    /// ([`crate::shape`]), with the time the scan saw it, for the window of
    /// [`SUSPICIOUS_WINDOW_MS`] (ADR 0001, amendment "suspicious local changes"). Each is held
    /// back on its own while it is here: the plan takes its synced version (or leaves a new
    /// file out), so none of these versions is published. Item IDs and times only, never names
    /// or content.
    #[serde(default)]
    pub suspicious: BTreeMap<ItemId, i64>,
    /// The synced originals each new file of [`Self::suspicious`] was made from, by the new
    /// file, kept from the round that found them by name ([`FolderSync::suspicious_originals`]):
    /// a re-anchor makes an older base the synced tree, where the original can have another
    /// name, and its delete must stay held all the same (security review S2). Keyed by the new
    /// file, so two copies of one original each keep it; the originals of a new file leave with
    /// its record. An index of an older version loads it empty and finds the originals by name
    /// alone.
    #[serde(default)]
    pub suspicious_sources: BTreeMap<ItemId, BTreeSet<ItemId>>,
    /// Grows by one whenever the folder stops for [`StopReason::Suspicious`], so a decision
    /// names the stop the person saw.
    #[serde(default)]
    pub suspicious_revision: u64,
    /// Items retried later (locked files), with the attempt count and the time to retry.
    pub backoff: BTreeMap<ItemId, (u32, i64)>,
    /// Local versions of index files of the notes profile that lost a merge and went out in a
    /// side commit already, as item and content ([`Plan::dropped_index_versions`]): while the
    /// disk keeps such a version (the remote one could not replace it yet, its scope lock
    /// held), the next rounds lose it again and must not publish a side commit for it each
    /// time. Only those the last plan dropped are kept.
    #[serde(default)]
    pub sent_index_versions: BTreeSet<(ItemId, [u8; 32])>,
    /// Entries never synced (links, system files, names that are not UTF-8).
    pub not_synced: Vec<(String, String)>,
    /// Heads of removed devices waiting for the person's decision
    /// ([`StopReason::RemovedHeads`]).
    #[serde(default)]
    pub removed_heads: Vec<RemovedHeadRec>,
    /// The next commit of this device carries a full reference delta, because the server's
    /// live set may not match the tree: the server refused a diff as not fitting it, a pulled
    /// commit's delta could not be checked, or a mismatching head of a removed device came in
    /// behind a barrier (ADR 0001, amendment "reference deltas bound to the tree").
    #[serde(default)]
    pub full_next: bool,
    /// Publishes with rekeys and intermediate commits whose answer this device has not seen
    /// ([`InFlightRec`]).
    #[serde(default)]
    pub in_flight: Vec<InFlightRec>,
    /// Generated directories this device leaves out, the open findings and the answers
    /// ([`crate::exclusions`]): this device's rule alone, never sent anywhere.
    #[serde(default)]
    pub exclusions: Exclusions,
    /// The folder's index was made anew here (a folder added or joined, a reset device, a
    /// restore of the index) and its first round has not ended yet: it has no synced tree, so the
    /// server's tree tells what came from there ([`Detection::finding`]). Cleared after the first
    /// round that brought the disk to a plan; an index of an older version loads it as false.
    #[serde(default)]
    pub fresh_index: bool,
    /// The text of the folder's ignore file in effect ([`crate::ignore_file`]): the last one
    /// read that compiled, so the rules hold the same after a restart before the disk is read.
    /// `None`: no rules.
    #[serde(default)]
    pub ignore_rules: Option<String>,
    /// The text of the global ignore list in effect for this folder ([`crate::global_ignore`]):
    /// the last one taken in, so the rules hold the same after a restart, and a change made while
    /// the app was off finds what it replaces (the entries it frees, the ones it takes off the
    /// sync). `None`: no global rules.
    #[serde(default)]
    pub global_ignore_rules: Option<String>,
    /// The changes of the ignore file the window names or asks about (security review M1,
    /// [`IgnoreChange`]).
    #[serde(default)]
    pub ignore_change: IgnoreChange,
}

/// A local change propagated or a remote change applied in a round.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemChange {
    /// The item.
    pub item: ItemId,
    /// Its path after the change ("/" separated).
    pub path: String,
    /// What happened.
    pub action: ChangeAction,
    /// From the server (true) or from this disk (false).
    pub incoming: bool,
    /// The item is a directory.
    pub dir: bool,
}

/// What happened to an item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeAction {
    /// Added.
    Added,
    /// Content changed.
    Changed,
    /// Deleted.
    Deleted,
    /// Moved or renamed.
    Moved,
}

/// What a round did.
#[derive(Debug, Clone, Default)]
pub struct RoundReport {
    /// New heads taken from the server.
    pub pulled: usize,
    /// This device published a commit.
    pub published: bool,
    /// Items applied to disk.
    pub applied: usize,
    /// Items that failed on disk.
    pub failed: Vec<(ItemId, ActionError)>,
    /// Local deletes held for the person (mass delete).
    pub held: Vec<ItemId>,
    /// Conflict copies made.
    pub copies: Vec<ConflictCopy>,
    /// The round stopped because the server is not reachable.
    pub offline: bool,
    /// Waiting for keys (the freshness rule after a removal, or no ring yet).
    pub waiting_keys: bool,
    /// Disk, server and synced tree agree.
    pub in_sync: bool,
    /// Changes for the activity list.
    pub changes: Vec<ItemChange>,
    /// Heads of removed devices this round found without a barrier; the folder stopped with
    /// [`StopReason::RemovedHeads`] and the app asks the person (security review H1).
    pub removed_heads: Vec<RemovedHeadRec>,
    /// The round stopped at its work budget ([`FolderSettings::work_budget_ms`]) or at the
    /// download bound of a round with work left: the next round should follow right away.
    pub more: bool,
    /// Commit calls the round sent (intermediate, side and repair commits included), for the
    /// engine's commit budget of the device.
    pub commits: u32,
    /// The round held its publish back until this time ([`FolderSettings::publish_interval_ms`],
    /// [`FolderSettings::commit_allowance`]); the engine wakes for it.
    pub held_until: Option<i64>,
}

/// What a person's action (a restore, "keep this") changed in the folder: every item it
/// touched with its node before the action, `None` for an item the action made. Undoing the
/// action ([`FolderSync::revert`]) is a new commit that puts exactly these items back (ADR 0001,
/// section 5: a restore is a commit), so changes of other devices since stay.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UndoState {
    items: BTreeMap<ItemId, Option<Node>>,
}

impl UndoState {
    /// The items `after` differs from `before` in, with their state in `before`.
    pub fn between(before: &Tree, after: &Tree) -> Self {
        let mut items = BTreeMap::new();
        for (id, node) in before.iter() {
            if after.get(id) != Some(node) {
                items.insert(*id, Some(node.clone()));
            }
        }
        for id in after.ids() {
            if !before.contains(id) {
                items.insert(*id, None);
            }
        }
        Self { items }
    }

    /// The state of those of these items that `tree` holds now; an item it lacks is left out,
    /// so an undo never removes what the server never had.
    pub fn of(tree: &Tree, items: impl IntoIterator<Item = ItemId>) -> Self {
        Self {
            items: items
                .into_iter()
                .filter_map(|id| tree.get(&id).map(|node| (id, Some(node.clone()))))
                .collect(),
        }
    }

    /// Adds the items of a later action; an item both touched keeps its state before the first.
    pub fn merge(&mut self, later: UndoState) {
        for (id, node) in later.items {
            self.items.entry(id).or_insert(node);
        }
    }

    /// Whether the action changed nothing.
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// The contents of the files this undo puts back: each was in the remote tree, so a
    /// commit named it.
    fn contents(&self) -> impl Iterator<Item = ContentKey> + '_ {
        self.items
            .values()
            .flatten()
            .filter_map(|n| n.kind.file().map(|v| v.content))
    }

    /// `tree` with every item back in its state before the action: items the action made leave
    /// with everything below them, the others take their old node.
    pub fn apply_to(&self, tree: &Tree) -> Result<Tree, SyncError> {
        let mut out = tree.clone();
        for (id, node) in &self.items {
            if node.is_none() {
                for below in out.subtree(id) {
                    out.remove(&below);
                }
            }
        }
        for (id, node) in &self.items {
            if let Some(node) = node {
                out.insert(*id, node.clone());
            }
        }
        out.check().map_err(CodecError::from)?;
        Ok(out)
    }
}

/// Everything a round needs from outside.
pub struct Ctx<'a> {
    /// The verified account.
    pub account: &'a mut Account,
    /// The server.
    pub server: &'a mut dyn ServerApi,
    /// The keychain.
    pub keychain: &'a mut dyn Keychain,
    /// The sync root.
    pub fs: &'a dyn FileSystem,
    /// The local index.
    pub store: &'a mut dyn Store,
    /// The clock.
    pub clock: &'a dyn Clock,
    /// Randomness.
    pub entropy: &'a mut dyn Entropy,
    /// Settings.
    pub settings: &'a FolderSettings,
}

/// New item IDs from the generator. The merge needs an ID whenever it asks, so a failing
/// generator still gets one, distinct within the run, and the failure is kept: the caller
/// refuses the result ([`EntropyIds::check`]) instead of publishing it. Before, every ID after a
/// failure was the same constant, so two new items could share one ID (security review, info).
struct EntropyIds<'a> {
    entropy: &'a mut dyn Entropy,
    failed: Option<hangar_drive_crypto::EntropyError>,
    fallback: u64,
}

impl<'a> EntropyIds<'a> {
    fn new(entropy: &'a mut dyn Entropy) -> Self {
        Self {
            entropy,
            failed: None,
            fallback: 0,
        }
    }

    /// The generator's failure, if it failed during the run.
    fn check(self) -> Result<(), SyncError> {
        match self.failed {
            Some(e) => Err(e.into()),
            None => Ok(()),
        }
    }
}

impl ItemIds for EntropyIds<'_> {
    fn new_item_id(&mut self) -> ItemId {
        match random_item_id(self.entropy) {
            Ok(id) => id,
            Err(e) => {
                self.failed.get_or_insert(e);
                self.fallback += 1;
                let mut bytes = [0xff; 16];
                bytes[8..].copy_from_slice(&self.fallback.to_be_bytes());
                ItemId::from_bytes(bytes)
            }
        }
    }
}

/// One synced folder (module docs).
pub struct FolderSync {
    folder: FolderId,
    remote: Tree,
    synced: Tree,
    local: Tree,
    file_ids: BTreeMap<ItemId, u128>,
    file_ids_dirty: BTreeMap<ItemId, Option<u128>>,
    meta: FolderMeta,
    view: FolderView,
    scan_scope: ScanScope,
    /// When the scan last found the folder too large ([`StopReason::LocalTooLarge`]); a
    /// change in the folder tries again at most once a minute. Not stored.
    too_large_at: Option<i64>,
    /// What the last commit of a person's action changed ([`FolderSync::publish_tree`]), until
    /// the engine takes it for an undo; not stored.
    last_action: Option<UndoState>,
    /// Contents whose chunks an upload could not seal under the writable generation; the next
    /// scan hashes their files again under it, even when size and time are unchanged. Chunk IDs
    /// are keyed per generation, so a file hashed before a key rotation and not uploaded since
    /// (or one whose old chunks the server's collection deleted) names IDs that only an older
    /// generation produces. Uploads never use older keys, since a removed device knows them, so
    /// without this every publish ended in [`PublishFailure::LocalChanged`]. Not stored: after a
    /// restart the next failed upload finds the contents again.
    rehash: BTreeSet<ContentKey>,
    /// Whether the local tree shows the disk: after a scan of this run, or loaded non-empty from
    /// the index. A new folder's empty tree says nothing about its size yet. Not stored.
    local_known: bool,
    /// The length of the timeline when the disk was last brought to the plan: the commits after
    /// it are the ones whose deletes the next plan sees, for naming the writing device. Not
    /// stored: after a restart the held deletes keep the devices they were stored with.
    applied_timeline: usize,
    /// The work budget of the running round ([`FolderSettings::work_budget_ms`]); `None`
    /// outside a round and for a round without a budget. Not stored.
    budget: Option<Budget>,
    /// Bytes the current upload still has to send, while one is under way or stopped at the
    /// budget; the window shows them as what is left. Not stored.
    upload_left: Option<u64>,
    /// New files a scan left unhashed when the budget was spent, with the stat that scan read;
    /// the next scan takes them in again, also a partial one (from here for a directory it
    /// takes from the index, else by listing their directory), and the snapshot counts them
    /// as files still to upload. Not stored: a restart scans in full.
    deferred: BTreeMap<Vec<String>, Stat>,
    /// Known files a scan left unhashed when the budget was spent: they keep their known
    /// version, and the next scan lists their directories again. Not stored.
    recheck: BTreeSet<Vec<String>>,
    /// Large files whose hashing stopped part way ([`ChunkError::Paused`]), by path: the next
    /// scan goes on from there while the file is unchanged. Not stored.
    partial_hashes: BTreeMap<Vec<String>, PartialHash>,
    /// Uploads under way, kept across rounds ([`UploadJob`]), newest last. Not stored.
    jobs: Vec<UploadJob>,
    /// A new upload's job made part way ([`JobBuild`]). Not stored.
    job_build: Option<JobBuild>,
    /// Sealed nodes and manifests of the publish under way that the index already remembers
    /// as uploaded: each round writes those that landed in it ([`FolderSync::remember_landed`]),
    /// so the commit writes only the rest. Kept by the cache pruning, dropped once a publish is
    /// done. Not stored.
    remembered: BTreeSet<ObjectId>,
    /// The download lane of a round that stopped with chunks in flight or fetched and not
    /// written yet ([`crate::download`]); the next round takes them from it. Not stored.
    fetch: Option<FetchLane>,
    /// Downloads in parts under way: chunks in the part file of each content
    /// ([`FileSystem::partial_write`]). Not stored: the part files go when the root is opened.
    partial_downloads: BTreeMap<ContentKey, PartialDownload>,
    /// Large files the last scan held back from upload, by path, and the last apply step held
    /// back from download, by item, with the reason ([`FolderSettings::transfers`]). Not
    /// stored: the next scan and apply step ask again.
    held_up: BTreeMap<Vec<String>, crate::ports::HoldReason>,
    /// See [`Self::held_up`].
    held_down: BTreeMap<ItemId, crate::ports::HoldReason>,
    /// The scopes of a notes folder whose lock failed without a break, and since when
    /// ([`crate::scope_lock::LockedScopes`]). Not stored: after a restart the count starts again.
    locked_scopes: crate::scope_lock::LockedScopes,
    /// Items of a notes folder failing for a while without a break, with the time of their
    /// first failure: one failing for [`crate::scope_lock::ORDER_HOLD_MAX_MS`] or longer no
    /// longer holds back the higher places of its scope ([`crate::scope_lock::OrderGate`]).
    /// Only items of the target that the disk does not hold as wanted are kept, and an item
    /// leaves once it lands, so the map stays within the tree. Not stored: after a restart the
    /// count starts again.
    order_failing: BTreeMap<ItemId, i64>,
    /// Objects the server held or received during the uploads under way: a new upload (the plan
    /// changed while the last one ran) asks only for the others, and asks for every candidate
    /// again before its commit. Cleared with every finished publish. Not stored.
    known_present: BTreeSet<ObjectId>,
    /// Whether uploads no commit named may wait on the server ([`FolderSync::release_leftovers`]).
    leftovers: Leftovers,
    /// A publish the budget cut, continued by the next round while nothing it was planned from
    /// changed ([`PendingPublish`]). Not stored: a restart plans and asks again.
    pending: Option<PendingPublish>,
    /// An intermediate commit the budget or a waiting command cut ([`PendingStage`]).
    stage: Option<Box<PendingStage>>,
    /// The reachable set of the last head asked about or committed by a publish under way. A
    /// root's ID names its content, so the set never changes; reading it again took the engine
    /// thread up to 1.5 s at 40,000 files, after every intermediate commit and in every round
    /// that went on with a publish. Dropped once a publish is done.
    reached: Option<(ObjectId, BTreeSet<ObjectId>)>,
    /// A scan the budget or a waiting command stopped part way, continued by the next round
    /// while nothing it was made from changed ([`PendingScan`]). Not stored.
    pending_scan: Option<PendingScan>,
    /// Items a dropped scan stored ahead of its tree ([`FolderSync::store_ahead`]), removed from
    /// the index with the next write. Not stored.
    stray_rows: BTreeSet<ItemId>,
    /// A plan made in steps, continued by the next round while nothing it was made from changed
    /// ([`PendingPlan`]). Not stored.
    planning: Option<PendingPlan>,
    /// Kept plans dropped in a row for a changed tree or head ([`FolderSync::plan_in_steps`]);
    /// from [`PLAN_DROPS_AT_ONCE`] on the next plan is made at once. Not stored.
    plan_drops: u32,
    /// The lanes of the whole-tree work on threads of their own: one thread of each kind at
    /// a time ([`JobLane`]). Not stored.
    lanes: JobLanes,
    /// The last round ended for a waiting command after its scan, before its plan
    /// ([`FolderSync::round_inner`]); this one goes on to the plan whatever waits, so commands
    /// that keep coming never hold the uploads back. Not stored.
    yielded: bool,
    /// Counts the rounds and the person's publishes, so an upload knows whether its last ask of
    /// the server was in the running one. Not stored.
    round_seq: u64,
    /// When the upload phase of the running round ends ([`FolderSync::upload_deadline`]).
    upload_until: Option<i64>,
    /// When this device last made an intermediate commit of a large upload. Not stored.
    last_stage_ms: Option<i64>,
    /// The next round pulls the server's commits (with [`FolderSettings::pull_on_demand`]). Set
    /// at start, by the engine and after a failed round. Not stored.
    pull_due: bool,
    /// The last round ended with disk, server and synced tree in agreement, and nothing was
    /// stored outside a round since; [`FolderSync::wants_round`] skips such a folder. Not stored.
    quiet: bool,
    /// A round runs: its own saves are no change by the person. Not stored.
    in_round: bool,
    /// The commit calls of the publish now under way belong to the last [`InFlightRec`]: each
    /// one is noted there and stored before it goes out. Holds how many commits of earlier tries
    /// the record had. Not stored.
    sending_in_flight: Option<usize>,
    /// The metadata as last written, so a save without a change writes nothing. Not stored.
    saved_meta: Option<Vec<u8>>,
    /// The last scan hashed at least one file: a round that leaves remote items alone for files
    /// waiting for their hash asks for the next round at once only then, so a scan that made no
    /// progress does not drive the loop without its pause (security review of the client
    /// changes, LOW 3). Not stored.
    hashed_in_scan: bool,
    /// The counters of a preparation that spans rounds: files left unhashed at the budget
    /// make the next rounds go on with it ([`crate::progress::Preparation`]). Not stored.
    preparation: Option<crate::progress::Preparation>,
    /// The first walk of the folder is under way (the local tree does not show the disk yet).
    /// Only within a round. Not stored.
    scanning: bool,
    /// The commits a round of this folder may still make at once, and when the bucket was last
    /// filled ([`FolderSettings::publish_interval_ms`]). Not stored.
    publish_tokens: u32,
    publish_filled_ms: Option<i64>,
    /// A held publish waits until then; the folder's rounds wait as well, unless a pull is due.
    /// Not stored.
    hold_until: Option<i64>,
    /// The state stored before a stop that lives only in memory ([`Self::stop_missing`]).
    stop_unsaved: Option<FolderState>,
    /// When [`Self::hold_until`] was set: a clock now before it went back, and the hold is
    /// over. Not stored.
    hold_set_ms: i64,
    /// The running round holds publishes by the interval and the allowance (a round of the
    /// loop, not one the person's undo runs). Not stored.
    gated: bool,
    /// Commits the running round may still send (`None`: no limit), and the ones it sent.
    commits_left: Option<u32>,
    commits_sent: u32,
    /// The commit calls of the last round, also of one that failed ([`Self::round_commits`]).
    round_commits: u32,
    /// The running round stopped at its budget somewhere ([`RoundReport::more`]). Not stored.
    cut: bool,
    /// The ignore file's rules in effect ([`ignore::IgnoreState`]).
    ignore: ignore::IgnoreState,
    /// The folder's profile, from its ring ([`Account::folder_profile`]); taken again at the
    /// start of every round. Not stored: the ring is the authority.
    profile: FolderProfile,
    /// The local items the last plan held back as too large for the profile
    /// ([`crate::planner::Plan::profile_held`]): they keep the folder from no "in sync". Not
    /// stored; every plan finds them again.
    profile_held: BTreeSet<ItemId>,
    /// The items of the local tree held at a place where the last scan found an entry that
    /// never syncs, with everything below them (ADR 0001, amendment "entries that stop being
    /// syncable"): nothing of them goes out, and nothing is written or deleted there. By item,
    /// so they stay known while their directory moves. Not stored; every scan finds them again.
    occupied: BTreeSet<ItemId>,
    /// Counts the changes of [`Self::occupied`], for what is kept while nothing changed.
    occupied_edition: u64,
    /// Whether the running scan's walk was to list every directory and could.
    walked_all: bool,
    /// What the running scan's walk found moved ([`WalkState::moved_along`]), until its end.
    moved_along: Vec<(Place, Vec<String>)>,
    /// `k_local` of the content MACs ([`crate::content_mac`]), taken from the keychain at the
    /// first round of a notes folder. Only notes folders hold one. Not stored.
    mac_key: Option<crate::content_mac::MacKey>,
    /// Content MACs computed from plaintexts in hand (a scan's read, a download), by item, until
    /// their version becomes the synced one ([`FolderSync::store_pending_macs`]). Not stored: a
    /// restart leaves the rows to the background pass.
    pending_macs: BTreeMap<ItemId, PendingMac>,
    /// The background pass that fills missing content MACs goes on from this clock time
    /// ([`FolderSync::fill_content_macs`]); `None` while nothing is missing. Not stored.
    mac_fill_due: Option<i64>,
    /// Contents the background pass could not make a MAC for in this run (the file changed or
    /// its chunk list is unknown): not read again until the scan gives them a new version. Not
    /// stored.
    mac_tried: BTreeSet<ContentKey>,
}

/// A content MAC computed from a plaintext in hand, waiting for its version to become the
/// synced one ([`FolderSync::pending_macs`]): the content it belongs to, the MAC, and the file's
/// metadata and change stamp when the plaintext was read or written, which the disk must still
/// show when the MAC is stored. The stamp catches a write that keeps size, modification time
/// and file ID (security review N3).
#[derive(Clone, Copy, PartialEq, Eq)]
struct PendingMac {
    content: ContentKey,
    mac: [u8; 32],
    stat: Stat,
    change_stamp: Option<u64>,
}

// The MAC stays out of every print.
impl std::fmt::Debug for PendingMac {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PendingMac")
            .field("content", &self.content)
            .field("stat", &self.stat)
            .field("change_stamp", &self.change_stamp)
            .finish_non_exhaustive()
    }
}

/// Files the background pass of the content MACs reads at most per call.
const MAC_FILL_FILES: usize = 32;
/// The time the background pass of the content MACs takes at most per call.
const MAC_FILL_MS: u128 = 50;
/// The pause between two calls of the background pass while rows are missing.
const MAC_FILL_PAUSE_MS: i64 = 2_000;

/// The objects one upload still has to send, kept across rounds, so a round cut at its budget
/// goes on where it stopped instead of asking the server about every object again (finding A of
/// the second performance review). Not stored.
#[derive(Debug)]
struct UploadJob {
    /// The root of the encoded tree the upload is for.
    root: ObjectId,
    /// The writable generation its chunks are sealed under.
    generation: u32,
    /// A digest of the candidates it was made for.
    candidates: [u8; 32],
    /// Objects still to send, in read order: chunks the disk cannot produce first (they end
    /// the upload at once), then chunks by path and chunk index, then sealed nodes and
    /// manifests.
    queue: VecDeque<ObjectId>,
    /// The bytes of each queued object.
    sizes: BTreeMap<ObjectId, u64>,
    /// Where each queued chunk lives on disk: path, chunk index and content.
    sources: BTreeMap<ObjectId, (Vec<String>, u64, ContentKey)>,
    /// Bytes still to send.
    left: u64,
    /// Objects sent in round `sent_round`: the next round asks whether the server kept them.
    sent: Vec<ObjectId>,
    sent_round: u64,
    /// Bytes and objects sent since the last intermediate commit.
    since_stage: (u64, usize),
    /// The round whose ask covered every candidate; in any other round the upload asks again
    /// before it reports done, since the server deletes uploads no commit names once this
    /// device stored nothing for 25 hours, and after an age limit even while it uploads.
    asked_round: u64,
    /// The ask before the upload reports done, made in queries across rounds: the last
    /// candidate asked about and what the server lacks so far.
    check: Option<(ObjectId, Vec<ObjectId>)>,
    /// The server lost objects this upload sent (a hostile or broken server): its cuts do not
    /// ask for an immediate next round, so the loop keeps its pause (security review of the
    /// budget, L2).
    stalled: bool,
    /// The lane of objects a round left in flight when it ended (at its budget or for a
    /// waiting command), so the next round books their results; `None` once nothing is in
    /// flight, which ends its workers.
    flight: Option<Lane>,
}

/// The queue of a new upload made in steps ([`FolderSync::queue_for`] is the same without a
/// stop): a walk over the disk's files for the chunks it holds, then the objects in read order.
/// Its parts are kept in the order they end up in, so nothing is sorted at the end. A step looks
/// at its stop after every [`QUEUE_STEP_ITEMS`] items, and each step does some work.
#[derive(Debug)]
struct QueueBuild {
    wanted: BTreeSet<ObjectId>,
    /// The last item of the disk looked at, and whether the walk is through.
    after: Option<ItemId>,
    walked: bool,
    sources: BTreeMap<ObjectId, (Vec<String>, u64, ContentKey)>,
    sizes: BTreeMap<ObjectId, u64>,
    /// The chunks found on the disk by path and chunk index: the read order.
    by_place: BTreeMap<(Vec<String>, u64), ObjectId>,
    /// The last wanted object sorted into `unknown`, the chunks or `sealed`, and whether all are.
    sorted_after: Option<ObjectId>,
    sorted: bool,
    unknown: Vec<ObjectId>,
    sealed: Vec<ObjectId>,
    left: u64,
    /// Items looked at so far, for tests.
    #[cfg_attr(not(any(test, feature = "test-support")), allow(dead_code))]
    looked: usize,
}

/// Items a [`QueueBuild`] takes between two looks at its stop.
const QUEUE_STEP_ITEMS: usize = 512;

impl QueueBuild {
    fn new(missing: &[ObjectId]) -> Self {
        Self {
            wanted: missing.iter().copied().collect(),
            after: None,
            walked: false,
            sources: BTreeMap::new(),
            sizes: BTreeMap::new(),
            by_place: BTreeMap::new(),
            sorted_after: None,
            sorted: false,
            unknown: Vec::new(),
            sealed: Vec::new(),
            left: 0,
            looked: 0,
        }
    }

    /// Goes on until the queue is made (its order, sizes, sources and bytes) or `stop` says so.
    #[allow(clippy::type_complexity)]
    fn step(
        &mut self,
        encoded: &Encoded,
        disk: &Tree,
        stop: &mut dyn FnMut() -> bool,
    ) -> Option<(
        Vec<ObjectId>,
        BTreeMap<ObjectId, u64>,
        BTreeMap<ObjectId, (Vec<String>, u64, ContentKey)>,
        u64,
    )> {
        let mut taken = 0usize;
        while !self.walked {
            let mut walk = disk.iter_after(self.after.as_ref());
            loop {
                if taken == QUEUE_STEP_ITEMS {
                    if stop() {
                        return None;
                    }
                    taken = 0;
                }
                let Some((item, node)) = walk.next() else {
                    self.walked = true;
                    break;
                };
                taken += 1;
                self.looked += 1;
                self.after = Some(*item);
                let Some(v) = node.kind.file() else {
                    continue;
                };
                let Some(chunks) = encoded.chunks.get(&v.content) else {
                    continue;
                };
                if !chunks
                    .iter()
                    .any(|c| self.wanted.contains(c) && !self.sources.contains_key(c))
                {
                    continue;
                }
                let Some(path) = disk.path(item) else {
                    continue;
                };
                for (index, chunk) in chunks.iter().enumerate() {
                    if !self.wanted.contains(chunk) || self.sources.contains_key(chunk) {
                        continue;
                    }
                    let start =
                        (index as u64).saturating_mul(hangar_drive_protocol::object::CHUNK_SIZE);
                    self.sizes.insert(
                        *chunk,
                        v.size
                            .saturating_sub(start)
                            .min(hangar_drive_protocol::object::CHUNK_SIZE),
                    );
                    self.sources
                        .insert(*chunk, (path.clone(), index as u64, v.content));
                    self.by_place.insert((path.clone(), index as u64), *chunk);
                }
            }
        }
        while !self.sorted {
            let lower = match self.sorted_after {
                Some(id) => std::ops::Bound::Excluded(id),
                None => std::ops::Bound::Unbounded,
            };
            let mut ids = self.wanted.range((lower, std::ops::Bound::Unbounded));
            loop {
                if taken == QUEUE_STEP_ITEMS {
                    if stop() {
                        return None;
                    }
                    taken = 0;
                }
                let Some(id) = ids.next() else {
                    self.sorted = true;
                    break;
                };
                taken += 1;
                self.looked += 1;
                self.sorted_after = Some(*id);
                if let Some(blob) = encoded.sealed.get(id) {
                    let size = blob.len() as u64;
                    self.sizes.insert(*id, size);
                    self.sealed.push(*id);
                    self.left = self.left.saturating_add(size);
                } else if self.sources.contains_key(id) {
                    let size = self.sizes.get(id).copied().unwrap_or(0);
                    self.left = self.left.saturating_add(size);
                } else {
                    self.unknown.push(*id);
                }
            }
        }
        let sealed = &encoded.sealed;
        let order: Vec<ObjectId> = std::mem::take(&mut self.unknown)
            .into_iter()
            .chain(
                self.by_place
                    .values()
                    .filter(|id| !sealed.contains_key(id))
                    .copied(),
            )
            .chain(std::mem::take(&mut self.sealed))
            .collect();
        Some((
            order,
            std::mem::take(&mut self.sizes),
            std::mem::take(&mut self.sources),
            self.left,
        ))
    }
}

/// A new upload's job made part way ([`FolderSync::build_job`]): valid for the root,
/// generation and candidates it was begun for, replaced by the next build for others, and
/// dropped with the uploads' state once a publish is done. Not stored.
#[derive(Debug)]
struct JobBuild {
    root: ObjectId,
    generation: u32,
    candidates: [u8; 32],
    /// The round it began in.
    began_round: u64,
    /// Some candidates were known to be on the server and not asked about.
    carried: bool,
    /// The candidates to ask about, how many of them were asked, and what the server lacks.
    ask: Vec<ObjectId>,
    asked: usize,
    missing: Vec<ObjectId>,
    /// The queue, once the ask is through.
    queue: Option<QueueBuild>,
}

/// How a staged upload stopped.
enum UploadStep {
    /// Every candidate is on the server.
    Done,
    /// Enough went up for an intermediate commit; these objects are still queued.
    StageDue(BTreeSet<ObjectId>),
}

/// Why an upload loop stops dispatching ([`FolderSync::dispatch`]).
enum Stop {
    /// Every candidate is on the server.
    Done,
    /// Enough went up for an intermediate commit.
    Stage,
    /// The round's upload deadline passed.
    Yield,
    /// A chunk is no longer what the disk holds.
    Changed,
    /// The server lacks nodes or manifests the index names as on it
    /// ([`FolderSync::forget_lost`]).
    Lost(Vec<ObjectId>),
    /// A failure to report.
    Error(PublishFailure),
}

impl Stop {
    /// Sets `stop` to `next` unless it already holds a failure: a failure of an object still in
    /// flight replaces an ordinary end, and the first failure is the one reported.
    fn halt(stop: &mut Option<Stop>, next: Stop) {
        if !matches!(stop, Some(Stop::Changed | Stop::Lost(_) | Stop::Error(_))) {
            *stop = Some(next);
        }
    }
}

/// A publish whose upload the budget cut: the plan and its encoding, reused by the next round
/// while the key matches, so that round goes on uploading without planning and sealing again.
#[derive(Debug)]
struct PendingPublish {
    key: PendingKey,
    plan: Plan,
    encoded: Option<Encoded>,
}

/// An intermediate commit a round could not finish (a command waits, or the round's budget
/// ended in its encoding or in the upload of its nodes): the next round goes on with the same
/// tree and encoding. Made afresh each time, the whole tree was encoded again in one piece per
/// round (up to 2.9 s at 40,000 files) while only a few more nodes went up, and each new encoding
/// sealed the nodes not yet uploaded again. Valid while the publish it belongs to is (`key`,
/// and `root`, the root of that publish's encoding); dropped like a [`PendingPlan`].
#[derive(Debug)]
struct PendingStage {
    key: PendingKey,
    root: ObjectId,
    tree: Tree,
    encoding: StageEncoding,
}

/// How far the encoding of a [`PendingStage`]'s tree is.
#[derive(Debug)]
enum StageEncoding {
    Steps(Box<codec::Encoding>),
    Done(Box<Encoded>),
}

/// A plan made in steps across rounds ([`FolderSync::plan_in_steps`]): the merge on a planning
/// thread, then the encoding of its target. Valid while its key matches, like a pending publish;
/// dropped with every change the person stores outside a round ([`FolderSync::save`]) and when
/// the folder does not run ([`FolderSync::release_transfers`]). Not stored: a restart plans
/// again.
#[derive(Debug)]
struct PendingPlan {
    key: PendingKey,
    stage: PlanStage,
}

/// Where a plan made in steps goes on.
#[derive(Debug)]
enum PlanStage {
    /// The merge runs on its thread. `delayed` are the deletes it takes as present, and `held`
    /// says it is the second merge of a plan whose local deletes the mass delete guard holds.
    Merge {
        job: PlanJob,
        delayed: BTreeSet<ItemId>,
        held: bool,
    },
    /// The plan is made and checked; its target is encoded in steps.
    Encode {
        plan: Box<Plan>,
        encoding: Box<codec::Encoding>,
    },
}

/// The lanes of a folder's whole-tree work on threads of their own, one per kind
/// ([`JobLane`]).
#[derive(Debug, Default)]
struct JobLanes {
    plan: JobLane,
    identify: JobLane,
    build: JobLane,
}

/// Kept plans dropped in a row for a changed tree or head after which the next plan is made at
/// once, on the engine thread: a server head that moves in every round (another device that
/// commits again and again) would otherwise drop every plan made across rounds before it is
/// through, and this device's changes would never go out (acceptance review of the stepwise
/// planning, N2).
const PLAN_DROPS_AT_ONCE: u32 = 2;

/// How long the engine thread waits for a planning thread at once before it looks at the budget
/// and for a waiting command again.
const PLAN_WAIT_SLICE: std::time::Duration = std::time::Duration::from_millis(5);

/// What a pending publish was planned from: the three trees (their editions change with every
/// insert and remove), the server's head and root, and the writable generation. Anything else a
/// plan reads is changed by the person's actions, which store outside a round and drop the
/// pending publish ([`FolderSync::save`]).
#[derive(Debug, Clone, PartialEq, Eq)]
struct PendingKey {
    trees: (u64, u64, u64),
    /// The rules of the ignore file it was planned under (`IgnoreState::epoch`).
    rules: u64,
    /// The items held at occupied places (`FolderSync::occupied_edition`): a link can take the
    /// place of an entry without a change of the local tree.
    occupied: u64,
    frontier: Option<CommitId>,
    remote_root: Option<ObjectId>,
    generation: Option<u32>,
}

/// How a re-anchor the person confirmed ended ([`FolderSync::reanchor`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReanchorOutcome {
    /// The re-anchor commit went out; the folder syncs on.
    Reanchored,
    /// Nothing went out: the scan found as many files that look encrypted as stop the folder
    /// ([`StopReason::Suspicious`]), and the person decides on them first.
    StoppedSuspicious,
}

/// How a scan ended ([`FolderSync::scan`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScanEnd {
    /// The local tree shows what the scan read.
    Done,
    /// Stopped part way for the round's budget or a waiting command; the next round of the
    /// folder goes on ([`PendingScan`]).
    Suspended,
}

/// A scan stopped part way ([`FolderSync::scan`]): what it read and decided so far. The local
/// tree, the files waiting for their hash, `rehash`, the held transfers and the failure counts
/// of [`FolderMeta::backoff`] change only when it ends, so dropping it loses nothing but the work:
/// the paths it took from the scan scope are reported again, and the next scan reads them. What
/// it does change before: the entries that cannot sync and the generated directories found (set
/// again by every scan), the hashes in parts it no longer needs (`partial_hashes`) and the chunk
/// lists of the files it hashed (a cache; the hourly pruning keeps those of a kept scan and drops
/// those of a dropped one). Not stored: a restart scans in full.
#[derive(Debug)]
struct PendingScan {
    key: ScanKey,
    /// What the scan took from [`FolderSync::scan_scope`].
    scope: ScanScope,
    /// The time the walk and the identification took so far, over every round of the scan
    /// ([`Budget::hash_until`]).
    walk_ms: i64,
    stage: ScanStage,
}

/// What a pending scan was made from: the three trees (their editions change with every insert
/// and remove), the rules of the ignore file, and the writable generation its hashes use. The
/// person's actions store outside a round and drop the pending scan ([`FolderSync::save`]), as
/// does a folder the engine lets go ([`FolderSync::release_transfers`]).
#[derive(Debug, Clone, PartialEq, Eq)]
struct ScanKey {
    trees: (u64, u64, u64),
    /// The rules of the ignore file its walk and identification use (`IgnoreState::epoch`).
    rules: u64,
    generation: Option<u32>,
}

/// Where a pending scan goes on.
#[derive(Debug)]
enum ScanStage {
    /// The walk, with the directories still to list (none once it is through).
    Walk(Box<WalkState>),
    /// The walk is through; the items are identified ([`Identifying`]).
    Identify(Box<Identifying>),
    /// The items are identified; hashing goes on with the files left.
    Hash(Box<HashState>),
    /// The hashing is through; the new local tree is built and stored ([`Ending`]).
    End(Box<Ending>),
}

/// The end of a scan under way ([`FolderSync::end_step`]): the new local tree built on a thread
/// of its own ([`crate::rebuild`]), then its new items stored ahead of it in short transactions,
/// then the tree taken. What waits for the next scan is settled when the tree is taken.
#[derive(Debug)]
struct Ending {
    /// The thread, until its tree came.
    job: Option<Job<Built>>,
    /// The new tree.
    built: Option<Box<Built>>,
    /// The rows of [`crate::rebuild::Built::ahead`] stored so far.
    written: usize,
    failed: Vec<ItemId>,
    /// Whether every file of the scan was hashed.
    all_done: bool,
    deferred: BTreeMap<Vec<String>, Stat>,
    recheck: BTreeSet<Vec<String>>,
    rehash: BTreeSet<ContentKey>,
    held_up: BTreeMap<Vec<String>, crate::ports::HoldReason>,
    /// Whether each file hashed now looks encrypted ([`suspicious_verdicts`]), judged when the
    /// end began, so the files that do are never stored ahead of the tree.
    verdicts: Vec<(ItemId, bool)>,
    /// The contents of the new tree's files, whose chunk lists the cache pruning keeps.
    contents: Vec<ContentKey>,
    /// The new files in no tree yet, hashed or waiting: how many and their bytes.
    waiting: (u64, u64),
}

/// The identification of a scan's items under way ([`FolderSync::identify_step`]): on a
/// thread of its own with copies of the trees ([`crate::identify`]), then the index's look at
/// the chunk lists of the changed files, in slices. The trees and the generation it read are
/// the key of its pending scan ([`ScanKey`]); the other values it read are kept here and
/// compared when its result comes.
#[derive(Debug)]
struct Identifying {
    /// The thread, until its result came.
    job: Option<Job<Identified>>,
    /// The result.
    found: Option<Box<Identified>>,
    /// Per job of the result taken so far: the content to compare with.
    compare_to: Vec<Option<ContentKey>>,
    unreadable: Vec<Vec<String>>,
    vanished: Vec<Place>,
    /// Why large files waited when it began ([`crate::ports::TransferGate::current`]).
    hold: Option<crate::ports::HoldReason>,
    /// [`FolderSync::rehash`] when it began.
    rehash: BTreeSet<ContentKey>,
}

/// How a round's part of the identification ended.
enum IdentifyEnd {
    /// The scan goes on with hashing.
    Done(Box<HashState>),
    /// Kept for the next round.
    Kept(Box<Identifying>),
    /// Made from values that are no longer the folder's: the scan starts afresh.
    Stale,
}

/// The items from which the whole-tree work of a round runs on a thread of its own
/// ([`FolderSettings::thread_items`]): the plan, the identification of a scan's items and the
/// new local tree each took about 2 to 7 µs an item at 184,000 items, so below this a folder
/// does each at once in about 40 to 140 ms
/// (`docs/wiki/raw/2026-12-03-stepwise-planning-measurement.md`). A small folder thus keeps the
/// order of a round as before: a command that waits from the round's start does not leave its
/// scan or plan for the next round, where a thread under load may not be through within a wait
/// slice.
pub const THREAD_ITEMS: usize = 20_000;

/// New items of a scan stored ahead of its local tree in one transaction
/// ([`FolderSync::end_step`]): a node and a file ID each, about 2 µs a row in the SQLite index,
/// so a piece takes about 16 ms.
pub const SAVE_STEP_ITEMS: usize = 4096;

/// Changed files whose chunk list a round asks the index for before it looks for a waiting
/// command ([`FolderSync::identify_step`]).
const COMPARE_STEP_FILES: usize = 256;

/// How a round's part of the walk ended ([`FolderSync::walk`]).
enum WalkEnd {
    Done,
    Suspended,
    /// The folder is beyond its limits (follow-up check N-4).
    TooLarge,
}

/// The walk of a scan so far ([`FolderSync::walk`]).
#[derive(Debug)]
struct WalkState {
    /// Files that waited since an earlier scan; hashed first.
    waited: BTreeSet<Vec<String>>,
    /// New files the last scan left unhashed, by the directory the index knows that holds them.
    carried: BTreeMap<Vec<String>, Vec<(String, Stat)>>,
    /// The directories a partial scan lists again; `None` for a full scan.
    relist: Option<BTreeSet<Vec<String>>>,
    found: Vec<(Vec<String>, Stat)>,
    unreadable: Vec<Vec<String>>,
    not_synced: Vec<(String, String)>,
    /// Directories still to list.
    dirs: Vec<Vec<String>>,
    /// The directory listed last and its entries not looked at yet.
    listing: Option<(Vec<String>, VecDeque<crate::ports::ListEntry>)>,
    quiet_paths: ExcludedPaths,
    /// Directories whose listing holds a `package.json`, for a `node_modules` below them.
    package_dirs: BTreeSet<Vec<String>>,
    /// Findings of this scan, by path, and whether each waits for its answer.
    generated: Vec<(Vec<String>, crate::exclusions::GeneratedKind, bool)>,
    held_dirs: BTreeSet<Vec<String>>,
    held_parents: BTreeMap<Vec<String>, Vec<Place>>,
    vanished: Vec<Place>,
    /// Left over excluded directories this scan found at a new path, where they are now
    /// ([`Excluded::left_over_in`]).
    moved_along: Vec<(Place, Vec<String>)>,
}

/// The hashing of a scan so far ([`FolderSync::hash_and_build`]): the identified items, the
/// files to hash and their results, and the scan's view of what waits, which replaces the
/// folder's once the scan ends.
#[derive(Debug)]
struct HashState {
    items: Vec<(ItemId, Vec<String>, Stat)>,
    by_path: BTreeMap<Vec<String>, ItemId>,
    unreadable: Vec<Vec<String>>,
    jobs: Vec<HashJob>,
    job_items: Vec<(ItemId, Option<FileVersion>, Stat)>,
    compare_to: Vec<Option<ContentKey>>,
    deferrable: Vec<bool>,
    versions: BTreeMap<ItemId, FileVersion>,
    /// Per job: hashed (or found unreadable) and taken in ([`FolderSync::take_hash`]).
    done: Vec<bool>,
    /// The files hashed so far, for the check whether they look encrypted.
    shapes: Vec<(ItemId, Vec<String>, Option<Sample>, ContentKey)>,
    /// The file IDs the hashes read, which win over the walk's for those items.
    hashed_ids: BTreeMap<ItemId, u128>,
    /// Files whose hash failed (locked or changed while read), counted in
    /// [`FolderMeta::backoff`] when the scan ends.
    failed: Vec<ItemId>,
    /// The jobs still to hash, in order.
    queue: VecDeque<usize>,
    deferred: BTreeMap<Vec<String>, Stat>,
    recheck: BTreeSet<Vec<String>>,
    held_up: BTreeMap<Vec<String>, crate::ports::HoldReason>,
    /// [`FolderSync::rehash`] when the jobs were made.
    rehash_contents: BTreeSet<ContentKey>,
    /// The hashing time left when a command stopped it; `None` before it began.
    hash_left_ms: Option<i64>,
}

/// What the window's numbers of a folder depend on ([`FolderSync::summary_key`]): equal keys
/// give equal counts and sizes, so the engine keeps them until the key changes instead of
/// walking every tree for each snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SummaryKey {
    trees: (u64, u64, u64),
    local_known: bool,
    state: FolderState,
    deferred: (u64, u64),
    upload_left: Option<u64>,
    cannot_sync: Vec<ItemId>,
    occupied: u64,
}

/// The work budget of one round, in [`Clock`] time.
#[derive(Debug, Clone, Copy)]
struct Budget {
    /// When the round's budget ends.
    until: i64,
    /// The whole budget of the round.
    slice: i64,
}

impl Budget {
    /// When a phase that starts at `now` has to stop: at the end of the round's budget, but
    /// never before a quarter of the budget has passed in the phase itself, so a round whose
    /// scan and plan already took the budget still moves the transfer on instead of doing one
    /// object per round.
    fn phase_until(self, now: i64) -> i64 {
        self.until.max(now.saturating_add(self.slice / 4))
    }

    /// When hashing that starts at `now`, after a walk that took `walk_ms`, has to stop:
    /// [`Self::phase_until`], but at least [`HASH_PER_WALK`] times the walk (at most
    /// [`MAX_HASH_SLICE_MS`]). The walk and the identification of the items cost 1 to 1.5 s per
    /// pass in a folder of 184,000 files, before anything is hashed; with a quarter of the
    /// budget left for hashing, a pass hashed about 750 files and the preparation ran at about
    /// 180 files a second instead of 885 (`docs/wiki/raw/2026-11-30-sync-throughput-
    /// measurement.md`). A waiting command stops the hashing at the next batch or chunk
    /// ([`FolderSettings::interrupt`]); the scan goes on with what is left of this time in the
    /// next round ([`PendingScan`]).
    fn hash_until(self, now: i64, walk_ms: i64) -> i64 {
        let floor = walk_ms
            .max(0)
            .saturating_mul(HASH_PER_WALK)
            .min(MAX_HASH_SLICE_MS);
        self.phase_until(now).max(now.saturating_add(floor))
    }
}

/// The real time a scan works in a round before it stops part way for a waiting command: the
/// scan of a small folder ends in the round it began, which takes a command less than a pass of
/// its own would, while the walk, identification and hashing of a large one stop within this
/// much of a command ([`FolderSettings::scan_yield_ms`]).
pub const SCAN_YIELD_MS: u64 = 50;

/// Hashing time a scan grants per millisecond its walk took ([`Budget::hash_until`]): the walk
/// stays at most a quarter of such a pass.
const HASH_PER_WALK: i64 = 3;
/// The most hashing time a long walk grants beyond the budget ([`Budget::hash_until`]), so a
/// pass of a very large folder still ends within seconds for the other folders.
const MAX_HASH_SLICE_MS: i64 = 5_000;

/// What the next scan reads from the disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScanScope {
    /// Every directory (at start, hourly, and after the watcher lost events).
    Full,
    /// Only these paths (from watcher events) and the directories above them.
    Paths(BTreeSet<Vec<String>>),
}

impl std::fmt::Debug for FolderSync {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FolderSync")
            .field("folder", &self.folder)
            .field("state", &self.meta.state)
            .field("remote", &self.remote.len())
            .field("local", &self.local.len())
            .finish_non_exhaustive()
    }
}

fn path_string(tree: &Tree, id: &ItemId) -> String {
    tree.path_string(id).unwrap_or_default()
}

fn expect_of(v: &FileVersion, file_id: Option<u128>) -> Expect {
    Expect {
        size: v.size,
        mtime_ms: v.mtime_ms,
        file_id,
    }
}

fn action_error(e: FsError) -> ActionError {
    match e {
        FsError::NotFound | FsError::NotEmpty | FsError::Changed => ActionError::Changed,
        FsError::Exists => ActionError::Exists,
        FsError::Locked => ActionError::Locked,
        FsError::CannotSync(reason) => ActionError::CannotSync(reason),
        FsError::DiskFull => ActionError::DiskFull,
        FsError::Denied => ActionError::Io("permission denied".into()),
        FsError::Io(m) => ActionError::Io(m),
    }
}

/// The first wait of a locked file, doubled per failed try up to [`LOCKED_MAX_SHIFT`] times.
const LOCKED_BASE_MS: i64 = 1_000;
const LOCKED_MAX_SHIFT: u32 = 10;
/// The first wait of a file that met a full disk, doubled up to [`DISK_FULL_MAX_SHIFT`] times:
/// from one minute up to 32 minutes.
const DISK_FULL_BASE_MS: i64 = 60_000;
const DISK_FULL_MAX_SHIFT: u32 = 5;
/// The longest wait of an item that failed ([`backoff_wait`]); a wait ending further ahead was
/// set before the clock went back.
const BACKOFF_MAX_MS: i64 = {
    let locked = LOCKED_BASE_MS << LOCKED_MAX_SHIFT;
    let full = DISK_FULL_BASE_MS << DISK_FULL_MAX_SHIFT;
    if locked > full {
        locked
    } else {
        full
    }
};

/// How long an item waits after its `attempts`-th failed try (from 1) with `error`, `None` for
/// an error that is not retried by waiting. An item that failed because its scope's lock was
/// not taken (`scope_lock`) waits at most [`crate::scope_lock::SCOPE_LOCK_RETRY_MAX_MS`].
fn retry_wait(error: &ActionError, attempts: u32, scope_lock: bool) -> Option<i64> {
    let wait = backoff_wait(error, attempts)?;
    Some(if scope_lock {
        wait.min(crate::scope_lock::SCOPE_LOCK_RETRY_MAX_MS)
    } else {
        wait
    })
}

/// [`retry_wait`] of an item that did not fail on a scope lock.
fn backoff_wait(error: &ActionError, attempts: u32) -> Option<i64> {
    match error {
        ActionError::Locked => Some(LOCKED_BASE_MS << attempts.min(LOCKED_MAX_SHIFT)),
        ActionError::DiskFull => {
            Some(DISK_FULL_BASE_MS << attempts.saturating_sub(1).min(DISK_FULL_MAX_SHIFT))
        }
        _ => None,
    }
}

/// Free space a download leaves on the sync root's volume at least, on top of the file itself:
/// room for the operating system, the local index and other programs, so a burst of files from
/// another device never fills this device's disk (security review M2 of the download path).
/// 256 MiB is about what Windows keeps before it warns about low space.
const DISK_RESERVE_MIN: u64 = 256 * 1024 * 1024;
/// The share of the volume, in percent, a download leaves free (LOW 4 of the follow-up
/// review): 256 MiB alone is nothing on a large disk, where system updates, swap and the
/// recycle bin need gigabytes, and a full disk breaks every program, not only this one.
const DISK_RESERVE_PERCENT: u64 = 5;
/// The reserve at most: 5 % of a 4 TB disk would hold back 200 GB the person paid for. 10 GiB
/// covers a system feature update and a working swap file.
const DISK_RESERVE_MAX: u64 = 10 * 1024 * 1024 * 1024;

/// The free space a download leaves on a volume of `volume` bytes: 5 % of it, between 256 MiB
/// and 10 GiB, or 256 MiB when the size is unknown.
pub fn disk_reserve(volume: Option<u64>) -> u64 {
    volume.map_or(DISK_RESERVE_MIN, |v| {
        (v / 100)
            .saturating_mul(DISK_RESERVE_PERCENT)
            .clamp(DISK_RESERVE_MIN, DISK_RESERVE_MAX)
    })
}

/// Whether a file of `size` bytes may be written with `free` bytes free on a volume of
/// `volume` bytes. Unknown free space is no room: a manifest may name the same chunk up to its
/// limit, so a file can be far larger than what the server stores, and without a reading this
/// device cannot bound what it writes. Every supported platform reports the space; `None`
/// means the call failed, and the file waits for the next round (backoff) as on a full disk.
pub fn room_for(size: u64, free: Option<u64>, volume: Option<u64>) -> bool {
    free.is_some_and(|f| f >= size.saturating_add(disk_reserve(volume)))
}

/// Bytes one apply run fetches at most; a file that would go beyond waits for the next round.
/// The first file of a run is always taken, so a single file larger than this still comes.
/// It is a bound on network traffic per round, not on the disk: it limits what one round
/// downloads before the next round checks the head and local changes again (1 GiB is about
/// 90 s at 100 Mbit/s). The disk is guarded per file by [`room_for`], against the free space
/// read right before that file.
const ROUND_DOWNLOAD_BYTES: u64 = 1024 * 1024 * 1024;

/// The bytes and files of one hash batch: the scan checks the round's work budget between
/// batches ([`FolderSettings::work_budget_ms`]). 64 MiB take well under a second on a usual
/// disk; a single larger file is a batch of its own and is not split.
const HASH_BATCH_BYTES: u64 = 64 * 1024 * 1024;
const HASH_BATCH_FILES: usize = 32;

/// How long an upload waits for an answer of the workers before it looks at its deadline and at
/// waiting commands again ([`FolderSettings::interrupt`]): a command is taken within about this
/// long even while every upload hangs on a slow server.
const UPLOAD_WAIT_SLICE: std::time::Duration = std::time::Duration::from_millis(50);

/// Plaintext a write keeps of chunks its manifest names again later, so a repeated chunk ID is
/// fetched and opened once while memory stays bounded (16 chunks of 4 MiB); beyond it, the chunk
/// is fetched again.
const CHUNK_CACHE_BYTES: u64 = 64 * 1024 * 1024;

/// The executor's disk: the sync root plus the content from the server.
struct FsDisk<'a> {
    fs: &'a dyn FileSystem,
    /// The directories this device excludes, as paths: refused like ignored entries.
    excluded: ExcludedPaths,
    server: &'a mut dyn ServerApi,
    /// Read for chunk lists and plaintexts; written with every finished operation
    /// ([`DiskActions::settled`]).
    store: &'a mut dyn Store,
    crypto: &'a FolderCrypto,
    file_ids: &'a mut BTreeMap<ItemId, u128>,
    dirty: &'a mut BTreeMap<ItemId, Option<u128>>,
    /// Bytes fetched in this apply run ([`ROUND_DOWNLOAD_BYTES`]).
    downloaded: u64,
    /// The clock, for the round's work budget.
    clock: &'a dyn Clock,
    /// When this apply run stops starting new downloads (the round's work budget).
    until: Option<i64>,
    /// Commands waiting for the engine thread: with a budget, no new download starts then.
    interrupt: &'a Interrupt,
    /// A download was left for the next round, by the byte bound or the budget.
    cut: bool,
    /// Where the chunks come from ([`crate::download`]).
    lane: &'a mut FetchLane,
    /// Downloads in parts under way: chunks in the part file of each content.
    partials: &'a mut BTreeMap<ContentKey, PartialDownload>,
    /// Where written bytes are reported, for live progress.
    progress: &'a crate::progress::Progress,
    /// The local row [`DiskActions::landing`] announced for the file about to be written,
    /// stored only once the write passed its checks ([`FsDisk::store_landing`]).
    landing: Option<(ItemId, Node)>,
    /// A landing row was stored for the current step ([`DiskActions::took_landing`]).
    landing_stored: bool,
    /// The scope locks of a notes folder ([`crate::scope_lock`]); takes none in other folders.
    locks: crate::scope_lock::ScopeLocks<'a>,
    /// The order of each scope kept when an operation fails ([`crate::scope_lock::OrderGate`]).
    gate: crate::scope_lock::OrderGate,
    /// Where a directory held the name an item was to get ([`FsDisk::taken`]), for
    /// [`FolderSync::make_way`].
    in_the_way: Vec<Vec<String>>,
    /// `k_local` in a notes folder: each file written from a plaintext in hand gets its content
    /// MAC ([`Self::macs`]). `None` elsewhere, so other folders pay nothing.
    mac_key: Option<&'a crate::content_mac::MacKey>,
    /// The content MACs of the files this run wrote, with the metadata each landed with.
    macs: Vec<(ItemId, PendingMac)>,
}

/// Whether the directory listing `entries` holds an entry the scan will see under `name` or a
/// name colliding with it ([`FsDisk::taken`]): a regular file or directory, not ignored, with a
/// UTF-8 name. `at_root` says the directory is the sync root (for the ignore list).
fn exists_is_newcomer(entries: &[crate::ports::ListEntry], name: &str, at_root: bool) -> bool {
    let keys = crate::names::case_keys(name);
    entries.iter().any(|e| {
        matches!(e.stat.kind, EntryType::File | EntryType::Directory)
            && e.name.as_deref().is_some_and(|n| {
                !is_ignored(n, at_root) && crate::names::case_keys(n).collides(&keys)
            })
    })
}

/// The name of the directory among `entries` that holds `name` or a name colliding with it.
fn directory_at<'e>(entries: &'e [crate::ports::ListEntry], name: &str) -> Option<&'e str> {
    let keys = case_keys(name);
    let dirs = || {
        entries
            .iter()
            .filter(|e| e.stat.kind == EntryType::Directory)
            .filter_map(|e| e.name.as_deref())
    };
    dirs()
        .find(|n| *n == name)
        .or_else(|| dirs().find(|n| case_keys(n).collides(&keys)))
}

impl FsDisk<'_> {
    /// What an [`ActionError::Exists`] at `path` means. The working tree said the name was
    /// free, so either the file system takes it for another name it holds (by case or an 8.3
    /// alias: "cannot sync on this device", security review N3), or an entry the scan will see
    /// came under that very name since the scan: the person saved a file there while it came
    /// in. That is a change on the disk ([`ActionError::Changed`]): the next scan finds it and
    /// the merge keeps both. Before, it was marked "cannot sync" for good, so the incoming file
    /// never reached this device while the folder said it was in sync (fault simulation, seed
    /// 38). An entry that is never synced (a link, a system file, an ignored or a non UTF-8
    /// name) keeps the name taken for good and stays `Exists`.
    ///
    /// A name nothing holds any more is a change as well: the person moved the newcomer on
    /// before it was looked at here (fault simulation with an excluded directory, seed 3106).
    /// An 8.3 alias still answers the `stat`. A directory at the name is noted: the scan leaves
    /// out one that holds only ignored entries, so it may have to make way.
    fn taken(&mut self, path: &[String], error: ActionError) -> ActionError {
        if error != ActionError::Exists {
            return error;
        }
        let Some((name, parent)) = path.split_last() else {
            return error;
        };
        let Ok(entries) = self.fs.list(parent) else {
            return error;
        };
        if exists_is_newcomer(&entries, name, parent.is_empty()) {
            if directory_at(&entries, name).is_some() {
                self.in_the_way.push(path.to_vec());
            }
            ActionError::Changed
        } else if matches!(self.fs.stat(path), Ok(None)) {
            ActionError::Changed
        } else {
            error
        }
    }

    /// [`DiskActions::write_file`] before [`Self::taken`] reads its `Exists`.
    fn write_file_at(
        &mut self,
        item: &ItemId,
        path: &[String],
        version: &FileVersion,
        expect: Option<&FileVersion>,
    ) -> Result<(), ActionError> {
        self.refuse(path)?;
        // Nothing beyond a limit of the folder's profile is written (ADR 0003, section 6); the
        // plan never asks for it, this is the last guard.
        if self.excluded.refuses_file(path, version.size) {
            return Err(ActionError::CannotSync(
                crate::profiled::CANNOT_SYNC_TOO_LARGE.into(),
            ));
        }
        // The run was cut (budget, a waiting command): no other download starts in it, so the
        // files still to come do not each wait for their content.
        if self.cut {
            return Err(ActionError::Unavailable);
        }
        let folder = *self.crypto.folder();
        let list = self
            .store
            .chunk_list(&folder, &version.content)
            .map_err(|_| ActionError::Unavailable)?
            .ok_or(ActionError::Unavailable)?;
        if list.chunks.len() as u64
            != version
                .size
                .div_ceil(hangar_drive_protocol::object::CHUNK_SIZE)
        {
            return Err(ActionError::Unavailable);
        }
        let size = version.size;
        let count = list.chunks.len() as u64;
        // A file of more than one chunk arrives in parts where the root keeps them, so a large
        // file goes on where it stopped instead of holding the round for its whole length.
        let in_parts = count > 1 && self.fs.partial_supported();
        let done = if in_parts {
            self.partials
                .get(&version.content)
                .map_or(0, |s| s.chunks)
                .min(count)
        } else {
            0
        };
        let written = done.saturating_mul(hangar_drive_protocol::object::CHUNK_SIZE);
        // Checked before anything is fetched: a manifest may name the same chunk up to its
        // limit, so the file can be far larger than what the server stores and the quota
        // counts. Without room the file waits (the caller backs off) and nothing is written.
        if !room_for(
            size.saturating_sub(written),
            self.fs.free_bytes(),
            self.fs.volume_bytes(),
        ) {
            return Err(ActionError::DiskFull);
        }
        // At least one file per run, so every round moves the download on.
        let over_bytes = self.downloaded.saturating_add(size) > ROUND_DOWNLOAD_BYTES;
        if self.downloaded > 0 && (over_bytes || self.spent()) {
            self.cut = true;
            return Err(ActionError::Unavailable);
        }
        if in_parts {
            self.store_landing(item);
            return self.write_in_parts(item, path, version, expect, &list.chunks);
        }
        // A file of one chunk: fetched first, so the wait for it gives way to the budget and to
        // waiting commands, then written in one go. No scope lock is held while it is fetched:
        // Drive never waits for anything while it holds one (ADR 0003, section 7).
        let single = match list.chunks.first() {
            Some(id) if count == 1 => {
                if !self.lane.ready_now(id) {
                    self.locks.release();
                }
                Some(self.fetch_plain(id, size, true)?)
            }
            _ => None,
        };
        // The bytes are in hand, so the lock is held only for the temporary file and the
        // rename. Every file of a notes folder is one chunk at most (its limits are below
        // `CHUNK_SIZE`), so the fill below fetches nothing while the lock is held.
        self.hold(path)?;
        self.store_landing(item);
        // How often each chunk is still to come, so a repeated one is kept until its last use.
        let mut left: BTreeMap<ObjectId, u64> = BTreeMap::new();
        for id in &list.chunks {
            *left.entry(*id).or_default() += 1;
        }
        let mut failure: Option<ActionError> = None;
        let known = self.file_ids.get(item).copied();
        let fs = self.fs;
        let mut fill = |out: &mut dyn std::io::Write| -> Result<(), FsError> {
            if let Some(plain) = &single {
                out.write_all(plain)
                    .map_err(|e| FsError::Io(e.to_string()))?;
                return Ok(());
            }
            // Several chunks on a root without parts: the whole file within this write.
            let mut written = 0u64;
            let mut cache: BTreeMap<ObjectId, zeroize::Zeroizing<Vec<u8>>> = BTreeMap::new();
            let mut cached = 0u64;
            for (index, id) in list.chunks.iter().enumerate() {
                let remaining = left.get_mut(id).map_or(0, |n| {
                    *n = n.saturating_sub(1);
                    *n
                });
                let expected = chunk_len(size, index as u64);
                let plain = match cache.remove(id) {
                    Some(p) => {
                        cached = cached.saturating_sub(p.len() as u64);
                        p
                    }
                    None => match self.fetch_plain(id, expected, false) {
                        Ok(p) => p,
                        Err(e) => {
                            failure = Some(e);
                            return Err(FsError::Io("content unavailable".into()));
                        }
                    },
                };
                out.write_all(&plain)
                    .map_err(|e| FsError::Io(e.to_string()))?;
                written += plain.len() as u64;
                if remaining > 0 && cached.saturating_add(plain.len() as u64) <= CHUNK_CACHE_BYTES {
                    cached += plain.len() as u64;
                    cache.insert(*id, plain);
                }
            }
            if written != size {
                failure = Some(ActionError::Unavailable);
                return Err(FsError::Io("size".into()));
            }
            Ok(())
        };
        let result = fs.write_atomic(
            path,
            &mut fill,
            version.mtime_ms,
            version.executable,
            expect.map(|e| expect_of(e, known)),
        );
        match result {
            Ok(stat) => {
                if let Some(id) = stat.file_id {
                    self.landed(item, id);
                }
                // The plaintext written is in hand: a notes file is one chunk at most, an empty
                // file none.
                if let Some(key) = self.mac_key {
                    let plain: Option<&[u8]> = match &single {
                        Some(p) => Some(p.as_slice()),
                        None if count == 0 => Some(&[]),
                        None => None,
                    };
                    if let Some(mac) = plain.and_then(|p| key.mac(&digest(p))) {
                        // Taken right after the write, before any other call: a change from
                        // here on moves it. The port's write returns no stamp, so a write by
                        // another program in this short window that keeps size and time is
                        // not seen.
                        let change_stamp = fs.change_stamp(path);
                        self.macs.push((
                            *item,
                            PendingMac {
                                content: version.content,
                                mac,
                                stat,
                                change_stamp,
                            },
                        ));
                    }
                }
                if single.is_some() {
                    self.progress.moved(size);
                }
                Ok(())
            }
            Err(e) => Err(failure.unwrap_or_else(|| action_error(e))),
        }
    }

    /// Stores the local row announced for `item` ([`DiskActions::landing`]) now that the write
    /// passed its checks and is about to land. A write cut or refused before (the budget, a
    /// missing chunk list, a full disk) stores nothing, so a run cut short costs no index write
    /// per file it leaves. Best effort, as [`DiskActions::settled`].
    fn store_landing(&mut self, item: &ItemId) {
        let Some((id, node)) = self.landing.take() else {
            return;
        };
        if id != *item {
            return;
        }
        let folder = *self.crypto.folder();
        let batch = SaveBatch {
            local: TreeDelta {
                upsert: vec![(id, node)],
                remove: Vec::new(),
            },
            ..SaveBatch::default()
        };
        let _ = self.store.save_folder(&folder, &batch);
        self.landing_stored = true;
    }

    /// Notes the file ID of a file this run wrote; [`DiskActions::settled`] stores it.
    fn landed(&mut self, item: &ItemId, id: u128) {
        self.file_ids.insert(*item, id);
        self.dirty.insert(*item, Some(id));
    }

    fn park_path(item: &ItemId) -> Vec<String> {
        vec![
            RESERVED_ROOT_DIR.to_owned(),
            PARK_DIR.to_owned(),
            item.to_hex(),
        ]
    }

    fn ensure_park_dir(&self) {
        let _ = self.fs.create_dir(&[RESERVED_ROOT_DIR.to_owned()]);
        let _ = self
            .fs
            .create_dir(&[RESERVED_ROOT_DIR.to_owned(), PARK_DIR.to_owned()]);
    }

    /// Whether the round's budget is spent or a command waits ([`FolderSync::spent`]).
    fn spent(&self) -> bool {
        self.until
            .is_some_and(|u| self.clock.now_ms() >= u || self.interrupt.pending())
    }

    /// Chunk `id` of `expected` plaintext bytes, fetched through the lane and opened. With
    /// `may_stop`, the wait for it gives way to the budget and to waiting commands: the fetch
    /// goes on in the lane and the file waits for the next round ([`Self::cut`]).
    fn fetch_plain(
        &mut self,
        id: &ObjectId,
        expected: u64,
        may_stop: bool,
    ) -> Result<zeroize::Zeroizing<Vec<u8>>, ActionError> {
        let (until, clock, interrupt) = (self.until, self.clock, self.interrupt);
        let stop =
            move || may_stop && until.is_some_and(|u| clock.now_ms() >= u || interrupt.pending());
        let blob = match self.lane.take(id, expected, &mut *self.server, &stop) {
            Fetched::Blob(blob) => blob,
            Fetched::Stopped => {
                self.cut = true;
                return Err(ActionError::Unavailable);
            }
            Fetched::Failed => return Err(ActionError::Unavailable),
        };
        self.downloaded = self.downloaded.saturating_add(blob.len() as u64);
        let plain = self
            .crypto
            .open(id, ObjectType::Chunk, &blob)
            .map_err(|_| ActionError::Unavailable)?;
        if plain.len() as u64 != expected {
            return Err(ActionError::Unavailable);
        }
        Ok(plain)
    }

    /// Keeps `state` as the download in parts of `content`, giving up the oldest other one
    /// beyond [`MAX_PARTIAL_DOWNLOADS`] (its part file goes as well).
    fn note_partial(&mut self, content: ContentKey, state: PartialDownload) {
        self.partials.insert(content, state);
        while self.partials.len() > MAX_PARTIAL_DOWNLOADS {
            let Some(other) = self.partials.keys().find(|k| **k != content).copied() else {
                break;
            };
            if let Some(gone) = self.partials.remove(&other) {
                let _ = self.fs.partial_remove(&gone.part.name);
            }
        }
    }

    /// Gives up the download in parts of `content`: its part file goes, the next attempt starts
    /// from the first chunk.
    fn drop_partial(&mut self, content: &ContentKey, part: &PartialFile) {
        self.partials.remove(content);
        let _ = self.fs.partial_remove(&part.name);
    }

    /// Writes a file of several chunks into its part file from the chunk its state reached on,
    /// chunk by chunk, and puts it in place once whole. It stops between two chunks once the
    /// budget is spent or a command waits, keeping what is written for the next round. Before
    /// the file lands, its whole content is read back through the handle it lands with and
    /// compared with the digests of what was written (security review M1): a part file that
    /// another program or the disk changed meanwhile is dropped and the download starts over,
    /// and nothing lands. The file itself appears only whole, by one rename, as with
    /// [`FileSystem::write_atomic`].
    fn write_in_parts(
        &mut self,
        item: &ItemId,
        path: &[String],
        version: &FileVersion,
        expect: Option<&FileVersion>,
        chunks: &[ObjectId],
    ) -> Result<(), ActionError> {
        let size = version.size;
        let content = version.content;
        let count = chunks.len() as u64;
        let mut state = self
            .partials
            .remove(&content)
            .filter(|s| s.chunks <= count && s.digests.len() as u64 == s.chunks)
            .unwrap_or_else(|| PartialDownload::new(&content));
        let done = state.chunks;
        // How often each chunk is still to come, so a repeated one is kept until its last use.
        let mut left: BTreeMap<ObjectId, u64> = BTreeMap::new();
        for id in chunks
            .iter()
            .skip(usize::try_from(done).unwrap_or(usize::MAX))
        {
            *left.entry(*id).or_default() += 1;
        }
        let mut cache: BTreeMap<ObjectId, zeroize::Zeroizing<Vec<u8>>> = BTreeMap::new();
        let mut cached = 0u64;
        // Never waited for under a scope lock.
        self.locks.release();
        for index in done..count {
            if index > done && self.spent() {
                self.note_partial(content, state);
                self.cut = true;
                return Err(ActionError::Unavailable);
            }
            let Some(id) = chunks.get(usize::try_from(index).unwrap_or(usize::MAX)) else {
                return Err(ActionError::Unavailable);
            };
            let remaining = left.get_mut(id).map_or(0, |n| {
                *n = n.saturating_sub(1);
                *n
            });
            let plain = match cache.remove(id) {
                Some(p) => {
                    cached = cached.saturating_sub(p.len() as u64);
                    p
                }
                None => match self.fetch_plain(id, chunk_len(size, index), true) {
                    Ok(p) => p,
                    Err(e) => {
                        self.note_partial(content, state);
                        return Err(e);
                    }
                },
            };
            let offset = index.saturating_mul(hangar_drive_protocol::object::CHUNK_SIZE);
            match self.fs.partial_write(&mut state.part, offset, &plain) {
                Ok(()) => {}
                // The part file is not what was written (it went missing or was replaced):
                // from the start.
                Err(FsError::Changed) => {
                    self.drop_partial(&content, &state.part);
                    return Err(ActionError::Unavailable);
                }
                Err(e) => {
                    self.note_partial(content, state);
                    return Err(action_error(e));
                }
            }
            state.digests.push(digest(&plain));
            state.chunks = index + 1;
            self.progress.moved(plain.len() as u64);
            if remaining > 0 && cached.saturating_add(plain.len() as u64) <= CHUNK_CACHE_BYTES {
                cached += plain.len() as u64;
                cache.insert(*id, plain);
            }
        }
        // The check reads the whole file once more. Only a waiting command stops it (not the
        // round's budget, which a large file would always outlast); it runs again in full next
        // time, since the file may change while nobody looks.
        let interrupt = self.interrupt;
        let budgeted = self.until.is_some();
        let mut stopped = false;
        let mut mismatch = false;
        let known = self.file_ids.get(item).copied();
        if let Err(e) = self.hold(path) {
            self.note_partial(content, state);
            return Err(e);
        }
        let result = {
            let digests = &state.digests;
            let mut check = |reader: &mut dyn std::io::Read| -> Result<(), FsError> {
                let mut buf = vec![0u8; hangar_drive_protocol::object::CHUNK_SIZE as usize];
                for (index, want) in digests.iter().enumerate() {
                    if budgeted && index > 0 && interrupt.pending() {
                        stopped = true;
                        return Err(FsError::Io("the check gave way to a command".into()));
                    }
                    let len = usize::try_from(chunk_len(size, index as u64)).unwrap_or(0);
                    let part = buf.get_mut(..len).ok_or(FsError::Changed)?;
                    if reader.read_exact(part).is_err() || digest(part) != *want {
                        mismatch = true;
                        return Err(FsError::Changed);
                    }
                }
                let mut extra = [0u8; 1];
                if digests.len() as u64 != count || reader.read(&mut extra).unwrap_or(1) != 0 {
                    mismatch = true;
                    return Err(FsError::Changed);
                }
                Ok(())
            };
            self.fs.partial_finish(
                &state.part,
                path,
                version.mtime_ms,
                version.executable,
                expect.map(|e| expect_of(e, known)),
                &mut check,
            )
        };
        match result {
            Ok(stat) => {
                if let Some(id) = stat.file_id {
                    self.landed(item, id);
                }
                Ok(())
            }
            Err(_) if stopped => {
                self.note_partial(content, state);
                self.cut = true;
                Err(ActionError::Unavailable)
            }
            // Not what was written, gone, or not the file created then: nothing lands, the
            // download starts over.
            Err(_) if mismatch => {
                self.drop_partial(&content, &state.part);
                Err(ActionError::Unavailable)
            }
            Err(FsError::Io(e)) => {
                self.drop_partial(&content, &state.part);
                Err(ActionError::Io(e))
            }
            // The target changed or is locked: the whole content stays in the part file, and
            // the next attempt checks it again and puts it in place.
            Err(e) => {
                self.note_partial(content, state);
                Err(action_error(e))
            }
        }
    }
}

/// A download in parts under way ([`FileSystem::partial_write`]): its part file, the chunks
/// written into it and the digest of each, which the finish checks the whole file against.
#[derive(Debug, Clone)]
struct PartialDownload {
    part: PartialFile,
    chunks: u64,
    digests: Vec<[u8; 32]>,
}

impl PartialDownload {
    fn new(content: &ContentKey) -> Self {
        Self {
            part: PartialFile {
                name: partial_name(content),
                file_id: None,
            },
            chunks: 0,
            digests: Vec::new(),
        }
    }
}

/// SHA-256 of a chunk's plaintext as it went into a part file.
fn digest(plain: &[u8]) -> [u8; 32] {
    use sha2::Digest as _;
    sha2::Sha256::digest(plain).into()
}

/// The plaintext length of chunk `index` of a file of `size` bytes.
fn chunk_len(size: u64, index: u64) -> u64 {
    size.saturating_sub(index.saturating_mul(hangar_drive_protocol::object::CHUNK_SIZE))
        .min(hangar_drive_protocol::object::CHUNK_SIZE)
}

/// The name of the part file of a download in parts: its content key in hex.
fn partial_name(content: &ContentKey) -> String {
    content.0.iter().map(|b| format!("{b:02x}")).collect()
}

/// What the scan reads to tell whether a directory is generated ([`crate::exclusions::detect`]).
struct Detection<'a, 'i> {
    fs: &'a dyn FileSystem,
    local: &'i Tree,
    local_index: &'a NameIndex<'i>,
    synced: &'i Tree,
    synced_index: &'a std::cell::OnceCell<NameIndex<'i>>,
    remote: &'i Tree,
    remote_index: &'a std::cell::OnceCell<NameIndex<'i>>,
    /// The index is new ([`FolderMeta::fresh_index`]): the server's tree stands in for the
    /// synced one.
    fresh: bool,
    /// The file IDs of the items, and the directories among them by file ID, built once when a
    /// finding needs them.
    file_ids: &'a BTreeMap<ItemId, u128>,
    dirs_by_id: std::cell::OnceCell<BTreeMap<u128, ItemId>>,
    /// The answers given so far.
    exclusions: &'a Exclusions,
}

impl Detection<'_, '_> {
    /// Whether the directory at `dir` (never the root) is generated, and whether it waits for
    /// the answer: a directory the folder synced already keeps syncing until then, a new one
    /// waits. `children` are its regular files and directories (name, is a directory).
    ///
    /// A directory the folder synced already counts by a `CACHEDIR.TAG` or a `pyvenv.cfg` only
    /// when that file is this disk's own work (new or changed here since the last sync): one
    /// that came from another device could make a real working directory look generated, and
    /// a hostile device must not get it left out here by one click. A `node_modules` next to a
    /// `package.json` counts either way: nobody keeps real work under that name.
    ///
    /// A directory is known by its item, not only by its path: one that moved, on its own or
    /// with a directory above it, still syncs. Taken for new it was left out of the scan, and
    /// since the answer for it was given already nothing held it: its absence went out as a
    /// delete, so renaming a project deleted its packages on every device (fault simulation
    /// with an excluded directory, seed 2377).
    ///
    /// `package_dirs` are the directories whose listing in this scan holds a `package.json`.
    fn finding(
        &self,
        dir: &[String],
        children: &[(&str, bool)],
        package_dirs: &BTreeSet<Vec<String>>,
    ) -> Option<(crate::exclusions::GeneratedKind, bool)> {
        use crate::exclusions::{
            detect, is_cachedir_tag, python_env, GeneratedKind, Listing, CACHEDIR_SIGNATURE,
            CACHEDIR_TAG, PACKAGE_JSON, PYVENV_CFG,
        };
        let (name, parent) = dir.split_last()?;
        let mut manifest = parent.to_vec();
        manifest.push(PACKAGE_JSON.to_owned());
        let parent_has_package_json = package_dirs.contains(parent)
            || self
                .local_index
                .lookup_exact(&manifest)
                .and_then(|id| self.local.get(&id))
                .is_some_and(|n| !n.is_dir());
        let listing = Listing {
            name,
            parent_has_package_json,
            python_env: python_env(children.iter().copied()),
            has_cachedir_tag: children
                .iter()
                .any(|(n, is_dir)| *n == CACHEDIR_TAG && !is_dir),
        };
        let kind = detect(listing, || {
            let mut tag = dir.to_vec();
            tag.push(CACHEDIR_TAG.to_owned());
            let mut start = [0u8; CACHEDIR_SIGNATURE.len()];
            self.fs
                .read_at(&tag, 0, &mut start)
                .is_ok_and(|n| is_cachedir_tag(&start[..n]))
        })?;
        // Known to the server counts as synced only while the index is new (a reset device, a
        // restored backup, a folder just added): it has no synced tree yet, and the server's tree
        // tells what came from there (security re-check N-new-3). Afterwards the synced tree
        // alone decides, so a directory the person makes here waits for the answer whatever
        // another device uploads at its path (security re-check M-new-2).
        let synced_index = self
            .synced_index
            .get_or_init(|| NameIndex::new(self.synced));
        let remote_index = self
            .remote_index
            .get_or_init(|| NameIndex::new(self.remote));
        let dir_in = |tree: &Tree, index: &NameIndex<'_>, path: &[String]| {
            index
                .lookup_exact(path)
                .and_then(|id| tree.get(&id))
                .is_some_and(Node::is_dir)
        };
        let item = self.item_at(dir);
        let synced_here = dir_in(self.synced, synced_index, dir)
            || item.is_some_and(|id| self.synced.get(&id).is_some_and(Node::is_dir))
            || (self.fresh && dir_in(self.remote, remote_index, dir));
        if synced_here {
            let signal = match kind {
                GeneratedKind::NodeModules => None,
                GeneratedKind::CacheTag => Some(CACHEDIR_TAG),
                GeneratedKind::PythonEnv => Some(PYVENV_CFG),
            };
            if let Some(signal) = signal {
                let mut path = dir.to_vec();
                path.push(signal.to_owned());
                // A directory moved while the last scan read it was seen at neither place: the
                // local tree lost it, and the synced tree still tells what came from there.
                let came_from = self
                    .fresh
                    .then(|| (self.remote, remote_index.lookup_exact(&path)))
                    .or_else(|| {
                        let lost = item.filter(|id| !self.local.contains(id))?;
                        let mut files = self.synced.children(&lost);
                        let file = files
                            .find(|c| self.synced.get(c).is_some_and(|n| n.name == signal))
                            .copied();
                        Some((self.synced, file))
                    });
                let disk = self.fs.stat(&path).ok().flatten();
                // The index still has the file of a moved directory at its old path.
                let known = self.local_index.lookup_exact(&path).or_else(|| {
                    let mut files = self.local.children(&item?);
                    files
                        .find(|c| self.local.get(c).is_some_and(|n| n.name == signal))
                        .copied()
                });
                if signal_from_sync(
                    self.local,
                    known,
                    self.synced,
                    came_from,
                    disk,
                    self.fs.mtime_tolerance_ms(),
                ) {
                    return None;
                }
            }
        }
        Some((kind, !synced_here && !self.keeps_syncing(name, parent)))
    }

    /// Whether the directory `name` in `parent` syncs by an answer, or until one, although the
    /// synced tree does not know it: made again after `parent` was renamed. Held, it left the
    /// scan with no question to release it, and stayed out until the next full scan while the
    /// folder reported in sync.
    fn keeps_syncing(&self, name: &str, parent: &[String]) -> bool {
        let parent = if parent.is_empty() {
            Some(ROOT)
        } else {
            self.item_at(parent)
        };
        parent.is_some_and(|parent| {
            self.exclusions.keeps_syncing(&Place {
                parent,
                name: name.to_owned(),
            })
        })
    }

    /// The item of the directory at `dir` on the disk, as the identification will find it
    /// ([`crate::identify`]): by its file ID, else by its name in the item of the directory
    /// above it, else by its path.
    fn item_at(&self, dir: &[String]) -> Option<ItemId> {
        let by_id = self.dirs_by_id.get_or_init(|| {
            let is_dir = |tree: &Tree, id: &ItemId| tree.get(id).is_some_and(Node::is_dir);
            // The items of the local tree last, so they win an ID a lost one holds as well.
            let lost = self
                .file_ids
                .iter()
                .filter(|(id, _)| !self.local.contains(id) && is_dir(self.synced, id));
            let held = self
                .file_ids
                .iter()
                .filter(|(id, _)| is_dir(self.local, id));
            lost.chain(held).map(|(id, f)| (*f, *id)).collect()
        });
        let stat = self.fs.stat(dir).ok().flatten();
        stat.and_then(|s| s.file_id)
            .and_then(|f| by_id.get(&f).copied())
            .or_else(|| {
                let (name, parent) = dir.split_last().filter(|(_, p)| !p.is_empty())?;
                self.local_index.child(&self.item_at(parent)?, name)
            })
            .or_else(|| self.local_index.lookup_exact(dir))
    }
}

/// Whether a signal file (`CACHEDIR.TAG`, `pyvenv.cfg`) came through the sync rather than being
/// this disk's own work: the local tree holds it as the synced tree has it. With a tree that tells
/// what came from the server and the file's item there (`came_from`: the server's tree for an
/// index made anew, the synced tree for a directory the local tree lost) also when the local tree
/// holds it as that tree has it, or does not know it while that tree's file has the size and the
/// time of the file on this disk (`disk`, compared with the file system's `tolerance`); a file of
/// another size or time is this disk's own (security re-check M-new-2). A file new or changed
/// here is own work.
fn signal_from_sync(
    local: &Tree,
    local_item: Option<ItemId>,
    synced: &Tree,
    came_from: Option<(&Tree, Option<ItemId>)>,
    disk: Option<Stat>,
    tolerance: i64,
) -> bool {
    match local_item.and_then(|id| local.get(&id).map(|n| (id, n))) {
        // The same content as the synced (or the server's) version: what came down, whatever
        // time the disk gave it. A join keeps the server's metadata, so after it the local and
        // the synced row of one file can differ in their time alone.
        Some((id, node)) => {
            let content = |tree: &Tree| {
                tree.get(&id)
                    .and_then(|n| n.kind.file())
                    .map(|v| (v.content, v.size))
            };
            let here = node.kind.file().map(|v| (v.content, v.size));
            here.is_some()
                && (content(synced) == here
                    || came_from.is_some_and(|(tree, _)| content(tree) == here))
        }
        None => {
            let Some((tree, Some(item))) = came_from else {
                return false;
            };
            let (Some(version), Some(stat)) = (tree.get(&item).and_then(|n| n.kind.file()), disk)
            else {
                return false;
            };
            stat.kind == EntryType::File
                && stat.size == version.size
                && (stat.mtime_ms - version.mtime_ms).abs() <= tolerance
        }
    }
}

/// Whether the directory at `path` on this disk is still a generated directory of `kind`, read
/// from the disk itself (it is not in the local tree while it is excluded).
fn generated_on_disk(
    fs: &dyn FileSystem,
    path: &[String],
    kind: crate::exclusions::GeneratedKind,
) -> bool {
    use crate::exclusions::{
        is_cachedir_tag, python_env, GeneratedKind, CACHEDIR_SIGNATURE, CACHEDIR_TAG, PACKAGE_JSON,
    };
    let is_dir = |p: &[String]| {
        fs.stat(p)
            .ok()
            .flatten()
            .is_some_and(|s| s.kind == EntryType::Directory)
    };
    if !is_dir(path) {
        return false;
    }
    let mut child = path.to_vec();
    match kind {
        GeneratedKind::NodeModules => {
            child.pop();
            child.push(PACKAGE_JSON.to_owned());
            fs.stat(&child)
                .ok()
                .flatten()
                .is_some_and(|s| s.kind == EntryType::File)
        }
        GeneratedKind::CacheTag => {
            child.push(CACHEDIR_TAG.to_owned());
            let mut start = [0u8; CACHEDIR_SIGNATURE.len()];
            fs.read_at(&child, 0, &mut start)
                .is_ok_and(|n| is_cachedir_tag(&start[..n]))
        }
        GeneratedKind::PythonEnv => fs.list(path).is_ok_and(|entries| {
            python_env(entries.iter().filter_map(|e| {
                let name = e.name.as_deref()?;
                match e.stat.kind {
                    EntryType::File => Some((name, false)),
                    EntryType::Directory => Some((name, true)),
                    _ => None,
                }
            }))
        }),
    }
}

/// Downloads in parts a folder keeps at once; the executor writes one file at a time, so one
/// more covers a file it went past and comes back to.
const MAX_PARTIAL_DOWNLOADS: usize = 2;

/// What can be done about a directory that holds the name of an incoming item
/// ([`FolderSync::way_at`]).
enum Way {
    /// It is not one the scan leaves out, or none is there: the next scan and merge settle it.
    NotOurs,
    /// It moves from the first path to the second.
    Moves(Vec<String>, Vec<String>),
    /// A rule of the ignore file reaches it only where it is.
    Blocked,
}

/// Finds the excluded directories of `left` below the new directory `path`, as long as that holds
/// nothing but directories and ignored entries: what was left around one of them, renamed or
/// moved by the person. Anything else is walked as usual, which meets them there.
fn left_over_below(
    fs: &dyn FileSystem,
    path: &[String],
    left: &[LeftOver],
    depth: usize,
    found: &mut Vec<(Place, Vec<String>)>,
) {
    if depth > ONLY_IGNORED_DEPTH {
        return;
    }
    let Ok(entries) = fs.list(path) else {
        return;
    };
    let mut dirs = Vec::new();
    for entry in entries {
        let Some(name) = entry.name else {
            return;
        };
        if is_ignored(&name, path.is_empty()) {
            continue;
        }
        if entry.stat.kind != EntryType::Directory {
            return;
        }
        let mut child = path.to_vec();
        child.push(name.clone());
        dirs.push((name, child, entry.stat.file_id));
    }
    for (name, child, file_id) in dirs {
        match left.iter().find(|l| l.is(&name, file_id)) {
            Some(l) => found.push((l.place.clone(), child)),
            None => left_over_below(fs, &child, left, depth + 1, found),
        }
    }
}

/// How deep [`holds_only_ignored`] looks; a deeper directory counts as holding something else.
const ONLY_IGNORED_DEPTH: usize = 32;

/// Whether the directory at `path` holds something, and nothing but entries on the ignore list
/// (`.git`, `desktop.ini`, `Thumbs.db`), directories this device excludes, or directories that
/// hold only such entries in turn. It lists, never descends into an ignored entry and never
/// changes anything. An empty directory, a file or link the scan would see, or a directory it
/// cannot read holds something else.
fn holds_only_ignored(fs: &dyn FileSystem, path: &[String], excluded: &ExcludedPaths) -> bool {
    holds_only_ignored_as(fs, path, path, excluded)
}

/// [`holds_only_ignored`] for a directory about to be renamed: every entry has to be left out at
/// its place below `path` and at the one below `to` as well.
fn holds_only_ignored_as(
    fs: &dyn FileSystem,
    path: &[String],
    to: &[String],
    excluded: &ExcludedPaths,
) -> bool {
    fn walk(
        fs: &dyn FileSystem,
        path: &[String],
        to: &[String],
        depth: usize,
        excluded: &ExcludedPaths,
    ) -> bool {
        if depth > ONLY_IGNORED_DEPTH {
            return false;
        }
        let Ok(entries) = fs.list(path) else {
            return false;
        };
        !entries.is_empty()
            && entries.into_iter().all(|entry| {
                let Some(name) = entry.name else {
                    return false;
                };
                if is_ignored(&name, path.is_empty()) {
                    return true;
                }
                let is_dir = entry.stat.kind == EntryType::Directory;
                let mut there = to.to_vec();
                there.push(name.clone());
                let mut child = path.to_vec();
                child.push(name);
                if excluded.covers_entry(&child, is_dir)
                    && (child == there || excluded.covers_entry(&there, is_dir))
                {
                    return true;
                }
                is_dir && walk(fs, &child, &there, depth + 1, excluded)
            })
    }
    walk(fs, path, to, 0, excluded)
}

impl FsDisk<'_> {
    /// The last line of defense for ignored entries (`crate::ignored`): the planner keeps every
    /// one of them out of the executor's work, and no disk operation ever reaches a path on or
    /// below one either, so a local `.git` or an excluded `node_modules` is never created,
    /// written, renamed, deleted or parked.
    fn refuse(&self, path: &[String]) -> Result<(), ActionError> {
        self.refuse_entry(path, false)
    }

    /// Runs the operation `op` of place `place` ([`crate::scope_lock::order`]) on `at` in the
    /// order of its scope ([`crate::scope_lock::OrderGate`]): as [`ActionError::Blocked`]
    /// without touching the disk while a lower place of the scope failed for a while in this
    /// run or waits in its backoff; its own failure for a while holds back the higher places.
    fn in_order(
        &mut self,
        at: &[String],
        place: u8,
        op: impl FnOnce(&mut Self) -> Result<(), ActionError>,
    ) -> Result<(), ActionError> {
        let scope = self.locks.scope_of(at).map(str::to_owned);
        if !self.gate.allows(scope.as_deref(), place) {
            return Err(ActionError::Blocked);
        }
        let result = op(self);
        if let Err(error) = &result {
            self.gate.failed(scope.as_deref(), place, at, error);
        }
        result
    }

    /// Holds the scope lock for one rename that changes `path` in a notes folder
    /// ([`crate::scope_lock::ScopeLocks::enter`]). A lock that was not taken (held by another
    /// program for the whole wait, or not a plain file) makes the operation fail as one on a
    /// locked file, retried with its backoff (ADR 0003, section 7).
    fn hold(&mut self, path: &[String]) -> Result<(), ActionError> {
        self.locks.enter(path).map_err(|_| ActionError::Locked)
    }

    /// [`Self::refuse`] for an entry known to be a directory (`is_dir`), which a pattern of the
    /// ignore file for directories only also reaches.
    fn refuse_entry(&self, path: &[String], is_dir: bool) -> Result<(), ActionError> {
        if is_ignored_path(path) || self.excluded.covers_entry(path, is_dir) {
            return Err(ActionError::CannotSync(
                "the name is reserved on this device".into(),
            ));
        }
        Ok(())
    }

    /// [`Self::refuse`] for an entry whose kind is read from the disk at `probe` (the entry
    /// itself, or where it is parked), for the operations that do not say it: a rename, a park
    /// and an unpark.
    fn refuse_at(&self, path: &[String], probe: &[String]) -> Result<(), ActionError> {
        if refused_at(self.fs, &self.excluded, path, probe) {
            return Err(ActionError::CannotSync(
                "the name is reserved on this device".into(),
            ));
        }
        Ok(())
    }
}

/// The items of `tree` beyond a limit of the profile of `rule` ([`crate::profiled`]), each with
/// everything below it; empty for a plain folder.
pub(crate) fn too_large_items(tree: &Tree, rule: &Excluded) -> BTreeSet<ItemId> {
    if rule.profile() == FolderProfile::Plain {
        return BTreeSet::new();
    }
    crate::profiled::cut(tree, rule.profile(), &|node| {
        crate::ignored::ignored_node(node, rule)
    })
    .too_large_items(tree)
}

/// Whether a disk operation on `path` is refused: an ignored name, or a place `excluded` covers
/// as the kind of entry the disk holds at `probe`. A kind that cannot be read is refused when
/// either kind would be, so a pattern for directories only (`cache/`) also stops the rename of a
/// directory, which a check as a file would let through.
fn refused_at(
    fs: &dyn FileSystem,
    excluded: &ExcludedPaths,
    path: &[String],
    probe: &[String],
) -> bool {
    if is_ignored_path(path) {
        return true;
    }
    match fs.stat(probe) {
        Ok(Some(stat)) => excluded.covers_entry(path, stat.kind == EntryType::Directory),
        _ => excluded.covers_entry(path, false) || excluded.covers_entry(path, true),
    }
}

impl DiskActions for FsDisk<'_> {
    /// Stores the item's synced and local rows and its file ID at once, in one transaction.
    /// The round stores its trees only when the apply ends; a process that died in between
    /// left a disk ahead of the index: a file that came in had a file ID the index did not know
    /// and no row in the local tree, so a move of it before the next scan read as a delete plus
    /// a new file, and the other device's version came back at the old place next to the moved
    /// one (fault simulation, seed 16); an edit of it read as a conflict with the version it
    /// came from. The round's own save writes the same rows once more, so a failed write here
    /// only leaves the old window open.
    fn settled(&mut self, item: &ItemId, synced: Option<&Node>, work: Option<&Node>) {
        let folder = *self.crypto.folder();
        let row = |node: Option<&Node>| match node {
            Some(node) => TreeDelta {
                upsert: vec![(*item, node.clone())],
                remove: Vec::new(),
            },
            None => TreeDelta {
                upsert: Vec::new(),
                remove: vec![*item],
            },
        };
        let file_id = match work {
            Some(_) => self.file_ids.get(item).copied(),
            None => None,
        };
        let batch = SaveBatch {
            synced: row(synced),
            local: row(work),
            file_ids: vec![(*item, file_id)],
            ..SaveBatch::default()
        };
        // Best effort by design (see above).
        let _ = self.store.save_folder(&folder, &batch);
    }

    /// Notes the local row of a file about to land (see [`DiskActions::landing`]); it is stored
    /// right before the file lands ([`FsDisk::store_landing`]). A crash between the rename and
    /// [`DiskActions::settled`] left a file the index did not know at all, and when another
    /// device then moved it, the scan took it for a new file next to the moved one (fault
    /// simulation, seed 619). With the row stored first, the scan finds the file as the item
    /// it is.
    fn landing(&mut self, item: &ItemId, node: &Node) {
        self.landing = Some((*item, node.clone()));
        self.landing_stored = false;
    }

    fn took_landing(&mut self) -> bool {
        self.landing = None;
        std::mem::take(&mut self.landing_stored)
    }

    fn order(&self, target: Option<&[String]>) -> u8 {
        crate::scope_lock::order(self.locks.profile(), target)
    }

    /// A move between two scopes of a notes folder is a move away from one and an arrival in
    /// the other: two operations, each under its own scope's lock, since only one is held at a
    /// time.
    fn splits_move(&self, from: &[String], to: &[String]) -> bool {
        match (self.locks.scope_of(from), self.locks.scope_of(to)) {
            (Some(a), Some(b)) => a != b,
            _ => false,
        }
    }

    fn create_dir(&mut self, path: &[String]) -> Result<(), ActionError> {
        use crate::scope_lock::order;
        let profile = self.locks.profile();
        self.in_order(path, order(profile, Some(path)), |d| {
            d.refuse_entry(path, true)?;
            d.hold(path)?;
            d.fs.create_dir(path)
                .map_err(|e| d.taken(path, action_error(e)))
        })
    }

    fn write_file(
        &mut self,
        item: &ItemId,
        path: &[String],
        version: &FileVersion,
        expect: Option<&FileVersion>,
    ) -> Result<(), ActionError> {
        use crate::scope_lock::order;
        let profile = self.locks.profile();
        self.in_order(path, order(profile, Some(path)), |d| {
            d.write_file_at(item, path, version, expect)
                .map_err(|e| d.taken(path, e))
        })
    }

    fn set_meta(
        &mut self,
        item: &ItemId,
        path: &[String],
        version: &FileVersion,
        expect: &FileVersion,
    ) -> Result<(), ActionError> {
        self.refuse(path)?;
        self.fs
            .set_meta(
                path,
                version.mtime_ms,
                version.executable,
                expect_of(expect, self.file_ids.get(item).copied()),
            )
            .map_err(action_error)
    }

    fn rename(&mut self, from: &[String], to: &[String]) -> Result<(), ActionError> {
        use crate::scope_lock::order;
        let profile = self.locks.profile();
        let at = if self.locks.scope_of(to).is_some() {
            to
        } else {
            from
        };
        self.in_order(at, order(profile, Some(to)), |d| {
            d.refuse_at(from, from)?;
            d.refuse_at(to, from)?;
            // Within one scope (or into or out of one, which the profile never asks for): that
            // scope's lock. Between two scopes the executor splits the move ([`Self::splits_move`]).
            match (d.locks.scope_of(from), d.locks.scope_of(to)) {
                (Some(a), Some(b)) if a != b => {
                    return Err(ActionError::Io(
                        "a move between two scopes in one step".into(),
                    ))
                }
                (Some(_), _) => d.hold(from)?,
                (None, _) => d.hold(to)?,
            }
            d.fs.rename(from, to)
                .map_err(|e| d.taken(to, action_error(e)))
        })
    }

    fn remove_file(
        &mut self,
        item: &ItemId,
        path: &[String],
        expect: &FileVersion,
    ) -> Result<(), ActionError> {
        use crate::scope_lock::order;
        let profile = self.locks.profile();
        self.in_order(path, order(profile, None), |d| {
            d.refuse(path)?;
            d.hold(path)?;
            // Another device deleted it: the recycle bin or the quarantine, never into nothing
            // (security review M2).
            d.fs.trash_file(item, path, expect_of(expect, d.file_ids.get(item).copied()))
                .map(|_| ())
                .map_err(action_error)
        })
    }

    fn remove_dir(&mut self, path: &[String]) -> Result<(), ActionError> {
        use crate::scope_lock::order;
        let profile = self.locks.profile();
        self.in_order(path, order(profile, None), |d| {
            d.refuse_entry(path, true)?;
            d.hold(path)?;
            match d.fs.remove_dir(path) {
                // Another device deleted the directory, and what keeps it on this disk is only what
                // this device never syncs (a `.git`, `desktop.ini`): it stays on the disk untouched,
                // and the delete counts as done, so the folder does not try again in every round
                // (`holds_only_ignored`; the scan does not take it in again either).
                Err(FsError::NotEmpty) if holds_only_ignored(d.fs, path, &d.excluded) => Ok(()),
                other => other.map_err(action_error),
            }
        })
    }

    fn park(&mut self, item: &ItemId, path: &[String]) -> Result<(), ActionError> {
        // The first half of a move away, of the lowest place: it never waits for another.
        self.in_order(path, 0, |d| {
            d.refuse_at(path, path)?;
            d.ensure_park_dir();
            d.hold(path)?;
            d.fs.rename(path, &Self::park_path(item))
                .map_err(action_error)
        })
    }

    fn unpark(&mut self, item: &ItemId, path: &[String]) -> Result<(), ActionError> {
        use crate::scope_lock::order;
        let profile = self.locks.profile();
        self.in_order(path, order(profile, Some(path)), |d| {
            d.refuse_at(path, &Self::park_path(item))?;
            d.hold(path)?;
            d.fs.rename(&Self::park_path(item), path)
                .map_err(|e| d.taken(path, action_error(e)))
        })
    }
}

/// Why a publish attempt did not go through.
enum PublishFailure {
    /// Another device won the compare-and-swap: pull and merge again.
    HeadMoved,
    /// The local disk changed under the upload: scan again.
    LocalChanged,
    /// The round's work budget is spent part way through an upload. Nothing was committed;
    /// what went up stays on the server (uploads without a commit are kept for a day) and the
    /// next round's missing-objects query skips it.
    Yielded,
    /// Everything is uploaded, but the commit waits ([`FolderSettings::publish_interval_ms`],
    /// [`FolderSettings::commit_allowance`]) until [`FolderSync::hold_until`].
    Held,
    /// Any other error.
    Error(SyncError),
}

impl From<SyncError> for PublishFailure {
    fn from(e: SyncError) -> Self {
        PublishFailure::Error(e)
    }
}

impl From<CodecError> for PublishFailure {
    fn from(e: CodecError) -> Self {
        PublishFailure::Error(e.into())
    }
}

impl From<NetError> for PublishFailure {
    fn from(e: NetError) -> Self {
        PublishFailure::Error(e.into())
    }
}

fn strs(path: &[String]) -> Vec<&str> {
    path.iter().map(String::as_str).collect()
}

/// `tops` with everything `tree` holds below them.
fn subtrees(tree: &Tree, tops: &BTreeSet<ItemId>) -> BTreeSet<ItemId> {
    let mut out = tops.clone();
    let mut open: Vec<ItemId> = tops.iter().copied().collect();
    while let Some(id) = open.pop() {
        open.extend(tree.children(&id).filter(|c| out.insert(**c)));
    }
    out
}

/// The keys of a name by which two spellings may be one entry on a disk that does not tell
/// them apart; ask the disk ([`never_syncs_at`]).
fn folded(name: &str) -> [String; 3] {
    let keys = case_keys(name);
    [keys.lower, keys.fold, keys.upper]
}

/// The items of `tree` at `places`, by the exact name, else under another spelling of it.
fn items_at(tree: &Tree, places: &[Vec<String>]) -> BTreeSet<ItemId> {
    if places.is_empty() {
        return BTreeSet::new();
    }
    let index = NameIndex::new(tree);
    // The other spellings once per directory: each link comparing with every entry beside it
    // took seconds with thousands of both.
    let mut spellings: HashMap<ItemId, [HashMap<String, ItemId>; 3]> = HashMap::new();
    let find = |path: &Vec<String>| {
        let (name, dir) = path.split_last()?;
        let parent = if dir.is_empty() {
            ROOT
        } else {
            index.lookup_exact(dir)?
        };
        index.child_exact(&parent, name).or_else(|| {
            let there = spellings
                .entry(parent)
                .or_insert_with(|| children_by_spelling(tree, &parent));
            let keys = folded(name);
            let same = keys.iter().zip(there.iter());
            same.filter_map(|(key, ids)| ids.get(key)).min().copied()
        })
    };
    places.iter().filter_map(find).collect()
}

/// The children of `parent` by each of their case keys, in the order of [`folded`]; of several
/// with the same key the one with the smallest ID.
fn children_by_spelling(tree: &Tree, parent: &ItemId) -> [HashMap<String, ItemId>; 3] {
    let mut out: [HashMap<String, ItemId>; 3] = Default::default();
    for id in tree.children(parent) {
        let Some(node) = tree.get(id) else {
            continue;
        };
        for (ids, key) in out.iter_mut().zip(folded(&node.name)) {
            ids.entry(key).or_insert(*id);
        }
    }
    out
}

/// Whether the disk finds an entry that never syncs at `path`.
fn never_syncs_at(fs: &dyn FileSystem, path: &[String]) -> bool {
    matches!(fs.stat(path), Ok(Some(s)) if !matches!(s.kind, EntryType::File | EntryType::Directory))
}

impl FolderSync {
    // -- Life cycle -------------------------------------------------------------------------

    /// A folder this device starts to sync now, at a place that may already hold files (the
    /// first round is then the join of ADR 0001, section 3).
    pub fn new(account: &Account, folder: FolderId, name: &str) -> Self {
        Self {
            folder,
            remote: Tree::new(),
            synced: Tree::new(),
            local: Tree::new(),
            file_ids: BTreeMap::new(),
            file_ids_dirty: BTreeMap::new(),
            meta: FolderMeta {
                name: name.to_owned(),
                fresh_index: true,
                ..FolderMeta::default()
            },
            view: FolderView::new(*account.id(), folder),
            scan_scope: ScanScope::Full,
            too_large_at: None,
            last_action: None,
            rehash: BTreeSet::new(),
            local_known: false,
            applied_timeline: 0,
            budget: None,
            upload_left: None,
            deferred: BTreeMap::new(),
            partial_hashes: BTreeMap::new(),
            recheck: BTreeSet::new(),
            jobs: Vec::new(),
            job_build: None,
            remembered: BTreeSet::new(),
            fetch: None,
            partial_downloads: BTreeMap::new(),
            held_up: BTreeMap::new(),
            held_down: BTreeMap::new(),
            locked_scopes: crate::scope_lock::LockedScopes::default(),
            order_failing: BTreeMap::new(),
            known_present: BTreeSet::new(),
            leftovers: Leftovers::new(),
            pending: None,
            stage: None,
            reached: None,
            pending_scan: None,
            stray_rows: BTreeSet::new(),
            planning: None,
            plan_drops: 0,
            lanes: JobLanes::default(),
            yielded: false,
            round_seq: 0,
            upload_until: None,
            last_stage_ms: None,
            pull_due: true,
            quiet: false,
            in_round: false,
            sending_in_flight: None,
            saved_meta: None,
            hashed_in_scan: false,
            preparation: None,
            scanning: false,
            publish_tokens: PUBLISH_BURST,
            publish_filled_ms: None,
            hold_until: None,
            stop_unsaved: None,
            hold_set_ms: 0,
            gated: false,
            commits_left: None,
            commits_sent: 0,
            round_commits: 0,
            cut: false,
            ignore: ignore::IgnoreState::default(),
            profile: account.folder_profile(&folder),
            profile_held: BTreeSet::new(),
            occupied: BTreeSet::new(),
            occupied_edition: 0,
            walked_all: false,
            moved_along: Vec::new(),
            mac_key: None,
            pending_macs: BTreeMap::new(),
            mac_fill_due: None,
            mac_tried: BTreeSet::new(),
        }
    }

    /// The folder from the local index.
    pub fn load(
        account: &Account,
        folder: FolderId,
        store: &dyn Store,
    ) -> Result<Option<Self>, SyncError> {
        let Some(stored) = store.load_folder(&folder)? else {
            return Ok(None);
        };
        let meta: FolderMeta =
            serde_json::from_slice(&stored.meta).map_err(|e| SyncError::Corrupt(e.to_string()))?;
        let view = FolderView::restore(
            *account.id(),
            folder,
            meta.chain.iter().map(ChainEntry::from).collect(),
            meta.marks.iter().copied().collect(),
            meta.discarded.iter().copied().collect(),
        )?;
        // An index written before a name joined the ignore list (a `.git` of version 0.1.0)
        // holds it in the local tree; it leaves at once, not only with the first scan, so no
        // command that works on the local tree (such as "keep this version" of a conflict)
        // reaches it in between (security review of the `.git` exclusion, N1).
        // The same holds for a directory this device excludes.
        let mut local = Tree::from_nodes(stored.local);
        let ignore = ignore::IgnoreState::of(
            meta.ignore_rules.as_deref(),
            meta.global_ignore_rules.as_deref(),
        );
        let profile = account.folder_profile(&folder);
        let rule = meta
            .exclusions
            .rule()
            .with_file(ignore.rules())
            .with_profile(profile);
        let dropped = ignored_items(&local, &rule);
        remove_ignored(&mut local, &rule);
        let mut file_ids: BTreeMap<ItemId, u128> = stored.file_ids.into_iter().collect();
        let mut file_ids_dirty = BTreeMap::new();
        for id in &dropped {
            if file_ids.remove(id).is_some() {
                file_ids_dirty.insert(*id, None);
            }
        }
        let saved_meta = Some(stored.meta.clone());
        let mut loaded = Self {
            folder,
            remote: Tree::from_nodes(stored.remote),
            synced: Tree::from_nodes(stored.synced),
            file_ids,
            file_ids_dirty,
            view,
            scan_scope: ScanScope::Full,
            too_large_at: None,
            last_action: None,
            rehash: BTreeSet::new(),
            local_known: !local.is_empty(),
            local,
            applied_timeline: meta.timeline.len(),
            meta,
            budget: None,
            upload_left: None,
            deferred: BTreeMap::new(),
            partial_hashes: BTreeMap::new(),
            recheck: BTreeSet::new(),
            jobs: Vec::new(),
            job_build: None,
            remembered: BTreeSet::new(),
            fetch: None,
            partial_downloads: BTreeMap::new(),
            held_up: BTreeMap::new(),
            held_down: BTreeMap::new(),
            locked_scopes: crate::scope_lock::LockedScopes::default(),
            order_failing: BTreeMap::new(),
            known_present: BTreeSet::new(),
            leftovers: Leftovers::new(),
            pending: None,
            stage: None,
            reached: None,
            pending_scan: None,
            stray_rows: BTreeSet::new(),
            planning: None,
            plan_drops: 0,
            lanes: JobLanes::default(),
            yielded: false,
            round_seq: 0,
            upload_until: None,
            last_stage_ms: None,
            pull_due: true,
            quiet: false,
            in_round: false,
            sending_in_flight: None,
            saved_meta,
            hashed_in_scan: false,
            preparation: None,
            scanning: false,
            publish_tokens: PUBLISH_BURST,
            publish_filled_ms: None,
            hold_until: None,
            stop_unsaved: None,
            hold_set_ms: 0,
            gated: false,
            commits_left: None,
            commits_sent: 0,
            round_commits: 0,
            cut: false,
            ignore,
            profile,
            profile_held: BTreeSet::new(),
            occupied: BTreeSet::new(),
            occupied_edition: 0,
            walked_all: false,
            moved_along: Vec::new(),
            mac_key: None,
            pending_macs: BTreeMap::new(),
            mac_fill_due: None,
            mac_tried: BTreeSet::new(),
        };
        // What the window shows until the first scan of the disk finds them again.
        loaded.occupied = loaded.occupied_by_path();
        Ok(Some(loaded))
    }

    fn save(&mut self, store: &mut dyn Store) -> Result<(), SyncError> {
        // A stop reason of a newer version: its stored state is the newer version's, and this
        // one writes none of it, so nothing of it is lost or rewritten as `Unknown`.
        if self.meta.state == FolderState::Stopped(StopReason::Unknown) {
            return Ok(());
        }
        self.meta.chain = self.view.chain().iter().map(ChainRec::from).collect();
        self.meta.marks = self.view.marks().iter().map(|(k, v)| (*k, *v)).collect();
        self.meta.discarded = self.view.discarded().iter().copied().collect();
        // The stop of the start is over once the folder left it (found or downloaded again); a
        // later stop as missing is the folder's own and is stored.
        if self.meta.state != FolderState::Stopped(StopReason::MarkerMissing) {
            self.stop_unsaved = None;
        }
        let meta = match self.stop_unsaved {
            Some(stored) if self.meta.state == FolderState::Stopped(StopReason::MarkerMissing) => {
                let mut kept = self.meta.clone();
                kept.state = stored;
                serde_json::to_vec(&kept)
            }
            _ => serde_json::to_vec(&self.meta),
        }
        .map_err(|e| SyncError::Corrupt(e.to_string()))?;
        let mut stray = self.take_stray_rows();
        let mut batch = SaveBatch {
            remote: self.remote.take_delta(),
            synced: self.synced.take_delta(),
            local: self.local.take_delta(),
            file_ids: std::mem::take(&mut self.file_ids_dirty)
                .into_iter()
                .collect(),
            meta: None,
        };
        let meta_changed = self.saved_meta.as_deref() != Some(meta.as_slice());
        let rows = [&batch.remote, &batch.synced, &batch.local]
            .iter()
            .any(|d| !d.upsert.is_empty() || !d.remove.is_empty())
            || !batch.file_ids.is_empty()
            || !stray.is_empty();
        // A round saves after every step; most of them change nothing in an idle folder, and
        // an unchanged state is not written again (finding F of the second performance review).
        if !meta_changed && !rows {
            return Ok(());
        }
        // A change stored outside a round is the person's action (a decision, a restore, a
        // pause): the work kept part way goes first, so the rows a dropped scan stored ahead of
        // its tree leave the index in this very write (security review of the stepwise
        // planning, N1); before, they stayed until the next one.
        if !self.in_round {
            self.drop_pending_work();
            stray.extend(self.take_stray_rows());
        }
        batch.local.remove.extend(stray.iter().copied());
        batch.file_ids.extend(
            stray
                .iter()
                .filter(|id| !self.file_ids.contains_key(*id))
                .map(|id| (*id, None)),
        );
        if meta_changed {
            batch.meta = Some(meta.clone());
        }
        if let Err(e) = store.save_folder(&self.folder, &batch) {
            self.stray_rows.extend(stray);
            return Err(e.into());
        }
        if meta_changed {
            self.saved_meta = Some(meta);
        }
        // The next round plans again and is not skipped.
        if !self.in_round {
            self.quiet = false;
            self.pending = None;
            self.stage = None;
        }
        Ok(())
    }

    /// Stores the folder's state now.
    pub(crate) fn save_state(&mut self, store: &mut dyn Store) -> Result<(), SyncError> {
        self.save(store)
    }

    /// Shrinks the folder's caches in the local index to what this device still uses (security
    /// review, MEDIUM 3; the engine calls it with the hourly scan): before, every plaintext,
    /// object ID and chunk list ever seen stayed until the folder was removed. Kept are
    ///
    /// - the object IDs of the remote and the local tree, found by encoding them against the
    ///   cache (nothing is uploaded), so the next publish seals no unchanged node again;
    /// - the plaintexts and object IDs of the nodes and manifests reachable from the remote
    ///   root, the last fully synced head and every commit of the timeline seen within
    ///   [`HISTORY_CACHE_MS`], so the history opens without the network as before;
    /// - the chunk lists of every file of the three trees, which a download, the next
    ///   publish and the scan need, and which cannot all be fetched again (local contents).
    ///
    /// What goes is a cache: a restore of an older commit fetches its nodes and manifests
    /// from the server again, and the chunk lists come with them. A tree that does not encode
    /// (a chunk list missing already) leaves everything as it is.
    pub fn prune_cache(&self, cx: &mut Ctx<'_>) -> Result<u64, SyncError> {
        let now = cx.clock.now_ms();
        let chain_generation = self.view.frontier().map(|f| f.generation);
        // Only the cache: a folder its profile holds keeps it pruned as well.
        let crypto = cx
            .account
            .folder_crypto_any_profile(&self.folder, chain_generation)?;
        let mut objects = BTreeSet::new();
        for tree in [&self.remote, &self.local] {
            match codec::encode(tree, &crypto, cx.store, cx.entropy) {
                Ok(encoded) => objects.extend(encoded.reachable),
                Err(CodecError::UnknownContent) => return Ok(0),
                Err(e) => return Err(e.into()),
            }
        }
        let roots: Vec<ObjectId> = self
            .meta
            .remote_root
            .into_iter()
            .chain(self.meta.sync_base.map(|b| b.root))
            .chain(
                self.meta
                    .timeline
                    .iter()
                    .filter(|t| now.saturating_sub(t.seen_at_ms) < HISTORY_CACHE_MS)
                    .map(|t| t.root),
            )
            .collect();
        objects.extend(codec::cached_reachable(&roots, &self.folder, cx.store)?);
        // The objects of the publish under way that landed already: its commit counts on them.
        objects.extend(self.remembered.iter().copied());
        let mut contents: BTreeSet<ContentKey> = [&self.remote, &self.synced, &self.local]
            .into_iter()
            .flat_map(|t| {
                t.iter()
                    .filter_map(|(_, n)| n.kind.file().map(|v| v.content))
            })
            .collect();
        // A scan kept while it hashes holds versions whose chunk lists are in the index but in
        // no tree yet; the publish after the scan needs them. A kept walk holds none, and the
        // lists of a scan dropped since are no one's and go with this pruning.
        match &self.pending_scan {
            Some(PendingScan {
                stage: ScanStage::Hash(h),
                ..
            }) => contents.extend(h.versions.values().map(|v| v.content)),
            Some(PendingScan {
                stage: ScanStage::End(e),
                ..
            }) => contents.extend(e.contents.iter().copied()),
            _ => {}
        }
        Ok(cx.store.retain_cache(&self.folder, &objects, &contents)?)
    }

    /// Writes the root marker (when the person sets the folder up at a place).
    pub fn write_marker(&self, fs: &dyn FileSystem) -> Result<(), SyncError> {
        match fs.create_dir(&[RESERVED_ROOT_DIR.to_owned()]) {
            Ok(()) | Err(FsError::Exists) => {}
            Err(e) => return Err(e.into()),
        }
        let content = self.folder.to_hex().into_bytes();
        let path = marker_path();
        let replace = fs.stat(&path)?.map(|s| Expect {
            size: s.size,
            mtime_ms: s.mtime_ms,
            file_id: s.file_id,
        });
        fs.write_atomic(
            &path,
            &mut |w| {
                w.write_all(&content)
                    .map_err(|e| FsError::Io(e.to_string()))
            },
            0,
            false,
            replace,
        )?;
        Ok(())
    }

    fn marker_ok(&self, fs: &dyn FileSystem) -> bool {
        let path = marker_path();
        let mut buf = [0u8; 64];
        match fs.read_at(&path, 0, &mut buf) {
            Ok(n) => &buf[..n] == self.folder.to_hex().as_bytes(),
            Err(_) => false,
        }
    }

    // -- Accessors --------------------------------------------------------------------------

    /// The folder ID.
    pub fn id(&self) -> &FolderId {
        &self.folder
    }

    /// The metadata.
    pub fn meta(&self) -> &FolderMeta {
        &self.meta
    }

    /// The remote tree.
    pub fn remote(&self) -> &Tree {
        &self.remote
    }

    /// The synced tree.
    pub fn synced(&self) -> &Tree {
        &self.synced
    }

    /// The local tree.
    pub fn local(&self) -> &Tree {
        &self.local
    }

    /// Puts an entry into the synced and the local tree as a device of an older version left
    /// them in its index, for tests of an upgrade: version 0.1.0 synced `.git`, so the index of
    /// such a device holds it in both trees.
    #[cfg(any(test, feature = "test-support"))]
    pub fn insert_as_synced_before_upgrade(&mut self, id: ItemId, node: Node) {
        self.synced.insert(id, node.clone());
        self.local.insert(id, node);
    }

    /// The bytes of the folder's files on this disk as the local tree holds them, so the window
    /// can show a size without walking the disk again; None until the tree shows the disk.
    pub fn local_bytes(&self) -> Option<u64> {
        self.local_known.then(|| self.local.file_bytes())
    }

    /// The files of the folder on this disk and their bytes, in one pass: the local tree plus
    /// the new files the last scan left unhashed at its budget ([`Self::deferred`]), so the
    /// numbers do not jump during a large first scan. None until the tree shows the disk.
    pub fn local_stats(&self) -> Option<(u64, u64)> {
        if !self.local_known {
            return None;
        }
        let (files, bytes) = self.local.file_stats();
        let (waiting, waiting_bytes) = self.deferred();
        Some((
            files.saturating_add(waiting),
            bytes.saturating_add(waiting_bytes),
        ))
    }

    /// The verified chain.
    pub fn view(&self) -> &FolderView {
        &self.view
    }

    /// The explicit state.
    pub fn state(&self) -> FolderState {
        self.meta.state
    }

    /// Paths the watcher reported as changed (below the root); the next scan reads them. Past
    /// [`crate::watch::MAX_CHANGED_PATHS`] (changes that pile up while rounds wait) the next
    /// scan reads everything instead.
    pub fn note_changes(&mut self, paths: impl IntoIterator<Item = Vec<String>>) {
        // Changes in a directory this device excludes are none of its business: an
        // `npm install` writes thousands of files there, and none of them starts a round.
        let excluded = self.excluded().paths_in(&self.local);
        if let ScanScope::Paths(set) = &mut self.scan_scope {
            set.extend(paths.into_iter().filter(|p| !excluded.covers(p)));
            if set.len() > crate::watch::MAX_CHANGED_PATHS {
                self.scan_scope = ScanScope::Full;
            }
        }
    }

    /// The next scan reads every directory (hourly, or after the watcher lost events).
    pub fn request_full_scan(&mut self) {
        self.scan_scope = ScanScope::Full;
    }

    /// The next round pulls the server's commits (with [`FolderSettings::pull_on_demand`]).
    pub fn request_pull(&mut self) {
        self.pull_due = true;
    }

    /// The change feed reports `sequence` as the folder's head on the server: the next round
    /// pulls unless that is the head this device already has (its own commit, say). A sequence
    /// below this device's is pulled as well, so an older state is noticed.
    pub fn note_remote_head(&mut self, sequence: u64) {
        if self.view.frontier().map(|f| f.sequence) != Some(sequence) {
            self.pull_due = true;
        }
    }

    /// Whether a round now has anything to do. A folder whose last round ended in sync, with no
    /// change on disk reported since, no head on the server to pull, nothing waiting (hashes,
    /// an upload, a repair) and nothing stored by the person since, is skipped by the engine
    /// (finding F of the second performance review). The root marker is still read every time
    /// (one small read), since no watcher reports its loss and a round stops the folder then. A
    /// paused or stopped folder's round does nothing either, except a folder stopped as too
    /// large that may try again.
    pub fn wants_round(&self, fs: &dyn FileSystem, now: i64) -> bool {
        // A held commit waits for its time; a head to pull, or files still waiting for their
        // hash, come in between (the scan goes on while the commit waits).
        if self
            .hold_until
            .is_some_and(|at| now < at && now >= self.hold_set_ms)
            && !self.pull_due
            && self.deferred.is_empty()
            && self.recheck.is_empty()
            && self.pending_scan.is_none()
            && self.planning.is_none()
        {
            return false;
        }
        match self.meta.state {
            FolderState::Active => {
                !self.quiet
                    || self.ignore.due().is_some_and(|at| now >= at)
                    || self.pull_due
                    || self.meta.full_next
                    || self.pending.is_some()
                    || self.pending_scan.is_some()
                    || self.planning.is_some()
                    || !self.deferred.is_empty()
                    || !self.recheck.is_empty()
                    || !self.rehash.is_empty()
                    || !matches!(&self.scan_scope, ScanScope::Paths(p) if p.is_empty())
                    || !self.marker_ok(fs)
            }
            FolderState::Stopped(StopReason::LocalTooLarge) => self.retry_too_large(now),
            _ => false,
        }
    }

    /// The commit calls the last round sent, also when it failed, for the engine's commit
    /// budget of the device.
    pub fn round_commits(&self) -> u32 {
        self.round_commits
    }

    /// When a held publish of this folder is due ([`RoundReport::held_until`]).
    pub fn hold_until(&self) -> Option<i64> {
        self.hold_until
    }

    /// When a change of the ignore file that waits for its minute is due
    /// ([`ignore::IGNORE_REAPPLY_MS`]).
    pub fn ignore_due(&self) -> Option<i64> {
        self.ignore.due()
    }

    /// Whether the folder is active and its last round ended in sync with nothing changed
    /// since: a skipped round of it counts as in sync.
    pub fn quiet(&self) -> bool {
        self.meta.state == FolderState::Active && self.quiet
    }

    /// Pauses or resumes.
    pub fn set_paused(&mut self, paused: bool, store: &mut dyn Store) -> Result<(), SyncError> {
        self.meta.state = match (paused, self.meta.state) {
            (true, FolderState::Active) => FolderState::Paused,
            (false, FolderState::Paused) => FolderState::Active,
            (_, other) => other,
        };
        self.save(store)
    }

    /// Stops an active folder as missing without storing it: its place did not open when the
    /// engine started. Finding it again (`relocate_folder`) or downloading it again clears the
    /// stop; a place that opens at the next start needs neither, since every save writes the
    /// state from before the stop while it lasts ([`Self::save`]).
    pub fn stop_missing(&mut self) {
        if self.meta.state == FolderState::Active {
            self.meta.state = FolderState::Stopped(StopReason::MarkerMissing);
            self.stop_unsaved = Some(FolderState::Active);
        }
    }

    /// Clears a stop after the person fixed its cause (the marker is back).
    pub fn clear_stop(&mut self, store: &mut dyn Store) -> Result<(), SyncError> {
        if matches!(
            self.meta.state,
            FolderState::Stopped(StopReason::MarkerMissing)
        ) {
            self.meta.state = FolderState::Active;
        }
        self.save(store)
    }

    /// The person's decision on held deletes: restore them or let them go.
    pub fn resolve_held(
        &mut self,
        restore: bool,
        store: &mut dyn Store,
    ) -> Result<usize, SyncError> {
        let held = std::mem::take(&mut self.meta.held);
        let n = held.len();
        if restore {
            self.meta.restore.extend(held);
        } else {
            self.meta.approved.extend(held);
        }
        // A decision starts the long window again.
        self.meta.long_deletes.clear();
        self.save(store)?;
        Ok(n)
    }

    /// The files among the held incoming deletes (the number the question shows).
    pub fn incoming_held_files(&self) -> usize {
        self.meta
            .incoming_held
            .iter()
            .filter(|id| self.synced.get(id).is_some_and(|n| !n.is_dir()))
            .count()
    }

    /// "Delete here too" for the held incoming deletes: exactly the held items pass the guard,
    /// and only when `revision` is the state the person was shown; deletes held since ask
    /// again. Returns the files approved.
    pub fn approve_incoming(
        &mut self,
        revision: u64,
        store: &mut dyn Store,
    ) -> Result<usize, SyncError> {
        if revision != self.meta.incoming_revision {
            return Err(SyncError::Invalid("the held deletes changed"));
        }
        let n = self.incoming_held_files();
        let held = std::mem::take(&mut self.meta.incoming_held);
        self.meta.incoming_approved.extend(held);
        self.meta.incoming_devices.clear();
        // A decision starts the long window again.
        self.meta.recent_incoming.clear();
        self.save(store)?;
        Ok(n)
    }

    /// "Restore on all devices" for the held incoming deletes: a new commit on the current head
    /// puts every held item that is still gone back at its place, from this device's synced
    /// tree (the files are still on this disk, so their content can be uploaded again). An
    /// item that is back already stays as it is. Returns the files that came back.
    pub fn restore_incoming(&mut self, cx: &mut Ctx<'_>) -> Result<u64, SyncError> {
        self.pull(cx)?;
        let date = date_label(cx.clock.now_ms(), cx.settings.tz_offset_minutes);
        let base = self.synced.clone();
        let (files, dirs): (Vec<ItemId>, Vec<ItemId>) = self
            .meta
            .incoming_held
            .iter()
            .filter(|id| base.contains(id))
            .partition(|id| base.get(id).is_some_and(|n| !n.is_dir()));
        // A directory comes back with its first file, an empty one on its own. One whose
        // entries moved elsewhere stays gone: grafting its subtree would bring them twice.
        let empty_dirs: Vec<ItemId> = dirs
            .into_iter()
            .filter(|id| base.children(id).next().is_none())
            .collect();
        let mut tree = self.remote.clone();
        // A held item another device moved into a Git directory is in the server's tree, below
        // `.git`: it goes back to its place instead (security review of the `.git` move, M2).
        // The topmost of them carries its subtree along. Where the place is gone or its name
        // taken meanwhile, it stays below `.git`: it still leaves the disk, so the next round
        // holds it again and the person is asked anew about what is left.
        let in_git = ignored_items(&tree, &self.excluded());
        let mut moved_back = 0u64;
        for item in &self.meta.incoming_held {
            let (Some(node), true) = (base.get(item), in_git.contains(item)) else {
                continue;
            };
            if self.meta.incoming_held.contains(&node.parent) && in_git.contains(&node.parent) {
                continue;
            }
            let place_held =
                node.parent == ROOT || tree.get(&node.parent).is_some_and(Node::is_dir);
            let name_free = tree
                .colliding_children(&node.parent, &node.name, item)
                .is_empty();
            if place_held && name_free {
                moved_back += tree
                    .subtree(item)
                    .iter()
                    .filter(|id| base.get(id).is_some_and(|n| !n.is_dir()))
                    .count() as u64;
                tree.insert(*item, node.clone());
            }
        }
        for item in files.iter().chain(empty_dirs.iter()) {
            if tree.contains(item) {
                continue;
            }
            let mut ids = EntropyIds::new(cx.entropy);
            tree = graft(&tree, &base, item, &cx.settings.words, &date, &mut ids)?.0;
            ids.check()?;
        }
        let back = tree
            .iter()
            .filter(|(id, n)| !n.is_dir() && !self.remote.contains(id))
            .count() as u64
            + moved_back;
        let tree = carry_ignored(&tree, &self.remote, &self.excluded());
        if tree != self.remote {
            self.publish_tree(cx, tree)?;
            // Brought back from a question, not an action with its own undo.
            self.last_action = None;
        }
        self.meta.incoming_held.clear();
        self.meta.incoming_devices.clear();
        self.meta.recent_incoming.clear();
        self.save(cx.store)?;
        Ok(back)
    }

    /// Whether disk, server and synced tree agree (cannot-sync items aside).
    pub fn in_sync(&self) -> bool {
        self.in_sync_without(&BTreeSet::new())
    }

    /// [`Self::in_sync`] with the items `held` left out.
    fn in_sync_without(&self, held: &BTreeSet<ItemId>) -> bool {
        let left_alone = self.left_alone();
        let skip = |id: &ItemId| {
            self.meta.cannot_sync.contains_key(id)
                || left_alone.contains(id)
                || held.contains(id)
                || self.profile_held.contains(id)
        };
        // Ignored entries (a `.git` an older device synced) are on the server's tree and never
        // on this disk; they keep no folder from being in sync (`crate::ignored`). Nor do the
        // directories this device excludes, nor what is too large for the folder's profile.
        let rule = self.excluded();
        let strip = |t: &Tree| -> Vec<(ItemId, Node)> {
            let ignored = ignored_items(t, &rule);
            let too_large = too_large_items(t, &rule);
            t.iter()
                .filter(|(id, _)| !skip(id) && !ignored.contains(id) && !too_large.contains(id))
                .map(|(id, n)| (*id, n.clone()))
                .collect()
        };
        strip(&self.remote) == strip(&self.synced) && strip(&self.synced) == strip(&self.local)
    }

    /// The items a link, a cloud placeholder, a system file or the like on this disk keeps as
    /// they are: those held at its place, what the server has below them or at that place, and
    /// the directories one side keeps only for them. They wait for nothing, so they count
    /// neither against "in sync" nor as work left.
    pub fn left_alone(&self) -> BTreeSet<ItemId> {
        let mut out = subtrees(&self.remote, &self.occupied);
        out.extend(subtrees(&self.synced, &self.occupied));
        if !self.occupied.is_empty() {
            for (from, to) in [
                (&self.local, &self.remote),
                (&self.remote, &self.local),
                (&self.synced, &self.local),
            ] {
                let above = crate::planner::held_ancestors(from, to, &self.occupied);
                out.extend(above);
            }
        }
        let blocked: BTreeSet<ItemId> = self
            .meta
            .cannot_sync
            .iter()
            .filter(|(_, reason)| *reason == CANNOT_SYNC_OCCUPIED)
            .map(|(id, _)| *id)
            .collect();
        out.extend(subtrees(&self.remote, &blocked));
        out
    }

    // -- The round --------------------------------------------------------------------------

    /// One round of the control loop (module docs). With a work budget
    /// ([`FolderSettings::work_budget_ms`]) the round may stop early at a clean point:
    /// within its scan ([`FolderSync::scan`]), after the scan before the plan when a command
    /// waits, between two object uploads before the commit, or between two downloaded files.
    /// Then [`RoundReport::more`] is set and the next round carries on from what is stored, the
    /// scan it kept and what the server already holds; nothing is committed half.
    pub fn round(&mut self, cx: &mut Ctx<'_>) -> Result<RoundReport, SyncError> {
        self.round_with(cx, cx.settings.work_budget_ms, true)
    }

    /// [`Self::round`] with the budget `budget_ms` (`None`: to its end).
    fn round_with(
        &mut self,
        cx: &mut Ctx<'_>,
        budget_ms: Option<i64>,
        gated: bool,
    ) -> Result<RoundReport, SyncError> {
        let now = cx.clock.now_ms();
        self.budget = budget_ms.map(|ms| {
            let slice = ms.max(1);
            Budget {
                until: now.saturating_add(slice),
                slice,
            }
        });
        self.cut = false;
        self.round_seq = self.round_seq.wrapping_add(1);
        self.upload_until = None;
        self.in_round = true;
        self.gated = gated;
        self.commits_left = if gated {
            cx.settings.commit_allowance
        } else {
            None
        };
        self.commits_sent = 0;
        let result = self.round_inner(cx);
        // Whatever the round made synced takes its content MAC now, also from a round that
        // failed after its commit or its writes.
        self.store_pending_macs(cx.fs, cx.store);
        // The walk is over either way, unless it waits for the next round; a live snapshot
        // showed it while it ran.
        if !matches!(
            &self.pending_scan,
            Some(PendingScan {
                stage: ScanStage::Walk(_) | ScanStage::Identify(_),
                ..
            })
        ) {
            self.scanning = false;
        }
        self.gated = false;
        self.commits_left = None;
        self.round_commits = std::mem::take(&mut self.commits_sent);
        self.in_round = false;
        self.budget = None;
        let more = std::mem::take(&mut self.cut);
        match result {
            Ok(mut report) => {
                report.more |= more;
                // Files waiting for their hash, or a round cut short, are not in sync yet.
                report.in_sync &= !report.more && self.deferred.is_empty();
                if !report.more {
                    self.upload_left = None;
                }
                // Files held back for looking encrypted keep the folder out of sync for up to a
                // day; with nothing else left it is quiet, so the engine does not plan it again
                // every pass. A change, a pull or the hourly scan wakes it, and the hourly scan
                // lets the files go once their window is over.
                self.quiet = report.in_sync
                    || (!report.more
                        && self.deferred.is_empty()
                        && !self.meta.suspicious.is_empty()
                        && self.in_sync_without(&self.held_suspicious()));
                report.commits = self.round_commits;
                report.held_until = self.hold_until;
                // In sync: the background pass fills the MACs older entries lack, a few at a
                // time ([`Self::fill_content_macs`]).
                if report.in_sync {
                    self.release_leftovers(cx);
                    self.fill_content_macs(cx);
                }
                Ok(report)
            }
            Err(e) => {
                self.upload_left = None;
                self.quiet = false;
                self.pull_due = true;
                Err(e)
            }
        }
    }

    /// Bytes the current upload still has to send, while one is under way or waits for the
    /// next round ([`FolderSettings::work_budget_ms`]); `None` when no upload is pending.
    pub fn upload_left(&self) -> Option<u64> {
        self.upload_left
    }

    /// The key of the window's numbers of this folder ([`SummaryKey`]).
    pub fn summary_key(&self) -> SummaryKey {
        SummaryKey {
            trees: (
                self.local.edition(),
                self.synced.edition(),
                self.remote.edition(),
            ),
            local_known: self.local_known,
            state: self.meta.state,
            deferred: self.deferred(),
            upload_left: self.upload_left,
            cannot_sync: self.meta.cannot_sync.keys().copied().collect(),
            occupied: self.occupied_edition,
        }
    }

    /// New files the last scan left unhashed at its budget: how many and their bytes. They are
    /// not in the local tree yet, so without them a large first scan reads as up to date.
    pub fn deferred(&self) -> (u64, u64) {
        let add =
            |(n, b): (u64, u64), stat: &Stat| (n.saturating_add(1), b.saturating_add(stat.size));
        // A scan kept while it hashes: its new files are in no tree yet, hashed or not, and the
        // last scan's list of waiting files is among them; they count as waiting meanwhile, so a
        // folder never reads as up to date while a scan of new files goes on.
        if let Some(PendingScan {
            stage: ScanStage::End(e),
            ..
        }) = &self.pending_scan
        {
            return e.waiting;
        }
        if let Some(PendingScan {
            stage: ScanStage::Hash(h),
            ..
        }) = &self.pending_scan
        {
            let new = h
                .job_items
                .iter()
                .filter(|(_, prev, _)| prev.is_none())
                .map(|(_, _, stat)| stat);
            return new.chain(h.deferred.values()).fold((0, 0), add);
        }
        self.deferred.values().fold((0, 0), add)
    }

    /// The folder's local work for the window ([`FolderPhase`]): the first walk, or a
    /// preparation that spans rounds, with the bytes already read of large files hashed in
    /// parts. Idle while the folder is not active, so a pause or a stop shows its own status.
    pub fn phase(&self) -> FolderPhase {
        if self.meta.state != FolderState::Active {
            return FolderPhase::Idle;
        }
        if self.scanning {
            return FolderPhase::Scanning;
        }
        match &self.preparation {
            Some(p) => p.phase(
                self.partial_hashes
                    .values()
                    .fold(0u64, |sum, h| sum.saturating_add(h.bytes_read())),
            ),
            None => FolderPhase::Idle,
        }
    }

    /// Whether the round's budget is spent at `until`, or a command waits for the engine
    /// thread ([`FolderSettings::interrupt`]); a round without a budget never is.
    fn spent(cx: &Ctx<'_>, until: Option<i64>) -> bool {
        until.is_some_and(|u| cx.clock.now_ms() >= u || cx.settings.interrupt.pending())
    }

    /// Whether a command waits and the scan that `began` then has worked long enough in this
    /// round to stop for it ([`FolderSettings::scan_yield_ms`]).
    fn yields(cx: &Ctx<'_>, began: std::time::Instant) -> bool {
        cx.settings.interrupt.pending()
            && began.elapsed() >= std::time::Duration::from_millis(cx.settings.scan_yield_ms)
    }

    /// [`Self::spent`] for a scan: at `until`, or for a waiting command once it may stop for one
    /// ([`Self::yields`]); never without a budget.
    fn stops(cx: &Ctx<'_>, until: Option<i64>, began: std::time::Instant) -> bool {
        until.is_some_and(|u| cx.clock.now_ms() >= u || Self::yields(cx, began))
    }

    fn round_inner(&mut self, cx: &mut Ctx<'_>) -> Result<RoundReport, SyncError> {
        let mut report = RoundReport::default();
        if self.meta.state == FolderState::Stopped(StopReason::LocalTooLarge) {
            if !self.retry_too_large(cx.clock.now_ms()) {
                return Ok(report);
            }
            self.meta.state = FolderState::Active;
            self.request_full_scan();
        }
        if self.meta.state != FolderState::Active {
            return Ok(report);
        }
        if !self.marker_ok(cx.fs) {
            self.meta.state = FolderState::Stopped(StopReason::MarkerMissing);
            self.save(cx.store)?;
            return Ok(report);
        }
        if cx.account.ring(&self.folder).is_none() {
            report.waiting_keys = true;
            return Ok(report);
        }
        // A ring only a newer app reads: the folder waits for the update, with nothing scanned
        // or pulled. The ring this device may still hold could lack the newer generations.
        if cx.account.needs_newer_app(&self.folder) {
            return Ok(report);
        }
        // A profile this build does not know, a contradiction between ring and folder list, or
        // a second notes folder (ADR 0003, section 6): nothing is scanned, pulled or written,
        // and the hold ends by itself once the cause is gone.
        if cx.account.profile_hold(&self.folder).is_some() {
            return Ok(report);
        }
        self.profile = cx.account.folder_profile(&self.folder);
        self.prepare_mac_key(cx);
        self.refresh_ignore_rules(cx.fs, cx.clock.now_ms(), &cx.settings.global_ignore);
        let began = std::time::Instant::now();
        // A plan made in steps is finished before the next scan: a scan that changed the local
        // tree would drop it, and during a long preparation, where nearly every round ends a
        // scan, no plan would ever be finished and nothing would go up. What the watcher reports
        // meanwhile waits in the scan scope for the round after the plan, as it waits for the
        // plan of a round today. A round without a budget (an undo, which must come after every
        // local change) scans and plans at once instead, and the kept plan goes.
        let planning = self.budget.is_some() && self.planning.is_some();
        let scanned = if planning {
            ScanEnd::Done
        } else {
            self.scan(cx)?
        };
        // What the scan found generated is settled at once, so the window never asks about a
        // directory that is excluded without a question or that the ignore file covers.
        if !planning {
            self.settle_findings(cx.settings.auto_exclude_generated, cx.clock.now_ms());
        }
        self.save(cx.store)?;
        // A scan stopped part way: the round ends here, and the next one goes on with it.
        if scanned == ScanEnd::Suspended || self.meta.state != FolderState::Active {
            return Ok(report);
        }
        // A command came while the scan built the tree: the round ends at this clean point, with
        // the scan stored and nothing planned, sent or applied, so the command does not wait for
        // the plan, the encoding of the whole tree and the first ask of its upload (3 to 6 s at
        // 140,000 to 180,000 items, `docs/wiki/raw/2026-12-01-command-latency-measurement.md`).
        // Once in a row only. A plan kept part way stops for the command itself, and no scan ran.
        if self.budget.is_some()
            && !planning
            && Self::yields(cx, began)
            && !std::mem::replace(&mut self.yielded, true)
        {
            self.cut = true;
            return Ok(report);
        }
        self.yielded = false;
        // Before anything is pulled or goes out (ADR 0001, amendment "suspicious local changes").
        if self.guard_suspicious(cx.clock.now_ms()) {
            self.save(cx.store)?;
            return Ok(report);
        }
        // With pulls on demand, a round pulls only when the change feed named a new head (or
        // at start, after an error, hourly); a missed feed entry is caught by the hourly pull.
        // A publish whose answer this device has not seen is settled by the pull before anything
        // is planned again ([`InFlightRec`]).
        if !cx.settings.pull_on_demand || self.pull_due || !self.meta.in_flight.is_empty() {
            match self.pull(cx) {
                Ok(n) => {
                    report.pulled = n;
                    self.pull_due = false;
                }
                Err(e) if e.is_offline() => {
                    // Gave way to a waiting command: not offline, the next pass follows at once.
                    report.offline = !e.is_interrupted();
                    report.more |= e.is_interrupted();
                    return Ok(report);
                }
                Err(e) => return self.stop_on(e, cx.store),
            }
        }
        if self.meta.state == FolderState::Stopped(StopReason::RemovedHeads) {
            report.removed_heads = self.meta.removed_heads.clone();
            self.save(cx.store)?;
            return Ok(report);
        }
        // A delta this device could not check, or a barrier that kept the empty diff: the
        // server's live set may not match the tree, so it is repaired now with the same tree
        // and a full delta, without waiting for a local change (ADR 0001, amendment "reference
        // deltas bound to the tree").
        if self.meta.full_next
            && self.meta.state == FolderState::Active
            && self.commits_left != Some(0)
        {
            match self.repair(cx) {
                Ok(()) => report.published = true,
                Err(PublishFailure::Error(e)) if e.is_offline() => {
                    // Gave way to a waiting command: not offline, the next pass follows at once.
                    report.offline = !e.is_interrupted();
                    report.more |= e.is_interrupted();
                    self.save(cx.store)?;
                    return Ok(report);
                }
                // `more` comes from the upload's cut (`self.cut`), which a stalled upload does
                // not set.
                Err(PublishFailure::Yielded) => {
                    self.save(cx.store)?;
                    return Ok(report);
                }
                // Stays due: the next round or publish tries again.
                Err(_) => {}
            }
        }
        self.save(cx.store)?;
        let attempts = cx.settings.max_publish_attempts.max(1);
        let mut planned: Option<Plan> = None;
        // The publish the last round's budget cut, while nothing it was planned from changed:
        // its upload goes on without a new plan, encoding and ask (finding A).
        let mut resumed = self.take_pending(cx);
        self.hold_until = None;
        for _ in 0..attempts {
            let (p, mut encoded) = match resumed.take() {
                Some(pending) => (pending.plan, pending.encoded),
                None => match self.plan_in_steps(cx, &mut report, !planning)? {
                    Some(planned) => planned,
                    // The plan goes on in the next round, which takes it while nothing changed.
                    None => {
                        self.save(cx.store)?;
                        return Ok(report);
                    }
                },
            };
            if !p.publish {
                // Nothing is left to commit, so nothing a publish kept for later is needed.
                self.stage = None;
                self.reached = None;
                planned = Some(p);
                break;
            }
            // The merged tree can be larger than the disk's and the server's tree alone; one
            // beyond the limits is never published (follow-up check N-4).
            if !p
                .merged
                .within(cx.settings.max_tree_items, cx.settings.max_tree_depth)
            {
                self.stop_too_large(cx.clock.now_ms());
                self.save(cx.store)?;
                return Ok(report);
            }
            match self.publish(cx, &p, &mut encoded) {
                Ok(()) => {
                    report.published = true;
                    self.note_deletes(cx.clock.now_ms(), &p.local_deletes);
                    self.meta.sent_index_versions.extend(
                        p.dropped_index_versions
                            .iter()
                            .map(|(item, content)| (*item, content.0)),
                    );
                    planned = Some(p);
                    break;
                }
                Err(PublishFailure::HeadMoved) => match self.pull(cx) {
                    Ok(_) if self.meta.state != FolderState::Active => {
                        report.removed_heads = self.meta.removed_heads.clone();
                        self.save(cx.store)?;
                        return Ok(report);
                    }
                    Ok(n) => report.pulled += n,
                    Err(e) if e.is_offline() => {
                        // Gave way to a waiting command: not offline, the next pass follows at once.
                        report.offline = !e.is_interrupted();
                        report.more |= e.is_interrupted();
                        self.save(cx.store)?;
                        return Ok(report);
                    }
                    Err(e) => return self.stop_on(e, cx.store),
                },
                Err(PublishFailure::LocalChanged) => {
                    self.request_full_scan();
                    if self.scan(cx)? == ScanEnd::Suspended {
                        self.save(cx.store)?;
                        return Ok(report);
                    }
                }
                // Stopped at the budget before the commit: the next round goes on with this
                // plan, its encoding and its upload's queue while nothing changed, and plans,
                // encodes and asks again otherwise; it uploads nothing twice. `more` comes from
                // the upload's cut (`self.cut`), which a stalled upload does not set.
                Err(PublishFailure::Yielded) => {
                    self.keep_pending(cx, p, encoded);
                    self.save(cx.store)?;
                    return Ok(report);
                }
                // Uploaded, but the commit is not due yet: the round ends without `more` and
                // not in sync, nothing of the plan reaches the disk, and the next round at
                // `hold_until` commits the kept plan (MEDIUM 1).
                Err(PublishFailure::Held) => {
                    self.keep_pending(cx, p, encoded);
                    self.save(cx.store)?;
                    return Ok(report);
                }
                Err(PublishFailure::Error(e)) if e.is_offline() => {
                    // Gave way to a waiting command: not offline, the next pass follows at once.
                    report.offline = !e.is_interrupted();
                    report.more |= e.is_interrupted();
                    self.save(cx.store)?;
                    return Ok(report);
                }
                Err(PublishFailure::Error(SyncError::Freshness(_))) => {
                    report.waiting_keys = true;
                    self.save(cx.store)?;
                    return Ok(report);
                }
                Err(PublishFailure::Error(e)) => {
                    self.save(cx.store)?;
                    return Err(e);
                }
            }
        }
        let Some(p) = planned else {
            // Every attempt lost the swap; the next round tries again.
            self.save(cx.store)?;
            return Ok(report);
        };
        // The apply stores each finished item on its own ([`DiskActions::settled`]), on top of
        // what is stored now. The plan's rekeys go first: its items' rows name the merged IDs,
        // so a file stored below a joined directory before the directory's own new ID left the
        // index with a file whose parent it did not hold (fault simulation, seed 4385). After a
        // publish they are taken over already, and taking them again changes nothing.
        self.take_rekeys(&rekey_recs(&p));
        self.note_ignore_download(&p, *cx.account.device());
        self.save(cx.store)?;
        self.apply_plan(cx, p, &mut report)?;
        // A new version of the ignore file that came down holds from now on, or waits for the
        // person (`folder::ignore`).
        self.refresh_ignore_rules(cx.fs, cx.clock.now_ms(), &cx.settings.global_ignore);
        // After this round's plan, so what was held stays carried in it, and the next scan
        // reads it as an ordinary directory that joins the server's. The index is no longer new
        // once a round brought the disk to a plan that knew the server's tree.
        self.recheck_findings_against_remote(cx.fs);
        if self.view.frontier().is_some() || self.meta.sync_base.is_some() {
            self.meta.fresh_index = false;
        }
        if same_without_ignored(&self.remote, &self.synced, &self.excluded()) {
            if let Some(frontier) = self.view.frontier() {
                if let Some(root) = self.meta.remote_root {
                    self.meta.sync_base = Some(SyncBase {
                        entry: ChainRec::from(frontier),
                        root,
                    });
                }
            }
        }
        report.in_sync = self.in_sync();
        self.save(cx.store)?;
        Ok(report)
    }

    /// Stops the folder as too large for a folder (follow-up check N-4); the next try waits for
    /// a change in the folder or the hourly scan ([`Self::retry_too_large`]).
    fn stop_too_large(&mut self, now: i64) {
        self.meta.state = FolderState::Stopped(StopReason::LocalTooLarge);
        self.scan_scope = ScanScope::Paths(BTreeSet::new());
        self.too_large_at = Some(now);
        self.preparation = None;
    }

    /// Whether a folder stopped as too large tries again now: after the hourly full scan was
    /// requested, or after a change the watcher reported, at most once a minute, so a folder
    /// that keeps changing is not walked up to its limit in every round.
    fn retry_too_large(&self, now: i64) -> bool {
        match &self.scan_scope {
            ScanScope::Full => true,
            ScanScope::Paths(paths) => {
                !paths.is_empty()
                    && self
                        .too_large_at
                        .is_none_or(|at| !(0..TOO_LARGE_RETRY_MS).contains(&(now - at)))
            }
        }
    }

    fn stop_on(&mut self, e: SyncError, store: &mut dyn Store) -> Result<RoundReport, SyncError> {
        let older = matches!(
            &e,
            SyncError::Chain(hangar_drive_crypto::commit::ChainError::OlderState)
                | SyncError::Chain(hangar_drive_crypto::commit::ChainError::Discarded)
        );
        if older {
            self.meta.state = FolderState::Stopped(StopReason::OlderState);
            self.save(store)?;
            return Ok(RoundReport::default());
        }
        if matches!(&e, SyncError::Net(n) if n.code() == Some(ErrorCode::FolderRetired)) {
            self.meta.state = FolderState::Stopped(StopReason::Retired);
            self.save(store)?;
            return Ok(RoundReport::default());
        }
        self.save(store)?;
        Err(e)
    }

    /// Records local deletes that went out, for the windows of the mass delete guard.
    fn note_deletes(&mut self, now: i64, deletes: &[ItemId]) {
        let counted = deletes
            .iter()
            .filter(|id| !self.meta.approved.contains(id))
            .count() as u64;
        if counted > 0 {
            self.meta.recent_deletes.push((now, counted));
        }
        let old = self.old_files(deletes.iter().filter(|id| !self.meta.approved.contains(id)));
        if old > 0 {
            self.meta.long_deletes.push((now, old));
        }
    }

    /// Local deletes this device propagated within the window before `now`; older records go.
    fn recent_deletes(&mut self, now: i64) -> u64 {
        window_sum(&mut self.meta.recent_deletes, now, DELETE_WINDOW_MS)
    }

    /// The files among `items` that the synced tree holds and that did not just arrive: what
    /// the guards count.
    fn old_files<'a>(&self, items: impl Iterator<Item = &'a ItemId>) -> u64 {
        items
            .filter(|id| {
                self.synced.get(id).is_some_and(|n| !n.is_dir())
                    && !self.meta.fresh_files.contains_key(id)
            })
            .count() as u64
    }

    /// The folder's size the guards take a share of (security review M3): the fewest files the
    /// synced tree held over the long window, now included, plus the deletes carried out within
    /// it (which took files away from that count). Files added just before a delete raise the
    /// count only after the fewest of the day, so they do not dilute it. Also keeps this hour's
    /// fewest files, once the folder was fully synced.
    fn files_before(&mut self, now: i64) -> u64 {
        // Ignored files of the base (a `.git` an older device synced, carried over and never on
        // this disk) are left out: tens of thousands of them would dilute the share rule until
        // a real mass delete passes unasked (security review of the `.git` exclusion, M1).
        let ignored = ignored_items(&self.synced, &self.excluded());
        let count = self
            .synced
            .iter()
            .filter(|(id, n)| !n.is_dir() && !ignored.contains(id))
            .count() as u64;
        let minimums = &mut self.meta.file_minimums;
        minimums.retain(|(at, _)| (now - at).abs() < LONG_DELETE_WINDOW_MS);
        if self.meta.sync_base.is_some() {
            let hour = now - now.rem_euclid(FILE_COUNT_STEP_MS);
            match minimums.iter_mut().find(|(at, _)| *at == hour) {
                Some((_, fewest)) => *fewest = (*fewest).min(count),
                None => minimums.push((hour, count)),
            }
        }
        let fewest = minimums
            .iter()
            .map(|(_, n)| *n)
            .chain([count])
            .min()
            .unwrap_or(count);
        let carried =
            window_sum(&mut self.meta.recent_incoming, now, LONG_DELETE_WINDOW_MS).saturating_add(
                window_sum(&mut self.meta.long_deletes, now, LONG_DELETE_WINDOW_MS),
            );
        fewest.saturating_add(carried)
    }

    /// Remembers the files that came into the synced tree in this round (`arriving`, files of
    /// the plan the base lacked), when the folder was fully synced before; forgets the ones
    /// past the long window or gone from the base, and the oldest past [`FRESH_FILES_CAP`].
    fn note_fresh(&mut self, now: i64, arriving: &[ItemId], baseline: bool) {
        let synced = &self.synced;
        let fresh = &mut self.meta.fresh_files;
        if baseline {
            for id in arriving.iter().filter(|id| synced.contains(id)) {
                fresh.entry(*id).or_insert(now);
            }
        }
        fresh.retain(|id, at| synced.contains(id) && (now - *at).abs() < LONG_DELETE_WINDOW_MS);
        if fresh.len() > FRESH_FILES_CAP {
            let mut by_age: Vec<(i64, ItemId)> = fresh.iter().map(|(id, at)| (*at, *id)).collect();
            by_age.sort_unstable();
            for (_, id) in by_age.iter().take(fresh.len() - FRESH_FILES_CAP) {
                fresh.remove(id);
            }
        }
    }

    /// The guard for deletes another device made (ADR 0001, amendment "incoming mass deletes";
    /// security review, LOW 4). An incoming delete is an item of the base and of the disk that
    /// the server's tree and the plan no longer have; moves keep their item and are none. Once
    /// the incoming file deletes of the window reach the threshold ([`hold_deletes`]), or while
    /// a question is open, the new ones are held: the executor leaves them (and the deleted
    /// directories above them) on the disk and in the synced tree, so everything else of the
    /// folder keeps syncing. A local change to a held file makes the plan keep it (the merge
    /// rules), so it leaves the question by itself. An item another device moved into an
    /// ignored entry (a directory renamed to `.git` by version 0.1.0) leaves this disk all the
    /// same ([`leaving_for_ignored`]), so it counts as an incoming delete too.
    fn guard_incoming(&mut self, now: i64, files: u64, own: DeviceId, p: &mut Plan) {
        let leaving = leaving_for_ignored(&p.merged, &p.disk, &self.excluded());
        let (synced, remote) = (&self.synced, &self.remote);
        let incoming: BTreeSet<ItemId> = p
            .disk
            .ids()
            .filter(|id| {
                synced.contains(id)
                    && ((!remote.contains(id) && !p.merged.contains(id)) || leaving.contains(id))
            })
            .copied()
            .collect();
        self.meta.incoming_held.retain(|id| incoming.contains(id));
        self.meta
            .incoming_approved
            .retain(|id| incoming.contains(id));
        if self.meta.incoming_held.is_empty() {
            self.meta.incoming_devices.clear();
        }
        let new: Vec<ItemId> = incoming
            .iter()
            .filter(|id| {
                !self.meta.incoming_approved.contains(id) && !self.meta.incoming_held.contains(id)
            })
            .copied()
            .collect();
        if !new.is_empty() {
            let asking = !self.meta.incoming_held.is_empty();
            let recent = window_sum(&mut self.meta.recent_incoming, now, LONG_DELETE_WINDOW_MS);
            let deleted = self.old_files(new.iter());
            if asking || (deleted > 0 && hold_deletes(deleted.saturating_add(recent), files)) {
                self.meta.incoming_held.extend(new);
                self.meta.incoming_revision = self.meta.incoming_revision.saturating_add(1);
                let writers = self
                    .meta
                    .timeline
                    .get(self.applied_timeline..)
                    .unwrap_or_default()
                    .iter()
                    .filter(|t| !t.side && t.device != own)
                    .map(|t| t.device)
                    .collect::<Vec<_>>();
                self.meta.incoming_devices.extend(writers);
            }
        }
        for id in &self.meta.incoming_held {
            p.skip.insert(*id);
            let mut at = p.disk.get(id).map(|n| n.parent);
            while let Some(parent) = at {
                if parent == ROOT || !incoming.contains(&parent) || !p.skip.insert(parent) {
                    break;
                }
                at = p.disk.get(&parent).map(|n| n.parent);
            }
        }
    }

    /// The guard for changes on this disk that look encrypted (ADR 0001, amendment "suspicious
    /// local changes"), run after the scan and before anything is pulled or published. Forgets
    /// records past the window and of items gone from both trees, and stops the folder once
    /// [`SUSPICIOUS_THRESHOLD`] are left. Below that, every record is held back on its own by
    /// the plan ([`Self::plan_round`]), and the rest of the folder syncs on. Returns whether the
    /// folder stopped.
    fn guard_suspicious(&mut self, now: i64) -> bool {
        // A file below a directory this device excludes is no change of this device any more:
        // the plan carries the server's version there and never touches the disk, so a record
        // of it (made before the directory was excluded) would hold nothing and could still
        // stop the folder.
        let excluded = if self.meta.suspicious.is_empty() {
            BTreeSet::new()
        } else {
            let rule = self.excluded();
            let mut items = ignored_items(&self.synced, &rule);
            items.extend(ignored_items(&self.local, &rule));
            items
        };
        let (synced, local) = (&self.synced, &self.local);
        self.meta.suspicious.retain(|id, at| {
            // A time ahead of the clock (the clock was set back) counts from now, so it holds
            // the file for one window and not until the clock catches up.
            *at = (*at).min(now);
            now - *at < SUSPICIOUS_WINDOW_MS
                && (synced.contains(id) || local.contains(id))
                && !excluded.contains(id)
        });
        let suspicious = &self.meta.suspicious;
        self.meta
            .suspicious_sources
            .retain(|copy, _| suspicious.contains_key(copy));
        for (original, copy) in self.originals_by_name() {
            self.meta
                .suspicious_sources
                .entry(copy)
                .or_default()
                .insert(original);
        }
        if self.meta.suspicious.len() < SUSPICIOUS_THRESHOLD {
            return false;
        }
        self.meta.state = FolderState::Stopped(StopReason::Suspicious);
        self.meta.suspicious_revision = self.meta.suspicious_revision.saturating_add(1);
        true
    }

    /// The synced files the new files of the record may have been made from
    /// ([`shape::earlier_names`]: `a.docx` for `a.docx.locked` at the same place) that are gone
    /// from this disk, as when ransomware writes an encrypted copy and deletes the original.
    /// Their deletes are held with the copies, and "get the server's state back" restores them.
    /// Those found by name in an earlier round count too ([`FolderMeta::suspicious_sources`]).
    fn suspicious_originals(&self) -> BTreeSet<ItemId> {
        let mut out: BTreeSet<ItemId> = self
            .originals_by_name()
            .into_iter()
            .map(|(original, _)| original)
            .collect();
        out.extend(
            self.meta
                .suspicious_sources
                .iter()
                .filter(|(copy, _)| self.meta.suspicious.contains_key(copy))
                .flat_map(|(_, originals)| originals)
                .filter(|original| {
                    self.synced.get(original).is_some_and(|n| !n.is_dir())
                        && !self.local.contains(original)
                }),
        );
        out
    }

    /// The originals of [`Self::suspicious_originals`] found by name in the synced tree, each
    /// with the new file it was made from.
    fn originals_by_name(&self) -> Vec<(ItemId, ItemId)> {
        let index = std::cell::OnceCell::new();
        let mut out = Vec::new();
        for id in self.meta.suspicious.keys() {
            if self.synced.contains(id) {
                continue;
            }
            let Some(path) = self.local.path(id) else {
                continue;
            };
            let Some((name, parent)) = path.split_last() else {
                continue;
            };
            for earlier in shape::earlier_names(name) {
                let mut at = parent.to_vec();
                at.push(earlier.to_owned());
                let Some(original) = index
                    .get_or_init(|| NameIndex::new(&self.synced))
                    .lookup_exact(&at)
                else {
                    continue;
                };
                if self.synced.get(&original).is_some_and(|n| !n.is_dir())
                    && !self.local.contains(&original)
                {
                    out.push((original, *id));
                }
            }
        }
        out
    }

    /// The items the plan holds back for looking encrypted: the record, the originals of its
    /// new copies, and the directories above them on the disk that the server's tree dropped
    /// (the plan leaves those on the disk too, [`crate::planner::held_ancestors`]).
    fn held_suspicious(&self) -> BTreeSet<ItemId> {
        let mut held: BTreeSet<ItemId> = self.meta.suspicious.keys().copied().collect();
        held.extend(self.suspicious_originals());
        let above = crate::planner::held_ancestors(&self.local, &self.remote, &held);
        held.extend(above);
        // And what the server holds at the place of a held new file, which the round leaves
        // alone ([`Self::apply_plan`]).
        let held_new = held_new_paths(&self.meta.suspicious, &self.synced, &self.local);
        held.extend(items_at_paths(&self.remote, &self.local, &held_new));
        held
    }

    /// The files that looked encrypted when the folder stopped ([`StopReason::Suspicious`]).
    pub fn suspicious_files(&self) -> usize {
        self.meta.suspicious.len()
    }

    /// Checks that the folder waits for the decision on stop `revision`.
    fn suspicious_stop(&self, revision: u64) -> Result<(), SyncError> {
        if self.meta.state != FolderState::Stopped(StopReason::Suspicious) {
            return Err(SyncError::Invalid(
                "the folder is not stopped for suspicious changes",
            ));
        }
        if revision != self.meta.suspicious_revision {
            return Err(SyncError::Invalid("the suspicious changes changed"));
        }
        Ok(())
    }

    /// "That was me": the changes the folder stopped for go out as they are, and only those of
    /// `revision`, the stop the person was shown. The record starts empty, so further files
    /// that look encrypted count from zero. Returns the files let go.
    pub fn approve_suspicious(
        &mut self,
        revision: u64,
        store: &mut dyn Store,
    ) -> Result<usize, SyncError> {
        self.suspicious_stop(revision)?;
        let n = self.meta.suspicious.len();
        self.meta.suspicious.clear();
        self.meta.suspicious_sources.clear();
        self.meta.state = FolderState::Active;
        self.save(store)?;
        Ok(n)
    }

    /// "Get the server's state back" after the stop of `revision`, for the files of the record
    /// only: a file of the synced tree that differs here goes to the recycle bin and comes back
    /// in its synced version, one missing here comes back, a new file of the record goes to the
    /// recycle bin, and a synced original such a new file was made from comes back
    /// ([`Self::suspicious_originals`]). Every other file stays as it is on the disk and syncs
    /// as usual. None of the record's versions was published, so the synced version is the one
    /// before the changes. A file that changed again since the scan is left as it is (its next
    /// scan judges it anew). Ignored entries and items that cannot sync are never restored.
    /// Returns the files that come back, with the server files at the places of trashed new
    /// files, which the next round downloads.
    pub fn revert_suspicious(
        &mut self,
        revision: u64,
        cx: &mut Ctx<'_>,
    ) -> Result<usize, SyncError> {
        self.suspicious_stop(revision)?;
        let ignored = ignored_items(&self.synced, &self.excluded());
        let cannot_sync = &self.meta.cannot_sync;
        let restorable = |id: &ItemId| !ignored.contains(id) && !cannot_sync.contains_key(id);
        let mut back: BTreeSet<ItemId> = self
            .suspicious_originals()
            .into_iter()
            .filter(|id| restorable(id))
            .collect();
        // The item, its path, what the disk holds there, and whether its synced version comes
        // back once it is in the recycle bin.
        let mut trash: Vec<(ItemId, Vec<String>, Expect, bool)> = Vec::new();
        for id in self.meta.suspicious.keys().filter(|id| restorable(id)) {
            let here = self.local.get(id).and_then(|n| n.kind.file());
            match self.synced.get(id).map(|n| n.kind.file()) {
                // A directory in the base: nothing of it to take back.
                Some(None) => {}
                Some(Some(was)) => match here {
                    None if self.local.contains(id) => {}
                    None => {
                        back.insert(*id);
                    }
                    Some(now) if now.content != was.content => {
                        if let Some(path) = self.local.path(id) {
                            trash.push((*id, path, self.expect_of(id, now), true));
                        }
                    }
                    Some(_) => {}
                },
                None => {
                    if let (Some(v), Some(path)) = (here, self.local.path(id)) {
                        trash.push((*id, path, self.expect_of(id, v), false));
                    }
                }
            }
        }
        // A new file at the place of a server file (after "download again" every file on the
        // disk is new) gets the server's version once it is in the recycle bin.
        let remote_index = std::cell::OnceCell::new();
        let mut from_server = 0usize;
        for (id, path, expect, restore) in trash {
            if cx.fs.trash_file(&id, &path, expect).is_err() {
                continue;
            }
            if restore {
                back.insert(id);
            } else if remote_index
                .get_or_init(|| NameIndex::new(&self.remote))
                .lookup_exact(&path)
                .and_then(|r| self.remote.get(&r))
                .is_some_and(|n| !n.is_dir())
            {
                from_server += 1;
            }
        }
        let n = back.len() + from_server;
        for id in &back {
            self.meta.held.remove(id);
            self.meta.deleted_seen.remove(id);
        }
        self.meta.restore.extend(back);
        self.meta.suspicious.clear();
        self.meta.suspicious_sources.clear();
        self.meta.state = FolderState::Active;
        self.request_full_scan();
        self.save(cx.store)?;
        Ok(n)
    }

    /// The places where the last scan found a link, a cloud placeholder, a system file or
    /// another entry that never syncs.
    fn occupied_places(&self) -> Vec<Vec<String>> {
        self.meta
            .not_synced
            .iter()
            .filter(|(_, reason)| reason == NOT_SYNCED_LINK || reason == NOT_SYNCED_SYSTEM)
            .map(|(path, _)| path.split('/').map(str::to_owned).collect())
            .collect()
    }

    /// The items of the local tree at an occupied place by its path, with what lies below. An
    /// item under another spelling of the name counts where none has it exactly: whether this
    /// disk tells the two apart shows at the next scan.
    fn occupied_by_path(&self) -> BTreeSet<ItemId> {
        items_at(&self.local, &self.occupied_places())
            .iter()
            .flat_map(|top| self.local.subtree(top))
            .collect()
    }

    /// The occupied places for the new local tree, each with the other spellings under which
    /// this disk finds the entry. Only a spelling some item uses that the scan did not find
    /// (`items`), or that is held already, is looked up on the disk.
    fn occupied_spellings(
        &self,
        fs: &dyn FileSystem,
        items: &[(ItemId, Vec<String>, Stat)],
    ) -> Vec<Occupied> {
        let places = self.occupied_places();
        if places.is_empty() {
            return Vec::new();
        }
        let found: HashSet<&ItemId> = items.iter().map(|(id, _, _)| id).collect();
        let mut names: HashMap<String, BTreeSet<&str>> = HashMap::new();
        for (id, node) in self.local.iter().chain(self.synced.iter()) {
            if !found.contains(id) || self.occupied.contains(id) {
                for key in folded(&node.name) {
                    names.entry(key).or_default().insert(&node.name);
                }
            }
        }
        let taken: HashSet<&Vec<String>> = places.iter().collect();
        places
            .iter()
            .map(|path| {
                let mut spellings: BTreeSet<&str> = BTreeSet::new();
                if let Some(name) = path.last() {
                    for key in folded(name) {
                        spellings.extend(names.get(&key).into_iter().flatten());
                    }
                    spellings.remove(name.as_str());
                }
                let spellings = spellings
                    .into_iter()
                    .filter(|other| {
                        let mut path = path.clone();
                        path.pop();
                        path.push((*other).to_owned());
                        !taken.contains(&path) && never_syncs_at(fs, &path)
                    })
                    .map(str::to_owned)
                    .collect();
                Occupied {
                    path: path.clone(),
                    spellings,
                }
            })
            .collect()
    }

    /// Per path the scan found: the names of held items, spelled otherwise, under which this
    /// disk finds the same entry ([`IdentifyRequest::spellings`]).
    fn held_spellings(
        &self,
        fs: &dyn FileSystem,
        found: &[(Vec<String>, Stat)],
    ) -> BTreeMap<Vec<String>, Vec<String>> {
        let mut out = BTreeMap::new();
        if self.occupied.is_empty() {
            return out;
        }
        let mut names: HashMap<String, BTreeSet<&str>> = HashMap::new();
        for node in self.occupied.iter().filter_map(|id| self.local.get(id)) {
            for key in folded(&node.name) {
                names.entry(key).or_default().insert(&node.name);
            }
        }
        for (path, stat) in found {
            let Some((name, dir)) = path.split_last() else {
                continue;
            };
            let others: BTreeSet<&str> = folded(name)
                .iter()
                .filter_map(|key| names.get(key))
                .flatten()
                .copied()
                .filter(|other| other != name)
                .collect();
            let same: Vec<String> = others
                .into_iter()
                .filter(|other| {
                    let mut path = dir.to_vec();
                    path.push((*other).to_owned());
                    matches!(fs.stat(&path), Ok(Some(s)) if s.kind == stat.kind && s.file_id == stat.file_id)
                })
                .map(str::to_owned)
                .collect();
            if !same.is_empty() {
                out.insert(path.clone(), same);
            }
        }
        out
    }

    /// The items of the target `merged` that have no room on this disk because of an occupied
    /// place: another device gave the name of a held item, or of one that has to stay where it
    /// is, to something else. `disk` is the disk under the target's
    /// item IDs.
    fn without_room(&self, fs: &dyn FileSystem, disk: &Tree, merged: &Tree) -> BTreeSet<ItemId> {
        let mut by_dir: BTreeMap<Vec<String>, BTreeSet<String>> = BTreeMap::new();
        for mut path in self.occupied_places() {
            if let Some(name) = path.pop() {
                by_dir.entry(path).or_default().insert(name);
            }
        }
        if by_dir.is_empty() {
            return BTreeSet::new();
        }
        let index = NameIndex::new(disk);
        let mut out = BTreeSet::new();
        for (dir, names) in by_dir {
            let parent = if dir.is_empty() {
                Some(ROOT)
            } else {
                index
                    .lookup_exact(&dir)
                    .filter(|id| disk.path(id).as_ref() == Some(&dir))
            };
            let Some(parent) = parent else {
                continue;
            };
            let keys: HashSet<String> = names.iter().flat_map(|n| folded(n)).collect();
            for id in merged.children(&parent) {
                let Some(node) = merged.get(id) else {
                    continue;
                };
                if self.occupied.contains(id) {
                    continue;
                }
                let there = names.contains(&node.name)
                    || (folded(&node.name).iter().any(|k| keys.contains(k)) && {
                        let mut path = dir.clone();
                        path.push(node.name.clone());
                        never_syncs_at(fs, &path)
                    });
                if there {
                    out.insert(*id);
                }
            }
        }
        // An item another device moved below an occupied place stays where it is on this disk,
        // and so does one without room at its new place: neither gives its old name free.
        let mut staying: Vec<ItemId> = subtrees(merged, &self.occupied)
            .into_iter()
            .chain(out.iter().flat_map(|top| merged.subtree(top)))
            .filter(|id| !self.occupied.contains(id))
            // A directory another device deleted stays for the held item below it.
            .chain(crate::planner::held_ancestors(disk, merged, &self.occupied))
            .collect();
        while let Some(id) = staying.pop() {
            let Some(here) = disk.get(&id) else {
                continue;
            };
            let keys = case_keys(&here.name);
            for other in merged.children(&here.parent) {
                let Some(node) = merged.get(other) else {
                    continue;
                };
                let in_place = disk
                    .get(other)
                    .is_some_and(|d| d.parent == node.parent && d.name == node.name);
                if *other == id
                    || in_place
                    || self.occupied.contains(other)
                    || !(node.name == here.name || case_keys(&node.name).collides(&keys))
                {
                    continue;
                }
                let same_name = node.name == here.name
                    || disk.path(&here.parent).is_some_and(|mut path| {
                        path.push(node.name.clone());
                        matches!(fs.stat(&path), Ok(Some(_)))
                    });
                if same_name && out.insert(*other) {
                    staying.extend(merged.subtree(other));
                }
            }
        }
        out
    }

    /// What a file operation expects to find of a local item.
    fn expect_of(&self, id: &ItemId, v: &FileVersion) -> Expect {
        Expect {
            size: v.size,
            mtime_ms: v.mtime_ms,
            file_id: self.file_ids.get(id).copied(),
        }
    }

    /// What a plan holds back besides the trees: the items to restore, the changes held for
    /// looking encrypted, and the deletes delayed or held (with the originals of the held
    /// changes). Also forgets held deletes that are no question any more.
    #[allow(clippy::type_complexity)]
    fn plan_sets(
        &mut self,
        now: i64,
        delay: i64,
    ) -> (BTreeSet<ItemId>, BTreeSet<ItemId>, BTreeSet<ItemId>) {
        // A held delete whose item is back on the disk (or gone from the base) is no question
        // any more, nor is one this device ignores now (the ignore file came or changed, a
        // directory was excluded): its delete never goes out, the base's version is carried.
        let (synced, local) = (&self.synced, &self.local);
        self.meta
            .held
            .retain(|id| synced.contains(id) && !local.contains(id));
        if !self.meta.held.is_empty() {
            let ignored = ignored_items(&self.synced, &self.excluded());
            self.meta.held.retain(|id| !ignored.contains(id));
        }
        // An item to restore is never delayed: delayed items are left untouched on the disk, so
        // a file the person's "get the server's state back" just put in the recycle bin (a
        // delete seen a moment ago) would only come back once the delay is over.
        let restore = self.meta.restore.clone();
        // Changes that look encrypted are held on their own (ADR 0001, amendment "suspicious
        // local changes"), and so are the deletes of the originals their new copies were made
        // from.
        let mut suspended: BTreeSet<ItemId> = self.meta.suspicious.keys().copied().collect();
        let originals = if suspended.is_empty() {
            BTreeSet::new()
        } else {
            self.suspicious_originals()
        };
        suspended.extend(self.occupied.iter().copied());
        let delayed: BTreeSet<ItemId> = self
            .meta
            .deleted_seen
            .iter()
            .filter(|(_, seen)| now - **seen < delay)
            .map(|(id, _)| *id)
            .chain(self.meta.held.iter().copied())
            .chain(originals)
            .filter(|id| !restore.contains(id))
            .collect();
        (restore, suspended, delayed)
    }

    /// The new IDs the tries of a publish on this server head gave local items, by the local
    /// item: a plan made again gives them out again. With new ones for every try, a server that
    /// keeps failing had this device store a record with all conflict copies per try
    /// ([`InFlightRec`]). An ID a tree holds by now is no new one, such as that of a server item
    /// a local one joins.
    fn known_ids(&self) -> BTreeMap<ItemId, ItemId> {
        let head = self.view.frontier().map_or(0, |f| f.sequence);
        self.meta
            .in_flight
            .iter()
            .filter(|rec| rec.base_sequence == head)
            .flat_map(|rec| &rec.rekeys)
            .filter(|r| {
                [&self.remote, &self.synced, &self.local]
                    .iter()
                    .all(|tree| !tree.contains(&r.to))
            })
            .map(|r| (r.from, r.to))
            .collect()
    }

    fn plan_round(
        &mut self,
        cx: &mut Ctx<'_>,
        report: &mut RoundReport,
    ) -> Result<Plan, SyncError> {
        let now = cx.clock.now_ms();
        let (restore, suspended, delayed) = self.plan_sets(now, cx.settings.delete_delay_ms);
        let date = date_label(now, cx.settings.tz_offset_minutes);
        let device_name = cx.account.device_name().to_owned();
        let labels = MergeLabels {
            words: &cx.settings.words,
            device: &device_name,
            date: &date,
        };
        let excluded = self.excluded();
        let mut ids = EntropyIds::new(cx.entropy);
        let mut p = plan(
            PlanInput {
                remote: &self.remote,
                synced: &self.synced,
                local: &self.local,
                delayed: &delayed,
                restore: &restore,
                excluded: &excluded,
                suspended: &suspended,
            },
            &labels,
            &mut KnownIds::new(&mut ids, self.known_ids()),
        );
        ids.check()?;
        let files = self.files_before(now);
        if let Some(unapproved) = self.mass_delete_holds(cx, files, &p.local_deletes) {
            self.meta.held.extend(unapproved);
            report.held = self.meta.held.iter().copied().collect();
            let delayed: BTreeSet<ItemId> = delayed.union(&self.meta.held).copied().collect();
            let mut ids = EntropyIds::new(cx.entropy);
            p = plan(
                PlanInput {
                    remote: &self.remote,
                    synced: &self.synced,
                    local: &self.local,
                    delayed: &delayed,
                    restore: &restore,
                    excluded: &excluded,
                    suspended: &suspended,
                },
                &labels,
                &mut KnownIds::new(&mut ids, self.known_ids()),
            );
            ids.check()?;
        }
        self.guard_incoming(now, files, *cx.account.device(), &mut p);
        self.skip_sent_index_versions(&mut p);
        report.copies.extend(p.copies.iter().copied());
        Ok(p)
    }

    /// The plan of a round with a work budget, made in steps across rounds so that a command
    /// never waits for the plan and the encoding of a large tree (ADR 0001, amendment "large
    /// folders planned in steps"): the merge runs on a planning thread ([`PlanJob`]) while the
    /// engine thread waits for it in slices and stops for a waiting command or at the budget,
    /// and the encoding of the target goes on across rounds ([`codec::Encoding`]). What it has
    /// made so far is kept in [`PendingPlan`], keyed like a pending publish ([`PendingKey`]):
    /// once a tree or the server's head changed it is dropped and the plan starts afresh, so a
    /// plan is never taken from inputs that are no longer the folder's. The guards run on the
    /// engine thread as in [`Self::plan_round`], when the merge is taken: the mass delete guard
    /// (with a second merge on the thread when it holds deletes), the incoming delete guard,
    /// and the conflict copies for the report.
    ///
    /// A kept plan dropped for a changed tree or head in a round that did not scan (`scanned`
    /// false: the round went on with the kept plan instead) ends the round, so the next one
    /// scans before it plans again: a server head that moves in every round would otherwise
    /// keep the scan from ever running. From [`PLAN_DROPS_AT_ONCE`] such drops in a row on, the
    /// plan is made at once, as without a budget, so it is through before the head moves again.
    ///
    /// Without a budget (a direct caller that expects a whole round) it is [`Self::plan_round`],
    /// and a kept plan goes. Returns the plan and, when it publishes a target within the limits,
    /// its encoding; `None` when the round stops before ([`Self::cut`] set, the next round goes
    /// on).
    fn plan_in_steps(
        &mut self,
        cx: &mut Ctx<'_>,
        report: &mut RoundReport,
        scanned: bool,
    ) -> Result<Option<(Plan, Option<Encoded>)>, SyncError> {
        let Some(budget) = self.budget else {
            self.planning = None;
            return Ok(Some((self.plan_round(cx, report)?, None)));
        };
        let until = budget.phase_until(cx.clock.now_ms());
        let key = self.pending_key(cx);
        let mut stage = match self.planning.take() {
            Some(pending) if pending.key == key => pending.stage,
            kept => {
                if kept.is_some() {
                    self.plan_drops = self.plan_drops.saturating_add(1);
                    if !scanned {
                        self.cut = true;
                        return Ok(None);
                    }
                }
                if self.plan_drops >= PLAN_DROPS_AT_ONCE {
                    self.plan_drops = 0;
                    return Ok(Some((self.plan_round(cx, report)?, None)));
                }
                self.start_plan(cx, None)?
            }
        };
        loop {
            stage = match stage {
                PlanStage::Merge { job, delayed, held } => {
                    let outcome = loop {
                        match job.wait(PLAN_WAIT_SLICE) {
                            JobState::Ready(outcome) => break outcome,
                            JobState::Failed => {
                                return Err(SyncError::Invalid("the plan of a round failed"))
                            }
                            // The planning thread goes on meanwhile; the next round takes its
                            // plan.
                            JobState::Running if Self::spent(cx, Some(until)) => {
                                self.keep_planning(key, PlanStage::Merge { job, delayed, held });
                                return Ok(None);
                            }
                            JobState::Running => {}
                        }
                    };
                    let PlanOutcome { mut plan, within } = *outcome;
                    let now = cx.clock.now_ms();
                    let files = self.files_before(now);
                    if !held {
                        if let Some(unapproved) =
                            self.mass_delete_holds(cx, files, &plan.local_deletes)
                        {
                            // As in [`Self::plan_round`]: the same delayed deletes and the held
                            // ones, so no delete that was delayed in the first merge passes
                            // the second unchecked.
                            self.meta.held.extend(unapproved);
                            report.held = self.meta.held.iter().copied().collect();
                            let delayed: BTreeSet<ItemId> =
                                delayed.union(&self.meta.held).copied().collect();
                            stage = self.start_plan(cx, Some(delayed))?;
                            continue;
                        }
                    }
                    self.guard_incoming(now, files, *cx.account.device(), &mut plan);
                    self.skip_sent_index_versions(&mut plan);
                    report.copies.extend(plan.copies.iter().copied());
                    // Nothing to encode: the plan only brings the disk to the server's tree, or
                    // its target is beyond the limits, which the round checks next.
                    if !plan.publish || !within {
                        self.plan_drops = 0;
                        return Ok(Some((plan, None)));
                    }
                    PlanStage::Encode {
                        encoding: Box::new(codec::Encoding::new(&plan.merged, false)),
                        plan: Box::new(plan),
                    }
                }
                PlanStage::Encode { plan, mut encoding } => {
                    let chain_generation = self.view.frontier().map(|f| f.generation);
                    let crypto = cx.account.folder_crypto(&self.folder, chain_generation)?;
                    // Each round encodes for at least the scan's share before it stops for a
                    // waiting command, so the encoding gets on while commands keep coming.
                    let began = std::time::Instant::now();
                    let (clock, settings) = (cx.clock, cx.settings);
                    let mut stop = || {
                        clock.now_ms() >= until
                            || (settings.interrupt.pending()
                                && began.elapsed()
                                    >= std::time::Duration::from_millis(settings.scan_yield_ms))
                    };
                    match encoding.step(&plan.merged, &crypto, cx.store, cx.entropy, &mut stop)? {
                        Some(encoded) => {
                            self.plan_drops = 0;
                            return Ok(Some((*plan, Some(encoded))));
                        }
                        None => {
                            self.keep_planning(key, PlanStage::Encode { plan, encoding });
                            return Ok(None);
                        }
                    }
                }
            };
        }
    }

    /// Starts the merge of a plan on a planning thread ([`PlanJob`]) with copies of the trees
    /// and what the plan holds back ([`Self::plan_sets`]), or, after the mass delete guard held
    /// deletes, with `delayed` (the first merge's delayed and held deletes).
    fn start_plan(
        &mut self,
        cx: &mut Ctx<'_>,
        delayed: Option<BTreeSet<ItemId>>,
    ) -> Result<PlanStage, SyncError> {
        let now = cx.clock.now_ms();
        let held = delayed.is_some();
        let (restore, suspended, first) = self.plan_sets(now, cx.settings.delete_delay_ms);
        let delayed = delayed.unwrap_or(first);
        let mut seed = [0u8; 32];
        cx.entropy.fill(&mut seed)?;
        let request = PlanRequest {
            remote: self.remote.clone(),
            synced: self.synced.clone(),
            local: self.local.clone(),
            delayed: delayed.clone(),
            restore,
            excluded: self.excluded(),
            suspended,
            words: cx.settings.words.clone(),
            device: cx.account.device_name().to_owned(),
            date: date_label(now, cx.settings.tz_offset_minutes),
            seed,
            known_ids: self.known_ids(),
            max_items: cx.settings.max_tree_items,
            max_depth: cx.settings.max_tree_depth,
        };
        let size = self
            .local
            .len()
            .max(self.synced.len())
            .max(self.remote.len());
        let job = if self.on_thread(cx, size) {
            PlanJob::spawn_behind(request, cx.settings.plan_gate.clone(), &self.lanes.plan)
        } else {
            PlanJob::ready(crate::plan_job::run(&request))
        };
        Ok(PlanStage::Merge { job, delayed, held })
    }

    /// Whether whole-tree work over `items` runs on a thread of its own: in a round with a work
    /// budget, from [`FolderSettings::thread_items`] on.
    fn on_thread(&self, cx: &Ctx<'_>, items: usize) -> bool {
        self.budget.is_some() && items >= cx.settings.thread_items
    }

    /// Keeps a plan made part way for the folder's next round ([`PendingPlan`]).
    fn keep_planning(&mut self, key: PendingKey, stage: PlanStage) {
        self.planning = Some(PendingPlan { key, stage });
        self.cut = true;
    }

    /// Whether a plan made in steps waits for the folder's next round ([`PendingPlan`]), for
    /// tests.
    #[cfg(any(test, feature = "test-support"))]
    pub fn plan_pending(&self) -> bool {
        self.planning.is_some()
    }

    /// Where the job of a new upload made in steps is ([`JobBuild`]): whether the server was
    /// asked about every candidate, and how many items its queue looked at so far; for tests.
    #[cfg(any(test, feature = "test-support"))]
    pub fn job_build_progress(&self) -> Option<(bool, usize)> {
        self.job_build.as_ref().map(|b| {
            (
                b.asked >= b.ask.len(),
                b.queue.as_ref().map_or(0, |q| q.looked),
            )
        })
    }

    /// The mass delete guard (security review, LOW 1) for the local `deletes` of a plan, with
    /// `files` from [`Self::files_before`]: deletes the person approved pass; the others are
    /// held while a question is open, or when they reach the threshold together with what this
    /// device propagated within the window. Returns the deletes to hold, if any.
    fn mass_delete_holds(
        &mut self,
        cx: &Ctx<'_>,
        files: u64,
        deletes: &[ItemId],
    ) -> Option<Vec<ItemId>> {
        let now = cx.clock.now_ms();
        let unapproved: Vec<ItemId> = deletes
            .iter()
            .filter(|id| !self.meta.approved.contains(id))
            .copied()
            .collect();
        let asking = !self.meta.held.is_empty();
        let recent = self.recent_deletes(now);
        let threshold = cx.settings.mass_delete_threshold as u64;
        // The long window (security review M3): the old files this device deleted since the
        // last decision, by the share rule of the incoming guard and never below the set
        // threshold.
        let old = self.old_files(unapproved.iter());
        let long =
            window_sum(&mut self.meta.long_deletes, now, LONG_DELETE_WINDOW_MS).saturating_add(old);
        let slow = old > 0 && long >= threshold && hold_deletes(long, files);
        let holds = !unapproved.is_empty()
            && (asking || slow || (unapproved.len() as u64).saturating_add(recent) >= threshold);
        holds.then_some(unapproved)
    }

    // -- Scan -------------------------------------------------------------------------------

    /// Puts back what a crash left in the park directory: each entry is named by its item ID
    /// and goes back to the place the index knows, or under a free name at the root. Without
    /// this the scan would not see it and would take it for deleted.
    fn recover_parked(&self, fs: &dyn FileSystem) -> Result<(), SyncError> {
        let park = vec![RESERVED_ROOT_DIR.to_owned(), PARK_DIR.to_owned()];
        let entries = match fs.list(&park) {
            Ok(e) => e,
            Err(FsError::NotFound) => return Ok(()),
            Err(e) => return Err(e.into()),
        };
        for entry in entries {
            let Some(name) = entry.name else {
                continue;
            };
            let mut from = park.clone();
            from.push(name.clone());
            let item = ItemId::from_hex(&name).ok();
            let known = item.and_then(|i| self.local.path(&i));
            let fallback = known
                .as_ref()
                .and_then(|p| p.last().cloned())
                .unwrap_or_else(|| format!("recovered {name}"));
            let mut targets = Vec::new();
            if let Some(path) = known {
                targets.push(path);
            }
            for n in 1..50u32 {
                let (stem, ext) = crate::names::split_extension(&fallback);
                let candidate = if n == 1 {
                    fallback.clone()
                } else {
                    format!("{stem} ({n}){ext}")
                };
                targets.push(vec![candidate]);
            }
            for target in targets {
                if fs.stat(&target)?.is_none() && fs.rename(&from, &target).is_ok() {
                    break;
                }
            }
        }
        Ok(())
    }

    /// Hands the file IDs of the local tree's directories to the file system, which compares
    /// every directory on the way of an operation with them (security review L1).
    fn expect_directories(&self, fs: &dyn FileSystem) {
        let ids = self
            .local
            .iter()
            .filter(|(_, n)| n.is_dir())
            .filter_map(|(id, _)| Some((self.local.path(id)?, *self.file_ids.get(id)?)))
            .collect();
        fs.expect_directories(ids);
    }

    /// Reads the disk into the local tree: walk, identify the items, hash what changed, build
    /// the tree. With a work budget the scan stops part way at a clean point, at the end of the
    /// budget or when a command waits ([`FolderSettings::interrupt`]) once it worked
    /// [`SCAN_YIELD_MS`] in the round: between two directories or entries of the walk, after the
    /// walk, after the items are identified and between two hash batches. It is kept as it is
    /// ([`PendingScan`]) and the folder's next round goes on
    /// from there, so a command never waits for the walk of a large folder, and a command does
    /// not make the next round walk and identify every item again. Nothing of it reaches the
    /// local tree or the files waiting for their hash before it ends; only the entries that
    /// cannot sync and the generated directories found are noted once the items are identified.
    fn scan(&mut self, cx: &mut Ctx<'_>) -> Result<ScanEnd, SyncError> {
        let began = std::time::Instant::now();
        let (scope, mut walk_ms, stage) = match self.take_pending_scan(cx) {
            Some(pending) => (pending.scope, pending.walk_ms, pending.stage),
            None => {
                // Nothing to read: no path reported since the last scan and nothing left
                // waiting. The walk would take every directory from the index and build the same
                // tree again, which costs a pass over the whole folder in every round of a long
                // upload.
                let nothing_reported =
                    matches!(&self.scan_scope, ScanScope::Paths(p) if p.is_empty());
                if nothing_reported
                    && self.local_known
                    && self.deferred.is_empty()
                    && self.recheck.is_empty()
                    && self.rehash.is_empty()
                {
                    self.note_local_deletes(cx.clock.now_ms());
                    return Ok(ScanEnd::Done);
                }
                self.expect_directories(cx.fs);
                self.recover_parked(cx.fs)?;
                self.hashed_in_scan = false;
                let scope =
                    std::mem::replace(&mut self.scan_scope, ScanScope::Paths(BTreeSet::new()));
                let walk = self.begin_walk(cx, &scope);
                (scope, 0, ScanStage::Walk(Box::new(walk)))
            }
        };
        let identifying = match stage {
            ScanStage::Hash(hash) => return self.hash_and_build(cx, scope, walk_ms, hash, began),
            ScanStage::End(ending) => return self.end_step(cx, scope, walk_ms, ending),
            ScanStage::Identify(identifying) => identifying,
            ScanStage::Walk(mut walk) => {
                let started = cx.clock.now_ms();
                let until = self.budget.map(|b| b.phase_until(started));
                // A walk kept with nothing left to list goes on to the identification at once,
                // so a scan gets on also while commands keep coming.
                let walking = !walk.dirs.is_empty() || walk.listing.is_some();
                let end = self.walk(cx, &mut walk, until, began)?;
                walk_ms = walk_ms.saturating_add(cx.clock.now_ms().saturating_sub(started));
                match end {
                    WalkEnd::TooLarge => {
                        self.stop_too_large_in_scan(cx.clock.now_ms());
                        return Ok(ScanEnd::Done);
                    }
                    // Identifying the items of a large folder takes a while: a command that
                    // came during the walk goes first.
                    WalkEnd::Suspended | WalkEnd::Done
                        if walking && Self::stops(cx, until, began) =>
                    {
                        return Ok(self.suspend_scan(cx, scope, walk_ms, ScanStage::Walk(walk)));
                    }
                    WalkEnd::Suspended | WalkEnd::Done => {}
                }
                let started = cx.clock.now_ms();
                let begun = self.begin_identify(cx, *walk)?;
                walk_ms = walk_ms.saturating_add(cx.clock.now_ms().saturating_sub(started));
                let Some(identifying) = begun else {
                    self.stop_too_large_in_scan(cx.clock.now_ms());
                    return Ok(ScanEnd::Done);
                };
                Box::new(identifying)
            }
        };
        let started = cx.clock.now_ms();
        let until = self.budget.map(|b| b.phase_until(started));
        let step = self.identify_step(cx, identifying, until)?;
        walk_ms = walk_ms.saturating_add(cx.clock.now_ms().saturating_sub(started));
        let hash = match step {
            IdentifyEnd::Done(hash) => hash,
            IdentifyEnd::Kept(identifying) => {
                return Ok(self.suspend_scan(cx, scope, walk_ms, ScanStage::Identify(identifying)));
            }
            // The scan starts afresh in the next round, with the paths it took reported again.
            IdentifyEnd::Stale => {
                self.restore_scope(scope);
                self.scanning = false;
                self.cut = true;
                return Ok(ScanEnd::Suspended);
            }
        };
        if self.budget.is_some() && Self::yields(cx, began) {
            return Ok(self.suspend_scan(cx, scope, walk_ms, ScanStage::Hash(hash)));
        }
        self.hash_and_build(cx, scope, walk_ms, hash, began)
    }

    /// What the scan's walk starts from: the directories to list again and the files the
    /// last scan left waiting, taken from `scope` and the folder's state, which stays as it is
    /// until the scan ends.
    fn begin_walk(&mut self, cx: &Ctx<'_>, scope: &ScanScope) -> WalkState {
        // 1. Walk: list every directory in a full scan; in a partial one only the directories
        // the watcher named (with their ancestors) and new ones, and take the rest from the
        // index.
        // Files the last scan left unhashed at its budget are taken in again here, and hashed
        // first below.
        let waited: BTreeSet<Vec<String>> = self
            .deferred
            .keys()
            .chain(self.recheck.iter())
            .cloned()
            .collect();
        let local_index = NameIndex::new(&self.local);
        // A directory the walk takes from the index: the root, or one whose path leads to a
        // directory of the local tree at that very path.
        let known_dir = |dir: &[String]| -> Option<ItemId> {
            if dir.is_empty() {
                return Some(ROOT);
            }
            local_index
                .lookup_exact(dir)
                .filter(|id| self.local.path(id).as_deref() == Some(dir))
                .filter(|id| self.local.get(id).is_some_and(Node::is_dir))
        };
        // New files the last scan left unhashed, by the directory that holds them, with the
        // stat that scan read. A directory the index knows is not listed again for them: the
        // walk takes it from the index and these files with it. Listing every directory that
        // held one made each round of a large first upload walk most of the folder again: at
        // 20,000 files the walk of a pass took about 0.5 s instead of 0.1 s, and the
        // preparation 30 to 63 s instead of 17 (`docs/wiki/raw/2026-11-30-sync-throughput-
        // measurement.md`). A file changed since is read with its current stat by the hash, which
        // refuses a file that changes while it is read; one deleted since is not found there
        // and drops out; a directory the watcher names is listed as always.
        let mut carried: BTreeMap<Vec<String>, Vec<(String, Stat)>> = BTreeMap::new();
        let relist = match scope {
            ScanScope::Full => None,
            ScanScope::Paths(paths) => {
                let mut set = BTreeSet::new();
                let mut listed: Vec<Vec<String>> =
                    paths.iter().chain(self.recheck.iter()).cloned().collect();
                for (path, stat) in &self.deferred {
                    let Some((name, parent)) = path.split_last() else {
                        continue;
                    };
                    if known_dir(parent).is_some() {
                        carried
                            .entry(parent.to_vec())
                            .or_default()
                            .push((name.clone(), *stat));
                    } else {
                        listed.push(path.clone());
                    }
                }
                for path in listed {
                    for len in 0..=path.len() {
                        set.insert(path[..len].to_vec());
                    }
                }
                Some(set)
            }
        };
        // The first walk of a folder can list hundreds of thousands of entries before anything
        // is hashed: the window learns it at once instead of after the pass.
        if relist.is_none() && !self.local_known {
            self.scanning = true;
            cx.settings
                .progress
                .phase(&self.folder.to_string(), FolderPhase::Scanning);
        }
        let not_synced: Vec<(String, String)> = match &relist {
            None => Vec::new(),
            Some(set) => self
                .meta
                .not_synced
                .iter()
                .filter(|(path, _)| {
                    let parent: Vec<String> = path
                        .split('/')
                        .map(str::to_owned)
                        .collect::<Vec<_>>()
                        .split_last()
                        .map(|(_, p)| p.to_vec())
                        .unwrap_or_default();
                    !set.contains(&parent)
                })
                .cloned()
                .collect(),
        };
        // Below a finding, an exclusion or a directory the person keeps syncing nothing is
        // looked for: a `node_modules` holds many more. A place whose directory above is
        // another one on the disk by now (its project renamed, a new one under the old name)
        // says nothing about what lies there, so that is looked at.
        let still_there = |place: &&Place| {
            let Some(recorded) = self.file_ids.get(&place.parent) else {
                return true;
            };
            self.local.path(&place.parent).is_none_or(|path| {
                let stat = cx.fs.stat(&path).ok().flatten();
                stat.and_then(|s| s.file_id)
                    .is_none_or(|now| now == *recorded)
            })
        };
        let quiet_paths = Excluded::of(
            self.meta
                .exclusions
                .kept
                .iter()
                .chain(self.meta.exclusions.open.iter().map(|f| &f.place))
                .filter(still_there),
        )
        .paths_in(&self.local);
        // The parents of the held findings as the index knows them, with the directories their
        // listing holds: a held finding whose directory is gone leaves the question.
        let held_parents: BTreeMap<Vec<String>, Vec<Place>> = {
            let mut map: BTreeMap<Vec<String>, Vec<Place>> = BTreeMap::new();
            for f in self.meta.exclusions.open.iter().filter(|f| f.held) {
                if let Some(path) = f.place.path_in(&self.local) {
                    map.entry(path[..path.len() - 1].to_vec())
                        .or_default()
                        .push(f.place.clone());
                }
            }
            map
        };
        WalkState {
            waited,
            carried,
            relist,
            found: Vec::new(),
            unreadable: Vec::new(),
            not_synced,
            dirs: vec![Vec::new()],
            listing: None,
            quiet_paths,
            package_dirs: BTreeSet::new(),
            generated: Vec::new(),
            held_dirs: BTreeSet::new(),
            held_parents,
            vanished: Vec::new(),
            moved_along: Vec::new(),
        }
    }

    /// Lists the directories of `w` until none is left, or until `until` passed or a command
    /// waits; each round lists at least one directory, so a walk always gets on.
    fn walk(
        &self,
        cx: &mut Ctx<'_>,
        w: &mut WalkState,
        until: Option<i64>,
        began: std::time::Instant,
    ) -> Result<WalkEnd, SyncError> {
        let local_index = NameIndex::new(&self.local);
        // Every lookup of the scan goes through indexes of the names, built once per scan
        // (security review of the scan, HIGH 1; the local one above); the remote one only when
        // a new file needs it.
        let remote_index = std::cell::OnceCell::new();
        let local_dir_ids: std::cell::OnceCell<BTreeSet<u128>> = std::cell::OnceCell::new();
        // Generated directories (`crate::exclusions`). The excluded ones and the findings held
        // for their answer are left out like ignored entries, at their place as the index
        // knows it; one whose directory above was renamed in this very scan is caught after
        // the items are identified (step 2).
        let rule = self.excluded();
        let mut excluded_paths = rule.paths_in(&self.local);
        for (_, path) in &w.moved_along {
            excluded_paths.push(path.clone());
        }
        let left_over = rule.left_over_in(&self.local);
        let mut dir_of_id: Option<BTreeMap<u128, ItemId>> = None;
        let synced_index = std::cell::OnceCell::new();
        let detection = Detection {
            fs: cx.fs,
            local: &self.local,
            local_index: &local_index,
            synced: &self.synced,
            synced_index: &synced_index,
            remote: &self.remote,
            remote_index: &remote_index,
            fresh: self.meta.fresh_index,
            file_ids: &self.file_ids,
            dirs_by_id: std::cell::OnceCell::new(),
            exclusions: &self.meta.exclusions,
        };
        // The limits of a folder (follow-up check N-4), checked while walking, so a folder far
        // beyond them is not read to its end: more items than a device decodes, or an item
        // deeper than it decodes.
        let (max_items, max_depth) = (cx.settings.max_tree_items, cx.settings.max_tree_depth);
        let beyond = |found: &[(Vec<String>, Stat)]| {
            found.len() > max_items || found.last().is_some_and(|(p, _)| p.len() > max_depth)
        };
        // A round lists at least one directory or takes one entry, so a walk always gets on.
        let mut worked = false;
        loop {
            // The entries of the directory listed last, one by one: a new directory among them
            // is looked into (`holds_only_ignored`), which in a directory of hundreds of new
            // directories lists each of them once more before the walk gets to them.
            if let Some((dir, mut entries)) = w.listing.take() {
                while let Some(entry) = entries.pop_front() {
                    if worked && Self::stops(cx, until, began) {
                        entries.push_front(entry);
                        w.listing = Some((dir, entries));
                        return Ok(WalkEnd::Suspended);
                    }
                    worked = true;
                    let Some(name) = entry.name else {
                        w.not_synced.push((entry.display, "name".into()));
                        continue;
                    };
                    if is_ignored(&name, dir.is_empty()) {
                        continue;
                    }
                    let mut path = dir.clone();
                    path.push(name);
                    if excluded_paths.covers_entry(&path, entry.stat.kind == EntryType::Directory) {
                        continue;
                    }
                    if let (false, EntryType::Directory, Some(file_id)) =
                        (left_over.is_empty(), entry.stat.kind, entry.stat.file_id)
                    {
                        let was = dir_of_id
                            .get_or_insert_with(|| {
                                self.file_ids
                                    .iter()
                                    .filter(|(id, _)| self.local.get(id).is_some_and(Node::is_dir))
                                    .map(|(id, f)| (*f, *id))
                                    .collect()
                            })
                            .get(&file_id)
                            .and_then(|id| self.local.path(id))
                            .filter(|was| *was != path);
                        let mut found: Vec<(Place, Vec<String>)> = Vec::new();
                        if let Some(was) = &was {
                            for left in &left_over {
                                if let Some(rest) = left.path.strip_prefix(&was[..]) {
                                    let now = path.iter().chain(rest).cloned().collect();
                                    found.push((left.place.clone(), now));
                                }
                            }
                        }
                        let itself = path
                            .last()
                            .and_then(|name| left_over.iter().find(|l| l.is(name, Some(file_id))));
                        if let Some(left) = itself {
                            found.push((left.place.clone(), path.clone()));
                        } else if local_index.lookup_exact(&path).is_none() {
                            left_over_below(cx.fs, &path, &left_over, 0, &mut found);
                        }
                        for (place, now) in found {
                            excluded_paths.push(now.clone());
                            w.moved_along.push((place, now));
                        }
                        if itself.is_some() {
                            continue;
                        }
                    }
                    match entry.stat.kind {
                        EntryType::File => w.found.push((path, entry.stat)),
                        // A directory this device does not know and the server's tree does
                        // not hold, with nothing in it but ignored entries, is not taken in: it
                        // is what a delete from another device left behind around a `.git` (the
                        // executor's `remove_dir`), or a new repository without a file yet. It
                        // syncs with its first real file; taking it in now would bring a
                        // deleted directory back on every device.
                        EntryType::Directory
                            if local_index.lookup_exact(&path).is_none()
                                && !entry.stat.file_id.is_some_and(|f| {
                                    local_dir_ids
                                        .get_or_init(|| {
                                            self.file_ids
                                                .iter()
                                                .filter(|(item, _)| self.local.contains(item))
                                                .map(|(_, f)| *f)
                                                .collect()
                                        })
                                        .contains(&f)
                                })
                                && !remote_index
                                    .get_or_init(|| NameIndex::new(&self.remote))
                                    .lookup_exact(&path)
                                    .is_some_and(|id| {
                                        // A file at its place is no reason to take it in: the
                                        // merge gave it another name on every device then, and
                                        // its excluded directory went up (`make_way`).
                                        self.profile != FolderProfile::Plain
                                            || self.remote.get(&id).is_some_and(Node::is_dir)
                                    })
                                && holds_only_ignored(cx.fs, &path, &excluded_paths) => {}
                        EntryType::Directory => {
                            w.found.push((path.clone(), entry.stat));
                            w.dirs.push(path);
                        }
                        EntryType::Symlink | EntryType::Reparse => {
                            w.not_synced.push((path.join("/"), NOT_SYNCED_LINK.into()))
                        }
                        EntryType::System | EntryType::Other => w
                            .not_synced
                            .push((path.join("/"), NOT_SYNCED_SYSTEM.into())),
                    }
                }
            }
            let Some(dir) = w.dirs.pop() else {
                break;
            };
            if beyond(&w.found) {
                return Ok(WalkEnd::TooLarge);
            }
            if worked && Self::stops(cx, until, began) {
                w.dirs.push(dir);
                return Ok(WalkEnd::Suspended);
            }
            worked = true;
            if let Some(set) = &w.relist {
                let known = if dir.is_empty() {
                    Some(ROOT)
                } else {
                    local_index
                        .lookup_exact(&dir)
                        .filter(|id| self.local.path(id).as_deref() == Some(&dir[..]))
                };
                if let (false, Some(parent)) = (set.contains(&dir), known) {
                    // A directory taken from the index is looked at as well: one that came
                    // down from another device is found without a full scan.
                    if !w.quiet_paths.covers(&dir) {
                        let children: Vec<(&str, bool)> = self
                            .local
                            .children(&parent)
                            .filter_map(|c| self.local.get(c))
                            .map(|n| (n.name.as_str(), n.is_dir()))
                            .collect();
                        let finding = detection.finding(&dir, &children, &w.package_dirs);
                        if let Some((kind, held)) = finding {
                            w.generated.push((dir.clone(), kind, held));
                            w.quiet_paths.push(dir.clone());
                            if held {
                                w.held_dirs.insert(dir.clone());
                                continue;
                            }
                        }
                    }
                    for child in self.local.children(&parent) {
                        let Some(node) = self.local.get(child) else {
                            continue;
                        };
                        // An index written before a name joined the ignore list (a `.git` of
                        // version 0.1.0) still holds it; it never comes back from there.
                        if is_ignored(&node.name, dir.is_empty()) {
                            continue;
                        }
                        let mut path = dir.clone();
                        path.push(node.name.clone());
                        if excluded_paths.covers_entry(&path, node.is_dir()) {
                            continue;
                        }
                        let file_id = self.file_ids.get(child).copied();
                        match &node.kind {
                            NodeKind::Directory => {
                                w.found.push((
                                    path.clone(),
                                    Stat {
                                        kind: EntryType::Directory,
                                        size: 0,
                                        mtime_ms: 0,
                                        file_id,
                                        executable: false,
                                    },
                                ));
                                w.dirs.push(path);
                            }
                            NodeKind::File(v) => w.found.push((
                                path,
                                Stat {
                                    kind: EntryType::File,
                                    size: v.size,
                                    mtime_ms: v.mtime_ms,
                                    file_id,
                                    executable: v.executable,
                                },
                            )),
                        }
                    }
                    // The new files of this directory that wait for their hash (`carried`),
                    // unless the index holds an entry at that path by now.
                    for (name, stat) in w.carried.remove(&dir).unwrap_or_default() {
                        let mut path = dir.clone();
                        path.push(name);
                        let indexed = local_index
                            .lookup_exact(&path)
                            .is_some_and(|id| self.local.path(&id).as_deref() == Some(&path[..]));
                        if indexed || excluded_paths.covers(&path) {
                            continue;
                        }
                        w.found.push((path, stat));
                    }
                    continue;
                }
            }
            let entries = match cx.fs.list(&dir) {
                Ok(e) => e,
                Err(_) if !dir.is_empty() => {
                    w.unreadable.push(dir);
                    continue;
                }
                Err(e) => return Err(e.into()),
            };
            // The notes carried over from the last scan give way to this listing, also where
            // the directory is new under the name of one that was renamed away.
            if w.relist.is_some() {
                w.not_synced
                    .retain(|(path, _)| path.rsplit_once('/').map_or("", |p| p.0) != dir.join("/"));
            }
            {
                let holds_file = |name: &str| {
                    entries
                        .iter()
                        .any(|e| e.stat.kind == EntryType::File && e.name.as_deref() == Some(name))
                };
                if holds_file(crate::exclusions::PACKAGE_JSON) {
                    w.package_dirs.insert(dir.clone());
                }
                for place in w.held_parents.get(&dir).into_iter().flatten() {
                    let keys = crate::names::case_keys(&place.name);
                    let there = entries.iter().any(|e| {
                        e.stat.kind == EntryType::Directory
                            && e.name.as_deref().is_some_and(|n| {
                                n == place.name || crate::names::case_keys(n).collides(&keys)
                            })
                    });
                    if !there {
                        w.vanished.push(place.clone());
                    }
                }
                if !w.quiet_paths.covers(&dir) {
                    let children: Vec<(&str, bool)> = entries
                        .iter()
                        .filter_map(|e| {
                            let name = e.name.as_deref()?;
                            match e.stat.kind {
                                EntryType::File => Some((name, false)),
                                EntryType::Directory => Some((name, true)),
                                _ => None,
                            }
                        })
                        .collect();
                    let finding = detection.finding(&dir, &children, &w.package_dirs);
                    if let Some((kind, held)) = finding {
                        w.generated.push((dir.clone(), kind, held));
                        w.quiet_paths.push(dir.clone());
                        if held {
                            w.held_dirs.insert(dir.clone());
                            continue;
                        }
                    }
                }
            }
            w.listing = Some((dir, entries.into()));
        }
        if beyond(&w.found) {
            return Ok(WalkEnd::TooLarge);
        }
        Ok(WalkEnd::Done)
    }

    /// Begins the identification of the items the walk found ([`crate::identify`]); `None` when
    /// the folder is beyond its limits. What needs the disk or changes the folder's state is
    /// done here: held directories leave the scan, a file ID found at two paths is read again,
    /// and the entries that cannot sync are noted. The rest runs on a thread of its own with
    /// copies of the trees in a round with a work budget, else here at once.
    fn begin_identify(
        &mut self,
        cx: &mut Ctx<'_>,
        w: WalkState,
    ) -> Result<Option<Identifying>, SyncError> {
        let WalkState {
            waited,
            mut found,
            unreadable,
            mut not_synced,
            generated,
            held_dirs,
            vanished,
            moved_along,
            relist,
            ..
        } = w;
        self.walked_all = relist.is_none() && unreadable.is_empty();
        self.moved_along = moved_along;
        let (max_items, max_depth) = (cx.settings.max_tree_items, cx.settings.max_tree_depth);
        if found.len() > max_items || found.last().is_some_and(|(p, _)| p.len() > max_depth) {
            return Ok(None);
        }
        // A finding held for its answer stays out like an excluded directory; its parent's
        // listing put it in before its own listing told what it is.
        if !held_dirs.is_empty() {
            found.retain(|(path, _)| !held_dirs.contains(path));
        }
        // One file ID at several paths is a hard link, or an entry the person moved while the
        // walk read the folder: listed at its old place before the move and at its new one
        // after it. Read again, a path that no longer holds the ID is left out. Before, both
        // were kept as hard links, and the moved file went out twice, as a new item next to
        // the old one (fault simulation, seed 779). Sorted pairs instead of a map of lists:
        // the check runs on the engine thread over every entry of the walk.
        let mut by_id: Vec<(u128, usize)> = found
            .iter()
            .enumerate()
            .filter_map(|(i, (_, stat))| stat.file_id.map(|f| (f, i)))
            .collect();
        by_id.sort_unstable();
        let mut stale: BTreeSet<usize> = BTreeSet::new();
        for run in by_id
            .chunk_by(|a, b| a.0 == b.0)
            .filter(|run| run.len() > 1)
        {
            for &(f, i) in run {
                let holds = cx
                    .fs
                    .stat(&found[i].0)
                    .ok()
                    .flatten()
                    .is_some_and(|s| s.file_id == Some(f));
                if !holds {
                    stale.insert(i);
                }
            }
        }
        drop(by_id);
        if !stale.is_empty() {
            found = found
                .into_iter()
                .enumerate()
                .filter(|(i, _)| !stale.contains(i))
                .map(|(_, e)| e)
                .collect();
        }
        // What the last scan noted below a directory this one could not read still holds, and a
        // note whose directory is gone goes with it: kept, it would hold a file another device
        // puts there later.
        let in_unreadable =
            |path: &[&str]| unreadable.iter().any(|dir| path.starts_with(&strs(dir)));
        if !unreadable.is_empty() {
            let kept = self.meta.not_synced.iter();
            not_synced.extend(
                kept.filter(|(path, _)| in_unreadable(&path.split('/').collect::<Vec<_>>()))
                    .cloned(),
            );
        }
        if !not_synced.is_empty() {
            let dirs: HashSet<Vec<&str>> = found
                .iter()
                .filter(|(_, stat)| stat.kind == EntryType::Directory)
                .map(|(path, _)| strs(path))
                .collect();
            not_synced.retain(|(path, _)| {
                let mut path: Vec<&str> = path.split('/').collect();
                path.pop();
                path.is_empty() || dirs.contains(&path) || in_unreadable(&path)
            });
        }
        not_synced.sort();
        not_synced.dedup();
        self.meta.not_synced = not_synced;

        let newest = cx
            .account
            .folder_reader(&self.folder)?
            .writable_generation();
        let rule = self.excluded();
        let places: Vec<Place> = self
            .meta
            .exclusions
            .excluded
            .iter()
            .map(|e| &e.place)
            .chain(
                self.meta
                    .exclusions
                    .open
                    .iter()
                    .filter(|f| f.held)
                    .map(|f| &f.place),
            )
            .cloned()
            .collect();
        let mut seed = [0u8; 32];
        cx.entropy.fill(&mut seed)?;
        let hold = cx.settings.transfers.current();
        let spellings = self.held_spellings(cx.fs, &found);
        let request = IdentifyRequest {
            local: Cow::Borrowed(&self.local),
            synced: Cow::Borrowed(&self.synced),
            remote: Cow::Borrowed(&self.remote),
            file_ids: Cow::Borrowed(&self.file_ids),
            partial_hashes: Cow::Borrowed(&self.partial_hashes),
            rehash: Cow::Borrowed(&self.rehash),
            found,
            generated,
            waited,
            excludes: !rule.is_empty(),
            places,
            excluded_paths: rule.paths_in(&self.local),
            tolerance: cx.fs.mtime_tolerance_ms(),
            newest,
            hold,
            seed,
            held: self.occupied.clone(),
            spellings,
        };
        let size = request.found.len().max(self.local.len());
        let (job, found) = if self.on_thread(cx, size) {
            let request = IdentifyRequest {
                local: Cow::Owned(request.local.into_owned()),
                synced: Cow::Owned(request.synced.into_owned()),
                remote: Cow::Owned(request.remote.into_owned()),
                file_ids: Cow::Owned(request.file_ids.into_owned()),
                partial_hashes: Cow::Owned(request.partial_hashes.into_owned()),
                rehash: Cow::Owned(request.rehash.into_owned()),
                ..request
            };
            let job = Job::start(
                "hangar-drive-identify",
                request,
                identify,
                cx.settings.job_gate.clone(),
                &self.lanes.identify,
            );
            (Some(job), None)
        } else {
            (None, Some(Box::new(identify(request))))
        };
        Ok(Some(Identifying {
            job,
            found,
            compare_to: Vec::new(),
            unreadable,
            vanished,
            hold,
            rehash: self.rehash.clone(),
        }))
    }

    /// Goes on with the identification of a scan's items ([`Identifying`]): waits for its
    /// thread in slices, then asks the index which changed files to compare with an older
    /// generation, a slice of files at a time. Stops for a waiting command or at `until` and
    /// keeps what it has; a result made from values that are no longer the folder's is dropped.
    fn identify_step(
        &mut self,
        cx: &mut Ctx<'_>,
        mut identifying: Box<Identifying>,
        until: Option<i64>,
    ) -> Result<IdentifyEnd, SyncError> {
        if identifying.found.is_none() {
            let Some(job) = identifying.job.as_ref() else {
                return Err(SyncError::Invalid("an identification without its job"));
            };
            let found = loop {
                match job.wait(PLAN_WAIT_SLICE) {
                    JobState::Ready(found) => break found,
                    JobState::Failed => {
                        return Err(SyncError::Invalid("the identification of a scan failed"))
                    }
                    // The thread goes on meanwhile; the next round takes its result.
                    JobState::Running if Self::spent(cx, until) => {
                        return Ok(IdentifyEnd::Kept(identifying))
                    }
                    JobState::Running => {}
                }
            };
            identifying.job = None;
            // The trees and the generation are the pending scan's key ([`ScanKey`]); these
            // are the other values the identification read.
            if identifying.hold != cx.settings.transfers.current()
                || identifying.rehash != self.rehash
            {
                return Ok(IdentifyEnd::Stale);
            }
            identifying.found = Some(found);
        }
        let Some(found) = identifying.found.as_mut() else {
            return Err(SyncError::Invalid("an identification without its result"));
        };
        let reader = cx.account.folder_reader(&self.folder)?;
        let mut asked = 0usize;
        while identifying.compare_to.len() < found.before.len() {
            if asked >= COMPARE_STEP_FILES && Self::spent(cx, until) {
                return Ok(IdentifyEnd::Kept(identifying));
            }
            let i = identifying.compare_to.len();
            let compare = found.before[i]
                .and_then(|c| {
                    cx.store
                        .chunk_list(&self.folder, &c)
                        .ok()
                        .flatten()
                        .and_then(|l| l.generation)
                        .map(|g| (c, Generation(g)))
                })
                .filter(|(_, g)| *g != found.jobs[i].generation && reader.keys(*g).is_ok());
            found.jobs[i].compare = compare.map(|(_, g)| g);
            identifying.compare_to.push(compare.map(|(c, _)| c));
            if found.before[i].is_some() {
                asked += 1;
            }
        }
        let Identifying {
            found,
            compare_to,
            unreadable,
            vanished,
            rehash,
            ..
        } = *identifying;
        let Some(found) = found else {
            return Err(SyncError::Invalid("an identification without its result"));
        };
        Ok(IdentifyEnd::Done(Box::new(self.finish_identify(
            cx, *found, compare_to, unreadable, vanished, rehash,
        ))))
    }

    /// Takes an identification in ([`crate::identify::Identified`]): notes the generated
    /// directories found, and the scan goes on with hashing.
    fn finish_identify(
        &mut self,
        cx: &mut Ctx<'_>,
        found: Identified,
        compare_to: Vec<Option<ContentKey>>,
        unreadable: Vec<Vec<String>>,
        vanished: Vec<Place>,
        rehash_contents: BTreeSet<ContentKey>,
    ) -> HashState {
        let Identified {
            items,
            by_path,
            notes,
            jobs,
            job_items,
            deferrable,
            versions,
            deferred,
            recheck,
            held_up,
            queue,
            left,
            ..
        } = found;
        for (place, kind, held) in notes {
            self.meta.exclusions.note(place, kind, held);
        }
        for place in &vanished {
            self.meta.exclusions.forget_open(place);
        }
        self.hashed_in_scan = !jobs.is_empty();
        // What is left to hash is the preparation's remaining work: counted from the stats the
        // walk read anyway, so the progress costs no extra pass over the disk.
        if !jobs.is_empty() {
            self.preparation
                .get_or_insert_with(Default::default)
                .plan(jobs.len() as u64, left);
        }
        // The walk is over: the live snapshots of the rest of the pass (its uploads) must not
        // keep showing it. Throttled like any phase report; a later live snapshot carries it.
        if std::mem::take(&mut self.scanning) {
            cx.settings
                .progress
                .phase(&self.folder.to_string(), self.phase());
        }
        // A job resumes the chunks an earlier scan hashed of its file; those of files no job
        // hashes any more go.
        let resumed: BTreeSet<&Vec<String>> = jobs
            .iter()
            .filter(|j| j.resume.is_some())
            .map(|j| &j.path)
            .collect();
        self.partial_hashes.retain(|path, _| resumed.contains(path));
        let done = vec![false; jobs.len()];
        HashState {
            items,
            by_path,
            unreadable,
            jobs,
            job_items,
            compare_to,
            deferrable,
            versions,
            done,
            shapes: Vec::new(),
            hashed_ids: BTreeMap::new(),
            failed: Vec::new(),
            queue,
            deferred,
            recheck,
            held_up,
            rehash_contents,
            hash_left_ms: None,
        }
    }

    /// Hashes the files of `h` and builds the new local tree, or keeps the scan for the next
    /// round when a command waits before the hashing is through.
    fn hash_and_build(
        &mut self,
        cx: &mut Ctx<'_>,
        scope: ScanScope,
        walk_ms: i64,
        mut h: Box<HashState>,
        began: std::time::Instant,
    ) -> Result<ScanEnd, SyncError> {
        let reader = cx.account.folder_reader(&self.folder)?;
        let tolerance = cx.fs.mtime_tolerance_ms();
        let exec_supported = cx.fs.exec_supported();
        // 4. Hash, in parallel with backpressure, in batches so the round's work budget is
        // checked between them. `None`: left for the next scan. A scan that goes on after a
        // command gets what was left of its hashing time, at least the phase's share.
        let now = cx.clock.now_ms();
        let until = self.budget.map(|b| match h.hash_left_ms {
            None => b.hash_until(now, walk_ms),
            Some(left) => b.phase_until(now).max(now.saturating_add(left)),
        });
        let threads = cx.settings.hash_threads;
        // A large file stops between two chunks at the budget or for a waiting command, checked
        // by the hashing threads themselves in wall time ([`ChunkError::Paused`]).
        let stop = {
            let interrupt = cx.settings.interrupt.clone();
            let deadline = until.map(|u| {
                let left = u.saturating_sub(cx.clock.now_ms()).max(0);
                std::time::Instant::now()
                    + std::time::Duration::from_millis(u64::try_from(left).unwrap_or(0))
            });
            move || deadline.is_some_and(|d| std::time::Instant::now() >= d || interrupt.pending())
        };
        // Large files stopped part way in this round: hashed first when the scan goes on.
        let mut stopped: Vec<usize> = Vec::new();
        let mut hashed_here = false;
        while !h.queue.is_empty() {
            let mut batch: Vec<usize> = Vec::new();
            let mut bytes = 0u64;
            while let Some(&i) = h.queue.front() {
                if !batch.is_empty()
                    && (bytes >= HASH_BATCH_BYTES || batch.len() >= HASH_BATCH_FILES)
                {
                    break;
                }
                bytes = bytes.saturating_add(h.job_items[i].2.size);
                batch.push(i);
                h.queue.pop_front();
            }
            let batch_jobs: Vec<HashJob> =
                batch.iter().map(|i| self.hash_job(&h.jobs[*i])).collect();
            let hashed = hash_many(cx.fs, &batch_jobs, reader.all_keys(), threads, &stop);
            hashed_here = true;
            for (&index, result) in batch.iter().zip(hashed) {
                match result {
                    // Left for later, which goes on from these chunks.
                    Err(ChunkError::Paused(partial)) => {
                        h.jobs[index].resume = Some((*partial).clone());
                        self.partial_hashes
                            .insert(h.jobs[index].path.clone(), *partial);
                        stopped.push(index);
                    }
                    other => {
                        self.partial_hashes.remove(&h.jobs[index].path);
                        self.take_hash(cx, &mut h, index, other, exec_supported, tolerance)?;
                    }
                }
            }
            if h.queue.is_empty() && stopped.is_empty() {
                break;
            }
            // A command waits within the hashing time: the scan stops here as it is, and the
            // next round goes on with the files left, the stopped ones first, without walking
            // the folder again. Once the time is over the scan ends as usual even when a
            // command waits, so the tree grows and the uploads go on while commands keep
            // coming; the end of a scan is bounded by the files of one hashing time.
            let over = until.is_some_and(|u| cx.clock.now_ms() >= u);
            if until.is_some() && !over && Self::yields(cx, began) {
                for index in stopped.drain(..).rev() {
                    h.queue.push_front(index);
                }
                h.hash_left_ms = until.map(|u| u.saturating_sub(cx.clock.now_ms()).max(0));
                return Ok(self.suspend_scan(cx, scope, walk_ms, ScanStage::Hash(h)));
            }
            if !stopped.is_empty() && h.queue.is_empty() {
                self.cut = true;
                break;
            }
            if !stopped.is_empty() || Self::spent(cx, until) {
                // The budget is spent: what may wait is left for the next scan, what may not
                // is hashed now.
                let rest: Vec<usize> = h.queue.drain(..).collect();
                let must: Vec<usize> = rest.into_iter().filter(|i| !h.deferrable[*i]).collect();
                let must_jobs: Vec<HashJob> =
                    must.iter().map(|i| self.hash_job(&h.jobs[*i])).collect();
                let hashed = hash_many(cx.fs, &must_jobs, reader.all_keys(), threads, &|| false);
                for (&index, result) in must.iter().zip(hashed) {
                    self.take_hash(cx, &mut h, index, result, exec_supported, tolerance)?;
                }
                self.cut = true;
                break;
            }
        }
        // A command that came while this round hashed goes before the end of a large scan, which
        // copies the trees for the new one (50 ms at 184,000 items, 100 to 370 ms under load):
        // the next round begins it at once, with nothing left to hash. A small scan ends here,
        // in well under a millisecond.
        if hashed_here
            && until.is_some()
            && Self::yields(cx, began)
            && self.on_thread(cx, h.items.len().max(self.local.len()))
        {
            return Ok(self.suspend_scan(cx, scope, walk_ms, ScanStage::Hash(h)));
        }
        let ending = self.begin_end(cx, h)?;
        self.end_step(cx, scope, walk_ms, Box::new(ending))
    }

    /// Begins the end of a scan whose hashing is through ([`Ending`]): settles what waits for
    /// the next scan, and builds the new local tree ([`crate::rebuild`]) on a thread of its own
    /// from copies of the trees in a round with a work budget, else here at once.
    fn begin_end(&mut self, cx: &mut Ctx<'_>, h: Box<HashState>) -> Result<Ending, SyncError> {
        let HashState {
            items,
            by_path,
            unreadable,
            jobs,
            job_items,
            mut versions,
            done,
            mut deferred,
            mut recheck,
            held_up,
            rehash_contents,
            shapes,
            hashed_ids,
            failed,
            ..
        } = *h;
        let mut rehash = BTreeSet::new();
        let mut waiting = (0u64, 0u64);
        for (index, (item, prev, stat)) in job_items.iter().enumerate() {
            if done[index] {
                if prev.is_none() {
                    waiting = (
                        waiting.0.saturating_add(1),
                        waiting.1.saturating_add(stat.size),
                    );
                }
                continue;
            }
            // Left for the next scan: the known version stays meanwhile, and an unchanged file
            // that waits for a new hash stays marked for it.
            if let Some(v) = prev.and_then(|v| landed_version(item, v, &self.synced, &self.remote))
            {
                versions.insert(*item, v);
                recheck.insert(jobs[index].path.clone());
                if rehash_contents.contains(&v.content) {
                    rehash.insert(v.content);
                }
            } else {
                deferred.insert(jobs[index].path.clone(), *stat);
            }
        }
        for stat in deferred.values() {
            waiting = (
                waiting.0.saturating_add(1),
                waiting.1.saturating_add(stat.size),
            );
        }
        let contents: Vec<ContentKey> = versions.values().map(|v| v.content).collect();
        // Judged now, from the trees the scan's key holds unchanged until its end: a file that
        // looks encrypted, or one held already, is not stored ahead, so a crash between two
        // pieces leaves no row of it in the index without its verdict (security review of the
        // stepwise planning, M2).
        let verdicts = suspicious_verdicts(&self.synced, &self.remote, shapes);
        let held_back: BTreeSet<ItemId> = verdicts
            .iter()
            .filter(|(_, flagged)| *flagged)
            .map(|(item, _)| *item)
            .chain(self.meta.suspicious.keys().copied())
            .collect();
        let unlanded = self.unlanded(&unreadable);
        let occupied = self.occupied_spellings(cx.fs, &items);
        let (job, built) = if self.on_thread(cx, items.len().max(self.local.len())) {
            let request = BuildRequest {
                local: self.local.clone(),
                synced: Cow::Owned(self.synced.clone()),
                file_ids: Cow::Owned(self.file_ids.clone()),
                items,
                by_path,
                versions,
                hashed_ids,
                unreadable,
                occupied,
                held_before: self.occupied.clone(),
                unlanded,
                ahead: true,
                held_back,
            };
            let job = Job::start(
                "hangar-drive-build",
                request,
                build_local,
                cx.settings.job_gate.clone(),
                &self.lanes.build,
            );
            (Some(job), None)
        } else {
            let local = std::mem::take(&mut self.local);
            let built = build_local(BuildRequest {
                local,
                synced: Cow::Borrowed(&self.synced),
                file_ids: Cow::Borrowed(&self.file_ids),
                items,
                by_path,
                versions,
                hashed_ids,
                unreadable,
                occupied,
                held_before: self.occupied.clone(),
                unlanded,
                ahead: false,
                held_back,
            });
            (None, Some(Box::new(built)))
        };
        Ok(Ending {
            job,
            built,
            written: 0,
            failed,
            all_done: done.iter().all(|d| *d),
            deferred,
            recheck,
            rehash,
            held_up,
            verdicts,
            contents,
            waiting,
        })
    }

    /// The files of the local tree whose only evidence is a row stored ahead of a write
    /// ([`FsDisk::store_landing`]): the index has them as the server does, and the synced tree
    /// does not. After a crash the disk may hold an older version or nothing. A scan that reads
    /// their directory finds out; only for one it cannot read (`unreadable`) is the set needed.
    /// A file in it by mistake costs nothing: the server holds that very version, and a write
    /// over what the disk really has is refused until the next scan has seen it.
    fn unlanded(&self, unreadable: &[Vec<String>]) -> BTreeSet<ItemId> {
        if unreadable.is_empty() {
            return BTreeSet::new();
        }
        self.local
            .iter()
            .filter(|(id, node)| {
                node.kind
                    .file()
                    .is_some_and(|v| landed_version(id, *v, &self.synced, &self.remote) != Some(*v))
            })
            .map(|(id, _)| *id)
            .collect()
    }

    /// Goes on with the end of a scan ([`Ending`]): waits for the new tree's thread in slices,
    /// then stores its new items ahead ([`crate::rebuild::Built::ahead`]) in transactions of
    /// [`FolderSettings::save_step_items`], and takes the tree once all are stored. Stops for a
    /// waiting command or at the budget between two, at least one a round, and keeps the end
    /// for the next round.
    fn end_step(
        &mut self,
        cx: &mut Ctx<'_>,
        scope: ScanScope,
        walk_ms: i64,
        mut ending: Box<Ending>,
    ) -> Result<ScanEnd, SyncError> {
        let until = self.budget.map(|b| b.phase_until(cx.clock.now_ms()));
        if ending.built.is_none() {
            let Some(job) = ending.job.as_ref() else {
                return Err(SyncError::Invalid("the end of a scan without its job"));
            };
            let built = loop {
                match job.wait(PLAN_WAIT_SLICE) {
                    JobState::Ready(built) => break built,
                    JobState::Failed => {
                        return Err(SyncError::Invalid("the new tree of a scan failed"))
                    }
                    // The thread goes on meanwhile; the next round takes its tree.
                    JobState::Running if Self::spent(cx, until) => {
                        return Ok(self.suspend_scan(cx, scope, walk_ms, ScanStage::End(ending)));
                    }
                    JobState::Running => {}
                }
            };
            ending.job = None;
            ending.built = Some(built);
        }
        let step = cx.settings.save_step_items.max(1);
        let mut pieces = 0usize;
        loop {
            let Some(built) = ending.built.as_ref() else {
                return Err(SyncError::Invalid("the end of a scan without its tree"));
            };
            if ending.written >= built.ahead.len() {
                break;
            }
            if pieces > 0 && Self::spent(cx, until) {
                return Ok(self.suspend_scan(cx, scope, walk_ms, ScanStage::End(ending)));
            }
            let to = ending.written.saturating_add(step).min(built.ahead.len());
            if let Err(e) = self.store_ahead(cx.store, &built.ahead[ending.written..to]) {
                // What went to the index before is no one's now; the next save removes it.
                let stored = built.ahead[..ending.written].iter().map(|(id, _, _)| *id);
                self.stray_rows.extend(stored);
                return Err(e);
            }
            ending.written = to;
            pieces += 1;
        }
        self.finish_end(cx, *ending)?;
        Ok(ScanEnd::Done)
    }

    /// Stores `rows` of a new local tree ahead of it ([`crate::rebuild::Built::ahead`]) in one
    /// transaction, with the removal of rows a dropped scan stored ahead ([`Self::stray_rows`]):
    /// those must be gone before new ones go, so no two items of one path meet in the index.
    fn store_ahead(
        &mut self,
        store: &mut dyn Store,
        rows: &[(ItemId, Node, Option<u128>)],
    ) -> Result<(), SyncError> {
        let stray = self.take_stray_rows();
        let mut batch = SaveBatch {
            remote: TreeDelta::default(),
            synced: TreeDelta::default(),
            local: TreeDelta {
                upsert: rows.iter().map(|(id, n, _)| (*id, n.clone())).collect(),
                remove: stray.clone(),
            },
            file_ids: rows
                .iter()
                .filter_map(|(id, _, f)| f.map(|f| (*id, Some(f))))
                .collect(),
            meta: None,
        };
        batch.file_ids.extend(
            stray
                .iter()
                .filter(|id| !self.file_ids.contains_key(*id))
                .map(|id| (*id, None)),
        );
        if let Err(e) = store.save_folder(&self.folder, &batch) {
            self.stray_rows.extend(stray);
            return Err(e.into());
        }
        Ok(())
    }

    /// The rows a dropped scan stored ahead whose items the local tree does not hold.
    fn take_stray_rows(&mut self) -> Vec<ItemId> {
        std::mem::take(&mut self.stray_rows)
            .into_iter()
            .filter(|id| !self.local.contains(id))
            .collect()
    }

    /// Ends a scan with its new local tree: takes it and settles what waits.
    fn finish_end(&mut self, cx: &mut Ctx<'_>, ending: Ending) -> Result<(), SyncError> {
        let Ending {
            built,
            failed,
            all_done,
            deferred,
            recheck,
            rehash,
            held_up,
            verdicts,
            ..
        } = ending;
        let Some(built) = built else {
            return Err(SyncError::Invalid("the end of a scan without its tree"));
        };
        for item in failed {
            let entry = self.meta.backoff.entry(item).or_insert((0, 0));
            entry.0 += 1;
        }
        // A file left for the next scan keeps the preparation going; without one it is over.
        if all_done {
            self.preparation = None;
        }
        // The scan's view of what waits replaces the last one's.
        self.deferred = deferred;
        self.recheck = recheck;
        self.rehash = rehash;
        self.held_up = held_up;
        let now = cx.clock.now_ms();
        for (item, flagged) in verdicts {
            if flagged {
                self.meta.suspicious.entry(item).or_insert(now);
            } else {
                self.meta.suspicious.remove(&item);
            }
        }
        let Built {
            local,
            file_ids,
            file_ids_changed,
            occupied,
            ..
        } = *built;
        self.local = local;
        if self.occupied != occupied {
            self.occupied = occupied;
            self.occupied_edition = self.occupied_edition.wrapping_add(1);
        }
        self.file_ids = file_ids;
        self.file_ids_dirty.extend(file_ids_changed);
        // A question whose directory above is gone from every tree went with it; an exclusion
        // keeps its last path and binds to a directory found there again.
        let (local, synced, remote) = (&self.local, &self.synced, &self.remote);
        let known = |id: &ItemId| local.contains(id) || synced.contains(id) || remote.contains(id);
        self.meta.exclusions.prune(known);
        for (place, path) in std::mem::take(&mut self.moved_along) {
            self.meta.exclusions.moved_to(&place, &path);
        }
        let fs = cx.fs;
        self.meta.exclusions.refresh_paths(
            local,
            known,
            |path| {
                local
                    .lookup_exact(path)
                    .filter(|id| local.get(id).is_some_and(Node::is_dir))
            },
            |path, kind| generated_on_disk(fs, path, kind),
            |path| {
                fs.stat(path)
                    .ok()
                    .flatten()
                    .is_some_and(|s| s.kind == EntryType::Directory)
            },
            cx.clock.now_ms(),
        );
        let (full, now) = (self.walked_all, cx.clock.now_ms());
        self.meta.exclusions.note_dir_ids(full, now, |path| {
            fs.stat(path)
                .ok()
                .flatten()
                .filter(|s| s.kind == EntryType::Directory)
                .and_then(|s| s.file_id)
        });
        self.note_local_deletes(cx.clock.now_ms());
        self.local_known = true;
        Ok(())
    }

    /// Stops the folder as too large from a scan: what waited for its hash waits no longer.
    fn stop_too_large_in_scan(&mut self, now: i64) {
        self.deferred.clear();
        self.recheck.clear();
        self.stop_too_large(now);
    }

    /// Takes the hash of job `index` of `h` into the scan: its chunk list into the index and its
    /// version, at once, so the end of a scan that hashed for a long time has little left to
    /// do.
    fn take_hash(
        &mut self,
        cx: &mut Ctx<'_>,
        h: &mut HashState,
        index: usize,
        result: Result<crate::chunker::Hashed, ChunkError>,
        exec_supported: bool,
        tolerance: i64,
    ) -> Result<(), SyncError> {
        let (item, prev, stat) = h.job_items[index];
        h.done[index] = true;
        if let Some(prep) = &mut self.preparation {
            prep.hashed(stat.size);
        }
        match result {
            // The hash read another file than the walk saw at this path (replaced in between,
            // or a waiting file's walk stat is out of date): its bytes are not the walked
            // entry's. Nothing of it is taken; the known version stays, and the next scan lists
            // the directory again and hashes what is there then (security review of the
            // throughput change, N1).
            Ok(hashed)
                if stat.file_id.is_some()
                    && hashed.stat.file_id.is_some()
                    && stat.file_id != hashed.stat.file_id =>
            {
                if let Some(v) =
                    prev.and_then(|v| landed_version(&item, v, &self.synced, &self.remote))
                {
                    h.versions.insert(item, v);
                }
                h.recheck.insert(h.jobs[index].path.clone());
                // Not in sync yet: the next pass follows at once.
                self.cut = true;
            }
            Ok(hashed) => {
                let generation = h.jobs[index].generation;
                // The file ID the hash read, which the version's bytes belong to; the walk's
                // stat may be older (a waiting file's, carried from an earlier walk).
                if let Some(f) = hashed.stat.file_id {
                    h.hashed_ids.insert(item, f);
                }
                // The content of the previous version (or the remote file) when the bytes are
                // still its bytes: its chunks are known to this device and kept, and the new IDs
                // are not needed.
                let content = match (h.compare_to[index], &hashed.compare_chunks) {
                    (Some(before), Some(old)) if ContentKey::of_chunks(old) == before => before,
                    _ => ContentKey::of_chunks(&hashed.chunks),
                };
                if cx.store.chunk_list(&self.folder, &content)?.is_none() {
                    cx.store.put_chunk_list(
                        &self.folder,
                        &content,
                        &ChunkList {
                            generation: Some(generation.0),
                            chunks: hashed.chunks,
                        },
                    )?;
                }
                // The plaintext's hash came with the same read (notes folders only): its MAC
                // waits until this version is the synced one ([`Self::store_pending_macs`]).
                if let (Some(key), Some(sha)) = (&self.mac_key, hashed.plain_sha256) {
                    if let Some(mac) = key.mac(&sha) {
                        self.pending_macs.insert(
                            item,
                            PendingMac {
                                content,
                                mac,
                                stat: hashed.stat,
                                change_stamp: hashed.change_stamp,
                            },
                        );
                    }
                }
                let executable = if exec_supported {
                    hashed.stat.executable
                } else {
                    prev.map(|v| v.executable)
                        .or_else(|| {
                            self.synced
                                .get(&item)
                                .and_then(|n| n.kind.file())
                                .map(|v| v.executable)
                        })
                        .unwrap_or(false)
                };
                let version = match prev {
                    Some(v) if v.content == content && v.size == hashed.stat.size => FileVersion {
                        mtime_ms: if (v.mtime_ms - hashed.stat.mtime_ms).abs() <= tolerance {
                            v.mtime_ms
                        } else {
                            hashed.stat.mtime_ms
                        },
                        executable,
                        ..v
                    },
                    _ => FileVersion {
                        size: hashed.stat.size,
                        mtime_ms: hashed.stat.mtime_ms,
                        executable,
                        content,
                    },
                };
                h.versions.insert(item, version);
                h.shapes
                    .push((item, h.jobs[index].path.clone(), hashed.sample, content));
            }
            Err(ChunkError::Fs(FsError::NotFound)) => {}
            Err(_) => {
                // Locked or changed while reading: keep the known version for now. The failure
                // counts once the scan ends, so a scan dropped and run again counts it once.
                if let Some(prev) = prev {
                    let known = landed_version(&item, prev, &self.synced, &self.remote);
                    if let Some(v) = known {
                        h.versions.insert(item, v);
                    }
                    // What the disk really holds is still to be found out.
                    if known != Some(prev) {
                        h.recheck.insert(h.jobs[index].path.clone());
                    }
                }
                h.failed.push(item);
            }
        }
        Ok(())
    }

    /// What a pending scan holds is valid for now ([`ScanKey`]).
    fn scan_key(&self, cx: &Ctx<'_>) -> ScanKey {
        ScanKey {
            trees: (
                self.local.edition(),
                self.synced.edition(),
                self.remote.edition(),
            ),
            rules: self.ignore.epoch(),
            generation: cx.account.newest_generation(&self.folder).map(|g| g.0),
        }
    }

    /// Keeps the scan for the folder's next round, which goes on from `stage`.
    fn suspend_scan(
        &mut self,
        cx: &Ctx<'_>,
        scope: ScanScope,
        walk_ms: i64,
        stage: ScanStage,
    ) -> ScanEnd {
        self.pending_scan = Some(PendingScan {
            key: self.scan_key(cx),
            scope,
            walk_ms,
            stage,
        });
        self.cut = true;
        ScanEnd::Suspended
    }

    /// The scan the last round kept, while nothing it was made from changed since; otherwise
    /// it is dropped and the next scan starts afresh.
    fn take_pending_scan(&mut self, cx: &Ctx<'_>) -> Option<PendingScan> {
        let pending = self.pending_scan.take()?;
        if pending.key == self.scan_key(cx) {
            return Some(pending);
        }
        self.pending_scan = Some(pending);
        self.drop_pending_scan();
        None
    }

    /// Drops a kept scan ([`Self::drop_pending_scan`]) and a plan made part way
    /// ([`PendingPlan`]): the folder lets go of what it worked on, and the next round reads the
    /// disk and plans afresh. A planning thread still at work finishes alone, and its plan goes.
    fn drop_pending_work(&mut self) {
        self.drop_pending_scan();
        self.planning = None;
        self.stage = None;
        self.reached = None;
    }

    /// Drops a kept scan: the paths it took from [`Self::scan_scope`] are reported again, so
    /// the next scan reads them. Nothing else of it reached the folder's state.
    fn drop_pending_scan(&mut self) {
        let Some(pending) = self.pending_scan.take() else {
            return;
        };
        self.scanning = false;
        if let ScanStage::End(ending) = &pending.stage {
            if let Some(built) = &ending.built {
                let stored = built.ahead[..ending.written].iter().map(|(id, _, _)| *id);
                self.stray_rows.extend(stored);
            }
        }
        self.restore_scope(pending.scope);
    }

    /// Reports the paths a scan took from [`Self::scan_scope`] again, so the next scan reads
    /// them.
    fn restore_scope(&mut self, scope: ScanScope) {
        match (scope, &mut self.scan_scope) {
            (ScanScope::Full, scope) => *scope = ScanScope::Full,
            (ScanScope::Paths(_), ScanScope::Full) => {}
            (ScanScope::Paths(paths), ScanScope::Paths(set)) => {
                set.extend(paths);
                if set.len() > crate::watch::MAX_CHANGED_PATHS {
                    self.scan_scope = ScanScope::Full;
                }
            }
        }
    }

    /// Whether a scan waits for the folder's next round ([`PendingScan`]), for tests.
    #[cfg(any(test, feature = "test-support"))]
    pub fn scan_pending(&self) -> bool {
        self.pending_scan.is_some()
    }

    /// Where the end of a scan kept for the next round is ([`Ending`]): the new items stored
    /// ahead of the tree so far and in all, once the tree is built; for tests.
    #[cfg(any(test, feature = "test-support"))]
    pub fn scan_end_pending(&self) -> Option<(usize, usize)> {
        match &self.pending_scan {
            Some(PendingScan {
                stage: ScanStage::End(e),
                ..
            }) => e.built.as_ref().map(|b| (e.written, b.ahead.len())),
            _ => None,
        }
    }

    /// Whether a scan waits for the folder's next round with its items being identified
    /// ([`Identifying`]), for tests.
    #[cfg(any(test, feature = "test-support"))]
    pub fn identify_pending(&self) -> bool {
        matches!(
            &self.pending_scan,
            Some(PendingScan {
                stage: ScanStage::Identify(_),
                ..
            })
        )
    }

    /// Local deletes: remembers when each was first seen.
    fn note_local_deletes(&mut self, now: i64) {
        // Ignored entries of the base are never on the scan's tree and never a delete
        // (`crate::ignored`), and neither are the directories this device excludes.
        let ignored = ignored_items(&self.synced, &self.excluded());
        let deleted: BTreeSet<ItemId> = self
            .synced
            .ids()
            .filter(|id| !self.local.contains(id) && !ignored.contains(id))
            .copied()
            .collect();
        self.meta.deleted_seen.retain(|id, _| deleted.contains(id));
        for id in deleted {
            let seen = self.meta.deleted_seen.entry(id).or_insert(now);
            // The clock went back: the delay counts from now, so the delete does not wait
            // until the clock has caught up with the time it was first seen.
            if *seen > now {
                *seen = now;
            }
        }
    }

    // -- Pull -------------------------------------------------------------------------------

    fn pull(&mut self, cx: &mut Ctx<'_>) -> Result<usize, SyncError> {
        // A commit ahead of this device's log or of an unknown generation, or a stored pull of
        // another log: the account is read again and the pull begins again, once.
        let mut refreshed = false;
        let verdict = loop {
            match self.pull_delta(cx, PullMode::Check { persist: true }) {
                Ok(v) => break v,
                Err(e) if !refreshed && needs_refresh(&e) => {
                    refreshed = true;
                    cx.account.refresh(cx.server, cx.keychain, cx.store)?;
                }
                Err(e) => return Err(e),
            }
        };
        let pulled = match verdict {
            PullVerdict::Accepted(pulled) => pulled,
            PullVerdict::RemovedSigner(refusal) => {
                // Only after this real refusal does this device look at the delta without the
                // removed signer rule, and it writes no barrier on its own: the heads it would
                // let in go to the person (security review H1).
                let permit =
                    BarrierPermit::takeover(cx.account.state(), cx.account.device(), &refusal)
                        .ok_or(SyncError::Chain(
                            hangar_drive_crypto::commit::ChainError::RemovedSigner,
                        ))?;
                let before = match self.pull_delta(cx, PullMode::BeforeBarrier(&permit))? {
                    PullVerdict::Accepted(before) => before,
                    PullVerdict::RemovedSigner(_) => {
                        return Err(SyncError::Chain(
                            hangar_drive_crypto::commit::ChainError::RemovedSigner,
                        ))
                    }
                };
                self.meta.removed_heads = before.removed_heads.iter().map(Into::into).collect();
                self.meta.state = FolderState::Stopped(StopReason::RemovedHeads);
                return Ok(0);
            }
        };
        let Some(head) = pulled.last_head.clone() else {
            return Ok(0);
        };
        let reader = cx.account.folder_reader(&self.folder)?;
        let decoded = if pulled.tree_limit {
            // A head on the way is beyond the limits: its delta could not be checked, and the
            // folder stops as for a head beyond the limits (HIGH 1 of the follow-up review).
            Err(codec::CodecError::Limit)
        } else {
            codec::decode(&head.commit.root, &reader, cx.store, cx.server)
        };
        let n = pulled.heads;
        let tree = match decoded {
            Ok(tree) => tree,
            Err(codec::CodecError::Limit) => {
                // The commits verified, so they are the folder's chain and its history; only
                // the head's tree stays out (security review M3). The remote tree keeps the last
                // one taken in, and the folder waits for a restore, which carries a full delta.
                self.meta.timeline.extend(pulled.timeline);
                self.meta.full_next = true;
                self.view = pulled.view;
                self.meta.remote_root = Some(head.commit.root);
                self.meta.frontier_wire = Some(Blob(head.wire.clone()));
                self.meta.sync_base = None;
                self.meta.state = FolderState::Stopped(StopReason::TreeLimit);
                return Ok(n);
            }
            Err(e) => return Err(e.into()),
        };
        self.meta.full_next |= pulled.unchecked;
        self.view = pulled.view;
        self.set_remote(tree);
        self.meta.remote_root = Some(head.commit.root);
        self.meta.frontier_wire = Some(Blob(head.wire.clone()));
        self.settle_in_flight(cx.clock.now_ms(), &pulled.timeline);
        self.meta.timeline.extend(pulled.timeline);
        Ok(n)
    }

    /// The repair commit: the remote tree once more on the frontier, with a full delta, so the
    /// server's live set is the tree again (ADR 0001, amendment "reference deltas bound to the
    /// tree"). Every directory node and manifest is sealed again and every object the server
    /// lacks is uploaded first, also one the collection deleted; chunks come from the disk.
    fn repair(&mut self, cx: &mut Ctx<'_>) -> Result<(), PublishFailure> {
        let Some(frontier) = self.view.frontier().copied() else {
            self.meta.full_next = false;
            return Ok(());
        };
        let crypto = cx
            .account
            .folder_crypto(&self.folder, Some(frontier.generation))?;
        let tree = self.remote.clone();
        let fresh = codec::encode_fresh(&tree, &crypto, cx.store, cx.entropy)?;
        let (delta, digest) = full_delta(&fresh.reachable, cx.settings.max_delta_ids)
            .ok_or(SyncError::Invalid("too many objects for one commit"))?;
        let disk = self.local.clone();
        self.upload(cx, &crypto, &fresh, &fresh.reachable, &disk)?;
        codec::remember_uploaded(&fresh, &self.folder, cx.store).map_err(SyncError::from)?;
        self.send(
            cx,
            &crypto,
            fresh.root,
            Some(frontier),
            None,
            &delta,
            digest,
        )?;
        self.meta.full_next = false;
        self.meta.remote_root = Some(fresh.root);
        self.save(cx.store)?;
        Ok(())
    }

    fn newest(&self, cx: &Ctx<'_>) -> Result<Generation, SyncError> {
        cx.account
            .newest_generation(&self.folder)
            .ok_or(SyncError::NotSetUp("no key ring for the folder"))
    }

    /// The heads of removed devices the person was asked about.
    pub fn removed_heads(&self) -> &[RemovedHeadRec] {
        &self.meta.removed_heads
    }

    /// Ends the [`StopReason::RemovedHeads`] stop after the person decided (the barrier is
    /// written by `crate::removal::accept_removed_heads`).
    pub(crate) fn clear_removed_heads(&mut self) {
        self.meta.removed_heads.clear();
        if self.meta.state == FolderState::Stopped(StopReason::RemovedHeads) {
            self.meta.state = FolderState::Active;
        }
    }

    /// Stops the folder for the person's decision on `heads` (security review H1).
    pub(crate) fn hold_removed_heads(
        &mut self,
        heads: &[RemovedHead],
        store: &mut dyn Store,
    ) -> Result<(), SyncError> {
        self.meta.removed_heads = heads.iter().map(Into::into).collect();
        self.meta.state = FolderState::Stopped(StopReason::RemovedHeads);
        self.save(store)
    }

    fn set_remote(&mut self, tree: Tree) {
        let old: Vec<ItemId> = self.remote.ids().copied().collect();
        for id in old {
            if !tree.contains(&id) {
                self.remote.remove(&id);
            }
        }
        for (id, node) in tree.iter() {
            if self.remote.get(id) != Some(node) {
                self.remote.insert(*id, node.clone());
            }
        }
    }

    // -- Publish ----------------------------------------------------------------------------

    fn reachable_of(
        &mut self,
        root: Option<ObjectId>,
        crypto: &FolderCrypto,
        cx: &mut Ctx<'_>,
    ) -> Result<BTreeSet<ObjectId>, SyncError> {
        let Some(root) = root else {
            return Ok(BTreeSet::new());
        };
        // The objects themselves, not a decoded tree (security review M3): the parent may be a
        // head beyond the limits of a folder that a restore replaces.
        if let Some((known, set)) = &self.reached {
            if *known == root {
                return Ok(set.clone());
            }
        }
        let set = codec::reachable(&root, crypto, cx.store, cx.server)?;
        self.reached = Some((root, set.clone()));
        Ok(set)
    }

    /// When a gated round may commit its publish, if not now: the folder's bucket of
    /// [`PUBLISH_BURST`] commits refills by one per [`FolderSettings::publish_interval_ms`], and
    /// every commit waits while the device's allowance is used up.
    fn publish_hold(&mut self, cx: &Ctx<'_>) -> Option<i64> {
        if !self.gated {
            return None;
        }
        let now = cx.clock.now_ms();
        let interval = cx.settings.publish_interval_ms;
        if self.commits_left == Some(0) {
            return Some(now.saturating_add(interval.max(1_000)));
        }
        if interval <= 0 {
            return None;
        }
        if let Some(at) = self.publish_filled_ms {
            if now < at {
                // The clock went back: count from now instead of holding until it caught up.
                self.publish_filled_ms = Some(now);
            } else {
                let steps = (now - at) / interval;
                if steps > 0 {
                    let gained = u32::try_from(steps).unwrap_or(u32::MAX);
                    self.publish_tokens = self
                        .publish_tokens
                        .saturating_add(gained)
                        .min(PUBLISH_BURST);
                    self.publish_filled_ms = if self.publish_tokens >= PUBLISH_BURST {
                        None
                    } else {
                        Some(at.saturating_add(steps.saturating_mul(interval)))
                    };
                }
            }
        }
        if self.publish_tokens > 0 {
            return None;
        }
        Some(
            self.publish_filled_ms
                .unwrap_or(now)
                .saturating_add(interval),
        )
    }

    /// What a pending publish is valid for now ([`PendingKey`]).
    fn pending_key(&self, cx: &Ctx<'_>) -> PendingKey {
        PendingKey {
            trees: (
                self.local.edition(),
                self.synced.edition(),
                self.remote.edition(),
            ),
            rules: self.ignore.epoch(),
            occupied: self.occupied_edition,
            frontier: self.view.frontier().map(|f| f.commit),
            remote_root: self.meta.remote_root,
            generation: cx.account.newest_generation(&self.folder).map(|g| g.0),
        }
    }

    /// The publish the last round's budget cut, when nothing it was planned from changed since.
    fn take_pending(&mut self, cx: &Ctx<'_>) -> Option<PendingPublish> {
        let pending = self.pending.take()?;
        (pending.key == self.pending_key(cx)).then_some(pending)
    }

    /// The intermediate commit a former round left unfinished, when it still belongs to the
    /// publish of `root` and nothing it was made from changed since.
    fn take_stage(&mut self, cx: &Ctx<'_>, root: ObjectId) -> Option<Box<PendingStage>> {
        let stage = self.stage.take()?;
        (stage.root == root && stage.key == self.pending_key(cx)).then_some(stage)
    }

    /// Keeps an unfinished intermediate commit for the next round ([`PendingStage`]).
    fn keep_stage(&mut self, cx: &Ctx<'_>, root: ObjectId, tree: Tree, encoding: StageEncoding) {
        self.stage = Some(Box::new(PendingStage {
            key: self.pending_key(cx),
            root,
            tree,
            encoding,
        }));
    }

    /// The intermediate commit of `tree` within the publish of `root`, not yet encoded.
    fn new_stage(&self, cx: &Ctx<'_>, root: ObjectId, tree: Tree) -> Box<PendingStage> {
        Box::new(PendingStage {
            key: self.pending_key(cx),
            root,
            encoding: StageEncoding::Steps(Box::new(codec::Encoding::new(&tree, false))),
            tree,
        })
    }

    /// The directories encoded so far and all of them, of an unfinished intermediate commit
    /// whose encoding is under way; for tests.
    #[cfg(any(test, feature = "test-support"))]
    pub fn stage_progress(&self) -> Option<(usize, usize)> {
        match &self.stage.as_ref()?.encoding {
            StageEncoding::Steps(encoding) => Some(encoding.progress()),
            StageEncoding::Done(_) => None,
        }
    }

    /// Whether an unfinished intermediate commit, and the reachable set of a head, are held
    /// in memory; for tests.
    #[cfg(any(test, feature = "test-support"))]
    pub fn publish_memory(&self) -> (bool, bool) {
        (self.stage.is_some(), self.reached.is_some())
    }

    /// Keeps a publish the budget cut for the next round, keyed by the state after this round
    /// (which includes its own intermediate commits).
    fn keep_pending(&mut self, cx: &Ctx<'_>, plan: Plan, encoded: Option<Encoded>) {
        self.pending = Some(PendingPublish {
            key: self.pending_key(cx),
            plan,
            encoded,
        });
    }

    /// When the upload phase of the running round ends: at the round's budget, but never before
    /// a quarter of the folder's share, and at least [`UPLOAD_FLOOR_MS`], has passed in the
    /// phase, so a round whose scan took the budget, or a folder with a small share of a pass,
    /// still moves its upload on. Fixed once per round: the uploads of a publish, its stages and
    /// its side commit share it.
    fn upload_deadline(&mut self, cx: &Ctx<'_>) -> Option<i64> {
        let budget = self.budget?;
        let floor = (budget.slice / 4).max(UPLOAD_FLOOR_MS.min(budget.slice));
        let now = cx.clock.now_ms();
        Some(
            *self
                .upload_until
                .get_or_insert_with(|| budget.until.max(now.saturating_add(floor))),
        )
    }

    /// The contents of `encoded` that would name chunks to the server under another generation
    /// than `writable` (security review "chunk IDs of new content under a generation a removed
    /// device knows"): their chunk list is of an older generation (a list without one came from
    /// a manifest of a commit), some of their chunks are among `candidates`, no file of the
    /// remote or the synced tree has them, and no commit this device made or decoded named them
    /// ([`Store::is_committed`]). A file hashed before this device learnt of a rotation (an
    /// edit while offline, say) is such a content. Asking the server about those IDs would
    /// hand it, and a removed device that knows the older keys, an ID it could check guesses of
    /// the content against; they are hashed again instead. Chunks a commit named are the
    /// server's already, and asking about them tells it nothing new.
    fn stale_contents(
        &self,
        cx: &Ctx<'_>,
        writable: u32,
        encoded: &Encoded,
        candidates: &BTreeSet<ObjectId>,
    ) -> Result<Vec<ContentKey>, SyncError> {
        let mut committed: Option<BTreeSet<ContentKey>> = None;
        let mut stale = Vec::new();
        for (content, chunks) in &encoded.chunks {
            if !chunks.iter().any(|c| candidates.contains(c)) {
                continue;
            }
            // The generation the encoding read with the list; the index only for an encoding
            // that did not record it.
            let generation = match encoded.chunk_generations.get(content) {
                Some(generation) => *generation,
                None => cx
                    .store
                    .chunk_list(&self.folder, content)?
                    .and_then(|l| l.generation),
            };
            // No generation: the list came from a manifest of a commit, whose chunks the
            // server holds.
            if generation.is_none_or(|g| g == writable) {
                continue;
            }
            let committed = committed.get_or_insert_with(|| {
                self.remote
                    .iter()
                    .chain(self.synced.iter())
                    .filter_map(|(_, n)| n.kind.file().map(|v| v.content))
                    .collect()
            });
            // An old version restored, or an action undone: no tree holds it now, but a
            // commit named it ([`Store::mark_committed`]).
            if !committed.contains(content) && !cx.store.is_committed(&self.folder, content)? {
                stale.push(*content);
            }
        }
        Ok(stale)
    }

    /// Asks the server which of `ids` it lacks, in queries of the protocol's size.
    fn ask_missing(
        cx: &mut Ctx<'_>,
        folder: &FolderId,
        ids: &[ObjectId],
    ) -> Result<Vec<ObjectId>, NetError> {
        let mut missing = Vec::new();
        for batch in ids.chunks(hangar_drive_protocol::api::MAX_MISSING_QUERY) {
            missing.extend(cx.server.missing_objects(folder, batch)?);
        }
        Ok(missing)
    }

    /// A digest of an upload's candidates, to tell whether a kept job was made for them.
    fn candidates_digest(candidates: &BTreeSet<ObjectId>) -> [u8; 32] {
        use sha2::Digest;
        let mut hash = sha2::Sha256::new();
        for id in candidates {
            hash.update(id.as_bytes());
        }
        hash.finalize().into()
    }

    /// The objects of `missing` in read order with their sizes, where each chunk lives on
    /// disk, and their bytes (finding H: chunks by path and chunk index, so a file is read from
    /// its start to its end, not in the order of the IDs). Chunks the disk cannot produce come
    /// first, so a changed disk ends the upload before anything else is sent; sealed nodes and
    /// manifests come last. [`QueueBuild`] without a stop.
    #[allow(clippy::type_complexity)]
    fn queue_for(
        encoded: &Encoded,
        disk: &Tree,
        missing: &[ObjectId],
    ) -> (
        Vec<ObjectId>,
        BTreeMap<ObjectId, u64>,
        BTreeMap<ObjectId, (Vec<String>, u64, ContentKey)>,
        u64,
    ) {
        let mut build = QueueBuild::new(missing);
        loop {
            if let Some(queue) = build.step(encoded, disk, &mut || false) {
                return queue;
            }
        }
    }

    /// Puts `ids` back at the front of the job's queue, in read order.
    fn requeue(job: &mut UploadJob, encoded: &Encoded, disk: &Tree, ids: &[ObjectId]) {
        let queued: BTreeSet<ObjectId> = job.queue.iter().copied().collect();
        let ids: Vec<ObjectId> = ids
            .iter()
            .filter(|id| !queued.contains(id))
            .copied()
            .collect();
        let (order, sizes, sources, left) = Self::queue_for(encoded, disk, &ids);
        job.sizes.extend(sizes);
        job.sources.extend(sources);
        job.left = job.left.saturating_add(left);
        for id in order.into_iter().rev() {
            job.queue.push_front(id);
        }
    }

    /// Lets the server release this device's uploads that no commit named ([`crate::leftovers`]),
    /// after a round that ended in sync. Not while anything may still go up from what is there:
    /// a commit whose answer was lost, files held back, locked, changed or not hashed yet. That
    /// spares sending parts twice. What keeps a needed part is the server's rule, together with
    /// forgetting here what it holds: from now on this folder asks about every object it needs.
    fn release_leftovers(&mut self, cx: &mut Ctx<'_>) {
        let now = cx.clock.now_ms();
        let waiting = self.meta.state != FolderState::Active
            || !self.meta.in_flight.is_empty()
            || !self.held_up.is_empty()
            || !self.recheck.is_empty()
            || !self.rehash.is_empty()
            || !self.partial_hashes.is_empty()
            || self.pending.is_some()
            || self.pending_scan.is_some()
            || self.planning.is_some()
            || self.hold_until.is_some()
            || self.locked_scopes.failing().next().is_some();
        if waiting || !self.leftovers.is_due(now) {
            return;
        }
        let sending = self
            .jobs
            .iter()
            .any(|j| j.flight.as_ref().is_some_and(|l| l.in_flight() > 0));
        self.jobs.clear();
        self.job_build = None;
        self.remembered.clear();
        self.known_present.clear();
        // What a publish kept counts on those objects too. A round in sync has freed it already,
        // so neither holds the release back.
        self.stage = None;
        self.reached = None;
        self.leftovers
            .release(cx.server, &self.folder, now, sending);
    }

    /// Ends the transfer threads of a folder that does not run a round now (paused, stopped,
    /// nothing to do): upload lanes take nothing new and their workers end once their request
    /// is answered, while the answers stay for the next round to book. Nothing is lost.
    pub fn release_transfers(&mut self) {
        // A scan goes on only within a run of the folder, as its hashes in parts do.
        self.drop_pending_work();
        for job in &mut self.jobs {
            if let Some(lane) = &mut job.flight {
                lane.close();
            }
        }
        // Fetched chunks not written yet are fetched again when the folder runs.
        self.fetch = None;
        // A hash in parts goes on only within a run of the folder (security review M3).
        self.partial_hashes.clear();
    }

    /// Removes every part file of a download in parts of this folder from `fs` (security
    /// review N1): the engine calls it before it lets the folder go (stopped, removed, the
    /// device signed out) or gives it another root.
    pub fn discard_partials(&mut self, fs: &dyn FileSystem) {
        // What a kept scan read belongs to the place the folder leaves.
        self.drop_pending_work();
        for (_, gone) in std::mem::take(&mut self.partial_downloads) {
            let _ = fs.partial_remove(&gone.part.name);
        }
        self.fetch = None;
    }

    /// The new files the scan holds back from upload ([`FolderSettings::transfers`]) among the
    /// files [`Self::deferred`] counts: how many and their bytes. They wait for the device's
    /// conditions, so they are no work under way. A changed file held back keeps its known
    /// version and counts nowhere.
    pub fn held_new_uploads(&self) -> (u64, u64) {
        self.held_up
            .keys()
            .filter_map(|path| self.deferred.get(path))
            .fold((0u64, 0u64), |(n, b), stat| {
                (n.saturating_add(1), b.saturating_add(stat.size))
            })
    }

    /// Publishes no side commit again for local versions of index files that went out in one
    /// already ([`FolderMeta::sent_index_versions`]): a plan whose merged tree is the server's
    /// and whose dropped versions were all sent has nothing to publish. Forgets the versions
    /// this plan no longer drops.
    fn skip_sent_index_versions(&mut self, p: &mut Plan) {
        let dropped: BTreeSet<(ItemId, [u8; 32])> = p
            .dropped_index_versions
            .iter()
            .map(|(item, content)| (*item, content.0))
            .collect();
        self.meta
            .sent_index_versions
            .retain(|sent| dropped.contains(sent));
        if p.publish
            && !dropped.is_empty()
            && dropped.is_subset(&self.meta.sent_index_versions)
            && p.merged == self.remote
        {
            p.publish = false;
        }
    }

    /// The scopes of a notes folder paused at `now_ms` because their lock was not free for
    /// [`crate::scope_lock::PAUSED_AFTER_MS`] (ADR 0003, section 7, reason `locked`); they
    /// resume by themselves once the lock is taken again.
    pub fn locked_scopes(&self, now_ms: i64) -> Vec<String> {
        self.locked_scopes.paused(now_ms)
    }

    /// Whether the apply step holds `item` back from download ([`FolderSettings::transfers`]).
    pub fn holds_download(&self, item: &ItemId) -> bool {
        self.held_down.contains_key(item)
    }

    /// Large files this folder holds back now ([`FolderSettings::transfers`]): how many, in
    /// both directions, and the reason of the first.
    pub fn held_transfers(&self) -> (u64, Option<crate::ports::HoldReason>) {
        let count = self.held_up.len() + self.held_down.len();
        let reason = self
            .held_up
            .values()
            .chain(self.held_down.values())
            .next()
            .copied();
        (u64::try_from(count).unwrap_or(u64::MAX), reason)
    }

    /// Part files of downloads in parts this folder keeps, for tests.
    pub fn partial_download_count(&self) -> usize {
        self.partial_downloads.len()
    }

    /// Worker threads of this folder's upload lanes that still take objects, for tests.
    pub fn open_transfer_lanes(&self) -> usize {
        self.jobs
            .iter()
            .filter(|j| j.flight.as_ref().is_some_and(|l| !l.closed()))
            .count()
            + usize::from(self.fetch.as_ref().is_some_and(FetchLane::parallel))
    }

    /// Keeps a job for later rounds; the oldest beyond [`MAX_UPLOAD_JOBS`] goes.
    fn store_job(&mut self, job: UploadJob) {
        self.jobs.push(job);
        if self.jobs.len() > MAX_UPLOAD_JOBS {
            self.jobs.remove(0);
        }
    }

    /// Uploads every object of `encoded` among `candidates` the server lacks: sealed nodes and
    /// manifests, and chunks read from the disk. A chunk that does not seal to its ID marks its
    /// content for the next scan to hash again ([`FolderSync::rehash`]).
    fn upload(
        &mut self,
        cx: &mut Ctx<'_>,
        crypto: &FolderCrypto,
        encoded: &Encoded,
        candidates: &BTreeSet<ObjectId>,
        disk: &Tree,
    ) -> Result<(), PublishFailure> {
        self.upload_part(cx, crypto, encoded, candidates, disk, false)
            .map(|_| ())
    }

    /// [`Self::upload`], kept across rounds in an [`UploadJob`]: the server is asked once which
    /// candidates it lacks, a later round goes on with the queue (after asking whether the
    /// server kept what the last round sent), and before the upload reports done the server is
    /// asked about every candidate again unless that ask was in this round, since it deletes
    /// uploads no commit names once this device stored nothing for 25 hours, and after an age
    /// limit even while it uploads (older servers: a day after the upload). With `stage`, it
    /// stops with [`UploadStep::StageDue`] once enough went up for an intermediate commit.
    fn upload_part(
        &mut self,
        cx: &mut Ctx<'_>,
        crypto: &FolderCrypto,
        encoded: &Encoded,
        candidates: &BTreeSet<ObjectId>,
        disk: &Tree,
        stage: bool,
    ) -> Result<UploadStep, PublishFailure> {
        let generation = crypto.writable_generation().0;
        let digest = Self::candidates_digest(candidates);
        let kept = self
            .jobs
            .iter()
            .position(|j| j.root == encoded.root && j.generation == generation);
        let mut job = match kept {
            Some(index) => {
                // A kept job for the same candidates passed this check when it was made.
                if self.jobs[index].candidates != digest {
                    let stale = self.stale_contents(cx, generation, encoded, candidates)?;
                    if !stale.is_empty() {
                        // Never asked about: the next scan hashes these files under the
                        // writable generation, and the publish goes on with their new chunks.
                        self.rehash.extend(stale);
                        return Err(PublishFailure::LocalChanged);
                    }
                }
                let mut job = self.jobs.remove(index);
                if job.candidates != digest {
                    // The parent moved on (an intermediate commit): what is no candidate any
                    // more is on the server already, and a new candidate is found by the ask
                    // before the upload reports done.
                    job.queue.retain(|id| candidates.contains(id));
                    // Objects still in flight are booked when they land, so they stay counted.
                    let in_flight = job.flight.as_ref().map_or(&[][..], |l| l.in_flight_ids());
                    job.left = job
                        .queue
                        .iter()
                        .chain(in_flight)
                        .map(|id| job.sizes.get(id).copied().unwrap_or(0))
                        .fold(0u64, u64::saturating_add);
                    job.candidates = digest;
                    job.asked_round = 0;
                    job.check = None;
                }
                job
            }
            None => match self.build_job(cx, encoded, candidates, disk, generation, digest)? {
                Some(job) => job,
                // Made in part: the next round goes on with it ([`JobBuild`]).
                None => return Err(PublishFailure::Yielded),
            },
        };
        // Uploads of other plans take nothing new while this one runs: their workers end once
        // their request is answered, and the answers stay for a round that takes that job up
        // again, so at most one lane per folder keeps threads waiting.
        for other in &mut self.jobs {
            if let Some(lane) = &mut other.flight {
                lane.close();
            }
        }
        let result = self.run_job(cx, crypto, encoded, candidates, disk, stage, &mut job);
        let remembered = self.remember_landed(cx, encoded, &job);
        match &result {
            // The disk changed: the next scan and plan start a new upload.
            Err(PublishFailure::LocalChanged) => {}
            _ => self.store_job(job),
        }
        remembered?;
        result
    }

    /// The job of a new upload, made in steps across rounds while the round has a budget
    /// ([`JobBuild`]): the check for stale contents, the ask which candidates the server lacks
    /// (in queries of the protocol's size), and the queue in read order ([`QueueBuild`]). At
    /// 184,000 new files the ask and the queue took 1 to 2.5 s in one piece
    /// (`docs/wiki/raw/2026-12-03-stepwise-planning-measurement.md`); now a waiting command or
    /// the end of the upload phase stops it between two queries or after a slice of the queue,
    /// and the next round goes on while the job is for the same root, generation and
    /// candidates. `None` when it stopped part way. Each call does some work.
    fn build_job(
        &mut self,
        cx: &mut Ctx<'_>,
        encoded: &Encoded,
        candidates: &BTreeSet<ObjectId>,
        disk: &Tree,
        generation: u32,
        digest: [u8; 32],
    ) -> Result<Option<UploadJob>, PublishFailure> {
        let same = |b: &JobBuild| {
            b.root == encoded.root && b.generation == generation && b.candidates == digest
        };
        let mut build = match self.job_build.take() {
            Some(build) if same(&build) => build,
            _ => {
                let stale = self.stale_contents(cx, generation, encoded, candidates)?;
                if !stale.is_empty() {
                    // Never asked about: the next scan hashes these files under the writable
                    // generation, and the publish goes on with their new chunks.
                    self.rehash.extend(stale);
                    return Err(PublishFailure::LocalChanged);
                }
                // Objects an upload under way already found on the server, or sent, are not
                // asked about again now; the ask before the commit covers them.
                let ask: Vec<ObjectId> = candidates
                    .iter()
                    .filter(|id| !self.known_present.contains(id))
                    .copied()
                    .collect();
                JobBuild {
                    root: encoded.root,
                    generation,
                    candidates: digest,
                    began_round: self.round_seq,
                    carried: ask.len() < candidates.len(),
                    ask,
                    asked: 0,
                    missing: Vec::new(),
                    queue: None,
                }
            }
        };
        // Without a budget it runs to its end, as before.
        let until = self.upload_deadline(cx);
        let mut worked = false;
        while build.asked < build.ask.len() {
            if worked && Self::spent(cx, until) {
                self.job_build = Some(build);
                self.cut = true;
                return Ok(None);
            }
            let end = build
                .asked
                .saturating_add(hangar_drive_protocol::api::MAX_MISSING_QUERY)
                .min(build.ask.len());
            let batch = &build.ask[build.asked..end];
            let missing = cx.server.missing_objects(&self.folder, batch)?;
            let lacking: BTreeSet<ObjectId> = missing.iter().copied().collect();
            self.known_present
                .extend(batch.iter().filter(|id| !lacking.contains(id)).copied());
            build.missing.extend(missing);
            build.asked = end;
            worked = true;
        }
        let made = {
            let queue = build
                .queue
                .get_or_insert_with(|| QueueBuild::new(&build.missing));
            // A step looks at its stop only after a slice of items, so it does some work also
            // in a round that asked nothing; before, such a round made the rest of the queue in
            // one piece (acceptance review of the stepwise planning, N3).
            let mut stop = || Self::spent(cx, until);
            queue.step(encoded, disk, &mut stop)
        };
        let Some((order, sizes, sources, left)) = made else {
            self.job_build = Some(build);
            self.cut = true;
            return Ok(None);
        };
        // A job made within one round asked about every candidate in it; one made across
        // rounds asks once more before it reports done.
        let asked_round = if !build.carried && build.began_round == self.round_seq {
            self.round_seq
        } else {
            0
        };
        Ok(Some(UploadJob {
            root: encoded.root,
            generation,
            candidates: digest,
            queue: order.into(),
            sizes,
            sources,
            left,
            sent: Vec::new(),
            sent_round: self.round_seq,
            since_stage: (0, 0),
            asked_round,
            check: None,
            stalled: false,
            flight: None,
        }))
    }

    #[allow(clippy::too_many_arguments)]
    fn run_job(
        &mut self,
        cx: &mut Ctx<'_>,
        crypto: &FolderCrypto,
        encoded: &Encoded,
        candidates: &BTreeSet<ObjectId>,
        disk: &Tree,
        stage: bool,
        job: &mut UploadJob,
    ) -> Result<UploadStep, PublishFailure> {
        // Did the server keep what the last round sent? One that lists it as missing again
        // keeps nothing (a hostile or broken server): it is sent again, but the upload's cuts
        // no longer ask for an immediate next round (security review of the budget, L2).
        if job.sent_round != self.round_seq && !job.sent.is_empty() {
            let lost = Self::ask_missing(cx, &self.folder, &job.sent)?;
            job.sent.clear();
            job.stalled = !lost.is_empty();
            for id in &lost {
                self.known_present.remove(id);
            }
            Self::requeue(job, encoded, disk, &lost);
        }
        let until = self.upload_deadline(cx);
        self.upload_left = Some(job.left);
        let width = cx
            .settings
            .upload_workers
            .clamp(1, crate::upload::MAX_UPLOAD_WORKERS);
        let folder = self.folder;
        // Objects a former round left in flight are booked by this one; otherwise a new lane.
        // Worker threads pay off only with more than one object to send.
        let carried = match job.flight.take() {
            // A lane closed while the folder did not run: its last answers are booked first,
            // then a new lane with workers of its own takes over.
            Some(mut closed) if closed.closed() => {
                let mut stop: Option<Stop> = None;
                let mut unsealable: Vec<ObjectId> = Vec::new();
                loop {
                    match closed.next(Some(UPLOAD_WAIT_SLICE)) {
                        Next::Done(done) => {
                            self.collect(cx, job, &mut closed, done, &mut stop, &mut unsealable)
                        }
                        Next::Waiting if Self::spent(cx, until) => {
                            job.flight = Some(closed);
                            Stop::halt(&mut stop, Stop::Yield);
                            let stop = stop.unwrap_or(Stop::Yield);
                            return self.finish(cx, crypto, job, stop, &unsealable);
                        }
                        Next::Waiting => {}
                        Next::Empty => break,
                    }
                }
                if let Some(stop) = stop {
                    return self.finish(cx, crypto, job, stop, &unsealable);
                }
                None
            }
            other => other,
        };
        let mut lane = match carried {
            Some(lane) => lane,
            None => {
                let uploader = if width > 1 && job.queue.len() > 1 {
                    cx.server.uploader()?
                } else {
                    None
                };
                match uploader {
                    // No more workers than objects to send: a small upload starts few threads.
                    Some(uploader) => Lane::workers(width.min(job.queue.len()), uploader, folder),
                    None => Lane::inline(folder),
                }
            }
        };
        let fs: &dyn FileSystem = cx.fs;
        let keys = crypto.writable().ok();
        let result = std::thread::scope(|scope| {
            // The round's sealing threads borrow the disk and the keys; they end with the scope,
            // once what was handed to them is sealed. The workers that send are not scoped.
            let sealers = lane.sealers(scope, fs, keys);
            self.dispatch(
                cx,
                crypto,
                encoded,
                candidates,
                disk,
                stage,
                job,
                until,
                &mut lane,
                sealers.as_ref(),
            )
        });
        // What is still in flight stays with the job; an empty lane drops and ends its workers.
        if lane.in_flight() > 0 {
            job.flight = Some(lane);
        }
        cx.server.settle_uploads();
        result
    }

    /// The upload loop of [`Self::run_job`] (module [`crate::upload`]): dispatches objects in
    /// the queue's order while the lane has room, books every result as it comes, and stops
    /// dispatching at the first reason to stop (done, a stage due, the deadline, a changed disk,
    /// an error). It waits for the answers in flight in slices of [`UPLOAD_WAIT_SLICE`] and
    /// books each as one upload at a time did (`sent` for the next round's check,
    /// `known_present`, the bytes left and the stage counters); once the deadline passes or a
    /// command waits, it returns without the answers still out, which stay in the lane for the
    /// next round, so a slow server never holds the engine thread.
    #[allow(clippy::too_many_arguments)]
    fn dispatch(
        &mut self,
        cx: &mut Ctx<'_>,
        crypto: &FolderCrypto,
        encoded: &Encoded,
        candidates: &BTreeSet<ObjectId>,
        disk: &Tree,
        stage: bool,
        job: &mut UploadJob,
        until: Option<i64>,
        lane: &mut Lane,
        sealers: Option<&Sealers>,
    ) -> Result<UploadStep, PublishFailure> {
        let mut dispatched = 0usize;
        let mut stop: Option<Stop> = None;
        let mut unsealable: Vec<ObjectId> = Vec::new();
        loop {
            if stop.is_none() {
                stop = self.fill(
                    cx,
                    crypto,
                    encoded,
                    candidates,
                    disk,
                    stage,
                    job,
                    until,
                    lane,
                    sealers,
                    &mut dispatched,
                );
            }
            match lane.next(Some(UPLOAD_WAIT_SLICE)) {
                Next::Done(done) => self.collect(cx, job, lane, done, &mut stop, &mut unsealable),
                Next::Waiting => {
                    if Self::spent(cx, until) {
                        // The answers still out stay in the lane; a stage waits for them in a
                        // later round, a failure or changed disk is reported now.
                        Stop::halt(&mut stop, Stop::Yield);
                        let stop = stop.unwrap_or(Stop::Yield);
                        return self.finish(cx, crypto, job, stop, &unsealable);
                    }
                }
                Next::Empty => {
                    // `fill` either dispatched or named a reason to stop; nothing else empties
                    // the lane, so a missing reason is a broken invariant, reported as an error.
                    let stop = stop.unwrap_or(Stop::Error(PublishFailure::Error(
                        SyncError::Invalid("the upload stopped without a reason"),
                    )));
                    return self.finish(cx, crypto, job, stop, &unsealable);
                }
            }
        }
    }

    /// Dispatches objects while the lane has room; returns why it stopped dispatching for good,
    /// or `None` while it waits for objects in flight.
    #[allow(clippy::too_many_arguments)]
    fn fill(
        &mut self,
        cx: &mut Ctx<'_>,
        crypto: &FolderCrypto,
        encoded: &Encoded,
        candidates: &BTreeSet<ObjectId>,
        disk: &Tree,
        stage: bool,
        job: &mut UploadJob,
        until: Option<i64>,
        lane: &mut Lane,
        sealers: Option<&Sealers>,
        dispatched: &mut usize,
    ) -> Option<Stop> {
        while lane.in_flight() < lane.width() {
            if job.queue.is_empty() {
                // The ask before the upload reports done waits for every answer, so it sees
                // what is still in flight as sent.
                if lane.in_flight() > 0 {
                    return None;
                }
                if job.asked_round != self.round_seq {
                    // In queries of the protocol's size, kept across rounds: a waiting command
                    // or the deadline stops it between two (at 370,000 candidates the ask took
                    // about a second in one piece), and each round asks at least once.
                    let mut asked = false;
                    let missing = loop {
                        let (after, mut lacking) = match job.check.take() {
                            Some((after, lacking)) => (Some(after), lacking),
                            None => (None, Vec::new()),
                        };
                        let lower = after.map_or(std::ops::Bound::Unbounded, |id| {
                            std::ops::Bound::Excluded(id)
                        });
                        let batch: Vec<ObjectId> = candidates
                            .range((lower, std::ops::Bound::Unbounded))
                            .take(hangar_drive_protocol::api::MAX_MISSING_QUERY)
                            .copied()
                            .collect();
                        let Some(last) = batch.last().copied() else {
                            break lacking;
                        };
                        if (asked || *dispatched > 0) && Self::spent(cx, until) {
                            if let Some(after) = after {
                                job.check = Some((after, lacking));
                            }
                            return Some(Stop::Yield);
                        }
                        match cx.server.missing_objects(&self.folder, &batch) {
                            Ok(missing) => lacking.extend(missing),
                            Err(e) => return Some(Stop::Error(e.into())),
                        }
                        asked = true;
                        job.check = Some((last, lacking));
                    };
                    job.asked_round = self.round_seq;
                    if !missing.is_empty() {
                        for id in &missing {
                            self.known_present.remove(id);
                        }
                        Self::requeue(job, encoded, disk, &missing);
                        self.upload_left = Some(job.left);
                        continue;
                    }
                }
                return Some(Stop::Done);
            }
            if stage && self.stage_due(cx, job) {
                return Some(Stop::Stage);
            }
            // Checked before each object but the first, so every round moves the upload on.
            if *dispatched > 0 && Self::spent(cx, until) {
                return Some(Stop::Yield);
            }
            let id = *job.queue.front()?;
            // An unknown size counts as large.
            let bytes = job.sizes.get(&id).copied().unwrap_or(u64::MAX);
            // Kept in the queue's order: small objects behind it wait until a large one is done.
            if !lane.has_room(bytes) {
                return None;
            }
            job.queue.pop_front();
            let payload = if let Some(blob) = encoded.sealed.get(&id) {
                Payload::Sealed(Bytes::copy_from_slice(blob))
            } else {
                let Some((path, index, _)) = job.sources.get(&id) else {
                    job.queue.push_front(id);
                    let lost = Self::lost_objects(encoded, job);
                    if lost.contains(&id) {
                        return Some(Stop::Lost(lost));
                    }
                    // A chunk this device cannot produce: the disk changed, scan again.
                    return Some(Stop::Changed);
                };
                if let Err(e) = crypto.writable() {
                    job.queue.push_front(id);
                    return Some(Stop::Error(SyncError::from(e).into()));
                }
                let nonce = match draw_nonce(cx.entropy) {
                    Ok(nonce) => nonce,
                    Err(e) => {
                        job.queue.push_front(id);
                        return Some(Stop::Error(SyncError::from(e).into()));
                    }
                };
                Payload::Chunk {
                    path: path.clone(),
                    index: *index,
                    nonce,
                }
            };
            lane.submit(
                Work { id, bytes, payload },
                sealers,
                cx.fs,
                crypto.writable().ok(),
                &mut *cx.server,
            );
            *dispatched += 1;
        }
        None
    }

    /// Books one result of the lane.
    fn collect(
        &mut self,
        cx: &mut Ctx<'_>,
        job: &mut UploadJob,
        lane: &mut Lane,
        done: Done,
        stop: &mut Option<Stop>,
        unsealable: &mut Vec<ObjectId>,
    ) {
        let id = done.id;
        let (blob, mut error) = match done.outcome {
            Outcome::Sent => {
                self.book_sent(cx, job, id);
                return;
            }
            Outcome::Unsealable => {
                unsealable.push(id);
                Stop::halt(stop, Stop::Changed);
                return;
            }
            Outcome::Failed { blob, error } => (blob, error),
        };
        if error.code() == Some(ErrorCode::Unauthorized) && !blob.is_empty() {
            // The session ran out under a worker, which never signs in: this connection signs
            // in again, which renews the token for the workers as well.
            match cx.server.put_object(&self.folder, &id, &blob) {
                Ok(_) => {
                    self.book_sent(cx, job, id);
                    return;
                }
                Err(e) => error = e,
            }
        }
        job.queue.push_front(id);
        // The client already waited as `Retry-After` asked. Still refused: other uploads of the
        // account hold the server's slots (another device, a folder of the account), so this
        // upload goes on with one object less at once instead of failing the round; one object
        // at a time that is still refused is an error as before.
        if error.code() == Some(ErrorCode::RateLimited) && lane.narrow() {
            return;
        }
        Stop::halt(stop, Stop::Error(error.into()));
    }

    /// Remembers in the index the sealed nodes and manifests of `encoded` that landed on the
    /// server in this round (`job.sent`), in one write. Before, the commit wrote every object of
    /// a publish at once, one row at a time: 27.5 s on the engine thread for the 185,841 objects
    /// of a first sync of 184,000 files
    /// (`docs/wiki/raw/2026-12-03-stepwise-planning-measurement.md`); a round lands at most a
    /// few hundred. Remembering an object before its commit is what the commit did as well: it
    /// remembered before it sent, and the ask before an upload reports done finds an object the
    /// server dropped meanwhile.
    fn remember_landed(
        &mut self,
        cx: &mut Ctx<'_>,
        encoded: &Encoded,
        job: &UploadJob,
    ) -> Result<(), PublishFailure> {
        if job.sent_round != self.round_seq {
            return Ok(());
        }
        let landed: BTreeSet<ObjectId> = job
            .sent
            .iter()
            .filter(|id| encoded.digests.contains_key(id) && !self.remembered.contains(id))
            .copied()
            .collect();
        if landed.is_empty() {
            return Ok(());
        }
        codec::remember_some(encoded, &self.folder, cx.store, &|id| landed.contains(id))
            .map_err(SyncError::from)?;
        self.remembered.extend(landed);
        Ok(())
    }

    /// The queued objects of `job` that are no chunk of `encoded` and were not sealed now: nodes
    /// and manifests the encoding found in the index as on the server ([`Store::object_for`]),
    /// which the server lacks.
    fn lost_objects(encoded: &Encoded, job: &UploadJob) -> Vec<ObjectId> {
        let chunks: BTreeSet<&ObjectId> = encoded.chunks.values().flatten().collect();
        job.queue
            .iter()
            .filter(|id| {
                !encoded.sealed.contains_key(id)
                    && !job.sources.contains_key(id)
                    && !chunks.contains(id)
            })
            .copied()
            .collect()
    }

    /// Forgets that the server holds `lost` ([`Store::forget_uploaded`]), so the next encoding
    /// seals them again and their upload sends them (security review of the stepwise planning,
    /// M1). The index remembers nodes and manifests once they land ([`Self::remember_landed`]),
    /// and the server deletes uploads no commit names after a day: after a restart, an upload
    /// left that long found them in the index, could not send them and scanned again, round
    /// after round, without ever committing.
    fn forget_lost(&mut self, cx: &mut Ctx<'_>, lost: &[ObjectId]) -> Result<(), PublishFailure> {
        cx.store
            .forget_uploaded(&self.folder, lost)
            .map_err(SyncError::from)?;
        for id in lost {
            self.remembered.remove(id);
            self.known_present.remove(id);
        }
        Ok(())
    }

    /// Books an object the server now holds, as one upload at a time did.
    fn book_sent(&mut self, cx: &Ctx<'_>, job: &mut UploadJob, id: ObjectId) {
        let size = job.sizes.get(&id).copied().unwrap_or(0);
        cx.settings.progress.moved(size);
        job.left = job.left.saturating_sub(size);
        job.since_stage.0 = job.since_stage.0.saturating_add(size);
        job.since_stage.1 = job.since_stage.1.saturating_add(1);
        if job.sent_round != self.round_seq {
            job.sent.clear();
            job.sent_round = self.round_seq;
        }
        job.sent.push(id);
        self.known_present.insert(id);
        self.leftovers.uploaded();
        self.upload_left = Some(job.left);
    }

    /// The result of an upload loop that stopped with nothing in flight.
    fn finish(
        &mut self,
        cx: &mut Ctx<'_>,
        crypto: &FolderCrypto,
        job: &mut UploadJob,
        stop: Stop,
        unsealable: &[ObjectId],
    ) -> Result<UploadStep, PublishFailure> {
        match stop {
            Stop::Done => {
                self.upload_left = None;
                Ok(UploadStep::Done)
            }
            Stop::Stage => Ok(UploadStep::StageDue(job.queue.iter().copied().collect())),
            Stop::Yield => {
                // A stalled upload waits for the loop's pause instead of running without one.
                self.cut |= !job.stalled;
                Err(PublishFailure::Yielded)
            }
            Stop::Lost(lost) => {
                self.forget_lost(cx, &lost)?;
                Err(PublishFailure::LocalChanged)
            }
            Stop::Changed => {
                let queued: Vec<ObjectId> =
                    unsealable.iter().chain(job.queue.iter()).copied().collect();
                for id in unsealable {
                    if let Some((_, _, content)) = job.sources.get(id) {
                        let content = *content;
                        self.mark_rehash(cx, crypto, content, &queued, &job.sources)?;
                    }
                }
                Err(PublishFailure::LocalChanged)
            }
            Stop::Error(e) => Err(e),
        }
    }

    /// Whether the upload sent enough since its last intermediate commit for the next one, and
    /// the last one is long enough ago.
    fn stage_due(&self, cx: &Ctx<'_>, job: &UploadJob) -> bool {
        let volume = job.since_stage.0 >= cx.settings.stage_bytes
            || job.since_stage.1 >= cx.settings.stage_objects;
        let now = cx.clock.now_ms();
        // An intermediate commit leaves at least one commit of the device's allowance for the
        // final one.
        volume
            && self.commits_left.is_none_or(|n| n >= 2)
            && self
                .last_stage_ms
                .is_none_or(|at| !(0..cx.settings.stage_interval_ms).contains(&(now - at)))
    }

    /// Uploads what the plan's tree adds to `parent`, committing the files complete so far
    /// whenever enough went up ([`FolderSettings::stage_bytes`], finding C): each intermediate
    /// commit is the server's tree plus whole files whose every chunk is on the server, with the
    /// directories they need ([`stage_ready`]); a file still uploading never shows. Other devices
    /// see a large first upload grow, and what went up is named by a commit long before the
    /// server's collection would delete it. `parent` follows each intermediate commit.
    fn upload_in_stages(
        &mut self,
        cx: &mut Ctx<'_>,
        crypto: &FolderCrypto,
        p: &Plan,
        encoded: &Encoded,
        parent: &mut BTreeSet<ObjectId>,
    ) -> Result<(), PublishFailure> {
        let limit = delta_limit(cx.settings.max_delta_ids);
        loop {
            // An unfinished stage goes first; it keeps the last of the commit allowance free.
            let kept = match self.commits_left {
                Some(n) if n < 2 => None,
                _ => self.take_stage(cx, encoded.root),
            };
            let stage = match kept {
                Some(stage) => Some(stage),
                None => {
                    let added: BTreeSet<ObjectId> =
                        encoded.reachable.difference(parent).copied().collect();
                    let queued =
                        match self.upload_part(cx, crypto, encoded, &added, &p.disk, true)? {
                            UploadStep::Done => return Ok(()),
                            UploadStep::StageDue(queued) => queued,
                        };
                    let ready = |content: &ContentKey| {
                        encoded
                            .chunks
                            .get(content)
                            .is_some_and(|chunks| chunks.iter().all(|c| !queued.contains(c)))
                    };
                    stage_ready(&self.remote, &p.merged, encoded, limit / 2, &ready)
                        .map(|tree| self.new_stage(cx, encoded.root, tree))
                }
            };
            let before = self.view.frontier().map(|f| f.commit);
            if let Some(stage) = stage {
                self.publish_stage(cx, crypto, stage, p)?;
                self.last_stage_ms = Some(cx.clock.now_ms());
                // The disk held the head before fully, and the stage adds whole files from the
                // disk: the disk holds the stage as well, so the final commit needs no side
                // commit on the older head. A folder never fully synced keeps no base.
                if self
                    .meta
                    .sync_base
                    .is_some_and(|b| Some(b.entry.commit) == before)
                {
                    if let (Some(frontier), Some(root)) =
                        (self.view.frontier(), self.meta.remote_root)
                    {
                        self.meta.sync_base = Some(SyncBase {
                            entry: ChainRec::from(frontier),
                            root,
                        });
                    }
                }
                self.save(cx.store)?;
                *parent = self.reachable_of(self.meta.remote_root, crypto, cx)?;
                // The stage's own upload is done; only this publish's job is kept.
                let root = encoded.root;
                self.jobs.retain(|j| j.root == root);
            }
            // Nothing complete to commit yet (one large file still going up): the next stage
            // comes after the next volume.
            if let Some(job) = self.jobs.iter_mut().find(|j| j.root == encoded.root) {
                job.since_stage = (0, 0);
            }
        }
    }

    /// Marks `failed` for the next scan to hash again. When its chunks were hashed under an
    /// older generation than the writable one, every other content with chunks the server lacks
    /// and an older generation is marked as well, so a rotation costs one failed publish, not
    /// one per pending file. A file that merely changed marks only itself: the others still
    /// seal and are not read twice.
    fn mark_rehash(
        &mut self,
        cx: &Ctx<'_>,
        crypto: &FolderCrypto,
        failed: ContentKey,
        missing: &[ObjectId],
        sources: &BTreeMap<ObjectId, (Vec<String>, u64, ContentKey)>,
    ) -> Result<(), SyncError> {
        self.rehash.insert(failed);
        let writable = crypto.writable_generation().0;
        let older = |content: &ContentKey| -> Result<bool, SyncError> {
            Ok(cx
                .store
                .chunk_list(&self.folder, content)?
                .and_then(|l| l.generation)
                .is_some_and(|g| g != writable))
        };
        if !older(&failed)? {
            return Ok(());
        }
        let pending: BTreeSet<ContentKey> = missing
            .iter()
            .filter_map(|id| sources.get(id).map(|(_, _, c)| *c))
            .collect();
        let mut stale = Vec::new();
        for content in pending {
            if older(&content)? {
                stale.push(content);
            }
        }
        self.rehash.extend(stale);
        Ok(())
    }

    fn content(
        &self,
        cx: &mut Ctx<'_>,
        crypto: &FolderCrypto,
        root: ObjectId,
        delta: DeltaDigest,
    ) -> Result<CommitContent, SyncError> {
        let counter = cx.account.next_counter(cx.store)?;
        Ok(CommitContent {
            root,
            generation: crypto.writable_generation(),
            device: *cx.account.device(),
            log_head: cx.account.log_head()?,
            counter,
            delta,
        })
    }

    /// Uploads what the encoded `tree` needs and commits it on `frontier`, with `side` if given
    /// (ADR 0001, amendment "reference deltas bound to the tree"); returns the committed root.
    /// The head's delta is a diff against `parent`, the first parent's reachable set, or the
    /// full set when the diff does not fit one commit or [`FolderMeta::full_next`] asks for it.
    ///
    /// - The server no longer retains the side commit's base: the merge alone, with one parent.
    /// - The server's live set does not fit the diff (`delta_mismatch`): another device broke
    ///   it. The same tree goes out again with a full delta and without the side commit, every
    ///   directory node and manifest sealed again ([`codec::encode_fresh`]), and every object of
    ///   the tree the server lacks, also one the collection deleted, uploaded first. That
    ///   repairs the live set, so an honest device is never locked out of a folder.
    #[allow(clippy::too_many_arguments)]
    fn commit_encoded(
        &mut self,
        cx: &mut Ctx<'_>,
        crypto: &FolderCrypto,
        tree: &Tree,
        encoded: &Encoded,
        parent: &BTreeSet<ObjectId>,
        frontier: Option<ChainEntry>,
        side: Option<&(SignedCommit, ReferenceDelta)>,
        disk: &Tree,
    ) -> Result<ObjectId, PublishFailure> {
        let limit = cx.settings.max_delta_ids;
        let wants_full = self.meta.full_next && full_delta(&encoded.reachable, limit).is_some();
        if !wants_full {
            let (delta, digest) = head_delta(parent, &encoded.reachable, limit, false)?;
            if !digest.full {
                let added: BTreeSet<ObjectId> = delta.added.iter().copied().collect();
                self.upload(cx, crypto, encoded, &added, disk)?;
                // What landed in earlier rounds is remembered already ([`Self::remember_landed`]).
                let remembered = &self.remembered;
                codec::remember_some(encoded, &self.folder, cx.store, &|id| {
                    !remembered.contains(id)
                })
                .map_err(SyncError::from)?;
                let code = |r: &Result<(), PublishFailure>| match r {
                    Err(PublishFailure::Error(SyncError::Net(e))) => e.code(),
                    _ => None,
                };
                let mut result =
                    self.send(cx, crypto, encoded.root, frontier, side, &delta, digest);
                if side.is_some() && code(&result) == Some(ErrorCode::BaseExpired) {
                    result = self.send(cx, crypto, encoded.root, frontier, None, &delta, digest);
                }
                if code(&result) != Some(ErrorCode::DeltaMismatch) {
                    result?;
                    return Ok(encoded.root);
                }
                self.meta.full_next = true;
            }
        }
        let fresh = codec::encode_fresh(tree, crypto, cx.store, cx.entropy)?;
        let (delta, digest) = full_delta(&fresh.reachable, limit)
            .ok_or(SyncError::Invalid("too many objects for one commit"))?;
        self.upload(cx, crypto, &fresh, &fresh.reachable, disk)?;
        codec::remember_uploaded(&fresh, &self.folder, cx.store).map_err(SyncError::from)?;
        self.send(cx, crypto, fresh.root, frontier, None, &delta, digest)?;
        self.meta.full_next = false;
        Ok(fresh.root)
    }

    /// Publishes `tree` as a normal commit on the frontier, without a side commit: one stage of
    /// a publish that is too large for one commit (open point B). The encoding stops for a
    /// waiting command or the round's budget like a plan's ([`Self::plan_in_steps`]); a stage
    /// that ends unfinished is kept ([`PendingStage`]) and ends the publish as yielded.
    fn publish_stage(
        &mut self,
        cx: &mut Ctx<'_>,
        crypto: &FolderCrypto,
        stage: Box<PendingStage>,
        p: &Plan,
    ) -> Result<(), PublishFailure> {
        let PendingStage {
            root: publish_root,
            tree,
            encoding,
            ..
        } = *stage;
        let encoded = match encoding {
            StageEncoding::Done(encoded) => encoded,
            StageEncoding::Steps(mut encoding) => {
                let until = self.budget.map(|b| b.phase_until(cx.clock.now_ms()));
                let began = std::time::Instant::now();
                let (clock, settings) = (cx.clock, cx.settings);
                let mut stop = || {
                    until.is_some_and(|u| {
                        clock.now_ms() >= u
                            || (settings.interrupt.pending()
                                && began.elapsed()
                                    >= std::time::Duration::from_millis(settings.scan_yield_ms))
                    })
                };
                match encoding.step(&tree, crypto, cx.store, cx.entropy, &mut stop)? {
                    Some(encoded) => Box::new(encoded),
                    None => {
                        self.cut = true;
                        let encoding = StageEncoding::Steps(encoding);
                        self.keep_stage(cx, publish_root, tree, encoding);
                        return Err(PublishFailure::Yielded);
                    }
                }
            }
        };
        let parent = self.reachable_of(self.meta.remote_root, crypto, cx)?;
        let frontier = self.view.frontier().copied();
        let staged = self.staged_items(&tree, p);
        let rekeys = staged_rekeys(rekey_recs(p), &staged, &p.disk);
        if !staged.is_empty() {
            self.begin_in_flight(InFlightRec {
                base_sequence: frontier.map_or(0, |f| f.sequence),
                commits: Vec::new(),
                rekeys: rekeys.clone(),
                staged: staged.clone(),
            });
        }
        let sent = self.commit_encoded(
            cx, crypto, &tree, &encoded, &parent, frontier, None, &p.disk,
        );
        let root = match self.end_in_flight(sent) {
            Ok(root) => root,
            Err(failure) => {
                let gave_way = match &failure {
                    PublishFailure::Yielded => true,
                    PublishFailure::Error(e) => e.is_interrupted(),
                    _ => false,
                };
                if gave_way {
                    let encoding = StageEncoding::Done(encoded);
                    self.keep_stage(cx, publish_root, tree, encoding);
                }
                return Err(failure);
            }
        };
        self.take_rekeys(&rekeys);
        self.take_staged(cx.clock.now_ms(), &staged);
        self.set_remote(tree);
        self.meta.remote_root = Some(root);
        // What the commit holds is what was encoded, unless it had to be sealed afresh.
        if root == encoded.root {
            self.reached = Some((root, encoded.reachable));
        }
        self.save(cx.store)?;
        Ok(())
    }

    /// What the commit of `stage` (an intermediate tree or the whole one) brings in sync: the
    /// files the plan's disk holds with the same content and the synced tree does not, each
    /// after the directories above it that the synced tree lacks.
    ///
    /// The plan's disk is the local tree under the merged IDs, so files below a directory that
    /// joins one of the same name on the server count as well, and so do conflict copies. Their
    /// rekeys are taken over with them ([`staged_rekeys`]); without them the next plan made
    /// every copy the server already had a second time.
    ///
    /// An item counts at the place the disk has it, also when the stage has it under another
    /// name (a conflict copy): its move there is then the only change left to apply. The
    /// synced tree may give that place to another item as well, which the person moved away: it
    /// is a base per item, not a folder tree.
    fn staged_items(&self, stage: &Tree, p: &Plan) -> Vec<StagedRec> {
        let disk = &p.disk;
        let mut items = Vec::new();
        let mut taken = BTreeSet::new();
        for (id, node) in stage.iter() {
            let (Some(version), Some(here)) =
                (node.kind.file(), disk.get(id).and_then(|n| n.kind.file()))
            else {
                continue;
            };
            let synced = self.synced.get(id);
            if synced.and_then(|n| n.kind.file()) == Some(here) || !version.same_content(here) {
                continue;
            }
            let mut chain = Vec::new();
            if synced.is_some() {
                // A move on either side is still open: only the content is in sync.
                chain.push((*id, node));
            } else {
                let mut at = *id;
                let held = loop {
                    if at == ROOT
                        || taken.contains(&at)
                        || self.synced.get(&at).is_some_and(Node::is_dir)
                    {
                        break true;
                    }
                    match (stage.get(&at), disk.get(&at)) {
                        (Some(node), Some(here)) if node.is_dir() == here.is_dir() => {
                            chain.push((at, here));
                            at = here.parent;
                        }
                        _ => break false,
                    }
                };
                if !held {
                    continue;
                }
            }
            for (item, node) in chain.into_iter().rev() {
                taken.insert(item);
                let mut node = node.clone();
                if item == *id {
                    // The time this disk holds: a file of the same content that was on both
                    // sides before a join still has to take the server's.
                    node.kind = NodeKind::File(*here);
                }
                items.push(StagedRec {
                    item,
                    node: NodeRec::from(&node),
                });
            }
        }
        items
    }

    /// Takes what a commit brought in sync ([`Self::staged_items`]) into the synced tree, once
    /// the commit landed. After an intermediate commit, the final one can be hours away or
    /// never come, when the person changes the folder first. Without this the next merge took
    /// the device's own upload for news from another device: a file deleted meanwhile came back,
    /// and one changed meanwhile became a conflict copy of itself.
    fn take_staged(&mut self, now: i64, staged: &[StagedRec]) {
        let baseline = self.meta.sync_base.is_some();
        let mut arriving = Vec::new();
        for rec in staged {
            let mut node = Node::from(&rec.node);
            if let Some(synced) = self.synced.get(&rec.item) {
                if synced.is_dir() || node.is_dir() {
                    continue;
                }
                let kind = node.kind;
                node = synced.clone();
                node.kind = kind;
            } else if node.parent != ROOT
                && !self.synced.get(&node.parent).is_some_and(Node::is_dir)
            {
                continue;
            } else if !node.is_dir() {
                arriving.push(rec.item);
            }
            self.synced.insert(rec.item, node);
        }
        self.note_fresh(now, &arriving, baseline);
    }

    /// Publishes the plan's tree. `slot` holds its encoding: one a cut round kept, or `None` to
    /// encode now; it keeps the encoding afterwards for a round that is cut again.
    fn publish(
        &mut self,
        cx: &mut Ctx<'_>,
        p: &Plan,
        slot: &mut Option<Encoded>,
    ) -> Result<(), PublishFailure> {
        let chain_generation = self.view.frontier().map(|f| f.generation);
        let crypto = cx.account.folder_crypto(&self.folder, chain_generation)?;
        let mut encoded = match slot.take() {
            Some(encoded) => encoded,
            None => codec::encode(&p.merged, &crypto, cx.store, cx.entropy)?,
        };
        let result = self.publish_encoded(cx, &crypto, p, &mut encoded);
        if result.is_ok() {
            // The commit names the contents of its new manifests: their chunks may be asked
            // about again later, after a rotation as well ([`FolderSync::stale_contents`]).
            let contents: Vec<ContentKey> = encoded.fresh_contents.iter().copied().collect();
            cx.store
                .mark_committed_all(&self.folder, &contents)
                .map_err(SyncError::from)?;
        }
        *slot = Some(encoded);
        if result.is_ok() && self.gated {
            self.publish_tokens = self.publish_tokens.saturating_sub(1);
            self.publish_filled_ms.get_or_insert(cx.clock.now_ms());
        }
        if result.is_ok() {
            // Everything is committed: the uploads' state starts afresh with the next change.
            self.jobs.clear();
            self.job_build = None;
            self.remembered.clear();
            self.known_present.clear();
            self.stage = None;
            self.reached = None;
        }
        result
    }

    fn publish_encoded(
        &mut self,
        cx: &mut Ctx<'_>,
        crypto: &FolderCrypto,
        p: &Plan,
        encoded: &mut Encoded,
    ) -> Result<(), PublishFailure> {
        let limit = delta_limit(cx.settings.max_delta_ids);
        let mut parent = self.reachable_of(self.meta.remote_root, crypto, cx)?;
        // Too many changes for one commit, as a diff and as the full set: publish valid
        // intermediate trees first, each the server's tree plus whole new files and their new
        // directories (open point B). Half the limit for the new objects leaves room for the
        // old versions a stage drops.
        while !fits_one_commit(&parent, &encoded.reachable, limit) {
            let stage = match self.take_stage(cx, encoded.root) {
                Some(stage) => stage,
                None => {
                    let Some(tree) = stage_tree(&self.remote, &p.merged, encoded, limit / 2) else {
                        return Err(SyncError::Invalid("too many changes for one commit").into());
                    };
                    self.new_stage(cx, encoded.root, tree)
                }
            };
            self.publish_stage(cx, crypto, stage, p)?;
            *encoded = codec::encode(&p.merged, crypto, cx.store, cx.entropy)?;
            parent = self.reachable_of(self.meta.remote_root, crypto, cx)?;
        }
        // A large upload goes out with intermediate commits of the files complete so far, before
        // the side commit and the commit of the whole tree (finding C).
        self.upload_in_stages(cx, crypto, p, encoded, &mut parent)?;
        if let Some(due) = self.publish_hold(cx) {
            self.hold_until = Some(due);
            self.hold_set_ms = cx.clock.now_ms();
            return Err(PublishFailure::Held);
        }

        // A side commit when the server moved on since the last fully synced head.
        let frontier = self.view.frontier().copied();
        let side_base = self
            .meta
            .sync_base
            .filter(|b| frontier.is_some_and(|f| f.commit != b.entry.commit));
        let mut side: Option<(SignedCommit, ReferenceDelta)> = None;
        if let (Some(base), Some(_)) = (side_base, frontier) {
            if let Ok(side_enc) = codec::encode(&p.disk, crypto, cx.store, cx.entropy) {
                let base_reach = self.reachable_of(Some(base.root), crypto, cx)?;
                // A side commit's delta is always a diff against its base. One that would not
                // fit one commit is left out: the merge commit alone loses nothing, as with an
                // expired base.
                if let Some((side_delta, side_digest)) =
                    diff_delta(&base_reach, &side_enc.reachable, limit)
                {
                    let side_added: BTreeSet<ObjectId> = side_delta.added.iter().copied().collect();
                    self.upload(cx, crypto, &side_enc, &side_added, &p.disk)?;
                    codec::remember_uploaded(&side_enc, &self.folder, cx.store)
                        .map_err(SyncError::from)?;
                    let content = self.content(cx, crypto, side_enc.root, side_digest)?;
                    let commit = Commit::side(
                        *cx.account.id(),
                        self.folder,
                        &ChainEntry::from(&base.entry),
                        content,
                    );
                    let signed = cx.account.sign(commit)?;
                    side = Some((signed, side_delta));
                }
            }
        }
        let rekeys = rekey_recs(p);
        let staged = self.staged_items(&p.merged, p);
        if !rekeys.is_empty() || !staged.is_empty() {
            self.begin_in_flight(InFlightRec {
                base_sequence: frontier.map_or(0, |f| f.sequence),
                commits: Vec::new(),
                rekeys: rekeys.clone(),
                staged: staged.clone(),
            });
        }
        let sent = self.commit_encoded(
            cx,
            crypto,
            &p.merged,
            encoded,
            &parent,
            frontier,
            side.as_ref(),
            &p.disk,
        );
        let root = self.end_in_flight(sent)?;
        self.set_remote(p.merged.clone());
        self.meta.remote_root = Some(root);
        self.take_rekeys(&rekeys);
        self.take_staged(cx.clock.now_ms(), &staged);
        self.save(cx.store)?;
        Ok(())
    }

    /// Begins the sending of `rec`, whose commits are still to come. An earlier try of the same
    /// publish that may have landed goes on in its own record, so a server that keeps failing
    /// does not pile up copies.
    fn begin_in_flight(&mut self, rec: InFlightRec) {
        let sent = add_in_flight(&mut self.meta.in_flight, rec, MAX_STAGED_LAST);
        self.sending_in_flight = Some(sent);
    }

    /// Ends the sending of the last [`InFlightRec`], if this publish has one. A commit that
    /// landed took the record along ([`Self::send`]). A clear refusal, or a failure before the
    /// first call, takes this try's commits out of it. Anything else may have come after the
    /// server took one, also a moved head: the connection repeats a call whose reply was lost,
    /// and the head that moved is then this very commit. Such a record stays for the pull.
    fn end_in_flight(
        &mut self,
        sent: Result<ObjectId, PublishFailure>,
    ) -> Result<ObjectId, PublishFailure> {
        let Some(earlier) = self.sending_in_flight.take() else {
            return sent;
        };
        let Err(failure) = &sent else {
            return sent;
        };
        let refused = match failure {
            PublishFailure::Error(SyncError::Net(e)) => e.code().is_some() && !e.is_transient(),
            _ => false,
        };
        if let Some(rec) = self.meta.in_flight.last_mut() {
            if refused {
                rec.commits.truncate(earlier);
            }
            if rec.commits.is_empty() {
                self.meta.in_flight.pop();
            }
        }
        sent
    }

    /// Takes over the rekeys of a publish that landed, or of a plan that publishes nothing (a
    /// join of a directory the server already has): the local items are known under their
    /// merged IDs from now on, in the file IDs, the synced tree and the local tree.
    fn take_rekeys(&mut self, rekeys: &[RekeyRec]) {
        for rekey in rekeys {
            if let Some(f) = self.file_ids.remove(&rekey.from) {
                self.file_ids.insert(rekey.to, f);
                self.file_ids_dirty.insert(rekey.to, Some(f));
                self.file_ids_dirty.insert(rekey.from, None);
            }
            if let Some(node) = self.synced.remove(&rekey.from) {
                // The local version of a content conflict copy was synced at its old place.
                if rekey.merged && !self.synced.contains(&rekey.to) {
                    let disk_node = rekey.disk.as_ref().map(Node::from).unwrap_or(node);
                    self.synced.insert(rekey.to, disk_node);
                }
            }
            // A no-op after a publish in the same round, whose apply rebuilds the local tree
            // from the plan's disk; after a lost reply the scan has the old IDs.
            self.local.rekey(&rekey.from, rekey.to);
            // An exclusion names its directory by the item that holds it, which a join gives
            // the server's ID.
            self.meta.exclusions.rekey(&rekey.from, rekey.to);
        }
    }

    /// Settles the publishes in flight against the commits a pull took in ([`InFlightRec`]).
    fn settle_in_flight(&mut self, now: i64, pulled: &[TimelineRec]) {
        let Some(frontier) = self.view.frontier().map(|f| f.sequence) else {
            return;
        };
        let records = std::mem::take(&mut self.meta.in_flight);
        for rec in records {
            let landed = pulled
                .iter()
                .any(|t| !t.side && rec.commits.contains(&t.commit));
            if landed {
                self.take_rekeys(&rec.rekeys);
                if !rec.staged.is_empty() {
                    self.take_staged(now, &rec.staged);
                    // The round's scan came before: a delete of these files starts its delay
                    // only now that the synced tree knows them.
                    self.note_local_deletes(now);
                }
            } else if frontier <= rec.base_sequence {
                // The server is still at the base: a commit may land yet.
                self.meta.in_flight.push(rec);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn send(
        &mut self,
        cx: &mut Ctx<'_>,
        crypto: &FolderCrypto,
        root: ObjectId,
        frontier: Option<ChainEntry>,
        side: Option<&(SignedCommit, ReferenceDelta)>,
        delta: &ReferenceDelta,
        digest: DeltaDigest,
    ) -> Result<(), PublishFailure> {
        let content = self.content(cx, crypto, root, digest)?;
        let account = *cx.account.id();
        let commit = match (frontier, side) {
            (None, _) => Commit::first(account, self.folder, content),
            (Some(head), Some((side, _))) => {
                Commit::merge(account, self.folder, &head, side, content)
            }
            (Some(head), None) => Commit::on(account, self.folder, &head, content),
        };
        let signed = cx.account.sign(commit)?;
        let request = CommitRequest {
            expected_head: frontier.map(|f| f.commit),
            head: CommitUpload {
                commit: Blob(signed.wire.clone()),
                delta: delta.clone(),
            },
            side: side.map(|(s, d)| CommitUpload {
                commit: Blob(s.wire.clone()),
                delta: d.clone(),
            }),
        };
        // The publish's record learns this commit before it goes out, so a reply lost after the
        // server took it, or a crash right after, still finds its rekeys ([`InFlightRec`]).
        if self.sending_in_flight.is_some() {
            if let Some(rec) = self.meta.in_flight.last_mut() {
                rec.commits.push(signed.id);
            }
            self.save(cx.store)?;
        }
        // Every call counts against the server's limit, also one it refuses.
        self.commits_sent = self.commits_sent.saturating_add(1);
        if let Some(left) = &mut self.commits_left {
            *left = left.saturating_sub(1);
        }
        let response = match cx.server.commit(&self.folder, &request) {
            Ok(r) => r,
            Err(e) if e.code() == Some(ErrorCode::HeadMoved) => {
                return Err(PublishFailure::HeadMoved)
            }
            Err(e) => return Err(e.into()),
        };
        let newest = cx
            .account
            .newest_generation(&self.folder)
            .ok_or(SyncError::NotSetUp("no key ring for the folder"))?;
        self.view = self
            .view
            .accept_published(
                cx.account.state(),
                newest,
                &signed,
                side.map(|(s, _)| s),
                response.sequence,
            )
            .map_err(SyncError::from)?;
        let now = cx.clock.now_ms();
        if let Some((s, _)) = side {
            self.meta.timeline.push(TimelineRec {
                commit: s.id,
                sequence: response.sequence,
                device: s.commit.device,
                seen_at_ms: now,
                reanchor: false,
                side: true,
                root: s.commit.root,
                dropped_files: None,
                files_before: None,
            });
        }
        self.meta.timeline.push(TimelineRec {
            commit: signed.id,
            sequence: response.sequence,
            device: signed.commit.device,
            seen_at_ms: now,
            reanchor: signed.commit.reanchor,
            side: false,
            root: signed.commit.root,
            dropped_files: None,
            files_before: None,
        });
        self.meta.frontier_wire = Some(Blob(signed.wire.clone()));
        // The swap went through, so no other commit on an older head can land any more.
        self.meta
            .in_flight
            .retain(|rec| rec.base_sequence >= response.sequence);
        Ok(())
    }

    // -- Apply ------------------------------------------------------------------------------

    /// Takes the local items a plan held back as too large for the folder's profile
    /// ([`crate::planner::profile_holds`]) and names the topmost of them in the list of entries
    /// never synced, with the reason [`crate::profiled::NOT_SYNCED_TOO_LARGE`], in place of the
    /// ones the last plan named.
    fn note_profile_held(&mut self, held: &BTreeSet<ItemId>) {
        self.meta
            .not_synced
            .retain(|(_, reason)| reason != crate::profiled::NOT_SYNCED_TOO_LARGE);
        // The topmost entries beyond a limit, not the directories held only because they hold
        // nothing else that syncs ([`crate::profiled::local_holds`]): the note is too large,
        // not its scope.
        let tops: BTreeSet<ItemId> = if held.is_empty() {
            BTreeSet::new()
        } else {
            let rule = self.excluded();
            crate::profiled::cut(&self.local, self.profile, &|node| {
                crate::ignored::ignored_node(node, &rule)
            })
            .too_large
            .intersection(held)
            .copied()
            .collect()
        };
        for path in crate::profiled::paths_of(&self.local, &tops).into_values() {
            self.meta
                .not_synced
                .push((path, crate::profiled::NOT_SYNCED_TOO_LARGE.into()));
        }
        self.meta.not_synced.sort();
        self.meta.not_synced.dedup();
        self.profile_held = held.clone();
    }

    fn apply_plan(
        &mut self,
        cx: &mut Ctx<'_>,
        p: Plan,
        report: &mut RoundReport,
    ) -> Result<(), SyncError> {
        let now = cx.clock.now_ms();
        let mut skip: BTreeSet<ItemId> = p.skip.clone();
        let rule = self.excluded();
        self.note_profile_held(&p.profile_held);
        // The entries of the target the folder's profile leaves out (ADR 0003, section 6) are
        // never written and never deleted: off its list (the plan skips them as ignored
        // entries already) or beyond a limit. Where this disk holds such an item under a name
        // on the list, it is named as "cannot sync" and stays as it is. Those notes are found
        // anew in every apply.
        self.meta
            .cannot_sync
            .retain(|_, reason| !crate::profiled::is_profile_reason(reason));
        if rule.profile() != FolderProfile::Plain {
            let cut = crate::profiled::cut(&p.merged, rule.profile(), &|node| {
                crate::ignored::ignored_node(node, &rule)
            });
            for (tops, reason) in [
                (&cut.excluded, crate::profiled::CANNOT_SYNC_EXCLUDED),
                (&cut.too_large, crate::profiled::CANNOT_SYNC_TOO_LARGE),
            ] {
                for top in tops {
                    let below = p.merged.subtree(top);
                    if below.iter().any(|id| p.disk.contains(id)) {
                        self.meta.cannot_sync.insert(*top, reason.into());
                    }
                    skip.extend(below);
                }
            }
        }
        // What the disk holds under a real name and the target moves into an ignored entry
        // leaves the disk: the executor works toward the target without those items, so it
        // deletes them as it would an incoming delete, unless the incoming guard holds them
        // (then they are in `p.skip`). The merged tree still carries them for the server.
        let leaving = leaving_for_ignored(&p.merged, &p.disk, &rule);
        let target: Cow<'_, Tree> = if leaving.is_empty() {
            Cow::Borrowed(&p.merged)
        } else {
            Cow::Owned(without_items(&p.merged, &leaving))
        };
        // An incoming entry with a name this device ignores (the reserved directory at the
        // root, editor lock files, `desktop.ini` and the like) is never written: it could
        // overwrite the root marker or a quarantined file, and the scan would never see it
        // (security review L5). The planner skips them already; a `.git` and a `.hangar-drive`
        // below the root are expected in the trees of older devices and stay out of the
        // cannot-sync list, silently, and so does a directory this device excludes.
        for (id, node) in p.merged.iter() {
            let excluded = rule.matches(&node.parent, &node.name);
            if excluded || is_ignored(&node.name, node.parent == ROOT) {
                if !excluded && !synced_by_older_versions(node) {
                    self.meta
                        .cannot_sync
                        .insert(*id, "the name is reserved on this device".into());
                }
                skip.extend(
                    p.merged
                        .subtree(id)
                        .into_iter()
                        .filter(|s| !leaving.contains(s)),
                );
            }
        }
        // Nothing another device put below an occupied place is written: the way there leads
        // through the entry that holds it. An item it put at the place itself has no room on
        // this disk; it is named as such, anew in every apply. Tried instead, it failed in
        // every round and the folder was never in sync, without a reason shown.
        skip.extend(subtrees(&p.merged, &self.occupied));
        self.meta
            .cannot_sync
            .retain(|_, reason| reason != CANNOT_SYNC_OCCUPIED);
        let no_room = self.without_room(cx.fs, &p.disk, &p.merged);
        skip.extend(subtrees(&p.merged, &no_room));
        for id in no_room {
            self.meta
                .cannot_sync
                .insert(id, CANNOT_SYNC_OCCUPIED.into());
        }
        self.retry_freed_names(cx, &p.merged);
        // An item this device now carries for an excluded directory is no "cannot sync".
        let carried = crate::exclusions::excluded_items(&p.merged, &rule);
        self.meta.cannot_sync.retain(|id, _| !carried.contains(id));
        skip.extend(
            self.meta
                .cannot_sync
                .keys()
                .filter(|id| !leaving.contains(id))
                .copied(),
        );
        // A remote item at the path of a new file that waits for its hash is left alone this
        // round: written now it would meet the file on disk (`Exists`) and stay in the
        // cannot-sync list for good, or come back as a needless conflict copy. Once the file is
        // hashed the merge sees both (security review of the budget, H1).
        if !self.deferred.is_empty() {
            let key = |path: &[String]| -> Vec<String> {
                path.iter()
                    .map(|n| hangar_drive_protocol::name::case_key(n))
                    .collect()
            };
            let waiting: BTreeSet<Vec<String>> = self.deferred.keys().map(|p| key(p)).collect();
            let at_waiting: Vec<ItemId> = p
                .merged
                .iter()
                .filter(|(id, _)| !p.disk.contains(id))
                .filter(|(id, _)| {
                    p.merged
                        .path(id)
                        .is_some_and(|path| waiting.contains(&key(&path)))
                })
                .map(|(id, _)| *id)
                .collect();
            for id in at_waiting {
                skip.extend(p.merged.subtree(&id));
                // Next round at once only while the scan moves on (LOW 3).
                report.more |= self.hashed_in_scan;
            }
        }
        // A remote item at the path of a new file held back for looking encrypted is left alone
        // as well: the plan leaves that file out, so the merge gave its name away, and written
        // now the item would meet the file on disk (`Exists`) and stay in the cannot-sync list
        // for good. Once the file is let go, the merge sees both.
        let held_new = held_new_paths(&self.meta.suspicious, &self.synced, &p.disk);
        skip.extend(items_at_paths(&p.merged, &p.disk, &held_new));
        // Large incoming files wait while the device's conditions ask for it: left alone like
        // an item in its backoff, so the next round tries again. A file whose content the disk
        // holds already (a move, a metadata change) or whose download in parts is under way
        // goes on.
        self.held_down.clear();
        if let Some(reason) = cx.settings.transfers.current() {
            for (id, node) in p.merged.iter() {
                let Some(v) = node.kind.file() else {
                    continue;
                };
                if skip.contains(id)
                    || crate::ports::TransferGate::holds(Some(reason), v.size).is_none()
                    || self.partial_downloads.contains_key(&v.content)
                    || p.disk
                        .get(id)
                        .and_then(|n| n.kind.file())
                        .is_some_and(|d| d.content == v.content)
                {
                    continue;
                }
                skip.insert(*id);
                self.held_down.insert(*id, reason);
            }
        }
        self.expect_directories(cx.fs);
        // A wait that ends further ahead than any wait is long was set before the clock went
        // back: it is over, so the item is not left alone until the clock catches up.
        skip.extend(
            self.meta
                .backoff
                .iter()
                .filter(|(_, (_, until))| *until > now && *until - now <= BACKOFF_MAX_MS)
                .map(|(id, _)| *id),
        );
        // An item that waits in its backoff holds back the higher places of its scope as one
        // that fails in this run does: the index must not land before the note it names (ADR
        // 0003, section 7). An item failing for `ORDER_HOLD_MAX_MS` or longer holds back
        // nothing any more, in its backoff or when it fails again. Large files held back for
        // the device's conditions (`held_down`) are left out: they start at 50 MiB, far beyond
        // what a notes folder syncs.
        let mut gate = crate::scope_lock::OrderGate::default();
        if rule.profile() != FolderProfile::Plain {
            // Only items with something left to do: one the disk holds as the target wants
            // (written by a scan, or by another way) starts a later failure anew.
            self.order_failing
                .retain(|id, _| target.contains(id) && target.get(id) != p.disk.get(id));
            // A first failure noted before the clock went back counts from now, or the jump
            // would stretch the hold by its length.
            for since in self.order_failing.values_mut() {
                if *since > now {
                    *since = now;
                }
            }
            for (id, since) in &self.order_failing {
                if now.saturating_sub(*since) >= crate::scope_lock::ORDER_HOLD_MAX_MS {
                    for path in [target.path(id), p.disk.path(id)].into_iter().flatten() {
                        gate.outlasted(path);
                    }
                }
            }
            let waiting: Vec<ItemId> = self
                .meta
                .backoff
                .keys()
                .filter(|id| skip.contains(id) && target.get(id) != p.disk.get(id))
                .copied()
                .collect();
            for id in waiting {
                // A wait from before a restart counts from now.
                let since = *self.order_failing.entry(id).or_insert(now);
                if now.saturating_sub(since) >= crate::scope_lock::ORDER_HOLD_MAX_MS {
                    continue;
                }
                let place_path = target.path(&id);
                let Some(path) = place_path.clone().or_else(|| p.disk.path(&id)) else {
                    continue;
                };
                if let Some(scope) = crate::scope_lock::scope_of(rule.profile(), &path) {
                    let place = crate::scope_lock::order(rule.profile(), place_path.as_deref());
                    gate.hold_back(scope, place);
                }
            }
        } else {
            self.order_failing.clear();
        }
        // Stored before the first directory of them lands: a crash in the apply must not leave
        // the index with the directory at its new place and the files still in the base.
        let coming = crate::ignored::leaving_ignored(&self.synced, &p.merged, &self.local, &rule);
        if !coming.is_empty() {
            for id in &coming {
                self.synced.remove(id);
                self.meta.deleted_seen.remove(id);
            }
            self.save(cx.store)?;
        }
        let reader = cx.account.folder_reader(&self.folder)?;
        let before = p.disk.clone();
        // Files the base lacks that this round may bring in: once synced, they count as just
        // arrived for the long window (security review M3), unless the folder was never fully
        // synced (a first download or "download again" is no baseline).
        let baseline = self.meta.sync_base.is_some();
        let arriving: Vec<ItemId> = if baseline {
            p.merged
                .iter()
                .filter(|(id, n)| !n.is_dir() && !self.synced.contains(id))
                .map(|(id, _)| *id)
                .collect()
        } else {
            Vec::new()
        };
        let mut work = p.disk;
        // What the executor will write, in its order (item ID), for the lane to fetch ahead:
        // the chunks of files whose content the disk lacks, up to a few windows ahead.
        let mut ahead: Vec<(ObjectId, u64)> = Vec::new();
        let mut planned = 0u64;
        for (id, node) in p.merged.iter() {
            if planned >= 4 * FETCH_WINDOW_BYTES {
                break;
            }
            let Some(v) = node.kind.file() else {
                continue;
            };
            if skip.contains(id)
                || work
                    .get(id)
                    .and_then(|n| n.kind.file())
                    .is_some_and(|w| w.content == v.content)
            {
                continue;
            }
            let Ok(Some(list)) = cx.store.chunk_list(&self.folder, &v.content) else {
                continue;
            };
            let first = self
                .partial_downloads
                .get(&v.content)
                .map_or(0, |s| s.chunks);
            // The bound holds per chunk, so one large file cannot plan far past it.
            for (index, chunk) in list.chunks.iter().enumerate() {
                if planned >= 4 * FETCH_WINDOW_BYTES {
                    break;
                }
                if (index as u64) < first {
                    continue;
                }
                let bytes = chunk_len(v.size, index as u64);
                ahead.push((*chunk, bytes));
                planned = planned.saturating_add(bytes);
            }
        }
        // Part files of contents the plan no longer brings in go (security review N1): the
        // plaintext of a file another device replaced or deleted stays on no disk.
        let wanted: BTreeSet<ContentKey> = p
            .merged
            .iter()
            .filter_map(|(id, node)| {
                let v = node.kind.file()?;
                let on_disk = work.get(id).and_then(|n| n.kind.file()).map(|w| w.content);
                (on_disk != Some(v.content)).then_some(v.content)
            })
            .collect();
        let stale: Vec<ContentKey> = self
            .partial_downloads
            .keys()
            .filter(|k| !wanted.contains(k))
            .copied()
            .collect();
        for content in stale {
            if let Some(gone) = self.partial_downloads.remove(&content) {
                let _ = cx.fs.partial_remove(&gone.part.name);
            }
        }
        // Worker threads pay off only with more than one object to fetch.
        let mut lane = match self.fetch.take() {
            Some(lane) => lane,
            None if ahead.len() > 1 => match cx.server.fetcher()? {
                Some(fetcher) => FetchLane::workers(
                    DOWNLOAD_WORKERS,
                    fetcher,
                    self.folder,
                    cx.settings.fetch_budget.clone(),
                ),
                None => FetchLane::inline(self.folder),
            },
            None => FetchLane::inline(self.folder),
        };
        lane.ahead(ahead);
        // The executor's last guard sees paths: the excluded places as the target and the disk
        // place them.
        let mut excluded = rule.paths_in(&target);
        excluded.extend(rule.paths_in(&work));
        let mut disk = FsDisk {
            fs: cx.fs,
            excluded,
            server: &mut *cx.server,
            store: &mut *cx.store,
            crypto: &reader,
            file_ids: &mut self.file_ids,
            dirty: &mut self.file_ids_dirty,
            downloaded: 0,
            clock: cx.clock,
            until: self.budget.map(|b| b.phase_until(now)),
            interrupt: &cx.settings.interrupt,
            cut: false,
            lane: &mut lane,
            partials: &mut self.partial_downloads,
            progress: &cx.settings.progress,
            landing: None,
            landing_stored: false,
            locks: crate::scope_lock::ScopeLocks::new(cx.fs, cx.clock, rule.profile()),
            gate,
            in_the_way: Vec::new(),
            mac_key: self.mac_key.as_ref(),
            macs: Vec::new(),
        };
        let result = apply(&target, &mut work, &mut self.synced, &skip, &mut disk);
        let cut = disk.cut;
        let macs = std::mem::take(&mut disk.macs);
        let in_the_way = std::mem::take(&mut disk.in_the_way);
        // Released before anything else happens; what the run found decides whether a scope
        // counts as locked.
        disk.locks.release();
        let scopes_taken = disk.locks.taken().clone();
        let scopes_failed = disk.locks.failed().clone();
        drop(disk);
        self.pending_macs.extend(macs);
        if cut {
            report.more = true;
        }
        // Chunks in flight or fetched ahead stay for the next round of a cut run; a finished
        // run drops the lane, which ends its workers.
        if cut && !lane.idle() {
            self.fetch = Some(lane);
        }
        report.applied = result.done.len();
        // Incoming file deletes carried out, for the window of the incoming guard.
        let carried = result
            .done
            .iter()
            .filter(|id| {
                before.get(id).is_some_and(|n| !n.is_dir())
                    && !target.contains(id)
                    && !self.meta.incoming_approved.contains(id)
                    && !self.meta.fresh_files.contains_key(id)
            })
            .count() as u64;
        if carried > 0 {
            self.meta.recent_incoming.push((now, carried));
        }
        self.note_fresh(now, &arriving, baseline);
        for id in &result.done {
            let action = match (before.get(id), target.get(id)) {
                (None, Some(_)) => ChangeAction::Added,
                (Some(_), None) => ChangeAction::Deleted,
                (Some(a), Some(b)) if a.location() != b.location() => ChangeAction::Moved,
                _ => ChangeAction::Changed,
            };
            let path = path_string(&target, id);
            let path = if path.is_empty() {
                path_string(&before, id)
            } else {
                path
            };
            let dir = before
                .get(id)
                .or_else(|| p.merged.get(id))
                .is_some_and(Node::is_dir);
            report.changes.push(ItemChange {
                item: *id,
                path,
                action,
                incoming: true,
                dir,
            });
            self.meta.backoff.remove(id);
            self.meta.restore.remove(id);
        }
        for (id, error) in &result.failed {
            match error {
                ActionError::Exists | ActionError::CannotSync(_) => {
                    self.meta.cannot_sync.insert(*id, error.to_string());
                }
                // A locked file, and a full disk, which waits for space instead of being tried
                // every round; the wait ends once the file is written ([`backoff_wait`]).
                ActionError::Locked | ActionError::DiskFull => {
                    // Failed on its scope's lock: every operation in a scope whose lock was not
                    // taken in this run fails on it before it touches the disk.
                    let scope_lock = matches!(error, ActionError::Locked)
                        && target
                            .path(id)
                            .or_else(|| before.path(id))
                            .and_then(|path| {
                                crate::scope_lock::scope_of(rule.profile(), &path)
                                    .map(|scope| scopes_failed.contains_key(scope))
                            })
                            .unwrap_or(false);
                    let entry = self.meta.backoff.entry(*id).or_insert((0, 0));
                    entry.0 = entry.0.saturating_add(1);
                    if let Some(wait) = retry_wait(error, entry.0, scope_lock) {
                        entry.1 = now + wait;
                    }
                }
                _ => {}
            }
        }
        // The items failing for a while keep the time of their first failure; one that landed or
        // failed for good leaves ([`Self::order_failing`]).
        if rule.profile() != FolderProfile::Plain {
            for id in &result.done {
                self.order_failing.remove(id);
            }
            for (id, error) in &result.failed {
                if crate::scope_lock::OrderGate::passing(error) {
                    self.order_failing.entry(*id).or_insert(now);
                } else if !matches!(error, ActionError::Blocked) {
                    self.order_failing.remove(id);
                }
            }
        }
        // A scope still counts as locked while an item of it waits in its backoff; its first
        // failure stays the start of the 10 minutes until its lock is taken again.
        if rule.profile() != FolderProfile::Plain {
            let waiting: BTreeSet<String> = self
                .meta
                .backoff
                .keys()
                .filter_map(|id| target.path(id).or_else(|| before.path(id)))
                .filter_map(|path| {
                    crate::scope_lock::scope_of(rule.profile(), &path).map(str::to_owned)
                })
                .collect();
            self.locked_scopes
                .note(now, &scopes_taken, &scopes_failed, &waiting);
        }
        report.failed = result.failed;
        // Items of the plan this device may hold again (for example after a rename on another
        // device) leave the cannot-sync list when the target no longer has them.
        let merged = &p.merged;
        self.meta.cannot_sync.retain(|id, _| merged.contains(id));
        // The working tree is the disk now.
        let old: Vec<ItemId> = self.local.ids().copied().collect();
        for id in old {
            if !work.contains(&id) {
                self.local.remove(&id);
            }
        }
        for (id, node) in work.iter() {
            if self.local.get(id) != Some(node) {
                self.local.insert(*id, node.clone());
            }
        }
        self.reread_moved(&before);
        // Synced items the target dropped are gone from the base as well.
        let dropped: Vec<ItemId> = self
            .synced
            .ids()
            .filter(|id| !p.merged.contains(id) && !self.local.contains(id))
            .copied()
            .collect();
        // Ignored entries are never applied, so the base keeps the version of them this device
        // last had (or never had): it must not learn what never reached this disk, or a delete
        // of the directory above them here would take along what another device wrote there
        // meanwhile (fault simulation with an excluded directory, seed 11). A directory of them
        // that the target drops stays in the base while an entry of the base below it stays: a
        // package renamed inside an excluded `node_modules` on another device, with its old
        // directory deleted, otherwise left the base with an entry whose directory it no longer
        // held, and the folder was never in sync again (the same simulation, seed 1).
        let ignored_base = ignored_items(&self.synced, &rule);
        let mut dropped: BTreeSet<ItemId> = dropped.into_iter().collect();
        // An item of the base that the target moves into an ignored entry while this disk does
        // not hold it (the person deleted it here as another device moved it into an excluded
        // `node_modules`) leaves the base: it is carried for the server from now on, and its
        // old place in the base kept the folder from ever being in sync (fault simulation with
        // an excluded directory, seed 24).
        let ignored_target = ignored_items(&p.merged, &rule);
        dropped.extend(
            self.synced
                .ids()
                .filter(|id| {
                    ignored_target.contains(id)
                        && !ignored_base.contains(id)
                        && !self.local.contains(id)
                })
                .copied(),
        );
        loop {
            let held: Vec<ItemId> = self
                .synced
                .iter()
                .filter(|(id, _)| !dropped.contains(id))
                .map(|(_, n)| n.parent)
                .filter(|parent| dropped.contains(parent) && ignored_base.contains(parent))
                .collect();
            if held.is_empty() {
                break;
            }
            for id in held {
                dropped.remove(&id);
            }
        }
        for id in dropped {
            self.synced.remove(&id);
        }
        // An approved delete that went out, or whose item is back, leaves the approval.
        let (synced, local) = (&self.synced, &self.local);
        self.meta
            .approved
            .retain(|id| synced.contains(id) && !local.contains(id));
        // An approved incoming delete that was carried out leaves the approval.
        self.meta
            .incoming_approved
            .retain(|id| synced.contains(id) && local.contains(id));
        self.applied_timeline = self.meta.timeline.len();
        // A generated directory that came down from another device is asked about now, not
        // only at the next full scan: the scan of an unchanged folder reads no directory.
        let arrived: Vec<ItemId> = report
            .changes
            .iter()
            .filter(|c| c.incoming && c.dir && c.action == ChangeAction::Added)
            .map(|c| c.item)
            .collect();
        self.note_generated_arrivals(&arrived);
        for path in in_the_way {
            if let Some(item) = target.lookup_exact(&path) {
                let wants_dir = target.get(&item).is_some_and(Node::is_dir);
                self.make_way(cx, &path, item, wants_dir)?;
            }
        }
        Ok(())
    }

    /// Clears the name `path` of a directory that is on no tree and holds only what this device
    /// never syncs: what another device's delete of a project left here around its excluded
    /// `node_modules`, or a repository without a file. The scan leaves such a directory out, so
    /// no merge ever gave it another name, and the item that takes the name failed in every
    /// round (fault simulation with an excluded directory, seed 2135). It gets a conflict name
    /// on this device only, and the next round brings the item. Where a directory is to come
    /// (`wants_dir`), it takes that one's spelling instead, and the scan joins the two.
    ///
    /// The exclusions below it are stored for the new place before the rename and for the old
    /// one until after it: a crash in between must not leave the directory uncovered, or the
    /// next scan would upload it. A rule of the ignore file bound to the old place does not
    /// reach the new one: the directory then stays, and the item that wants the name is marked
    /// "cannot sync" (security review 2026-12-22, H1).
    fn make_way(
        &mut self,
        cx: &mut Ctx<'_>,
        path: &[String],
        item: ItemId,
        wants_dir: bool,
    ) -> Result<(), SyncError> {
        let (from, to) = match self.way_at(cx, path, wants_dir) {
            Way::Moves(from, to) => (from, to),
            Way::Blocked => {
                self.meta
                    .cannot_sync
                    .insert(item, ActionError::Exists.to_string());
                return self.save(cx.store);
            }
            Way::NotOurs => return Ok(()),
        };
        self.meta.exclusions.follow(&from, &to);
        self.save(cx.store)?;
        let moved = cx.fs.rename(&from, &to).is_ok();
        self.meta
            .exclusions
            .drop_below(if moved { &from } else { &to });
        if !moved {
            // A program holds a file in it: without a wait the item was downloaded again in
            // every round.
            let entry = self.meta.backoff.entry(item).or_insert((0, 0));
            entry.0 = entry.0.saturating_add(1);
            if let Some(wait) = backoff_wait(&ActionError::Locked, entry.0) {
                entry.1 = cx.clock.now_ms() + wait;
            }
        }
        self.save(cx.store)
    }

    /// What [`Self::make_way`] can do about the directory at `path`; it changes nothing.
    fn way_at(&self, cx: &Ctx<'_>, path: &[String], wants_dir: bool) -> Way {
        // Every rename in a notes folder takes a scope's lock, and nothing is excluded there.
        if self.profile != FolderProfile::Plain {
            return Way::NotOurs;
        }
        let Some((name, parent)) = path.split_last() else {
            return Way::NotOurs;
        };
        let Ok(entries) = cx.fs.list(parent) else {
            return Way::NotOurs;
        };
        let Some(held) = directory_at(&entries, name) else {
            return Way::NotOurs;
        };
        let at = |name: &str| {
            let mut path = parent.to_vec();
            path.push(name.to_owned());
            path
        };
        let from = at(held);
        // One the index knows was moved here by the person: the scan sees that move.
        let known = entries
            .iter()
            .find(|e| e.name.as_deref() == Some(held))
            .and_then(|e| e.stat.file_id)
            .is_some_and(|f| self.file_ids.values().any(|v| *v == f));
        let covered =
            |exclusions: &Exclusions| self.excluded_with(exclusions).paths_in(&self.local);
        if known || !holds_only_ignored(cx.fs, &from, &covered(&self.meta.exclusions)) {
            return Way::NotOurs;
        }
        let to = if wants_dir {
            at(name)
        } else {
            let label = conflict_label(
                &cx.settings.words,
                cx.account.device_name(),
                &date_label(cx.clock.now_ms(), cx.settings.tz_offset_minutes),
            );
            let taken = |candidate: &str| {
                let keys = case_keys(candidate);
                entries
                    .iter()
                    .filter_map(|e| e.name.as_deref())
                    .any(|n| case_keys(n).collides(&keys))
            };
            at(&first_free_within(held, &label, NameLimit::WINDOWS, &taken))
        };
        if from == to {
            return Way::NotOurs;
        }
        let mut both = self.meta.exclusions.clone();
        both.follow(&from, &to);
        if holds_only_ignored_as(cx.fs, &from, &to, &covered(&both)) {
            Way::Moves(from, to)
        } else {
            Way::Blocked
        }
    }

    /// Tries the items again whose name was taken ("cannot sync") once nothing holds it any
    /// more or what holds it can make way by now: the person deleted the directory, or changed
    /// the ignore file. Before, such an item never arrived while the folder said it was in sync
    /// (review 2026-12-22, B2).
    fn retry_freed_names(&mut self, cx: &Ctx<'_>, target: &Tree) {
        let taken = ActionError::Exists.to_string();
        let freed: Vec<ItemId> = self
            .meta
            .cannot_sync
            .iter()
            .filter(|(_, reason)| **reason == taken)
            .filter(|(id, _)| {
                target.path(id).is_some_and(|path| {
                    let is_dir = target.get(id).is_some_and(Node::is_dir);
                    matches!(cx.fs.stat(&path), Ok(None))
                        || matches!(self.way_at(cx, &path, is_dir), Way::Moves(..))
                })
            })
            .map(|(id, _)| *id)
            .collect();
        for id in freed {
            self.meta.cannot_sync.remove(&id);
        }
    }

    /// The next scan lists every directory the apply moved, with all below it; `before` is the
    /// disk as the plan knew it. A change the person made below one right before the move was
    /// reported under its old path, which leads nowhere by now: the scan did not find it, and
    /// the folder said it was in sync until the hourly full scan (fault simulation with an
    /// excluded directory, seed 1101).
    fn reread_moved(&mut self, before: &Tree) {
        let moved = self.local.iter().filter(|(id, node)| {
            node.is_dir()
                && before
                    .get(id)
                    .is_some_and(|old| old.location() != node.location())
        });
        let below: BTreeSet<ItemId> = moved.flat_map(|(id, _)| self.local.subtree(id)).collect();
        let paths: BTreeSet<Vec<String>> = below
            .iter()
            .filter(|id| self.local.get(id).is_some_and(Node::is_dir))
            .filter_map(|id| self.local.path(id))
            .collect();
        self.note_changes(paths);
    }

    /// Notes the generated directories among `dirs`, directories the apply just created, from
    /// the local tree and the disk. They are synced, so they keep syncing until the answer.
    ///
    /// Only a `node_modules` next to a `package.json` counts here: a `CACHEDIR.TAG` or a
    /// `pyvenv.cfg` that came from another device is no signal ([`Detection::finding`]).
    fn note_generated_arrivals(&mut self, dirs: &[ItemId]) {
        use crate::exclusions::{detect, Listing, PACKAGE_JSON};
        if dirs.is_empty() {
            return;
        }
        let mut dirs: Vec<(usize, ItemId)> = dirs
            .iter()
            .map(|id| (self.local.depth(id), *id))
            .filter(|(depth, _)| *depth > 0)
            .collect();
        // Top down, so nothing below a finding of this call is found as well.
        dirs.sort();
        for (_, id) in dirs {
            let Some(node) = self.local.get(&id).filter(|n| n.is_dir()) else {
                continue;
            };
            let known = &self.meta.exclusions;
            let quiet = Excluded::of(
                known
                    .kept
                    .iter()
                    .chain(known.open.iter().map(|f| &f.place))
                    .chain(known.excluded.iter().map(|e| &e.place)),
            );
            let mut at = Some((id, node));
            let mut below_known = false;
            while let Some((_, n)) = at {
                if quiet.matches(&n.parent, &n.name) {
                    below_known = true;
                    break;
                }
                at = (n.parent != ROOT)
                    .then(|| self.local.get(&n.parent).map(|p| (n.parent, p)))
                    .flatten();
            }
            if below_known {
                continue;
            }
            let holds_file = |parent: &ItemId, name: &str| {
                self.local.children(parent).any(|c| {
                    self.local
                        .get(c)
                        .is_some_and(|n| n.name == name && !n.is_dir())
                })
            };
            let listing = Listing {
                name: &node.name,
                parent_has_package_json: holds_file(&node.parent, PACKAGE_JSON),
                python_env: false,
                has_cachedir_tag: false,
            };
            let kind = detect(listing, || false);
            if let Some(kind) = kind {
                let place = Place {
                    parent: node.parent,
                    name: node.name.clone(),
                };
                self.meta.exclusions.note(place, kind, false);
            }
        }
    }

    // -- Person's actions -------------------------------------------------------------------

    /// Publishes `tree` as a normal commit on the current head: the restore of ADR 0001,
    /// section 5 ("a restore is a commit"). Local changes are merged in the next round.
    pub fn publish_tree(&mut self, cx: &mut Ctx<'_>, tree: Tree) -> Result<(), SyncError> {
        let change = UndoState::between(&self.remote, &tree);
        // What the person's own action removes is their decision: the incoming guard lets it
        // pass on this device (other devices ask).
        let dropped: Vec<ItemId> = self
            .remote
            .ids()
            .filter(|id| !tree.contains(id))
            .copied()
            .collect();
        let p = Plan {
            merged: tree,
            disk: self.local.clone(),
            rekeys: Vec::new(),
            copies: Vec::new(),
            dropped_local_moves: 0,
            publish: true,
            dropped_index_versions: Vec::new(),
            local_deletes: Vec::new(),
            skip: BTreeSet::new(),
            profile_held: BTreeSet::new(),
        };
        // A person's publish asks the server afresh, as a new round does.
        self.round_seq = self.round_seq.wrapping_add(1);
        match self.publish(cx, &p, &mut None) {
            Ok(()) => {
                self.last_action = Some(change);
                if !dropped.is_empty() {
                    self.meta.incoming_approved.extend(dropped);
                    self.save(cx.store)?;
                }
                // A restore replaced a head beyond the limits (M3): the folder syncs again.
                if self.meta.state == FolderState::Stopped(StopReason::TreeLimit) {
                    self.meta.state = FolderState::Active;
                    self.request_full_scan();
                    self.save(cx.store)?;
                }
                Ok(())
            }
            Err(PublishFailure::HeadMoved) => Err(SyncError::Net(NetError::Server(
                hangar_drive_protocol::api::ErrorBody::new(ErrorCode::HeadMoved),
            ))),
            Err(PublishFailure::LocalChanged) => Err(SyncError::Invalid("the disk changed")),
            // A person's action runs outside a round, without a budget, so it never yields.
            Err(PublishFailure::Yielded) => Err(SyncError::Invalid("the upload was cut off")),
            // Not gated either.
            Err(PublishFailure::Held) => Err(SyncError::Invalid("the commit was held")),
            Err(PublishFailure::Error(e)) => Err(e),
        }
    }

    /// Removes the `.git` entries devices of version 0.1.0 put on the server: the server's tree
    /// without them, as a normal commit ([`crate::old_git`]). It has no undo: an undo carries
    /// the server's ignored entries over ([`carry_ignored`]), so it could not bring them back,
    /// and its change must not ride along on the undo of a later restore that takes the last
    /// action without a commit of its own.
    pub fn remove_old_git(&mut self, cx: &mut Ctx<'_>) -> Result<(), SyncError> {
        let tree = crate::old_git::without_old_git(&self.remote);
        self.publish_tree(cx, tree)?;
        self.last_action = None;
        Ok(())
    }

    /// A person's action on the history (a restore): `tree` with the ignored entries of the
    /// server's tree carried over in place of its own (`crate::ignored`), published as a
    /// normal commit.
    fn publish_action(&mut self, cx: &mut Ctx<'_>, tree: Tree) -> Result<(), SyncError> {
        let tree = carry_ignored(&tree, &self.remote, &self.excluded());
        self.publish_tree(cx, tree)
    }

    /// The tree of a commit of the timeline, without the entries this device ignores (a `.git`
    /// an older device synced): the history never shows them, and no restore brings an old
    /// version of them back.
    pub fn tree_at(&self, cx: &mut Ctx<'_>, commit: &CommitId) -> Result<Tree, SyncError> {
        let root = self
            .meta
            .timeline
            .iter()
            .find(|t| t.commit == *commit)
            .map(|t| t.root)
            .ok_or(SyncError::Invalid("unknown timeline entry"))?;
        let reader = cx.account.folder_reader(&self.folder)?;
        Ok(without_ignored(
            &codec::decode(&root, &reader, cx.store, cx.server)?,
            &self.excluded(),
        ))
    }

    /// Restores the whole folder to `commit` (pull first, then a commit with the old tree).
    pub fn restore_folder(&mut self, cx: &mut Ctx<'_>, commit: &CommitId) -> Result<(), SyncError> {
        self.pull(cx)?;
        let old = self.tree_at(cx, commit)?;
        self.publish_action(cx, old)
    }

    /// Restores one item of `commit` (a file or a directory with everything below it) into the
    /// current tree (ADR 0001, section 5, "Item IDs"); returns the name it got.
    pub fn restore_item(
        &mut self,
        cx: &mut Ctx<'_>,
        commit: &CommitId,
        item: &ItemId,
    ) -> Result<String, SyncError> {
        self.pull(cx)?;
        let old = self.tree_at(cx, commit)?;
        let date = date_label(cx.clock.now_ms(), cx.settings.tz_offset_minutes);
        let mut ids = EntropyIds::new(cx.entropy);
        let (tree, name) = graft(
            &self.remote,
            &old,
            item,
            &cx.settings.words,
            &date,
            &mut ids,
        )?;
        ids.check()?;
        self.publish_action(cx, tree)?;
        Ok(name)
    }

    /// Restores several items of `commit` that are gone from the current tree, in one commit
    /// (an incoming delete undone from the activity list, UX 8.1); an item that is back already
    /// is left as it is, so a newer version is never replaced. Returns the files that came back.
    pub fn restore_items(
        &mut self,
        cx: &mut Ctx<'_>,
        commit: &CommitId,
        items: &[ItemId],
    ) -> Result<u64, SyncError> {
        self.pull(cx)?;
        let old = self.tree_at(cx, commit)?;
        let date = date_label(cx.clock.now_ms(), cx.settings.tz_offset_minutes);
        let mut tree = self.remote.clone();
        for item in items {
            if tree.contains(item) || !old.contains(item) {
                continue;
            }
            let mut ids = EntropyIds::new(cx.entropy);
            tree = graft(&tree, &old, item, &cx.settings.words, &date, &mut ids)?.0;
            ids.check()?;
        }
        let back = tree
            .iter()
            .filter(|(id, n)| !n.is_dir() && !self.remote.contains(id))
            .count() as u64;
        if back > 0 {
            self.publish_action(cx, tree)?;
        }
        Ok(back)
    }

    /// What the last commit of a person's action changed, for its undo token; taken once.
    pub fn take_last_action(&mut self) -> Option<UndoState> {
        self.last_action.take()
    }

    /// Undoes a person's action (`undo`): local changes go out first (a "keep this" lives on
    /// the disk until its round), then a new commit puts the items `undo` names back in their
    /// state before the action. Nothing of the history is removed.
    pub fn revert(&mut self, cx: &mut Ctx<'_>, undo: &UndoState) -> Result<(), SyncError> {
        // A whole round: the undo must come after every local change, so no budget cuts it.
        // The person's undo is not held by the interval or the allowance.
        let report = self.round_with(cx, None, false)?;
        if report.offline {
            return Err(SyncError::Net(NetError::Unreachable));
        }
        let tree = carry_ignored(
            &undo.apply_to(&self.remote)?,
            &self.remote,
            &self.excluded(),
        );
        if tree == self.remote {
            return Ok(());
        }
        // The state it puts back was the remote tree's, so a commit named its contents; noted
        // here as well for an index without the notes ([`Store::mark_committed`]).
        for content in undo.contents() {
            if !cx.store.is_committed(&self.folder, &content)? {
                cx.store.mark_committed(&self.folder, &content)?;
            }
        }
        self.publish_tree(cx, tree)?;
        // The undo itself is not undone again.
        self.last_action = None;
        Ok(())
    }

    /// "Download again" for a folder whose place went missing (UX 8.2): this device forgets
    /// what it held on disk, so the next round fills the empty place from the server's tree.
    /// The verified chain, its marks and the history stay, so the folder keeps its protection
    /// against an older state and its versions (ADR 0001, section 4).
    pub fn forget_disk(&mut self, store: &mut dyn Store) -> Result<(), SyncError> {
        // Files that looked encrypted wait for their window or the person's decision; with the
        // base forgotten they would meet the server's versions as a join, so the person decides
        // first (ADR 0001, amendment "suspicious local changes"). The record itself is kept.
        if !self.meta.suspicious.is_empty() {
            return Err(SyncError::Invalid(
                "files that look encrypted wait for a decision",
            ));
        }
        self.drop_pending_work();
        let synced: Vec<ItemId> = self.synced.ids().copied().collect();
        for id in synced {
            self.synced.remove(&id);
        }
        let local: Vec<ItemId> = self.local.ids().copied().collect();
        for id in local {
            self.local.remove(&id);
        }
        for id in std::mem::take(&mut self.file_ids).into_keys() {
            self.file_ids_dirty.insert(id, None);
        }
        self.meta.sync_base = None;
        self.meta.deleted_seen.clear();
        self.meta.held.clear();
        self.meta.restore.clear();
        self.meta.approved.clear();
        self.meta.recent_deletes.clear();
        self.meta.incoming_held.clear();
        self.meta.incoming_devices.clear();
        self.meta.incoming_approved.clear();
        self.meta.recent_incoming.clear();
        self.meta.long_deletes.clear();
        self.meta.file_minimums.clear();
        self.meta.fresh_files.clear();
        self.meta.backoff.clear();
        self.meta.not_synced.clear();
        self.occupied.clear();
        self.occupied_edition = self.occupied_edition.wrapping_add(1);
        // Rekeys of a publish in flight name items of the disk it forgets.
        self.meta.in_flight.clear();
        if self.meta.state == FolderState::Stopped(StopReason::MarkerMissing) {
            self.meta.state = FolderState::Active;
        }
        self.scan_scope = ScanScope::Full;
        self.save(store)
    }

    /// Syncs again a folder that stopped because it was retired, once it is in the account's
    /// folder list again (another device brought it back); returns whether it was stopped so.
    pub fn clear_retired(&mut self, store: &mut dyn Store) -> Result<bool, SyncError> {
        if self.meta.state != FolderState::Stopped(StopReason::Retired) {
            return Ok(false);
        }
        self.meta.state = FolderState::Active;
        self.request_full_scan();
        self.save(store)?;
        Ok(true)
    }

    /// The re-anchor after "the server shows an older state", once the person confirmed
    /// (ADR 0001, section 4). The base is the newest commit of the server's chain that this
    /// device verified; the merge of base, server head and local tree is published as the
    /// re-anchor commit. Only a folder stopped for [`StopReason::OlderState`] re-anchors.
    pub fn reanchor(&mut self, cx: &mut Ctx<'_>) -> Result<ReanchorOutcome, SyncError> {
        if self.meta.state != FolderState::Stopped(StopReason::OlderState) {
            return Err(SyncError::Invalid(
                "the folder does not wait for a re-anchor",
            ));
        }
        // The person confirmed this against the disk as it is now: a scan kept from before
        // would merge what it read then.
        self.drop_pending_work();
        let folder = self.folder;
        let (delta, _) =
            crate::paging::collect_delta(0, |cursor| cx.server.commits(&folder, cursor))?;
        let newest = cx
            .account
            .newest_generation(&self.folder)
            .ok_or(SyncError::NotSetUp("no key ring for the folder"))?;
        let base = self
            .view
            .reanchor_base(cx.account.state(), newest, &delta)?;
        let head_commit = base
            .segment
            .last()
            .cloned()
            .or_else(|| {
                delta
                    .iter()
                    .rev()
                    .filter(|d| d.role == hangar_drive_protocol::api::CommitRole::Head)
                    .find_map(|d| SignedCommit::decode(d.commit.as_bytes()).ok())
                    .filter(|c| c.id == base.head.commit)
            })
            .ok_or(SyncError::Invalid("no server head"))?;
        let reader = cx.account.folder_reader(&self.folder)?;
        let remote = codec::decode(&head_commit.commit.root, &reader, cx.store, cx.server)?;
        let base_tree = match &base.base {
            Some(entry) => self
                .meta
                .timeline
                .iter()
                .find(|t| t.commit == entry.commit)
                .and_then(|t| codec::decode(&t.root, &reader, cx.store, cx.server).ok())
                .unwrap_or_default(),
            None => Tree::new(),
        };
        self.meta.state = FolderState::Active;
        let scanned = self.scan(cx);
        // Only what a whole scan read is merged. A stop the scan made (the folder grew too
        // large) stays; anything else leaves the folder waiting for the person as before.
        if !matches!(scanned, Ok(ScanEnd::Done)) || self.meta.state != FolderState::Active {
            if self.meta.state == FolderState::Active {
                self.meta.state = FolderState::Stopped(StopReason::OlderState);
            }
            self.drop_pending_work();
            self.save(cx.store)?;
            return Err(match scanned {
                Err(e) => e,
                Ok(_) => SyncError::Invalid("the scan for the re-anchor did not end"),
            });
        }
        let now = cx.clock.now_ms();
        // The person confirmed the re-anchor, not what ransomware may have written meanwhile:
        // the guard of every round runs before anything goes out (ADR 0001, amendment
        // "suspicious local changes"). From the threshold the folder stops for the decision
        // instead; once it is made, the next round finds the older state again and asks again.
        if self.guard_suspicious(now) {
            self.save(cx.store)?;
            return Ok(ReanchorOutcome::StoppedSuspicious);
        }
        let published = self.publish_reanchor(cx, newest, &base, &remote, base_tree);
        // A re-anchor that failed after the scan (the server, the upload, the disk changed)
        // published nothing: the folder waits for the person again, as after a failed scan, and
        // never syncs on against the older state.
        if published.is_err() && self.meta.state == FolderState::Active {
            self.meta.state = FolderState::Stopped(StopReason::OlderState);
            self.save(cx.store)?;
        }
        published
    }

    /// The re-anchor after its scan and the guard: merges, uploads and publishes the re-anchor
    /// commit on `base`, then makes `base_tree` the synced tree. Changes nothing of the folder's
    /// stored state before the commit landed but the guard's windows.
    fn publish_reanchor(
        &mut self,
        cx: &mut Ctx<'_>,
        newest: Generation,
        base: &hangar_drive_crypto::commit::ReanchorBase,
        remote: &Tree,
        base_tree: Tree,
    ) -> Result<ReanchorOutcome, SyncError> {
        let now = cx.clock.now_ms();
        // Below it, everything every round's plan holds back stays out of the re-anchor commit
        // as well (acceptance review N1): the files that look encrypted are taken as the base
        // has them, and the items to restore ("get the server's state back" put their versions
        // in the recycle bin), the held and the delayed deletes and the deletes of the originals
        // the encrypted copies were made from are taken as present. None of them goes out as a
        // delete, and the rounds after it bring the items to restore back.
        let mut suspended: BTreeSet<ItemId> = self.meta.suspicious.keys().copied().collect();
        // What is too large for the folder's profile stays out as in every round's plan.
        suspended.extend(crate::planner::profile_holds(
            &self.local,
            &base_tree,
            &self.excluded(),
        ));
        suspended.extend(self.occupied.iter().copied());
        let mut present: BTreeSet<ItemId> = self
            .meta
            .deleted_seen
            .iter()
            .filter(|(_, seen)| now - **seen < cx.settings.delete_delay_ms)
            .map(|(id, _)| *id)
            .chain(self.meta.held.iter().copied())
            .chain(self.meta.restore.iter().copied())
            .collect();
        if !suspended.is_empty() {
            present.extend(self.suspicious_originals());
        }
        let files = self.files_before(now);
        let mut newly_held = Vec::new();
        let (mut merged, local) = loop {
            let (merged, local) =
                self.reanchor_merge(cx, &base_tree, remote, &present, &suspended)?;
            // The mass delete guard of every round: the deletes the re-anchor would publish meet
            // it as well, together with what this device propagated within its windows, and the
            // ones it holds wait for the person's decision, once the re-anchor went out.
            let deletes = reanchor_deletes(&base_tree, remote, &local, &merged.tree);
            match self.mass_delete_holds(cx, files, &deletes) {
                Some(held) => {
                    present.extend(held.iter().copied());
                    newly_held.extend(held);
                }
                None => break (merged, local),
            }
        };
        // The local tree that follows is the disk as it is: the held files stay there as they
        // are, for the person's decision, and what was put back only for the merge is not
        // there (the next round downloads the items to restore).
        let (_, put_back) =
            crate::planner::hold_back(&self.local, &base_tree, &present, &suspended);
        crate::planner::keep_held_on_disk(
            &mut merged.local,
            &self.local,
            &put_back,
            &suspended,
            &merged.rekeys,
        );
        remove_ignored(&mut merged.local, &self.excluded());
        let local_deletes = reanchor_deletes(&base_tree, remote, &local, &merged.tree);
        let crypto = cx
            .account
            .folder_crypto(&self.folder, Some(base.head.generation))?;
        // Every node sealed again: the server that showed the older state may lack objects the
        // store lists as uploaded, and the full delta below asks for all of them.
        let encoded = codec::encode_fresh(&merged.tree, &crypto, cx.store, cx.entropy)?;
        let all = encoded.reachable.clone();
        match self.upload(cx, &crypto, &encoded, &all, &merged.local) {
            Ok(()) => {}
            Err(PublishFailure::Error(e)) => return Err(e),
            Err(_) => return Err(SyncError::Invalid("the disk changed")),
        }
        codec::remember_uploaded(&encoded, &self.folder, cx.store)?;
        // A full delta: the server's live set may be anything after the older state, and the
        // full set replaces it (ADR 0001, amendment "reference deltas bound to the tree").
        let (delta, digest) = full_delta(&all, cx.settings.max_delta_ids)
            .ok_or(SyncError::Invalid("too many objects for one commit"))?;
        let content = self.content(cx, &crypto, encoded.root, digest)?;
        let commit = Commit::reanchor(*cx.account.id(), self.folder, &base.head, content);
        let signed = cx.account.sign(commit)?;
        let request = CommitRequest {
            expected_head: Some(base.head.commit),
            head: CommitUpload {
                commit: Blob(signed.wire.clone()),
                delta,
            },
            side: None,
        };
        let response = cx.server.commit(&self.folder, &request)?;
        self.meta.full_next = false;
        // The deletes that went out count for the guard's windows, as those of a round do;
        // counted against the synced tree before it is replaced.
        self.note_deletes(now, &local_deletes);
        self.meta.held.extend(newly_held);
        self.view = self.view.apply_reanchor(
            cx.account.state(),
            newest,
            base,
            &signed,
            response.sequence,
        )?;
        // The synced tree is the base now; the next round brings disk and server together.
        let old: Vec<ItemId> = self.synced.ids().copied().collect();
        for id in old {
            self.synced.remove(&id);
        }
        for (id, node) in base_tree.iter() {
            self.synced.insert(*id, node.clone());
        }
        self.local = merged.local;
        self.set_remote(merged.tree);
        self.meta.remote_root = Some(encoded.root);
        self.meta.frontier_wire = Some(Blob(signed.wire.clone()));
        self.meta.sync_base = None;
        // The re-anchor replaced the synced tree: rekeys of a publish in flight against the
        // older state no longer fit it.
        self.meta.in_flight.clear();
        self.meta.timeline.push(TimelineRec {
            commit: signed.id,
            sequence: response.sequence,
            device: signed.commit.device,
            seen_at_ms: cx.clock.now_ms(),
            reanchor: true,
            side: false,
            root: signed.commit.root,
            dropped_files: None,
            files_before: None,
        });
        self.save(cx.store)?;
        Ok(ReanchorOutcome::Reanchored)
    }

    /// The merge of a re-anchor: `base`, the server's head `remote` and the local tree with
    /// what the round holds back ([`crate::planner::hold_back`]). Returns the merge and its
    /// local input.
    fn reanchor_merge(
        &self,
        cx: &mut Ctx<'_>,
        base: &Tree,
        remote: &Tree,
        present: &BTreeSet<ItemId>,
        suspended: &BTreeSet<ItemId>,
    ) -> Result<(crate::merge::MergeOutcome, Tree), SyncError> {
        let (held, _) = crate::planner::hold_back(&self.local, base, present, suspended);
        let date = date_label(cx.clock.now_ms(), cx.settings.tz_offset_minutes);
        let device_name = cx.account.device_name().to_owned();
        let labels = MergeLabels {
            words: &cx.settings.words,
            device: &device_name,
            date: &date,
        };
        let mut ids = EntropyIds::new(cx.entropy);
        // As in every round, the ignored entries of the base are present and unchanged, so the
        // re-anchor never publishes their absence from the scan as a delete (`crate::ignored`).
        let local = with_ignored_of(&held, base, &self.excluded());
        let merged =
            crate::merge::merge3_with(base, remote, &local, &labels, self.profile, &mut ids);
        ids.check()?;
        Ok((merged, local))
    }

    /// Writes the barrier commit after a removal (ADR 0001, section 4; N1): the same tree on
    /// the verified head, naming the new log head and generation. `verified_head` is the head
    /// the caller verified with the removal permit.
    pub fn write_barrier(
        &mut self,
        cx: &mut Ctx<'_>,
        head: &SignedCommit,
        sequence: u64,
        view: FolderView,
        taken: Option<Vec<TimelineRec>>,
    ) -> Result<(), SyncError> {
        let chain_generation = Some(head.commit.generation);
        // The barrier keeps the server's tree and adds nothing of the disk, so a folder its
        // profile holds gets it as well: the removal must reach every folder.
        let crypto = cx
            .account
            .folder_crypto_any_profile(&self.folder, chain_generation)?;
        // A full delta of the tree when it fits one commit: the removed device may have
        // broken the server's live set, and the barrier resets it to the tree it keeps (ADR
        // 0001, amendment "reference deltas bound to the tree"). If the tree cannot be read or
        // the server lacks some of its objects, the barrier keeps the empty diff and this
        // device's next publish carries the full delta, with the objects uploaded again.
        let full = match readable_set(&head.commit.root, &crypto, cx, &mut BTreeMap::new())? {
            Readable::Set(reach) => full_delta(&reach.all, cx.settings.max_delta_ids),
            Readable::Gone | Readable::Limit => None,
        };
        let mut attempts = Vec::new();
        attempts.extend(full);
        attempts.push((
            ReferenceDelta::default(),
            DeltaDigest::diff(&BTreeSet::new(), &BTreeSet::new()),
        ));
        let mut accepted_response = None;
        let mut signed_barrier = None;
        let mut last_error = None;
        for (delta, digest) in attempts {
            let counter = cx.account.next_counter(cx.store)?;
            let commit = Commit::barrier(
                head,
                sequence,
                crypto.writable_generation(),
                *cx.account.device(),
                cx.account.log_head()?,
                counter,
                digest,
            );
            let signed = cx.account.sign(commit)?;
            let request = CommitRequest {
                expected_head: Some(head.id),
                head: CommitUpload {
                    commit: Blob(signed.wire.clone()),
                    delta,
                },
                side: None,
            };
            match cx.server.commit(&self.folder, &request) {
                Ok(r) => {
                    self.meta.full_next = !digest.full;
                    accepted_response = Some(r);
                    signed_barrier = Some(signed);
                    break;
                }
                // The removal must finish even when the full delta cannot pass now: objects
                // the server lacks, a live set it does not fit, or bytes it would make live
                // again beyond the quota or a budget (MEDIUM 2 of the follow-up review). The
                // empty diff goes out, and the repair follows once it can.
                Err(e)
                    if digest.full
                        && matches!(
                            e.code(),
                            Some(
                                ErrorCode::MissingObjects
                                    | ErrorCode::DeltaMismatch
                                    | ErrorCode::BudgetExceeded
                                    | ErrorCode::QuotaExceeded
                            )
                        ) =>
                {
                    last_error = Some(e);
                }
                Err(e) => return Err(e.into()),
            }
        }
        let (Some(response), Some(signed)) = (accepted_response, signed_barrier) else {
            return Err(last_error.map_or(SyncError::Invalid("no barrier sent"), Into::into));
        };
        let newest = cx
            .account
            .newest_generation(&self.folder)
            .ok_or(SyncError::NotSetUp("no key ring for the folder"))?;
        let accepted =
            view.accept_published(cx.account.state(), newest, &signed, None, response.sequence)?;
        // The barrier's tree is the verified head's tree.
        let reader = cx.account.folder_reader(&self.folder)?;
        let tree = codec::decode(&head.commit.root, &reader, cx.store, cx.server)?;
        self.view = accepted;
        self.set_remote(tree);
        self.meta.remote_root = Some(head.commit.root);
        self.meta.frontier_wire = Some(Blob(signed.wire.clone()));
        if let Some(records) = taken {
            // The heads the barrier covers, so "Undo a device" finds them (N2).
            self.meta.timeline.extend(records);
        }
        self.meta.timeline.push(TimelineRec {
            commit: signed.id,
            sequence: response.sequence,
            device: signed.commit.device,
            seen_at_ms: cx.clock.now_ms(),
            reanchor: false,
            side: false,
            root: signed.commit.root,
            dropped_files: None,
            files_before: None,
        });
        if self.meta.full_next {
            // The barrier kept the empty diff: repair at once where it can (objects the server
            // lacks are uploaded now); otherwise the flag stays and the next round tries again,
            // so a failure here never fails the removal.
            let _ = self.repair(cx);
        }
        self.save(cx.store)
    }

    /// The frontier's signed commit, if it is stored.
    pub fn frontier_commit(&self) -> Option<SignedCommit> {
        self.meta
            .frontier_wire
            .as_ref()
            .and_then(|w| SignedCommit::decode(w.as_bytes()).ok())
    }

    /// Takes a pulled delta, checked with every rule, as the new verified state (the removal
    /// job after its barrier check).
    pub(crate) fn take_outcome(
        &mut self,
        cx: &mut Ctx<'_>,
        pulled: Pulled,
    ) -> Result<(), SyncError> {
        self.meta.timeline.extend(pulled.timeline);
        self.meta.full_next |= pulled.unchecked;
        if let Some(head) = &pulled.last_head {
            let reader = cx.account.folder_reader(&self.folder)?;
            let tree = codec::decode(&head.commit.root, &reader, cx.store, cx.server)?;
            self.set_remote(tree);
            self.meta.remote_root = Some(head.commit.root);
            self.meta.frontier_wire = Some(Blob(head.wire.clone()));
        }
        self.view = pulled.view;
        self.save(cx.store)
    }

    /// "Keep both" (ADR 0001, section 3): the copy's entry is written without its conflict
    /// link; the next round publishes it, and a dropped link wins against a kept one.
    pub fn drop_conflict_link(
        &mut self,
        item: &ItemId,
        store: &mut dyn Store,
    ) -> Result<bool, SyncError> {
        let dropped = self.unlink_conflict(item);
        if dropped {
            self.save(store)?;
        }
        Ok(dropped)
    }

    /// [`Self::drop_conflict_link`] without the save, for many copies at once.
    pub(crate) fn unlink_conflict(&mut self, item: &ItemId) -> bool {
        let Some(mut node) = self.local.get(item).cloned() else {
            return false;
        };
        if node.conflict_of.is_none() {
            return false;
        }
        node.conflict_of = None;
        self.local.insert(*item, node);
        true
    }

    /// The file ID the last scan knows for `item`.
    pub(crate) fn file_id(&self, item: &ItemId) -> Option<u128> {
        self.file_ids.get(item).copied()
    }

    /// Takes the deletes of conflict copies the person just decided as approved: they pass the
    /// mass delete guard, which would otherwise ask a second time about the same files. Never
    /// for copies nobody was asked about. Saves the folder.
    pub(crate) fn approve_settled(
        &mut self,
        copies: impl IntoIterator<Item = ItemId>,
        store: &mut dyn Store,
    ) -> Result<(), SyncError> {
        self.meta.approved.extend(copies);
        self.request_full_scan();
        self.save(store)
    }

    /// Items marked "cannot sync on this device".
    pub fn cannot_sync(&self) -> &BTreeMap<ItemId, String> {
        &self.meta.cannot_sync
    }

    /// The items marked "cannot sync" that no rule covers: not the folder's ignore file, not the
    /// global list, not an excluded place, not the built-in list. What a rule covers is not
    /// synced here whatever its name is, so it is nobody's question. Only the marked items and
    /// their ancestors are looked at (review B3), never the whole tree.
    pub fn unlisted_cannot_sync(&self) -> Vec<ItemId> {
        if self.meta.cannot_sync.is_empty() {
            return Vec::new();
        }
        let rule = self.excluded().paths_in(&self.remote);
        self.meta
            .cannot_sync
            .keys()
            .filter(|id| {
                let (Some(node), Some(path)) = (self.remote.get(id), self.remote.path(id)) else {
                    return true;
                };
                !(rule.covers_entry(&path, node.is_dir())
                    || hangar_drive_protocol::name::is_ignored_path(&path))
            })
            .copied()
            .collect()
    }

    /// Marks `item` "cannot sync", as a refused name does in a round; for tests, which have no
    /// file system that refuses a name.
    #[cfg(any(test, feature = "test-support"))]
    pub fn mark_cannot_sync(&mut self, item: ItemId, reason: &str) {
        self.meta.cannot_sync.insert(item, reason.to_owned());
    }

    /// Forgets a "cannot sync" mark after the person renamed or ignored the item.
    pub fn clear_cannot_sync(
        &mut self,
        item: &ItemId,
        store: &mut dyn Store,
    ) -> Result<(), SyncError> {
        self.meta.cannot_sync.remove(item);
        self.save(store)
    }

    // -- Generated directories --------------------------------------------------------------

    /// What this device leaves out now ([`crate::exclusions`]): every exclusion, every finding
    /// held for its answer, and what the folder's ignore file matches ([`crate::ignore_file`]).
    pub fn excluded(&self) -> Excluded {
        self.excluded_with(&self.meta.exclusions)
    }

    fn excluded_with(&self, exclusions: &Exclusions) -> Excluded {
        exclusions
            .rule()
            .with_file(self.ignore.rules())
            .with_profile(self.profile)
    }

    /// The folder's profile ([`Account::folder_profile`]).
    pub fn profile(&self) -> FolderProfile {
        self.profile
    }

    /// This folder's exclusions, open findings and answers.
    pub fn exclusions(&self) -> &Exclusions {
        &self.meta.exclusions
    }

    /// Where a place is on this device, for display: as the local tree has its parent, else
    /// the synced tree.
    pub fn place_path(&self, place: &Place) -> Option<Vec<String>> {
        place
            .path_in(&self.local)
            .or_else(|| place.path_in(&self.synced))
    }

    /// The person's answer to the open findings `keys` ([`Place::key`]): exclude them on this
    /// device or keep syncing them. Returns how many were answered; a key that names no open
    /// finding answers nothing, so the window can never exclude a directory the scan did not
    /// find. An excluded directory the folder synced already leaves the local tree and the
    /// file IDs at once: from now on the base's version of it is carried over unchanged, which
    /// deletes nothing on any device. A held one the person keeps is read by the next scan.
    pub fn answer_generated(
        &mut self,
        keys: &[String],
        exclude: bool,
        now_ms: i64,
        store: &mut dyn Store,
    ) -> Result<crate::api::GeneratedAnswer, SyncError> {
        let Ok(answered) = self.meta.exclusions.answer(keys, exclude, now_ms) else {
            return Ok(crate::api::GeneratedAnswer::Full);
        };
        if exclude {
            self.drop_excluded_from_local();
        } else {
            let paths: Vec<Vec<String>> = answered
                .iter()
                .filter(|f| f.held)
                .filter_map(|f| self.place_path(&f.place))
                .collect();
            self.note_changes(paths);
        }
        self.save(store)?;
        Ok(crate::api::GeneratedAnswer::Done {
            count: answered.len() as u64,
        })
    }

    /// Syncs an excluded directory again ("sync again"); `false` when `key` names no exclusion.
    /// The base forgets the server's items below it, so the next merge meets them and the
    /// disk's entries as new on both sides, the way a join does: equal files are taken once,
    /// directories are merged by name, and a file that differs is kept as a conflict copy.
    /// Nothing on this disk or on the server is deleted for it, whether the disk still holds
    /// the directory or not; what the disk lacks comes down.
    pub fn include_excluded(
        &mut self,
        key: &str,
        store: &mut dyn Store,
    ) -> Result<bool, SyncError> {
        let Some(gone) = self.meta.exclusions.include(key) else {
            return Ok(false);
        };
        let place = Excluded::of([&gone.place]);
        for id in crate::exclusions::excluded_items(&self.synced, &place) {
            self.synced.remove(&id);
            self.meta.deleted_seen.remove(&id);
        }
        if let Some(path) = self.place_path(&gone.place) {
            self.note_changes([path]);
        }
        self.save(store)?;
        Ok(true)
    }

    /// How the regular files below a place on this disk are counted for the person's list,
    /// before deciding ([`crate::exclusions::FileCountJob`]). A directory the local tree holds (a
    /// finding that synced already) is counted from the tree at once, at most
    /// [`crate::exclusions::COUNT_LIMIT`], without the disk; one that waits is listed on the disk
    /// from its path ([`crate::exclusions::count_files`]), off the engine thread. No count is
    /// kept: each listing counts anew, so it never shows an old number after a change below the
    /// directory (security re-check N-new-4).
    pub fn count_step(&self, place: &Place) -> CountStep {
        let in_tree = place
            .path_in(&self.local)
            .and_then(|p| self.local.lookup_exact(&p));
        if let Some(id) = in_tree {
            use crate::exclusions::{count_tree_files, COUNT_BUDGET, COUNT_LIMIT};
            // Bounded, and nothing collected: up to 64 findings are counted on the engine
            // thread in one call (security review L1).
            return match count_tree_files(&self.local, &id, COUNT_LIMIT, COUNT_BUDGET) {
                Some(count) => CountStep::Known(count),
                None => CountStep::Unknown,
            };
        }
        match self.place_path(place) {
            Some(path) => CountStep::Walk(path),
            None => CountStep::Unknown,
        }
    }

    /// What syncing an exclusion again ([`Self::include_excluded`]) may keep twice: the server's
    /// entries below it whose path this disk holds as well, a file on either side (security
    /// re-check N-new-2: not only a file of another size, since equal sizes and times say
    /// nothing about the content, and a file against a directory is a change of type). Where
    /// they differ, the merge keeps both. Equal ones are taken once, so the number is an upper
    /// bound of the copies. `None` when `key` names no exclusion.
    pub fn include_conflicts(&self, fs: &dyn FileSystem, key: &str) -> Option<u64> {
        let exclusion = self
            .meta
            .exclusions
            .excluded
            .iter()
            .find(|e| e.place.is(key))?;
        let place = Excluded::of([&exclusion.place]);
        let both = crate::exclusions::excluded_items(&self.remote, &place)
            .into_iter()
            .filter_map(|id| {
                let node = self.remote.get(&id)?;
                let path = self.remote.path(&id)?;
                let stat = fs.stat(&path).ok().flatten()?;
                let disk_dir = stat.kind == EntryType::Directory;
                (!node.is_dir() || !disk_dir).then_some(())
            })
            .count();
        Some(both as u64)
    }

    /// After a pull: an open finding by a `CACHEDIR.TAG` or a `pyvenv.cfg` whose directory and
    /// signal file the server's tree holds as well came through the sync, not from this disk. The
    /// scan of an index made anew runs before its first pull and could not tell (security
    /// re-check N-new-3): such a finding is dropped, and one held for its answer is read by the
    /// next scan as an ordinary directory.
    ///
    /// Only while the index is new ([`FolderMeta::fresh_index`]), and for a held finding only
    /// then: afterwards a directory the person made here keeps waiting for the answer whatever
    /// another device uploads at its path. Freeing it then let a hostile device's `pyvenv.cfg`
    /// and a `.pth` file take over a local environment, and silently merged two devices' own
    /// environments (security re-check M-new-2).
    fn recheck_findings_against_remote(&mut self, fs: &dyn FileSystem) {
        use crate::exclusions::{GeneratedKind, CACHEDIR_TAG, PYVENV_CFG};
        if !self.meta.fresh_index || self.meta.exclusions.open.is_empty() || self.remote.is_empty()
        {
            return;
        }
        let remote_index = NameIndex::new(&self.remote);
        let local_index = NameIndex::new(&self.local);
        let mut dropped = Vec::new();
        for f in &self.meta.exclusions.open {
            let signal = match f.kind {
                GeneratedKind::NodeModules => continue,
                GeneratedKind::CacheTag => CACHEDIR_TAG,
                GeneratedKind::PythonEnv => PYVENV_CFG,
            };
            let Some(dir) = self.place_path(&f.place) else {
                continue;
            };
            let dir_known = remote_index
                .lookup_exact(&dir)
                .and_then(|id| self.remote.get(&id))
                .is_some_and(Node::is_dir);
            let mut path = dir.clone();
            path.push(signal.to_owned());
            if dir_known
                && signal_from_sync(
                    &self.local,
                    local_index.lookup_exact(&path),
                    &self.synced,
                    Some((&self.remote, remote_index.lookup_exact(&path))),
                    fs.stat(&path).ok().flatten(),
                    fs.mtime_tolerance_ms(),
                )
            {
                dropped.push((f.place.clone(), f.held, dir));
            }
        }
        for (place, held, dir) in dropped {
            // Kept, not only forgotten: the next scan, no longer of a new index, would find it
            // again before the synced tree holds it, and hold it once more.
            self.meta.exclusions.release(&place);
            if held {
                self.note_changes([dir]);
            }
        }
    }

    /// Takes everything the rule now leaves out off the local tree and its file IDs, as the
    /// load does for an index written before.
    fn drop_excluded_from_local(&mut self) {
        let rule = self.excluded();
        for id in crate::exclusions::excluded_items(&self.local, &rule) {
            self.local.remove(&id);
            if self.file_ids.remove(&id).is_some() {
                self.file_ids_dirty.insert(id, None);
            }
        }
    }
}

/// Whether `a` and `b` are the same file as it was: kind, size, modification time within
/// `tolerance` and file ID.
fn same_read(a: &Stat, b: &Stat, tolerance: i64) -> bool {
    a.kind == b.kind
        && a.size == b.size
        && (a.mtime_ms - b.mtime_ms).abs() <= tolerance
        && a.file_id == b.file_id
}

/// The content MACs and the item status of a notes folder (ADR 0003, section 8).
impl FolderSync {
    /// Takes `k_local` from the keychain for a notes folder, made there if it has none yet, and
    /// binds the index's MACs to it ([`crate::content_mac::MacKey::bind`]). Every other folder
    /// holds no key and computes no MAC. A keychain that fails leaves the folder without MACs
    /// (its notes answer `pending`) and is asked again at the next round.
    fn prepare_mac_key(&mut self, cx: &mut Ctx<'_>) {
        if self.profile != FolderProfile::HangarNote1 {
            self.mac_key = None;
            self.pending_macs.clear();
            self.mac_fill_due = None;
            return;
        }
        if self.mac_key.is_some() {
            return;
        }
        let Ok(key) = crate::content_mac::MacKey::load_or_create(cx.keychain, cx.entropy) else {
            return;
        };
        if key.bind(cx.store).is_ok() {
            self.mac_key = Some(key);
            self.mac_fill_due = Some(cx.clock.now_ms());
        }
    }

    /// `job` as this folder hashes it: in a notes folder with its key, the same read also
    /// hashes the plaintext for the content MAC.
    fn hash_job(&self, job: &HashJob) -> HashJob {
        let mut job = job.clone();
        job.plain_sha256 = self.mac_key.is_some();
        job
    }

    /// `k_local`, once a round of this notes folder took it from the keychain.
    pub fn mac_key(&self) -> Option<&crate::content_mac::MacKey> {
        self.mac_key.as_ref()
    }

    /// Stores the content MACs whose version became the synced one, and only while the file
    /// is still what was read or written: the local tree holds that content for the item and
    /// the disk shows the metadata of that read (a look at the entry, no read of its content).
    /// A MAC whose version no tree holds for its item any more goes; one whose version may
    /// still become the synced one waits. Best effort: a row that fails to land comes from the
    /// background pass.
    fn store_pending_macs(&mut self, fs: &dyn FileSystem, store: &mut dyn Store) {
        if self.pending_macs.is_empty() {
            return;
        }
        let tolerance = fs.mtime_tolerance_ms();
        let holds = |tree: &Tree, item: &ItemId, content: &ContentKey| {
            tree.get(item)
                .and_then(|n| n.kind.file())
                .is_some_and(|v| v.content == *content)
        };
        let mut rows = Vec::new();
        let mut done = Vec::new();
        for (item, pending) in &self.pending_macs {
            if holds(&self.synced, item, &pending.content) {
                // The change stamp as well: a write that keeps size, modification time and file
                // ID moves it (security review N3). A platform without stamps has `None` on
                // both sides.
                let unchanged = holds(&self.local, item, &pending.content)
                    && self.local.path(item).is_some_and(|path| {
                        fs.stat(&path)
                            .ok()
                            .flatten()
                            .is_some_and(|now| same_read(&now, &pending.stat, tolerance))
                            && fs.change_stamp(&path) == pending.change_stamp
                    });
                if unchanged {
                    rows.push((pending.content, pending.mac));
                }
                done.push(*item);
            } else if !holds(&self.local, item, &pending.content)
                && !holds(&self.remote, item, &pending.content)
            {
                done.push(*item);
            }
        }
        for item in done {
            self.pending_macs.remove(&item);
        }
        let _ = store.put_content_macs(&self.folder, &rows);
    }

    /// Whether the background pass of the content MACs is due ([`Self::fill_content_macs`]).
    pub fn mac_fill_due(&self, now_ms: i64) -> bool {
        self.mac_fill_due.is_some_and(|at| now_ms >= at)
    }

    /// The background pass of a notes folder: computes the content MACs that synced files lack
    /// (index entries from before the MACs, or a MAC that failed to land), reading at most
    /// [`MAC_FILL_FILES`] files or for [`MAC_FILL_MS`] per call, and comes back after
    /// [`MAC_FILL_PAUSE_MS`] while more are missing. Only a file the disk holds as the synced
    /// version is read (local and synced tree agree, the metadata matches the index), and its
    /// MAC is stored only when the same read gave the chunk IDs of the synced content, so a MAC
    /// always names the bytes of its content.
    pub fn fill_content_macs(&mut self, cx: &mut Ctx<'_>) {
        let now = cx.clock.now_ms();
        self.mac_fill_due = None;
        let Some(key) = self.mac_key.clone() else {
            return;
        };
        if self.profile != FolderProfile::HangarNote1 || self.meta.state != FolderState::Active {
            return;
        }
        let Ok(reader) = cx.account.folder_reader(&self.folder) else {
            return;
        };
        let synced_contents: BTreeSet<ContentKey> = self
            .synced
            .iter()
            .filter_map(|(_, n)| n.kind.file().map(|v| v.content))
            .collect();
        self.mac_tried.retain(|c| synced_contents.contains(c));
        let started = std::time::Instant::now();
        let mut candidates: Vec<(ItemId, FileVersion)> = Vec::new();
        let mut seen = BTreeSet::new();
        let mut more = false;
        for (id, node) in self.synced.iter() {
            let Some(version) = node.kind.file() else {
                continue;
            };
            if self.mac_tried.contains(&version.content)
                || seen.contains(&version.content)
                || self.local.get(id) != Some(node)
                || self.meta.cannot_sync.contains_key(id)
            {
                continue;
            }
            if !matches!(
                cx.store.content_mac(&self.folder, &version.content),
                Ok(None)
            ) {
                continue;
            }
            if candidates.len() >= MAC_FILL_FILES {
                more = true;
                break;
            }
            seen.insert(version.content);
            candidates.push((*id, *version));
        }
        let tolerance = cx.fs.mtime_tolerance_ms();
        let mut rows = Vec::new();
        for (index, (id, version)) in candidates.iter().enumerate() {
            if started.elapsed().as_millis() >= MAC_FILL_MS {
                more |= index < candidates.len();
                break;
            }
            match self.mac_from_disk(cx, &reader, &key, id, version, tolerance) {
                Some(mac) => rows.push((version.content, mac)),
                None => {
                    self.mac_tried.insert(version.content);
                }
            }
        }
        let _ = cx.store.put_content_macs(&self.folder, &rows);
        if more {
            self.mac_fill_due = Some(now.saturating_add(MAC_FILL_PAUSE_MS));
        }
    }

    /// The content MAC of the synced file `id` of `version`, read from the disk in one pass
    /// with its chunk IDs ([`Self::fill_content_macs`]); `None` when the disk does not hold
    /// exactly that version.
    fn mac_from_disk(
        &self,
        cx: &mut Ctx<'_>,
        reader: &FolderCrypto,
        key: &crate::content_mac::MacKey,
        id: &ItemId,
        version: &FileVersion,
        tolerance: i64,
    ) -> Option<[u8; 32]> {
        let path = self.local.path(id)?;
        let stat = cx.fs.stat(&path).ok()??;
        let expected = Stat {
            kind: EntryType::File,
            size: version.size,
            mtime_ms: version.mtime_ms,
            file_id: self.file_ids.get(id).copied().or(stat.file_id),
            executable: stat.executable,
        };
        if !same_read(&stat, &expected, tolerance) {
            return None;
        }
        let list = cx.store.chunk_list(&self.folder, &version.content).ok()??;
        let job = HashJob {
            path,
            generation: Generation(list.generation?),
            compare: None,
            pausable: false,
            resume: None,
            plain_sha256: true,
        };
        let hashed = hash_many(cx.fs, &[job], reader.all_keys(), 1, &|| false)
            .into_iter()
            .next()?
            .ok()?;
        if hashed.chunks != list.chunks || !same_read(&hashed.stat, &stat, tolerance) {
            return None;
        }
        key.mac(&hashed.plain_sha256?)
    }

    /// What this folder knows for the item status ([`crate::item_status`]), at `now_ms`.
    pub fn status_look(
        &self,
        fs: &dyn FileSystem,
        now_ms: i64,
    ) -> crate::item_status::FolderLook<'_> {
        crate::item_status::FolderLook {
            folder: self.folder,
            profile: self.profile,
            remote: &self.remote,
            synced: &self.synced,
            local: &self.local,
            file_ids: &self.file_ids,
            cannot_sync: &self.meta.cannot_sync,
            profile_held: &self.profile_held,
            excluded: self.excluded(),
            state: self.meta.state,
            attention: self
                .meta
                .held
                .iter()
                .chain(&self.meta.incoming_held)
                .chain(self.meta.suspicious.keys())
                .copied()
                .collect(),
            locked_scopes: self.locked_scopes(now_ms),
            tolerance_ms: fs.mtime_tolerance_ms(),
        }
    }

    /// The state of each of `items` ([`crate::item_status::items_status`]) on the root `fs`,
    /// with the folder's own `k_local` or else `key`.
    pub fn items_status(
        &self,
        fs: &dyn FileSystem,
        store: &dyn Store,
        key: Option<&crate::content_mac::MacKey>,
        conditions: crate::item_status::Conditions,
        now_ms: i64,
        items: &[crate::item_status::ItemQuery],
    ) -> Result<Vec<crate::item_status::ItemStatus>, crate::item_status::ItemStatusError> {
        crate::item_status::items_status(
            &self.status_look(fs, now_ms),
            fs,
            store,
            self.mac_key.as_ref().or(key),
            conditions,
            items,
        )
    }
}

/// Whether a refused pull may pass once the account is read again: a commit names a log head
/// or a generation this device does not know yet, or the device log changed under a stored
/// pull.
fn needs_refresh(e: &SyncError) -> bool {
    use hangar_drive_crypto::commit::{ChainError, CommitError};
    matches!(
        e,
        SyncError::Commit(CommitError::AheadOfLog { .. })
            | SyncError::Chain(ChainError::Commit(CommitError::AheadOfLog { .. }))
            | SyncError::Chain(ChainError::UnknownGeneration(_))
            | SyncError::Chain(ChainError::LogChanged)
    )
}

/// The rekeys of `p` as the index stores them ([`RekeyRec`]).
fn rekey_recs(p: &Plan) -> Vec<RekeyRec> {
    p.rekeys
        .iter()
        .map(|r| RekeyRec {
            from: r.from,
            to: r.to,
            merged: p.merged.contains(&r.to),
            disk: p.disk.get(&r.to).map(NodeRec::from),
        })
        .collect()
}

/// Those of a plan's `rekeys` an intermediate commit takes over with its `staged` items: their
/// own and those of the directories above them on the plan's `disk`. The synced tree names both
/// by the merged IDs from then on; a local tree that still had the old ones would read as a
/// delete of the one and a new item of the same name.
fn staged_rekeys(rekeys: Vec<RekeyRec>, staged: &[StagedRec], disk: &Tree) -> Vec<RekeyRec> {
    if rekeys.is_empty() {
        return rekeys;
    }
    let mut named = BTreeSet::new();
    for rec in staged {
        let mut at = rec.item;
        while at != ROOT && named.insert(at) {
            let Some(node) = disk.get(&at) else { break };
            at = node.parent;
        }
    }
    rekeys
        .into_iter()
        .filter(|r| named.contains(&r.to))
        .collect()
}

/// The sum of `records` within `window` before `now`; older records go.
fn window_sum(records: &mut Vec<(i64, u64)>, now: i64, window: i64) -> u64 {
    // A record from the future (the clock went back) counts until it is a window ahead.
    records.retain(|(at, _)| (now - at).abs() < window);
    records.iter().map(|(_, n)| *n).sum()
}

/// The IDs one commit's delta may list: the setting, at least 1 and at most
/// `hangar_drive_protocol::api::MAX_REFERENCE_DELTA_IDS`.
fn delta_limit(setting: usize) -> usize {
    setting.clamp(1, hangar_drive_protocol::api::MAX_REFERENCE_DELTA_IDS)
}

/// The diff from the reachable set `before` to `after`, if it fits `limit` IDs (ADR 0001,
/// amendment "reference deltas bound to the tree"). A diff is exact: every verifying device
/// recomputes it from the trees, so no ID may be left out, not even a dropped one.
pub fn diff_delta(
    before: &BTreeSet<ObjectId>,
    after: &BTreeSet<ObjectId>,
    limit: usize,
) -> Option<(ReferenceDelta, DeltaDigest)> {
    let added: Vec<ObjectId> = after.difference(before).copied().collect();
    let dropped: Vec<ObjectId> = before.difference(after).copied().collect();
    if added.len().saturating_add(dropped.len()) > delta_limit(limit) {
        return None;
    }
    let digest = DeltaDigest::of(false, &added, &dropped)?;
    Some((ReferenceDelta { added, dropped }, digest))
}

/// The full delta of the reachable set `all`, if it fits `limit` IDs.
pub fn full_delta(all: &BTreeSet<ObjectId>, limit: usize) -> Option<(ReferenceDelta, DeltaDigest)> {
    if all.len() > delta_limit(limit) {
        return None;
    }
    let added: Vec<ObjectId> = all.iter().copied().collect();
    let digest = DeltaDigest::of(true, &added, &[])?;
    Some((
        ReferenceDelta {
            added,
            dropped: Vec::new(),
        },
        digest,
    ))
}

/// A head's delta from `before` to `after`: the diff, or the full set when the diff does not
/// fit or `prefer_full` asks for it and the full set fits. Neither fitting is refused here,
/// before anything is signed; a publish that large is split by [`stage_tree`] first.
pub fn head_delta(
    before: &BTreeSet<ObjectId>,
    after: &BTreeSet<ObjectId>,
    limit: usize,
    prefer_full: bool,
) -> Result<(ReferenceDelta, DeltaDigest), SyncError> {
    let full = || full_delta(after, limit);
    let chosen = if prefer_full {
        full().or_else(|| diff_delta(before, after, limit))
    } else {
        diff_delta(before, after, limit).or_else(full)
    };
    chosen.ok_or(SyncError::Invalid("too many changes for one commit"))
}

/// Whether a commit from `before` to `after` fits one delta of `limit` IDs, as a diff or as
/// the full set.
fn fits_one_commit(before: &BTreeSet<ObjectId>, after: &BTreeSet<ObjectId>, limit: usize) -> bool {
    let limit = delta_limit(limit);
    after.len() <= limit
        || after
            .difference(before)
            .count()
            .saturating_add(before.difference(after).count())
            <= limit
}

/// The local deletes a re-anchor's merge publishes, as [`crate::planner::plan`] counts them for
/// a round: items of `base` the server's head holds unchanged, that the local input lacks and
/// the merged tree drops.
fn reanchor_deletes(base: &Tree, remote: &Tree, local: &Tree, merged: &Tree) -> Vec<ItemId> {
    base.iter()
        .filter(|(id, node)| {
            remote.get(id) == Some(*node) && !local.contains(id) && !merged.contains(id)
        })
        .map(|(id, _)| *id)
        .collect()
}

/// A path compared as the file system compares names.
fn case_path(path: &[String]) -> Vec<String> {
    path.iter()
        .map(|n| hangar_drive_protocol::name::case_key(n))
        .collect()
}

/// The places on the disk `disk` of the new files (the base lacks them) of a record of files
/// that looked encrypted.
fn held_new_paths(
    record: &BTreeMap<ItemId, i64>,
    synced: &Tree,
    disk: &Tree,
) -> BTreeSet<Vec<String>> {
    record
        .keys()
        .filter(|id| !synced.contains(id))
        .filter_map(|id| disk.path(id))
        .map(|path| case_path(&path))
        .collect()
}

/// The items of `tree` that stand at one of `paths` while `disk` has them elsewhere or not at
/// all (a new item, or a move onto that place), with everything below them.
fn items_at_paths(tree: &Tree, disk: &Tree, paths: &BTreeSet<Vec<String>>) -> BTreeSet<ItemId> {
    if paths.is_empty() {
        return BTreeSet::new();
    }
    tree.iter()
        .filter_map(|(id, _)| {
            let path = case_path(&tree.path(id)?);
            let here = disk.path(id).map(|p| case_path(&p));
            (paths.contains(&path) && here.as_ref() != Some(&path)).then_some(*id)
        })
        .flat_map(|id| tree.subtree(&id))
        .collect()
}

/// Which of the files hashed in a scan look encrypted (ADR 0001, amendment "suspicious local
/// changes"; [`crate::shape`]). A file of the synced tree is judged against its synced name,
/// and only when its content changed. A new file is judged against a file it may have been
/// made from, whose content differs from it:
///
/// - the synced or the server's file at the same place: after "download again" the base is
///   empty and every file on the disk is new, so a document encrypted in place meets the
///   server's version at its place there, and nothing else would judge it;
/// - a synced file at the same place whose name the new one extends by an extension (`a.docx`
///   and `a.docx.locked`), whether that file is still here or not, so ransomware that writes
///   every encrypted copy first and deletes the originals later is held from the first copy on.
///
/// `false` takes a file hashed again that no longer looks encrypted off the record.
fn suspicious_verdicts(
    synced: &Tree,
    remote: &Tree,
    hashed: Vec<(ItemId, Vec<String>, Option<Sample>, ContentKey)>,
) -> Vec<(ItemId, bool)> {
    let synced_index = std::cell::OnceCell::new();
    let remote_index = std::cell::OnceCell::new();
    // The file of `tree` at `at`, when its content is not `content`.
    let other_file = |tree: &Tree, index: &NameIndex, at: &[String], content: &ContentKey| {
        index
            .lookup_exact(at)
            .and_then(|id| tree.get(&id))
            .and_then(|n| n.kind.file())
            .is_some_and(|v| v.content != *content)
    };
    hashed
        .into_iter()
        .map(|(item, path, sample, content)| {
            let flagged = sample.is_some_and(|sample| match synced.get(&item) {
                Some(node) => node.kind.file().is_some_and(|v| {
                    v.content != content && shape::looks_encrypted(&node.name, &sample)
                }),
                None => path.split_last().is_some_and(|(name, parent)| {
                    let synced_index = synced_index.get_or_init(|| NameIndex::new(synced));
                    let same_place = shape::looks_encrypted(name, &sample)
                        && (other_file(synced, synced_index, &path, &content)
                            || other_file(
                                remote,
                                remote_index.get_or_init(|| NameIndex::new(remote)),
                                &path,
                                &content,
                            ));
                    same_place
                        || shape::earlier_names(name).any(|earlier| {
                            let mut at = parent.to_vec();
                            at.push(earlier.to_owned());
                            other_file(synced, synced_index, &at, &content)
                                && shape::looks_encrypted(earlier, &sample)
                        })
                }),
            });
            (item, flagged)
        })
        .collect()
}

/// How old a commit must be, by the server's time of its call, before a device accepts that
/// the server no longer holds its trees (ADR 0001, amendment "reference deltas bound to the
/// tree"). One day: the shortest retention an operator can set
/// (`HANGAR_DRIVE_RETENTION_DAYS` is at least 1), so no honest server's collection takes a
/// tree any sooner.
pub const UNREADABLE_AFTER_MS: u64 = 24 * 60 * 60 * 1000;

/// A tree as a delta check reads it.
#[derive(Debug, Clone)]
enum Readable {
    /// The objects, with their kinds.
    Set(codec::Reachable),
    /// An object the server no longer holds.
    Gone,
    /// Beyond the limits of a folder.
    Limit,
}

/// The outcome of checking one commit's delta.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verdict {
    Fits,
    Mismatch,
    Unchecked,
}

impl Verdict {
    fn of(fits: bool) -> Self {
        if fits {
            Verdict::Fits
        } else {
            Verdict::Mismatch
        }
    }
}

/// File objects a head dropped from its first parent's tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DropCount {
    /// Dropped file objects.
    pub dropped: u64,
    /// File objects of the parent's tree.
    pub before: u64,
}

/// A tree as [`DeltaWalk::goto`] reached it.
#[derive(Debug, Clone)]
enum Seen {
    /// Readable: the move to it from where the set was (`None` when the move failed and the
    /// tree was read alone), and the set's manifests and chunks before the move.
    Set {
        moved: Option<codec::Transition>,
        manifests_before: u64,
        chunks_before: u64,
    },
    /// An object the server no longer holds.
    Gone,
    /// Beyond the limits of a folder.
    Limit,
}

impl Seen {
    /// Manifests and chunks the move dropped, against those before it. A full delta counts
    /// chunks only: a barrier or a repair seals manifests again, which renames them without
    /// dropping a file, while the chunks of a dropped file go in every case.
    fn drops(&self, full: bool) -> DropCount {
        let Seen::Set {
            moved: Some(moved),
            manifests_before,
            chunks_before,
        } = self
        else {
            return DropCount {
                dropped: 0,
                before: 0,
            };
        };
        let (mut dropped, mut before) = (moved.dropped_chunks, *chunks_before);
        if !full {
            dropped += moved.dropped_manifests;
            before += manifests_before;
        }
        DropCount { dropped, before }
    }
}

impl codec::Transition {
    /// The diff digest of this move, as `DeltaDigest::diff` of the two sets gives it.
    fn digest(&self) -> DeltaDigest {
        DeltaDigest::of(false, &self.added, &self.dropped).unwrap_or(DeltaDigest {
            full: false,
            hash: [0; 32],
        })
    }
}

/// The counted reachable set of [`FolderSync::verify_tree_deltas`] with the roots found
/// unreadable, which are not read again.
#[derive(Debug, Default)]
struct DeltaWalk {
    state: codec::ReachState,
    unreadable: BTreeMap<ObjectId, Seen>,
}

impl DeltaWalk {
    /// Moves the set to the tree of `target` (`None`: the empty tree).
    fn goto(
        &mut self,
        target: Option<ObjectId>,
        crypto: &FolderCrypto,
        cx: &mut Ctx<'_>,
    ) -> Result<Seen, SyncError> {
        if let Some(known) = target.and_then(|root| self.unreadable.get(&root)) {
            return Ok(known.clone());
        }
        let (manifests_before, chunks_before) = (self.state.manifests(), self.state.chunks());
        let from_elsewhere = !self.state.is_empty();
        let mut graph = codec::StoreGraph {
            crypto,
            store: &mut *cx.store,
            server: &mut *cx.server,
        };
        let mut result = self.state.goto(target, &mut graph).map(Some);
        // A move also reads the old tree's dropped nodes (from the cache); a failure there is
        // not the target's. The set is empty after any failure, so one more try reads the
        // target alone and finds out; that read is no move from the old tree, which counts as
        // unreadable then, as a full read of it would have found.
        if from_elsewhere && result.is_err() {
            result = self.state.goto(target, &mut graph).map(|_| None);
        }
        let seen = match result {
            Ok(moved) => {
                return Ok(Seen::Set {
                    moved,
                    manifests_before,
                    chunks_before,
                })
            }
            Err(CodecError::Limit) => Seen::Limit,
            Err(CodecError::Net(NetError::Server(body))) if body.code == ErrorCode::NotFound => {
                Seen::Gone
            }
            Err(e) => return Err(e.into()),
        };
        if let Some(root) = target {
            self.unreadable.insert(root, seen.clone());
        }
        Ok(seen)
    }

    /// The full digest of the set.
    fn full_digest(&self) -> DeltaDigest {
        let all: Vec<ObjectId> = self.state.ids().copied().collect();
        DeltaDigest::of(true, &all, &[]).unwrap_or(DeltaDigest {
            full: true,
            hash: [0; 32],
        })
    }
}

/// The reachable objects of `root`, from `cache` or the objects (see [`Readable`]).
fn readable_set(
    root: &ObjectId,
    crypto: &FolderCrypto,
    cx: &mut Ctx<'_>,
    cache: &mut BTreeMap<ObjectId, Readable>,
) -> Result<Readable, SyncError> {
    if let Some(known) = cache.get(root) {
        return Ok(known.clone());
    }
    let read = match codec::reachable_typed(root, crypto, cx.store, cx.server) {
        Ok(set) => Readable::Set(set),
        Err(CodecError::Limit) => Readable::Limit,
        Err(CodecError::Net(NetError::Server(body))) if body.code == ErrorCode::NotFound => {
            Readable::Gone
        }
        Err(e) => return Err(e.into()),
    };
    cache.insert(*root, read.clone());
    Ok(read)
}

/// One intermediate tree of a publish that is too large for one commit (open point B): the
/// server's tree `remote` plus the files of `target` that `remote` lacks or holds with other
/// content, in path order, each with every directory above it, until their objects reach
/// `budget`. A new file comes in at its target place with the directories it needs; a changed
/// file keeps its place on the server and takes the new content. Everything else, moves,
/// renames, deletes and directories without a new file below them, waits for the last
/// commit, which publishes `target` itself. Every stage is therefore a whole tree: no file
/// without its content, no item without its parents, no name twice in a directory.
///
/// `None` when not even one file fits the budget or nothing is left to stage.
pub fn stage_tree(remote: &Tree, target: &Tree, encoded: &Encoded, budget: usize) -> Option<Tree> {
    let mut stage = remote.clone();
    // The root's directory node changes with the first staged file.
    let mut spent = 1usize;
    let mut staged = 0usize;
    // Directories of the server's tree whose node this stage already changes. Every directory
    // above a staged file gets a new node, so each one counts against the budget once
    // (security re-review: a stage of files in many existing deep directories exceeded the
    // commit limit and stopped the publish for good).
    let mut touched: BTreeSet<ItemId> = BTreeSet::new();
    let ancestors = |tree: &Tree, mut at: ItemId| -> Vec<ItemId> {
        let mut out = Vec::new();
        while at != ROOT {
            let Some(dir) = tree.get(&at) else {
                break;
            };
            out.push(at);
            at = dir.parent;
        }
        out
    };
    // Files of the target in path order, so a directory's files come together.
    let mut files: Vec<(Vec<String>, ItemId)> = target
        .iter()
        .filter(|(_, n)| !n.is_dir())
        .filter_map(|(id, _)| Some((target.path(id)?, *id)))
        .collect();
    files.sort();
    for (_, id) in files {
        let Some(node) = target.get(&id) else {
            continue;
        };
        let Some(version) = node.kind.file() else {
            continue;
        };
        let cost = encoded.chunks.get(&version.content).map_or(1, Vec::len) + 1;
        match remote.get(&id) {
            Some(old) if old.kind == node.kind => continue,
            Some(old) => {
                // New content at the place the server knows.
                let above: Vec<ItemId> = ancestors(&stage, old.parent)
                    .into_iter()
                    .filter(|d| !touched.contains(d))
                    .collect();
                let extra = cost + above.len();
                if spent + extra > budget {
                    break;
                }
                let mut changed = old.clone();
                changed.kind = node.kind;
                stage.insert(id, changed);
                touched.extend(above);
                spent += extra;
            }
            None => {
                // The new file and the directories it needs, from the top down.
                let mut chain = Vec::new();
                let mut at = node.parent;
                while at != ROOT && !stage.contains(&at) {
                    let Some(dir) = target.get(&at) else {
                        break;
                    };
                    chain.push((at, dir.clone()));
                    at = dir.parent;
                }
                if at != ROOT && !stage.contains(&at) {
                    continue;
                }
                let above: Vec<ItemId> = ancestors(&stage, at)
                    .into_iter()
                    .filter(|d| !touched.contains(d))
                    .collect();
                let extra = cost + chain.len() + above.len();
                if spent + extra > budget {
                    break;
                }
                let mut trial = stage.clone();
                let new_dirs: Vec<ItemId> = chain.iter().map(|(dir_id, _)| *dir_id).collect();
                for (dir_id, dir) in chain.into_iter().rev() {
                    trial.insert(dir_id, dir);
                }
                trial.insert(id, node.clone());
                // A name the server's tree still uses (a rename or delete of the last commit)
                // waits for that commit.
                let clash = |tree: &Tree, item: &ItemId| -> bool {
                    let Some(n) = tree.get(item) else {
                        return true;
                    };
                    tree.children(&n.parent).any(|other| {
                        other != item
                            && tree.get(other).is_some_and(|o| {
                                o.name == n.name
                                    || hangar_drive_protocol::name::collision(&o.name, &n.name)
                                        .is_some()
                            })
                    })
                };
                let mut item = id;
                let mut fine = true;
                loop {
                    if clash(&trial, &item) {
                        fine = false;
                        break;
                    }
                    match trial.get(&item).map(|n| n.parent) {
                        Some(parent) if parent != ROOT && !stage.contains(&parent) => item = parent,
                        _ => break,
                    }
                }
                if !fine || trial.check().is_err() {
                    continue;
                }
                stage = trial;
                touched.extend(above);
                touched.extend(new_dirs);
                spent += extra;
            }
        }
        staged += 1;
    }
    (staged > 0).then_some(stage)
}

/// One intermediate commit of a large upload (finding C of the second performance review): the
/// server's tree `remote` plus the files of `target` whose content is `ready` (every chunk on the
/// server) and that `remote` lacks or holds with other content, in path order, each with the
/// directories it needs, until their objects reach `budget`. Like [`stage_tree`], every stage is
/// a whole tree: no file without its content, no item without its parents, no name twice in a
/// directory; moves, renames, deletes and directories without a new file wait for the commit of
/// `target` itself. Unlike [`stage_tree`] it walks the tree once instead of copying it for every
/// file, since it runs every few hundred MiB of a first upload of any size; a name that
/// collides with one in the directory by any of its keys (a broader test than a collision)
/// waits for that commit too.
///
/// `None` when no file is ready or nothing fits the budget.
pub fn stage_ready(
    remote: &Tree,
    target: &Tree,
    encoded: &Encoded,
    budget: usize,
    ready: &dyn Fn(&ContentKey) -> bool,
) -> Option<Tree> {
    use hangar_drive_protocol::name::{case_key, fold_key, upper_key};
    let keys = |name: &str| -> [String; 4] {
        [
            name.to_owned(),
            case_key(name),
            fold_key(name),
            upper_key(name),
        ]
    };
    let mut stage = remote.clone();
    // The root's directory node changes with the first staged file.
    let mut spent = 1usize;
    let mut staged = 0usize;
    // Directories whose node this stage already changes, each counted once.
    let mut touched: BTreeSet<ItemId> = BTreeSet::new();
    // The name keys of the entries of each directory that takes a new entry, built once.
    let mut taken: BTreeMap<ItemId, BTreeSet<String>> = BTreeMap::new();
    let ancestors = |tree: &Tree, mut at: ItemId| -> Vec<ItemId> {
        let mut out = Vec::new();
        while at != ROOT {
            let Some(dir) = tree.get(&at) else {
                break;
            };
            out.push(at);
            at = dir.parent;
        }
        out
    };
    let mut files: Vec<(Vec<String>, ItemId)> = target
        .iter()
        .filter(|(id, n)| {
            n.kind.file().is_some_and(|v| ready(&v.content))
                && remote.get(id).is_none_or(|old| old.kind != n.kind)
        })
        .filter_map(|(id, _)| Some((target.path(id)?, *id)))
        .collect();
    files.sort();
    for (_, id) in files {
        let Some(node) = target.get(&id) else {
            continue;
        };
        let Some(version) = node.kind.file() else {
            continue;
        };
        let cost = encoded.chunks.get(&version.content).map_or(1, Vec::len) + 1;
        match remote.get(&id) {
            Some(old) if old.is_dir() => continue,
            Some(old) => {
                // New content at the place the server knows.
                let above: Vec<ItemId> = ancestors(&stage, old.parent)
                    .into_iter()
                    .filter(|d| !touched.contains(d))
                    .collect();
                let extra = cost + above.len();
                if spent + extra > budget {
                    break;
                }
                let mut changed = old.clone();
                changed.kind = node.kind;
                stage.insert(id, changed);
                touched.extend(above);
                spent += extra;
            }
            None => {
                // The new file and the directories it needs, from the top down.
                let mut chain: Vec<(ItemId, Node)> = Vec::new();
                let mut at = node.parent;
                while at != ROOT && !stage.contains(&at) {
                    let Some(dir) = target.get(&at) else {
                        break;
                    };
                    chain.push((at, dir.clone()));
                    at = dir.parent;
                }
                if at != ROOT && !stage.get(&at).is_some_and(Node::is_dir) {
                    continue;
                }
                // Only the topmost new entry joins an existing directory; the ones below it
                // go into directories this stage creates.
                let top_name = chain.last().map_or(&node.name, |(_, dir)| &dir.name);
                let names = taken.entry(at).or_insert_with(|| {
                    stage
                        .children(&at)
                        .filter_map(|c| stage.get(c))
                        .flat_map(|n| keys(&n.name))
                        .collect()
                });
                let top_keys = keys(top_name);
                if top_keys.iter().any(|k| names.contains(k)) {
                    continue;
                }
                let above: Vec<ItemId> = ancestors(&stage, at)
                    .into_iter()
                    .filter(|d| !touched.contains(d))
                    .collect();
                let extra = cost + chain.len() + above.len();
                if spent + extra > budget {
                    break;
                }
                names.extend(top_keys);
                for (dir_id, dir) in chain.into_iter().rev() {
                    stage.insert(dir_id, dir);
                    touched.insert(dir_id);
                }
                stage.insert(id, node.clone());
                touched.extend(above);
                spent += extra;
            }
        }
        staged += 1;
    }
    if staged == 0 || stage.check().is_err() {
        return None;
    }
    Some(stage)
}

/// Puts item `item` of `old` (with its subtree) into `current` at its old place (ADR 0001,
/// section 5): restored items keep their old ID unless it exists elsewhere in the current tree,
/// and a different item holding the name makes it `<name> (restored <date>)`.
pub fn graft(
    current: &Tree,
    old: &Tree,
    item: &ItemId,
    words: &LabelWords,
    date: &str,
    ids: &mut dyn ItemIds,
) -> Result<(Tree, String), SyncError> {
    let node = old.get(item).ok_or(SyncError::Invalid("unknown item"))?;
    let mut out = current.clone();
    // The current version at the same place is replaced by the old one.
    if current
        .get(item)
        .is_some_and(|n| n.location() == node.location())
    {
        for id in current.subtree(item) {
            out.remove(&id);
        }
    }
    // The parent chain comes from the old tree where the current one lacks it.
    let mut parent = node.parent;
    let mut chain = Vec::new();
    while parent != ROOT && !out.contains(&parent) {
        let p = old
            .get(&parent)
            .ok_or(SyncError::Invalid("broken old tree"))?;
        chain.push((parent, p.clone()));
        parent = p.parent;
    }
    for (id, p) in chain.into_iter().rev() {
        out.insert(id, p);
    }
    let subtree = old.subtree(item);
    // An ID that still exists elsewhere in the current tree gets a new one.
    let mut mapping: BTreeMap<ItemId, ItemId> = BTreeMap::new();
    for id in &subtree {
        let new = if out.contains(id) {
            ids.new_item_id()
        } else {
            *id
        };
        mapping.insert(*id, new);
    }
    let mut name = node.name.clone();
    for id in &subtree {
        let Some(mut n) = old.get(id).cloned() else {
            continue;
        };
        let new_id = mapping.get(id).copied().unwrap_or(*id);
        if let Some(p) = mapping.get(&n.parent) {
            n.parent = *p;
        }
        if id == item {
            let taken: Vec<String> = out
                .children(&n.parent)
                .filter_map(|c| out.get(c).map(|c| c.name.clone()))
                .collect();
            let clash = |candidate: &str| {
                taken.iter().any(|t| {
                    hangar_drive_protocol::name::collision(t, candidate).is_some() || t == candidate
                })
            };
            if clash(&n.name) {
                n.name = crate::names::restored_name(&n.name, words, date, &clash);
            }
            name = n.name.clone();
        }
        n.conflict_of = None;
        out.insert(new_id, n);
    }
    out.check().map_err(CodecError::from)?;
    Ok((out, name))
}

#[cfg(test)]
mod tests {
    /// Hashing gets its quarter of the budget, the rest of the budget, or three times the
    /// walk, whichever ends last, but never more than [`MAX_HASH_SLICE_MS`] for the walk.
    #[test]
    fn a_long_walk_grants_hashing_a_multiple_of_its_time() {
        let budget = super::Budget {
            until: 1_000,
            slice: 1_000,
        };
        // A short walk: the budget decides, as before.
        assert_eq!(budget.hash_until(100, 100), 1_000);
        // The budget is spent: a quarter of it, as before.
        assert_eq!(budget.hash_until(1_000, 50), 1_250);
        // A walk of 1.2 s (a folder of 184,000 files): 3.6 s of hashing.
        assert_eq!(budget.hash_until(1_200, 1_200), 4_800);
        // A walk of 10 s: capped.
        assert_eq!(
            budget.hash_until(10_000, 10_000),
            10_000 + MAX_HASH_SLICE_MS
        );
        // A clock that went back is no walk.
        assert_eq!(budget.hash_until(1_000, -5), 1_250);
    }

    /// A rename, park or unpark is checked as the kind of entry the disk holds (security review
    /// N4): a pattern for directories only reaches a directory there too, and a file of the
    /// same name stays free.
    #[test]
    fn renames_and_parks_are_refused_for_the_kind_the_disk_holds() {
        use super::refused_at;
        use crate::exclusions::Excluded;
        use crate::ignore_file::IgnoreRules;
        use std::sync::Arc;
        let fs = crate::memory::MemFs::new(true);
        let p = |names: &[&str]| names.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>();
        assert!(fs.user_mkdir(&p(&["cache"])));
        assert!(fs.user_mkdir(&p(&["docs"])));
        assert!(fs.user_write(&p(&["docs", "cache"]), b"a file"));
        let rules = IgnoreRules::parse("cache/\n").map(Arc::new);
        let excluded = Excluded::none()
            .with_file(rules)
            .paths_in(&crate::tree::Tree::new());
        assert!(refused_at(&fs, &excluded, &p(&["cache"]), &p(&["cache"])));
        // The directory moved to a new name below: still the directory that is read.
        assert!(refused_at(
            &fs,
            &excluded,
            &p(&["docs", "cache"]),
            &p(&["cache"])
        ));
        assert!(!refused_at(
            &fs,
            &excluded,
            &p(&["docs", "cache"]),
            &p(&["docs", "cache"])
        ));
        // Nothing to read: refused when either kind would be.
        assert!(refused_at(&fs, &excluded, &p(&["cache"]), &p(&["gone"])));
        assert!(!refused_at(&fs, &excluded, &p(&["other"]), &p(&["gone"])));
    }

    fn entry(name: Option<&str>, kind: EntryType) -> crate::ports::ListEntry {
        crate::ports::ListEntry {
            name: name.map(str::to_owned),
            display: name.unwrap_or("?").to_owned(),
            stat: Stat {
                kind,
                size: 1,
                mtime_ms: 0,
                file_id: Some(1),
                executable: false,
            },
        }
    }

    #[test]
    fn an_exists_is_a_newcomer_only_for_an_entry_the_scan_will_see() {
        use super::exists_is_newcomer;
        // A file the person saved under the name, or in another case on a case-blind disk.
        assert!(exists_is_newcomer(
            &[entry(Some("x.txt"), EntryType::File)],
            "x.txt",
            false
        ));
        assert!(exists_is_newcomer(
            &[entry(Some("X.TXT"), EntryType::File)],
            "x.txt",
            false
        ));
        assert!(exists_is_newcomer(
            &[entry(Some("x.txt"), EntryType::Directory)],
            "x.txt",
            false
        ));
        // A link, a system file, an ignored or a non UTF-8 name never syncs: the name stays
        // taken (`Exists`, "cannot sync on this device").
        for kind in [
            EntryType::Symlink,
            EntryType::Reparse,
            EntryType::System,
            EntryType::Other,
        ] {
            assert!(!exists_is_newcomer(
                &[entry(Some("x.txt"), kind)],
                "x.txt",
                false
            ));
        }
        assert!(!exists_is_newcomer(
            &[entry(Some("Thumbs.db"), EntryType::File)],
            "thumbs.db",
            false
        ));
        assert!(!exists_is_newcomer(
            &[entry(None, EntryType::File)],
            "x.txt",
            false
        ));
        // An 8.3 alias: the file system takes the name for another entry, none collides by
        // name.
        assert!(!exists_is_newcomer(
            &[entry(Some(".hangar-drive"), EntryType::Directory)],
            "HANGAR~1",
            true
        ));
        assert!(!exists_is_newcomer(
            &[entry(Some("other.txt"), EntryType::File)],
            "x.txt",
            false
        ));
    }

    #[test]
    fn no_backoff_waits_longer_than_its_bound() {
        use super::{backoff_wait, BACKOFF_MAX_MS};
        use crate::apply::ActionError;
        let mut longest = 0;
        for error in [ActionError::Locked, ActionError::DiskFull] {
            for attempts in 1..=200 {
                let wait = backoff_wait(&error, attempts).expect("waits");
                assert!(
                    wait > 0 && wait <= BACKOFF_MAX_MS,
                    "{error:?} {attempts}: {wait}"
                );
                longest = longest.max(wait);
            }
        }
        assert_eq!(longest, BACKOFF_MAX_MS, "the bound is the longest wait");
        assert_eq!(backoff_wait(&ActionError::Changed, 1), None);
        assert_eq!(backoff_wait(&ActionError::DiskFull, 1), Some(60_000));
        assert_eq!(backoff_wait(&ActionError::Locked, 1), Some(2_000));
    }

    #[test]
    fn only_a_scope_lock_caps_the_backoff_of_a_locked_item() {
        use super::{retry_wait, LOCKED_BASE_MS, LOCKED_MAX_SHIFT};
        use crate::apply::ActionError;
        use crate::scope_lock::SCOPE_LOCK_RETRY_MAX_MS;
        let locked_max = LOCKED_BASE_MS << LOCKED_MAX_SHIFT;
        let longest = |scope_lock| {
            (1..=40)
                .filter_map(|n| retry_wait(&ActionError::Locked, n, scope_lock))
                .max()
        };
        // A file a program keeps locked waits as long as before (1024 s).
        assert_eq!(longest(false), Some(locked_max));
        assert!(locked_max > SCOPE_LOCK_RETRY_MAX_MS);
        // A scope lock not taken: at most a minute, and the first tries as short as before.
        assert_eq!(longest(true), Some(SCOPE_LOCK_RETRY_MAX_MS));
        assert_eq!(retry_wait(&ActionError::Locked, 1, true), Some(2_000));
        assert_eq!(retry_wait(&ActionError::Changed, 1, true), None);
    }

    use super::*;

    /// Links find the item they stand for under every spelling, as a comparison with each entry
    /// beside them does, and the work grows with the entries, not with links times entries.
    #[test]
    fn many_links_beside_many_files_cost_one_pass() {
        let id = |n: u32| {
            let mut b = [0u8; 16];
            b[..4].copy_from_slice(&n.to_be_bytes());
            b[15] = 7;
            ItemId::from_bytes(b)
        };
        let mut tree = Tree::new();
        tree.insert(id(900_000), Node::dir(ROOT, "m".to_owned()));
        // One item per name; the IDs run against the order of the names.
        let odd = [
            "Straße", "STRASSE", "ſ", "K", "É", "e\u{301}", "a.txt", "A.TXT", "İ",
        ];
        let names = odd.iter().map(|n| (*n).to_owned());
        let names: Vec<String> = names.chain((0..500).map(|n| format!("f{n}"))).collect();
        for (n, name) in names.iter().enumerate() {
            let at = id(800_000 - n as u32);
            tree.insert(at, Node::dir(id(900_000), name.clone()));
        }
        let asked = [
            "strasse", "S", "k", "\u{212a}", "é", "E\u{301}", "a.TXT", "i", "nothing",
        ];
        let asked = asked.iter().map(|n| (*n).to_owned());
        let asked = asked.chain((0..250).map(|n| format!("F{n}")));
        let asked = asked.chain((0..250).map(|n| format!("link{n}")));
        let places: Vec<Vec<String>> = asked.map(|n| vec!["m".to_owned(), n]).collect();

        let before = crate::names::tests::keys_computed();
        let found = items_at(&tree, &places);
        let work = crate::names::tests::keys_computed() - before;
        assert_eq!(work, (names.len() + places.len()) as u64);

        let slow = places.iter().filter_map(|path| {
            let keys = case_keys(&path[1]);
            let mut there = tree.children(&id(900_000));
            there
                .find(|id| case_keys(&tree.get(id).unwrap().name).collides(&keys))
                .copied()
        });
        assert_eq!(found, slow.collect::<BTreeSet<_>>());
        assert!(found.len() > 250);
    }

    /// The queue of a new upload made in steps, stopped at every point it may stop at, is the
    /// queue made at once, and equals the order of the queue before it was made in steps:
    /// chunks the disk cannot produce first, then the chunks by path and chunk index, then the
    /// sealed nodes and manifests.
    #[test]
    fn a_queue_made_in_steps_equals_the_queue_made_at_once() {
        let id = |n: u32| {
            let mut b = [0u8; 16];
            b[..4].copy_from_slice(&n.to_be_bytes());
            b[15] = 7;
            ItemId::from_bytes(b)
        };
        let object = |tag: u8, n: u32| {
            let mut b = [tag; 32];
            b[..4].copy_from_slice(&n.to_be_bytes());
            ObjectId::from_bytes(b)
        };
        let chunk = hangar_drive_protocol::object::CHUNK_SIZE;
        let mut disk = Tree::new();
        let mut chunks = BTreeMap::new();
        let mut missing = Vec::new();
        // 40 directories of 30 files, each file of three chunks; IDs out of path order.
        for d in 0..40u32 {
            let dir = id(100_000 + (d * 7919) % 40);
            disk.insert(dir, Node::dir(ROOT, format!("d{d:02}")));
            for f in 0..30u32 {
                let n = d * 30 + f;
                let mut key = [0u8; 32];
                key[..4].copy_from_slice(&n.to_be_bytes());
                let content = ContentKey(key);
                let parts: Vec<ObjectId> = (0..3).map(|i| object(1, n * 3 + i)).collect();
                // Every chunk of every other file, and the last chunk of the rest.
                missing.extend(
                    parts
                        .iter()
                        .enumerate()
                        .filter_map(|(i, c)| (n.is_multiple_of(2) || i == 2).then_some(*c)),
                );
                chunks.insert(content, parts);
                let version = FileVersion {
                    size: 2 * chunk + n as u64,
                    mtime_ms: 0,
                    executable: false,
                    content,
                };
                disk.insert(
                    id((n * 104_729) % 1_000_003),
                    Node::file(dir, format!("f{f:02}"), version),
                );
            }
        }
        let mut sealed = BTreeMap::new();
        for n in 0..50u32 {
            sealed.insert(object(2, n), vec![0u8; 100 + n as usize]);
            missing.push(object(2, n));
        }
        // Chunks no file on the disk holds any more.
        missing.extend((0..5).map(|n| object(3, n)));
        let encoded = Encoded {
            root: object(2, 0),
            sealed,
            digests: BTreeMap::new(),
            plaintexts: BTreeMap::new(),
            reachable: BTreeSet::new(),
            chunks,
            chunk_generations: BTreeMap::new(),
            fresh_contents: BTreeSet::new(),
        };
        let whole = FolderSync::queue_for(&encoded, &disk, &missing);
        let mut build = QueueBuild::new(&missing);
        let mut steps = 0;
        let stepped = loop {
            steps += 1;
            if let Some(queue) = build.step(&encoded, &disk, &mut || true) {
                break queue;
            }
            assert!(steps < 1_000);
        };
        assert!(steps > 3, "{steps} steps");
        assert_eq!(stepped.0, whole.0);
        assert_eq!(stepped.1, whole.1);
        assert_eq!(stepped.2, whole.2);
        assert_eq!(stepped.3, whole.3);
        // The order: unknown chunks, chunks by path and index, sealed objects.
        let order = whole.0;
        assert_eq!(
            &order[..5],
            &(0..5).map(|n| object(3, n)).collect::<Vec<_>>()[..]
        );
        assert_eq!(
            &order[order.len() - 50..],
            &(0..50).map(|n| object(2, n)).collect::<Vec<_>>()[..]
        );
        let places: Vec<(Vec<String>, u64)> = order[5..order.len() - 50]
            .iter()
            .map(|c| {
                let (path, index, _) = &whole.2[c];
                (path.clone(), *index)
            })
            .collect();
        let mut sorted = places.clone();
        sorted.sort();
        assert_eq!(places, sorted, "chunks in read order");
        assert_eq!(places.len(), 20 * 30 * 3 + 20 * 30);
        let sizes: u64 = order
            .iter()
            .map(|c| whole.1.get(c).copied().unwrap_or(0))
            .sum();
        assert_eq!(whole.3, sizes);
    }

    struct Broken;

    impl Entropy for Broken {
        fn fill(&mut self, _: &mut [u8]) -> Result<(), hangar_drive_crypto::EntropyError> {
            Err(hangar_drive_crypto::EntropyError)
        }
    }

    /// A failing generator gives distinct IDs for the rest of the run and the run is refused,
    /// never two items under one constant ID (security review, info).
    #[test]
    fn a_failing_generator_gives_distinct_ids_and_an_error() {
        let mut broken = Broken;
        let mut ids = EntropyIds::new(&mut broken);
        let a = ids.new_item_id();
        let b = ids.new_item_id();
        assert_ne!(a, b);
        assert!(matches!(ids.check(), Err(SyncError::Entropy(_))));
    }

    #[test]
    fn a_stop_reason_this_version_does_not_know_reads_as_unknown() {
        let mut stored = serde_json::to_value(FolderMeta {
            name: "Docs".into(),
            state: FolderState::Stopped(StopReason::Suspicious),
            ..FolderMeta::default()
        })
        .unwrap();
        assert_eq!(
            stored["state"],
            serde_json::json!({ "Stopped": "Suspicious" })
        );
        stored["state"] = serde_json::json!({ "Stopped": "AReasonOfLaterVersions" });
        let meta: FolderMeta = serde_json::from_value(stored).unwrap();
        assert_eq!(meta.state, FolderState::Stopped(StopReason::Unknown));
        assert_eq!(meta.name, "Docs");
    }

    /// Metadata stored before the incoming guard existed still loads, with no question open.
    #[test]
    fn metadata_without_the_incoming_guard_fields_loads() {
        let mut stored = serde_json::to_value(FolderMeta {
            name: "Docs".into(),
            ..FolderMeta::default()
        })
        .unwrap();
        let fields = stored.as_object_mut().unwrap();
        for key in [
            "incoming_held",
            "incoming_revision",
            "incoming_devices",
            "incoming_approved",
            "recent_incoming",
            "long_deletes",
            "file_minimums",
            "fresh_files",
            "suspicious",
            "suspicious_sources",
            "suspicious_revision",
        ] {
            assert!(fields.remove(key).is_some(), "{key}");
        }
        let meta: FolderMeta = serde_json::from_value(stored).unwrap();
        assert_eq!(meta.name, "Docs");
        assert!(meta.suspicious.is_empty() && meta.suspicious_revision == 0);
        assert!(meta.suspicious_sources.is_empty());
        assert!(meta.incoming_held.is_empty() && meta.incoming_approved.is_empty());
        assert_eq!(meta.incoming_revision, 0);
        assert!(meta.incoming_devices.is_empty() && meta.recent_incoming.is_empty());
        assert!(meta.long_deletes.is_empty() && meta.file_minimums.is_empty());
        assert!(meta.fresh_files.is_empty());
    }

    /// A try over the limit gives its items up before it is looked for, so the same try again is
    /// one record with all its commits, not one per try.
    #[test]
    fn a_try_over_the_limit_stays_one_record() {
        let id = |n: u8| ItemId::from_bytes([n; 16]);
        let staged = (0..4)
            .map(|n| StagedRec {
                item: id(n),
                node: NodeRec {
                    parent: id(9),
                    name: format!("f{n}"),
                    file: None,
                    conflict_of: None,
                },
            })
            .collect::<Vec<_>>();
        let rekeys = vec![RekeyRec {
            from: id(1),
            to: id(2),
            merged: true,
            disk: None,
        }];
        let mut flying = Vec::new();
        for n in 0..5 {
            let rec = InFlightRec {
                base_sequence: 3,
                commits: Vec::new(),
                rekeys: rekeys.clone(),
                staged: staged.clone(),
            };
            assert_eq!(add_in_flight(&mut flying, rec, 3), usize::from(n));
            assert_eq!(flying.len(), 1);
            flying[0].commits.push(CommitId::from_bytes([n; 32]));
        }
        assert!(flying[0].staged.is_empty());
    }
}
