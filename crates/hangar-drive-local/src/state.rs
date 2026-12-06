//! The interface to the sync engine: [`DriveState`] and the states it answers with, as explicit
//! types (ADR 0003, sections 3, 4 and 8). The engine computes every state; this crate maps them
//! onto the wire and never guesses one.

use std::fmt;

use hangar_drive_protocol::profile::FolderProfile;

use crate::wire::RelPath;

/// What the local server asks the sync engine. Called from the server's connection threads, at
/// most [`crate::server::MAX_AUTHENTICATED`] at once; every call answers at once from state the
/// engine holds (never a wait for the person, the network or a file content read).
///
/// Changes reach Hangar Note through the [`crate::EventSink`] of the running server: the engine
/// reports there whatever changes an answer of [`DriveState::status`] (also after
/// [`DriveState::request_folder`] changed the consent) or of [`DriveState::items_status`].
pub trait DriveState: Send + Sync + 'static {
    /// The answer of `/v1/status`.
    fn status(&self) -> StatusView;

    /// A request from Hangar Note to sync `profile` (today only
    /// [`FolderProfile::HangarNote1`]): moves the consent from `none` to `requested` by the table
    /// of section 3, and returns the outside state right after. Never waits for the person; the
    /// decision reaches Hangar Note through `events` and `status`.
    fn request_folder(&self, profile: FolderProfile) -> OutsideState;

    /// The state of each item, in request order, one per item. Every path follows the rule and
    /// every hash is 32 bytes; matching a path against the folder (exact bytes, else NFC) and
    /// comparing the hash (`HMAC(k_local, sha256)` in constant time, section 8) is the engine's.
    ///
    /// [`NotActive`] when the notes are not `active` on this device, decided under the same lock
    /// as the answer, so no request sees states of a folder that just stopped. An answer of
    /// another length than `items` is a bug and goes out as `internal`.
    fn items_status(&self, items: &[ItemQuery]) -> Result<Vec<ItemState>, NotActive>;
}

/// `items/status` while the notes are not `active` on this device (409 `not-active`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the notes folder is not active on this device")]
pub struct NotActive;

/// The answer of `/v1/status` without the version fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusView {
    /// The account of this device.
    pub account: AccountState,
    /// Whether the server is reachable (the UX concept, 6.1).
    pub connection: Connection,
    /// The person paused syncing.
    pub paused: bool,
    /// The outside state of the notes folder (section 4).
    pub notes: OutsideState,
}

/// `account` of `/v1/status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccountState {
    /// No account on this device yet (setup may be running).
    NotSetUp,
    /// The account works.
    Ready,
    /// The device was removed, the app is too old, or a recovery is pending.
    NeedsAttention,
}

impl AccountState {
    /// The value on the wire.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotSetUp => "notSetUp",
            Self::Ready => "ready",
            Self::NeedsAttention => "needsAttention",
        }
    }
}

/// `connection` of `/v1/status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Connection {
    /// The server is reachable.
    Online,
    /// It is not.
    Offline,
}

impl Connection {
    /// The value on the wire.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Online => "online",
            Self::Offline => "offline",
        }
    }
}

/// Why the notes folder cannot be synced, with [`OutsideState::WaitingForFolder`] and
/// [`OutsideState::Unavailable`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FolderReason {
    /// The folder (or a part of its path) does not exist.
    Missing,
    /// It failed a check of the root exception (section 5).
    Refused,
    /// The Hangar on this device does not take the scope lock yet (section 4).
    HangarTooOld,
}

impl FolderReason {
    /// The value on the wire.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Missing => "missing",
            Self::Refused => "refused",
            Self::HangarTooOld => "hangarTooOld",
        }
    }
}

/// The outside state of the notes folder (section 4: consent and folder state, combined), as
/// `notes.state` of `/v1/status` and `state` of `/v1/folders/request`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutsideState {
    /// No consent state yet.
    None,
    /// Requested, but the folder is not `ok`: nothing is shown yet.
    WaitingForFolder(FolderReason),
    /// Requested, the card is shown.
    Requested,
    /// The notes sync.
    Active {
        /// The account folder's name, as Drive shows it.
        folder_name: String,
        /// When the folder last synced, in milliseconds since the Unix epoch, if ever.
        last_sync_ms: Option<u64>,
    },
    /// Consent was given, but the folder is missing or refused.
    Unavailable(FolderReason),
    /// The person said no, or ended the sync.
    Declined,
}

impl OutsideState {
    /// The value on the wire.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::None => "none",
            Self::WaitingForFolder(_) => "waitingForFolder",
            Self::Requested => "requested",
            Self::Active { .. } => "active",
            Self::Unavailable(_) => "unavailable",
            Self::Declined => "declined",
        }
    }

    /// The reason, with `waitingForFolder` and `unavailable`.
    pub fn reason(&self) -> Option<FolderReason> {
        match self {
            Self::WaitingForFolder(reason) | Self::Unavailable(reason) => Some(*reason),
            _ => None,
        }
    }

    /// Whether `items/status` is answered.
    pub fn is_active(&self) -> bool {
        matches!(self, Self::Active { .. })
    }
}

/// One item of `/v1/items/status`: a path that follows the rule and the note's version as Hangar
/// Note holds it (the SHA-256 of its bytes). The hash is kept out of `Debug`.
#[derive(Clone, PartialEq, Eq)]
pub struct ItemQuery {
    /// The path, relative to the notes folder.
    pub path: RelPath,
    /// The SHA-256 of the plaintext.
    pub sha256: [u8; 32],
}

impl fmt::Debug for ItemQuery {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ItemQuery")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

/// Which way a waiting change moves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    /// From this device to the server.
    Up,
    /// From the server to this device.
    Down,
    /// Both.
    Both,
}

impl Direction {
    /// The value on the wire.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Up => "up",
            Self::Down => "down",
            Self::Both => "both",
        }
    }
}

/// Why a change waits and cannot move, with [`ItemState::Paused`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PauseReason {
    /// The person paused.
    Paused,
    /// A decision of the person is open (the UX concept, 8).
    NeedsAttention,
    /// The scope lock is held (section 7).
    Locked,
}

impl PauseReason {
    /// The value on the wire.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Paused => "paused",
            Self::NeedsAttention => "needsAttention",
            Self::Locked => "locked",
        }
    }
}

/// Why a path is not part of the folder, with [`ItemState::NotSynced`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotSyncedReason {
    /// Drive does not know the path.
    Unknown,
    /// Outside the profile's positive list.
    Excluded,
    /// Beyond a limit of the profile.
    TooLargeForNotes,
    /// Cannot be synced here (ADR 0001, section 7).
    CannotSync,
    /// Not a file.
    NotAFile,
}

impl NotSyncedReason {
    /// The value on the wire.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Excluded => "excluded",
            Self::TooLargeForNotes => "tooLargeForNotes",
            Self::CannotSync => "cannotSync",
            Self::NotAFile => "notAFile",
        }
    }
}

/// The state of a path (section 8); the engine applies the precedence of its table, first rule
/// that applies: `notSynced`, `conflict`, `paused`, `offline`, `pending`, `synced`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ItemState {
    /// The file on disk is the version in the synced tree, nothing waits for it, and the caller's
    /// hash matches the version Drive synced.
    Synced,
    /// A change waits and will move by itself, or the hashes do not match yet (then without a
    /// direction).
    Pending {
        /// Which way, if a change waits.
        direction: Option<Direction>,
    },
    /// A change waits and cannot move: the server is unreachable.
    Offline {
        /// Which way.
        direction: Option<Direction>,
    },
    /// A change waits and cannot move: paused, a decision open, or the scope lock held.
    Paused {
        /// Why.
        reason: PauseReason,
        /// Which way.
        direction: Option<Direction>,
    },
    /// The file is in a conflict group (original or copy).
    Conflict {
        /// The other members of the group; at most [`crate::wire::MAX_CONFLICT_WITH`] go out.
        with: Vec<RelPath>,
    },
    /// Not part of the folder.
    NotSynced(NotSyncedReason),
}

impl ItemState {
    /// The value on the wire.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Synced => "synced",
            Self::Pending { .. } => "pending",
            Self::Offline { .. } => "offline",
            Self::Paused { .. } => "paused",
            Self::Conflict { .. } => "conflict",
            Self::NotSynced(_) => "notSynced",
        }
    }

    /// `direction` on the wire.
    pub fn direction(&self) -> Option<Direction> {
        match self {
            Self::Pending { direction }
            | Self::Offline { direction }
            | Self::Paused { direction, .. } => *direction,
            _ => None,
        }
    }

    /// `reason` on the wire, with `notSynced` and `paused`.
    pub fn reason(&self) -> Option<&'static str> {
        match self {
            Self::NotSynced(reason) => Some(reason.as_str()),
            Self::Paused { reason, .. } => Some(reason.as_str()),
            _ => None,
        }
    }

    /// `conflictWith` on the wire, with `conflict`.
    pub fn conflict_with(&self) -> Option<&[RelPath]> {
        match self {
            Self::Conflict { with } => Some(with),
            _ => None,
        }
    }
}
