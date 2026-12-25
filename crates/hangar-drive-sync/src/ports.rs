//! The traits behind which the sync core keeps file system, network, storage, clock,
//! randomness and keychain (ADR 0001, section 3: one deterministic control loop with every
//! effect behind a trait, so the seeded simulation can replace all of them).
//!
//! Real implementations: [`crate::localfs::LocalFs`], [`crate::http::HttpServer`],
//! [`crate::index::SqliteStore`], [`SystemClock`], [`OsRandom`]. In-memory ones for tests and
//! the simulation: `crate::memory` (feature `test-support`). The keychain is the app's (the OS keychain through Tauri);
//! this crate only defines the trait and an in-memory version.

use hangar_drive_crypto::{Entropy, EntropyError};
use hangar_drive_protocol::api::{
    ChallengeResponse, CommitRequest, CommitResponse, DeltaPage, ErrorBody, ErrorCode, FeedPage,
    LogAppendRequest, LogAppendResponse, LogPage, PairingRequest, RecordKey, RecordPut,
    RecordResponse, SessionResponse, UploadResponse, WrappedKeyResponse,
};
use hangar_drive_protocol::ids::{
    AccountId, Challenge, DeviceId, Epoch, FolderId, ItemId, ObjectId, PairingId, Signature,
};
use zeroize::Zeroizing;

use crate::tree::{ContentKey, TreeDelta};

// ------------------------------------------------------------------------------------------
// Clock and randomness
// ------------------------------------------------------------------------------------------

/// Wall clock time in milliseconds since the Unix epoch (UTC).
pub trait Clock {
    /// Now.
    fn now_ms(&self) -> i64;
}

/// The system clock.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_ms(&self) -> i64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
            .unwrap_or(0)
    }
}

/// Randomness: the crypto crate's [`Entropy`]. Item IDs, nonces and secrets come from it.
pub trait Random: Entropy {}

impl<T: Entropy> Random for T {}

/// The operating system's random number generator.
pub type OsRandom = hangar_drive_crypto::OsEntropy;

/// A random item ID that is never [`crate::tree::ROOT`].
pub fn random_item_id(random: &mut dyn Entropy) -> Result<ItemId, EntropyError> {
    loop {
        let mut bytes = [0u8; 16];
        random.fill(&mut bytes)?;
        let id = ItemId::from_bytes(bytes);
        if id != crate::tree::ROOT {
            return Ok(id);
        }
    }
}

// ------------------------------------------------------------------------------------------
// Keychain
// ------------------------------------------------------------------------------------------

/// Why the keychain failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum KeychainError {
    /// The OS keychain refused or is not available.
    #[error("the keychain is not available: {0}")]
    Unavailable(String),
}

/// The OS keychain: the device identity and the epoch secrets live only here (project rule:
/// secrets exclusively in the OS keychain).
pub trait Keychain {
    /// The secret under `key`.
    fn load(&self, key: &str) -> Result<Option<Zeroizing<Vec<u8>>>, KeychainError>;
    /// Stores a secret under `key`.
    fn store(&mut self, key: &str, secret: &[u8]) -> Result<(), KeychainError>;
    /// Deletes the secret under `key`.
    fn delete(&mut self, key: &str) -> Result<(), KeychainError>;
}

// ------------------------------------------------------------------------------------------
// File system
// ------------------------------------------------------------------------------------------

/// What an entry on disk is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryType {
    /// A regular file.
    File,
    /// A directory.
    Directory,
    /// A symbolic link: never synced, never followed.
    Symlink,
    /// A junction, mount point or other reparse point, or a cloud placeholder: never synced.
    Reparse,
    /// A file with the Windows system attribute: never synced.
    System,
    /// A FIFO, socket or device node: never synced.
    Other,
}

/// The identity of a directory on disk: the volume and the ID of the directory on it (Windows:
/// the volume serial number and the 128-bit `FILE_ID_INFO`; Unix: device and inode). Two handles
/// name the same directory exactly when their identities are equal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DirIdentity {
    pub(crate) volume: u64,
    pub(crate) id: u128,
}

/// Metadata of one entry, read without following links.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stat {
    /// What it is.
    pub kind: EntryType,
    /// Bytes (0 for a directory).
    pub size: u64,
    /// Modification time, milliseconds since the Unix epoch.
    pub mtime_ms: i64,
    /// NTFS file index or inode: kept by a move.
    pub file_id: Option<u128>,
    /// The owner's execute bit (always false on Windows).
    pub executable: bool,
}

/// The part file of a download in parts ([`FileSystem::partial_write`]): its name (lowercase
/// hex) and the file ID it got when it was created, which every later write and the finish
/// check, so a file put in its place is never taken for it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PartialFile {
    /// The name, lowercase hex.
    pub name: String,
    /// The file ID of the part file, set when it is created.
    pub file_id: Option<u128>,
}

/// The check [`FileSystem::partial_finish`] runs over the part file's content, read from its
/// start through the handle it then lands with.
pub type PartialCheck<'a> = &'a mut dyn FnMut(&mut dyn std::io::Read) -> Result<(), FsError>;

/// One entry of a directory listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListEntry {
    /// The name, or `None` if it is not valid UTF-8 (possible on Linux): such an entry is never
    /// synced and is shown as "cannot sync on this device".
    pub name: Option<String>,
    /// The raw name for display when it is not UTF-8.
    pub display: String,
    /// Its metadata.
    pub stat: Stat,
}

/// Why a file system call failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FsError {
    /// No such entry.
    #[error("not found")]
    NotFound,
    /// The name is taken.
    #[error("already exists")]
    Exists,
    /// Open in another program (sharing or lock violation).
    #[error("locked by another program")]
    Locked,
    /// A directory to remove is not empty.
    #[error("the directory is not empty")]
    NotEmpty,
    /// The disk holds something other than expected (precondition of a replace or delete).
    #[error("the entry changed")]
    Changed,
    /// This device cannot hold the name (Windows rules) or the entry.
    #[error("cannot sync on this device: {0}")]
    CannotSync(String),
    /// No space left.
    #[error("the disk is full")]
    DiskFull,
    /// No permission.
    #[error("permission denied")]
    Denied,
    /// Another error, with the OS message.
    #[error("i/o error: {0}")]
    Io(String),
}

/// What a replace or delete expects to find on disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Expect {
    /// Bytes.
    pub size: u64,
    /// Modification time.
    pub mtime_ms: i64,
    /// The file ID the index knows, if any: a file saved under the same name by another
    /// program (a new file ID with the same size and time) is not the expected one (security
    /// review L3).
    pub file_id: Option<u128>,
}

/// A read-only view of a sync root that may leave the engine thread: it only lists, with the
/// same checks as [`FileSystem::list`] (the names, every directory on the way, never a link).
/// The file count of the person's list of generated directories walks the disk with it on a
/// thread of its own, so the engine neither waits for that walk nor is held up by it
/// ([`crate::exclusions::FileCountJob`]).
pub trait DirLister: Send + Sync {
    /// The entries of a directory.
    fn list(&self, path: &[String]) -> Result<Vec<ListEntry>, FsError>;
}

/// A sync root on disk. Paths are lists of names below the root; the implementation checks
/// every name before it builds a platform path from it (ADR 0001, section 7).
pub trait FileSystem: Sync {
    /// Metadata of an entry, `None` if it does not exist.
    fn stat(&self, path: &[String]) -> Result<Option<Stat>, FsError>;
    /// The entries of a directory.
    fn list(&self, path: &[String]) -> Result<Vec<ListEntry>, FsError>;
    /// Reads up to `buf.len()` bytes at `offset`; 0 at the end.
    fn read_at(&self, path: &[String], offset: u64, buf: &mut [u8]) -> Result<usize, FsError>;
    /// Creates a directory; [`FsError::Exists`] if the name is taken.
    fn create_dir(&self, path: &[String]) -> Result<(), FsError>;
    /// Writes a file atomically: `fill` writes the content into a temporary file in the
    /// reserved directory, which is then renamed over the target. With `replace`, the target
    /// must still match it; without, the target name must be free ([`FsError::Exists`]).
    fn write_atomic(
        &self,
        path: &[String],
        fill: &mut dyn FnMut(&mut dyn std::io::Write) -> Result<(), FsError>,
        mtime_ms: i64,
        executable: bool,
        replace: Option<Expect>,
    ) -> Result<Stat, FsError>;
    /// Renames without replacing an existing target.
    fn rename(&self, from: &[String], to: &[String]) -> Result<(), FsError>;
    /// Deletes a file that still matches `expect`.
    fn remove_file(&self, path: &[String], expect: Expect) -> Result<(), FsError>;
    /// Takes away a file that still matches `expect` because another device deleted it: to
    /// the system's recycle bin, or to the quarantine of item `item` (security review M2). The
    /// default deletes it.
    fn trash_file(
        &self,
        item: &ItemId,
        path: &[String],
        expect: Expect,
    ) -> Result<crate::trash::Trashed, FsError> {
        let _ = item;
        self.remove_file(path, expect)
            .map(|()| crate::trash::Trashed::RecycleBin)
    }
    /// The file IDs the index knows for directories below the root, by path; every operation
    /// compares the directories on its way with them (security review L1). The default keeps
    /// nothing.
    fn expect_directories(&self, ids: Vec<(Vec<String>, u128)>) {
        let _ = ids;
    }
    /// Deletes an empty directory.
    fn remove_dir(&self, path: &[String]) -> Result<(), FsError>;
    /// Sets modification time and execute flag of a file that still matches `expect`.
    fn set_meta(
        &self,
        path: &[String],
        mtime_ms: i64,
        executable: bool,
        expect: Expect,
    ) -> Result<(), FsError>;
    /// The identity of the directory the root path named when this root was made, read once
    /// then and never again; `None` where it is not known (the in-memory file system, or a
    /// volume without file IDs). The root keeps no handle on that directory: every later
    /// operation opens the root by its path again. So the identity proves only what the root
    /// was made on; the notes folder's root is compared by it with the directory its checks ran
    /// on ([`crate::roots::notes::NotesFolder::identity`]) right after it is made, without
    /// opening the path a second time, and a root made for the notes folder any other way skips
    /// that comparison.
    fn root_identity(&self) -> Option<DirIdentity> {
        None
    }
    /// The tolerance for comparing modification times: 2 s on FAT and exFAT, else 0.
    fn mtime_tolerance_ms(&self) -> i64 {
        0
    }
    /// Whether the file system reports and keeps the execute bit (not on Windows, where the
    /// flag of the synced tree is kept).
    fn exec_supported(&self) -> bool {
        true
    }
    /// Periodic upkeep of the sync root's reserved directory at `now_ms` (Unix ms), called with
    /// the hourly full scan: quarantined files past their days go (security review, info), not
    /// only when the root is opened.
    fn housekeeping(&self, _now_ms: i64) {}
    /// Free bytes for this user on the volume of the sync root, `None` when the platform cannot
    /// tell. A download checks it before it writes anything (security review M2 of the
    /// download path: a manifest may name far more bytes than the server stores).
    fn free_bytes(&self) -> Option<u64> {
        None
    }
    /// The size of the volume of the sync root, `None` when the platform cannot tell. The
    /// free space a download leaves scales with it (LOW 4 of the follow-up review).
    fn volume_bytes(&self) -> Option<u64> {
        None
    }
    /// Whether this root keeps downloads in parts across rounds ([`Self::partial_write`]), so
    /// a large file need not arrive within one round.
    fn partial_supported(&self) -> bool {
        false
    }
    /// Appends `data` at `offset` to the part file `part` in the reserved directory. Offset 0
    /// starts it anew and sets `part.file_id`; any other offset must be the file's current
    /// length, and the file must still be the one created then (its file ID, and no other
    /// name), else [`FsError::Changed`], so a file never gets a gap or another file's bytes.
    fn partial_write(
        &self,
        part: &mut PartialFile,
        offset: u64,
        data: &[u8],
    ) -> Result<(), FsError> {
        let _ = (part, offset, data);
        Err(FsError::Io("downloads in parts are not supported".into()))
    }
    /// Puts the finished part file at `path` as [`Self::write_atomic`] puts its temporary
    /// file: the same checks of `replace`, modification time and execute flag, one rename.
    /// Before, `check` reads the whole content through the very handle the file lands with; its
    /// error ends the finish and nothing lands. A part file that is gone or not the one created
    /// is an [`FsError::Io`]. The part file is gone afterwards when this succeeds.
    fn partial_finish(
        &self,
        part: &PartialFile,
        path: &[String],
        mtime_ms: i64,
        executable: bool,
        replace: Option<Expect>,
        check: PartialCheck<'_>,
    ) -> Result<Stat, FsError> {
        let _ = (part, path, mtime_ms, executable, replace, check);
        Err(FsError::Io("downloads in parts are not supported".into()))
    }
    /// Removes the part file of download `name`; one that is gone is no error.
    fn partial_remove(&self, name: &str) -> Result<(), FsError> {
        let _ = name;
        Ok(())
    }
    /// A stamp that every change of the entry moves, its content included, also a write that
    /// keeps size and modification time (the status change time); `None` when the platform
    /// cannot tell or the entry does not exist.
    fn change_stamp(&self, path: &[String]) -> Option<u64> {
        let _ = path;
        None
    }
    /// A [`DirLister`] of this root for another thread; `None` when the root offers none, and
    /// then nothing is counted off the engine thread. The default offers none.
    fn lister(&self) -> Option<std::sync::Arc<dyn DirLister>> {
        None
    }
    /// Opens the file at `path` for a pass that reads it whole (hashing): its metadata, change
    /// stamp and content then come from the one open file. Every path-based call locates the
    /// entry anew, which on [`crate::localfs::LocalFs`] means opening and checking every
    /// directory from the root down (security review L1); a small file hashed through the paths
    /// paid that three times (stat, read, stat). The default goes through the path-based calls.
    fn open_read(&self, path: &[String]) -> Result<Box<dyn OpenFile + '_>, FsError> {
        Ok(Box::new(ByPath {
            fs: self,
            path: path.to_vec(),
        }))
    }
    /// Takes the scope lock of the directory `scope` of a notes folder, its file `.lock`
    /// ([`crate::scope_lock`], ADR 0003, section 7): exclusively, waiting a bounded time for
    /// another program that holds it. Dropping the returned hold releases it. The default takes
    /// nothing and holds nothing: a root no other program writes.
    fn lock_scope(&self, scope: &[String]) -> Result<ScopeHold, ScopeLockError> {
        let _ = scope;
        Ok(ScopeHold::none())
    }
}

/// A scope lock taken by [`FileSystem::lock_scope`]. Dropping it releases the lock; the
/// operating system releases it as well when the process ends, also by a crash.
pub struct ScopeHold(Option<Box<dyn std::any::Any>>);

impl ScopeHold {
    /// A hold of `held`, whose drop releases the lock.
    pub fn new(held: impl std::any::Any) -> Self {
        Self(Some(Box::new(held)))
    }

    /// A hold of nothing (the default of [`FileSystem::lock_scope`]).
    pub fn none() -> Self {
        Self(None)
    }
}

impl std::fmt::Debug for ScopeHold {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("ScopeHold").field(&self.0.is_some()).finish()
    }
}

/// Why a scope lock was not taken ([`FileSystem::lock_scope`]).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ScopeLockError {
    /// Another program held it for the whole wait.
    #[error("another program holds the scope lock")]
    Busy,
    /// Something else than a plain file with one name is at the place of the lock file (a
    /// directory, a link, a junction, a file with a second name), or it was not one any more
    /// after the lock was taken. Never followed or written through.
    #[error("the scope lock is not a plain file with one name: {0}")]
    Refused(String),
    /// The lock file could not be opened or locked.
    #[error("the scope lock failed: {0}")]
    Fs(FsError),
}

/// A file opened once for reading it whole ([`FileSystem::open_read`]). A write while it is
/// open shows in its [`OpenFile::stat`] (size, modification time); a file renamed over its
/// name meanwhile does not: the open file stays the one that was opened, and the next scan
/// finds the new one by its file ID.
pub trait OpenFile {
    /// The file's metadata, read from the open file.
    fn stat(&self) -> Result<Stat, FsError>;
    /// [`FileSystem::change_stamp`] of the open file.
    fn change_stamp(&self) -> Option<u64>;
    /// Reads up to `buf.len()` bytes at `offset`; 0 at the end.
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, FsError>;
}

/// [`OpenFile`] through the path-based calls of a [`FileSystem`] (the default of
/// [`FileSystem::open_read`]).
struct ByPath<'a, F: ?Sized> {
    fs: &'a F,
    path: Vec<String>,
}

impl<F: FileSystem + ?Sized> OpenFile for ByPath<'_, F> {
    fn stat(&self) -> Result<Stat, FsError> {
        self.fs.stat(&self.path)?.ok_or(FsError::NotFound)
    }
    fn change_stamp(&self) -> Option<u64> {
        self.fs.change_stamp(&self.path)
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, FsError> {
        self.fs.read_at(&self.path, offset, buf)
    }
}

impl<T: FileSystem + Send + ?Sized> DirLister for std::sync::Arc<T> {
    fn list(&self, path: &[String]) -> Result<Vec<ListEntry>, FsError> {
        (**self).list(path)
    }
}

impl<T: FileSystem + Send + ?Sized + 'static> FileSystem for std::sync::Arc<T> {
    fn stat(&self, path: &[String]) -> Result<Option<Stat>, FsError> {
        (**self).stat(path)
    }
    fn list(&self, path: &[String]) -> Result<Vec<ListEntry>, FsError> {
        (**self).list(path)
    }
    fn read_at(&self, path: &[String], offset: u64, buf: &mut [u8]) -> Result<usize, FsError> {
        (**self).read_at(path, offset, buf)
    }
    fn create_dir(&self, path: &[String]) -> Result<(), FsError> {
        (**self).create_dir(path)
    }
    fn write_atomic(
        &self,
        path: &[String],
        fill: &mut dyn FnMut(&mut dyn std::io::Write) -> Result<(), FsError>,
        mtime_ms: i64,
        executable: bool,
        replace: Option<Expect>,
    ) -> Result<Stat, FsError> {
        (**self).write_atomic(path, fill, mtime_ms, executable, replace)
    }
    fn rename(&self, from: &[String], to: &[String]) -> Result<(), FsError> {
        (**self).rename(from, to)
    }
    fn remove_file(&self, path: &[String], expect: Expect) -> Result<(), FsError> {
        (**self).remove_file(path, expect)
    }
    fn trash_file(
        &self,
        item: &ItemId,
        path: &[String],
        expect: Expect,
    ) -> Result<crate::trash::Trashed, FsError> {
        (**self).trash_file(item, path, expect)
    }
    fn expect_directories(&self, ids: Vec<(Vec<String>, u128)>) {
        (**self).expect_directories(ids)
    }
    fn remove_dir(&self, path: &[String]) -> Result<(), FsError> {
        (**self).remove_dir(path)
    }
    fn set_meta(
        &self,
        path: &[String],
        mtime_ms: i64,
        executable: bool,
        expect: Expect,
    ) -> Result<(), FsError> {
        (**self).set_meta(path, mtime_ms, executable, expect)
    }
    fn mtime_tolerance_ms(&self) -> i64 {
        (**self).mtime_tolerance_ms()
    }
    fn exec_supported(&self) -> bool {
        (**self).exec_supported()
    }
    fn housekeeping(&self, now_ms: i64) {
        (**self).housekeeping(now_ms)
    }
    fn free_bytes(&self) -> Option<u64> {
        (**self).free_bytes()
    }
    fn volume_bytes(&self) -> Option<u64> {
        (**self).volume_bytes()
    }
    fn partial_supported(&self) -> bool {
        (**self).partial_supported()
    }
    fn partial_write(
        &self,
        part: &mut PartialFile,
        offset: u64,
        data: &[u8],
    ) -> Result<(), FsError> {
        (**self).partial_write(part, offset, data)
    }
    fn partial_finish(
        &self,
        part: &PartialFile,
        path: &[String],
        mtime_ms: i64,
        executable: bool,
        replace: Option<Expect>,
        check: PartialCheck<'_>,
    ) -> Result<Stat, FsError> {
        (**self).partial_finish(part, path, mtime_ms, executable, replace, check)
    }
    fn partial_remove(&self, name: &str) -> Result<(), FsError> {
        (**self).partial_remove(name)
    }
    fn change_stamp(&self, path: &[String]) -> Option<u64> {
        (**self).change_stamp(path)
    }
    fn lister(&self) -> Option<std::sync::Arc<dyn DirLister>> {
        // A shared root can always list through the very value the engine holds.
        (**self)
            .lister()
            .or_else(|| Some(std::sync::Arc::new(std::sync::Arc::clone(self))))
    }
    fn open_read(&self, path: &[String]) -> Result<Box<dyn OpenFile + '_>, FsError> {
        (**self).open_read(path)
    }
    fn lock_scope(&self, scope: &[String]) -> Result<ScopeHold, ScopeLockError> {
        (**self).lock_scope(scope)
    }
}

/// The file system of a folder that has no sync root on this device. Jobs that only work on
/// the folder's chain (the barriers of a device removal) take it; every call fails, so a change
/// that starts to touch the disk on that path shows as an error instead of writing nowhere.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoLocalRoot;

impl NoLocalRoot {
    fn refuse<T>() -> Result<T, FsError> {
        Err(FsError::Io(
            "the folder has no sync root on this device".into(),
        ))
    }
}

impl FileSystem for NoLocalRoot {
    fn stat(&self, _: &[String]) -> Result<Option<Stat>, FsError> {
        Self::refuse()
    }
    fn list(&self, _: &[String]) -> Result<Vec<ListEntry>, FsError> {
        Self::refuse()
    }
    fn read_at(&self, _: &[String], _: u64, _: &mut [u8]) -> Result<usize, FsError> {
        Self::refuse()
    }
    fn create_dir(&self, _: &[String]) -> Result<(), FsError> {
        Self::refuse()
    }
    fn write_atomic(
        &self,
        _: &[String],
        _: &mut dyn FnMut(&mut dyn std::io::Write) -> Result<(), FsError>,
        _: i64,
        _: bool,
        _: Option<Expect>,
    ) -> Result<Stat, FsError> {
        Self::refuse()
    }
    fn rename(&self, _: &[String], _: &[String]) -> Result<(), FsError> {
        Self::refuse()
    }
    fn remove_file(&self, _: &[String], _: Expect) -> Result<(), FsError> {
        Self::refuse()
    }
    fn trash_file(
        &self,
        _: &ItemId,
        _: &[String],
        _: Expect,
    ) -> Result<crate::trash::Trashed, FsError> {
        Self::refuse()
    }
    fn remove_dir(&self, _: &[String]) -> Result<(), FsError> {
        Self::refuse()
    }
    fn set_meta(&self, _: &[String], _: i64, _: bool, _: Expect) -> Result<(), FsError> {
        Self::refuse()
    }
    fn lock_scope(&self, _: &[String]) -> Result<ScopeHold, ScopeLockError> {
        Self::refuse().map_err(ScopeLockError::Fs)
    }
}

// ------------------------------------------------------------------------------------------
// Server API
// ------------------------------------------------------------------------------------------

/// Why a server call failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum NetError {
    /// The server refused with one of its error codes.
    #[error("the server refused: {0:?}")]
    Server(ErrorBody),
    /// No connection, a timeout or a reset; retried with backoff.
    #[error("the server is not reachable")]
    Unreachable,
    /// The server's TLS key does not match the pin (ADR 0001, section 6). Nothing was sent.
    #[error("the server identifies itself differently than usual")]
    PinMismatch,
    /// TLS failed otherwise (no valid certificate).
    #[error("the connection is not secure: {0}")]
    Tls(String),
    /// The server's answer does not follow the protocol.
    #[error("the server's answer does not follow the protocol: {0}")]
    Protocol(String),
    /// The server speaks another protocol version.
    #[error("the server needs another version of the app")]
    Version,
    /// The server answered this device's own sign-in proof with `device_removed` (security
    /// review H2). Only the answer to the proof call means this; the same code on any other
    /// route is a [`NetError::Protocol`] error, because only a proof made with this device's
    /// key tells the server which device asks. It carries the device log from the head this
    /// device named up to the removal, when the server sent it; the engine forgets the account
    /// only when those entries continue its own verified log with a valid removal of this
    /// device, never on the code alone (`engine`, "reported removed").
    #[error("the server says this device was removed")]
    DeviceRemoved(Option<LogPage>),
    /// The call gave up before its next attempt because a command waits for the engine thread
    /// ([`crate::interrupt::Interrupt`]): a wait for `Retry-After`, a backoff or a sign-in
    /// after an expired session. Nothing of the call took effect beyond what an earlier
    /// attempt did; the next pass tries again.
    #[error("the call gave way to a waiting command")]
    Interrupted,
}

impl NetError {
    /// The server's error code, if it refused.
    pub fn code(&self) -> Option<ErrorCode> {
        match self {
            NetError::Server(body) => Some(body.code),
            NetError::DeviceRemoved(_) => Some(ErrorCode::DeviceRemoved),
            _ => None,
        }
    }

    /// Whether a retry later may succeed.
    pub fn is_transient(&self) -> bool {
        match self {
            NetError::Unreachable | NetError::Interrupted => true,
            NetError::Server(body) => matches!(
                body.code,
                ErrorCode::RateLimited | ErrorCode::Internal | ErrorCode::Unknown
            ),
            _ => false,
        }
    }
}

/// The answer to [`ServerApi::find_recovery`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecoveryLookup {
    /// The account of the recovery device, also when that device was removed since.
    Found(hangar_drive_protocol::api::RecoveryFound),
    /// The server knows no such recovery device.
    Unknown,
    /// The server is older than the call.
    Unsupported,
}

/// The server API of `hangar-drive-protocol::api`, one method per call. The session (token,
/// renewal by a new proof) is the implementation's concern.
pub trait ServerApi {
    /// The operator's minimum app version from the health check; `None` when none is set or the
    /// server does not tell (an older server). The default is `None`, the answer that keeps an
    /// app from writing records older apps cannot read.
    fn minimum_client_version(
        &mut self,
    ) -> Result<Option<hangar_drive_protocol::version::AppVersion>, NetError> {
        Ok(None)
    }

    /// `POST /accounts`.
    fn create_account(
        &mut self,
        request: &hangar_drive_protocol::api::CreateAccountRequest,
    ) -> Result<hangar_drive_protocol::api::CreateAccountResponse, NetError>;
    /// `POST /session/challenge`.
    fn challenge(
        &mut self,
        account: &AccountId,
        device: &DeviceId,
    ) -> Result<ChallengeResponse, NetError>;
    /// `POST /session/proof`.
    fn proof(
        &mut self,
        account: &AccountId,
        device: &DeviceId,
        challenge: &Challenge,
        signature: &Signature,
    ) -> Result<SessionResponse, NetError>;
    /// `GET /account/log?after=N`.
    fn log(&mut self, after: u64) -> Result<LogPage, NetError>;
    /// `POST /account/log`.
    fn append_log(&mut self, request: &LogAppendRequest) -> Result<LogAppendResponse, NetError>;
    /// `GET /account/epochs/{epoch}/key`.
    fn epoch_key(&mut self, epoch: Epoch) -> Result<WrappedKeyResponse, NetError>;
    /// `GET /account/records/...`; `None` if there is none.
    fn record(&mut self, key: &RecordKey) -> Result<Option<RecordResponse>, NetError>;
    /// `PUT /account/records/...`.
    fn put_record(&mut self, key: &RecordKey, put: &RecordPut) -> Result<(), NetError>;
    /// `GET /account/feed?after=N`.
    fn feed(&mut self, after: u64) -> Result<FeedPage, NetError>;
    /// `GET /account/devices`: when the server last saw each current device of the account,
    /// for the display only (ADR 0001, amendment "last seen per device"). `None` from a server
    /// without the route (older than the amendment) and from implementations that keep no
    /// times (the default).
    fn devices_seen(
        &mut self,
    ) -> Result<Option<hangar_drive_protocol::api::DevicesSeen>, NetError> {
        Ok(None)
    }
    /// `GET /account/usage`: what the account's folders take on the server and when retained
    /// bytes leave the window, for the storage overview only (ADR 0001, amendment "storage
    /// overview"). `None` from a server without the route and from implementations that keep
    /// no such numbers (the default).
    fn usage(&mut self) -> Result<Option<hangar_drive_protocol::api::AccountUsage>, NetError> {
        Ok(None)
    }
    /// `POST /recovery/find`, without a session: the account of a recovery device (ADR 0001,
    /// amendment 2026-12-15). Nothing of the answer is trusted before its tag was checked with
    /// the code. [`RecoveryLookup::Unsupported`] from a server without the call and from
    /// implementations that find nothing (the default).
    fn find_recovery(
        &mut self,
        _device: &hangar_drive_protocol::api::RecoveryFindRequest,
    ) -> Result<RecoveryLookup, NetError> {
        Ok(RecoveryLookup::Unsupported)
    }
    /// `PUT /account/recovery-tag`: stores the sheet tag of a current recovery device of this
    /// account, which is no secret; only the device that issued the code may. False when the
    /// server does not take it: it is older than the call or does not list the device (the
    /// default).
    fn put_recovery_tag(
        &mut self,
        _tag: &hangar_drive_protocol::api::RecoveryTagPut,
    ) -> Result<bool, NetError> {
        Ok(false)
    }
    /// `PUT /pairing/{id}` (the inviting device, with its session): reserves the slot before
    /// the offer is shown; the server allows a few open slots per account, and the new device
    /// may only answer a reserved one.
    fn reserve_pairing(
        &mut self,
        id: &PairingId,
    ) -> Result<hangar_drive_protocol::api::PairingReservation, NetError>;
    /// `POST /pairing/{id}` (the new device, without a session).
    fn post_pairing(&mut self, id: &PairingId, request: &PairingRequest) -> Result<(), NetError>;
    /// `GET /pairing/{id}` (the inviting device); `None` while nobody answered.
    fn get_pairing(&mut self, id: &PairingId) -> Result<Option<PairingRequest>, NetError>;
    /// `DELETE /pairing/{id}` (the inviting device, once the person answered): the request
    /// leaves the server. Closing a slot that is gone is no error.
    fn close_pairing(&mut self, id: &PairingId) -> Result<(), NetError>;
    /// `POST /folders/{folder}/objects/missing`.
    fn missing_objects(
        &mut self,
        folder: &FolderId,
        ids: &[ObjectId],
    ) -> Result<Vec<ObjectId>, NetError>;
    /// `POST /folders/{folder}/uploads/release`: gives up this device's uploads in the folder that
    /// no commit named, in two steps ([`hangar_drive_protocol::api::ReleaseUploadsRequest`]).
    /// `None` from a server without the call and from implementations that release nothing (the
    /// default).
    fn release_uploads(
        &mut self,
        _folder: &FolderId,
        _round: Option<u64>,
    ) -> Result<Option<hangar_drive_protocol::api::ReleaseUploadsResponse>, NetError> {
        Ok(None)
    }
    /// `PUT /folders/{folder}/objects/{id}`.
    fn put_object(
        &mut self,
        folder: &FolderId,
        id: &ObjectId,
        blob: &[u8],
    ) -> Result<UploadResponse, NetError>;
    /// `GET /folders/{folder}/objects/{id}`.
    fn get_object(&mut self, folder: &FolderId, id: &ObjectId) -> Result<Vec<u8>, NetError>;
    /// `POST /folders/{folder}/commit`.
    fn commit(
        &mut self,
        folder: &FolderId,
        request: &CommitRequest,
    ) -> Result<CommitResponse, NetError>;
    /// `GET /folders/{folder}/commits?after=N`.
    fn commits(&mut self, folder: &FolderId, after: u64) -> Result<DeltaPage, NetError>;
    /// `POST /folders/{folder}/retire`.
    fn retire(&mut self, folder: &FolderId) -> Result<(), NetError>;
    /// `DELETE /folders/{folder}/retire`: brings a retired folder back within the retention
    /// window (ADR 0001, section 3, "Folder list").
    fn bring_back(&mut self, folder: &FolderId) -> Result<(), NetError>;
    /// The SPKI pin of the key the server presented when the last call ended with
    /// [`NetError::PinMismatch`], so the person can compare its server key number with the
    /// server CLI (ADR 0001, section 6, "Pin rotation"). Learnt from the aborted handshake; it is
    /// never trusted until the person confirmed it. `None` when no mismatch was seen.
    fn seen_pin(&self) -> Option<[u8; 32]> {
        None
    }
    /// The length of the device log this device verified, sent with the next sign-in proof
    /// (`ProofRequest::log_length`), so a server that answers "removed" sends the log from there
    /// (security review H2). Implementations without sessions ignore it.
    fn set_known_log_length(&mut self, _length: u64) {}

    /// The commands waiting for the engine thread: a wait between attempts (`Retry-After`, a
    /// backoff) and a sign-in after an expired session give way to them
    /// ([`NetError::Interrupted`]). The default ignores it.
    fn set_interrupt(&mut self, _interrupt: crate::interrupt::Interrupt) {}
    /// An uploader for worker threads ([`ObjectUploader`]), so several objects go up at once
    /// beside this connection; `None` sends every object through [`ServerApi::put_object`] on
    /// the calling thread. An implementation with sessions signs in first, so the workers find a
    /// token. The default has none.
    fn uploader(&mut self) -> Result<Option<std::sync::Arc<dyn ObjectUploader>>, NetError> {
        Ok(None)
    }

    /// A fetcher for worker threads beside this connection ([`ObjectFetcher`]); `None` when
    /// objects are fetched only through [`Self::get_object`] (the default).
    fn fetcher(&mut self) -> Result<Option<std::sync::Arc<dyn ObjectFetcher>>, NetError> {
        Ok(None)
    }

    /// Called once the uploads of an [`ObjectUploader`] from this connection have all
    /// answered: an implementation that keeps them apart until then (the in-memory server of the
    /// tests) takes them in, so every later call sees them. Nothing to do for the real server.
    fn settle_uploads(&mut self) {}
}

/// `GET /folders/{folder}/objects/{id}` from worker threads (parallel downloads,
/// [`crate::download`]). Like an [`ObjectUploader`] it shares the session of the connection it
/// came from and never signs in: an expired token answers `unauthorized`, and the caller fetches
/// that object again through [`ServerApi::get_object`].
pub trait ObjectFetcher: Send + Sync {
    /// Fetches one sealed object.
    fn get_object(&self, folder: &FolderId, id: &ObjectId) -> Result<Vec<u8>, NetError>;
}

/// `PUT /folders/{folder}/objects/{id}` from worker threads (parallel uploads, ADR 0001,
/// amendment "upload throughput of the server"). The server allows a few uploads per account
/// at once (`HANGAR_DRIVE_UPLOADS_PER_ACCOUNT`); one upload at a time leaves the line idle for a
/// round trip and the server's flushes per object.
///
/// An uploader shares the session of the connection it came from but never signs in itself: an
/// expired token answers `unauthorized`, and the caller sends that object again through
/// [`ServerApi::put_object`], which signs in and renews the token for the uploader as well.
pub trait ObjectUploader: Send + Sync {
    /// Uploads one sealed object. `blob` is reference counted, so a retry sends it again
    /// without a copy.
    fn put_object(
        &self,
        folder: &FolderId,
        id: &ObjectId,
        blob: bytes::Bytes,
    ) -> Result<UploadResponse, NetError>;
}

// ------------------------------------------------------------------------------------------
// Storage (the local index)
// ------------------------------------------------------------------------------------------

/// Why the local index failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StoreError {
    /// The database failed.
    #[error("the local index failed: {0}")]
    Db(String),
    /// A stored value does not decode.
    #[error("the local index holds an invalid value: {0}")]
    Corrupt(String),
    /// The volume of the local index has no room left beyond its reserve: the cache is not
    /// written, so the index never fills the system drive (security review, MEDIUM 3).
    #[error("the disk of the local index is full")]
    DiskFull,
}

/// The chunk IDs of one content, and the generation they were sealed under if known.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChunkList {
    /// The generation of the chunks (known after an upload or a download).
    pub generation: Option<u32>,
    /// The chunk IDs in file order.
    pub chunks: Vec<ObjectId>,
}

/// The persisted state of one folder: its trees, the file IDs of the local tree and the
/// folder's metadata as JSON (the verified chain, cursor, journal).
#[derive(Debug, Clone, Default)]
pub struct StoredFolder {
    /// The remote tree.
    pub remote: Vec<(ItemId, crate::tree::Node)>,
    /// The synced tree.
    pub synced: Vec<(ItemId, crate::tree::Node)>,
    /// The local tree.
    pub local: Vec<(ItemId, crate::tree::Node)>,
    /// File IDs of local items.
    pub file_ids: Vec<(ItemId, u128)>,
    /// The folder's metadata ([`crate::folder::FolderMeta`] as JSON).
    pub meta: Vec<u8>,
}

/// One atomic write of a folder's state.
#[derive(Debug, Clone, Default)]
pub struct SaveBatch {
    /// Changed rows of the remote tree.
    pub remote: TreeDelta,
    /// Changed rows of the synced tree.
    pub synced: TreeDelta,
    /// Changed rows of the local tree.
    pub local: TreeDelta,
    /// File IDs set or cleared.
    pub file_ids: Vec<(ItemId, Option<u128>)>,
    /// New metadata, if it changed.
    pub meta: Option<Vec<u8>>,
}

/// The local index (ADR 0001, section 3): lives in the platform's config directory, never in
/// the sync folder.
pub trait Store {
    /// Folder IDs with stored state.
    fn folders(&self) -> Result<Vec<FolderId>, StoreError>;
    /// A folder's stored state.
    fn load_folder(&self, folder: &FolderId) -> Result<Option<StoredFolder>, StoreError>;
    /// Writes a batch atomically.
    fn save_folder(&mut self, folder: &FolderId, batch: &SaveBatch) -> Result<(), StoreError>;
    /// Deletes a folder's state.
    fn delete_folder(&mut self, folder: &FolderId) -> Result<(), StoreError>;
    /// The chunk list of a content in a folder.
    fn chunk_list(
        &self,
        folder: &FolderId,
        content: &ContentKey,
    ) -> Result<Option<ChunkList>, StoreError>;
    /// Stores a chunk list.
    fn put_chunk_list(
        &mut self,
        folder: &FolderId,
        content: &ContentKey,
        list: &ChunkList,
    ) -> Result<(), StoreError>;
    /// Notes that a commit named `content` (one this device made, or one it decoded), so the
    /// server holds its chunks under whatever generation its chunk list names
    /// ([`Self::is_committed`]). Kept until the folder or its cache entry goes.
    fn mark_committed(&mut self, folder: &FolderId, content: &ContentKey)
        -> Result<(), StoreError>;
    /// Whether [`Self::mark_committed`] noted `content`: asking the server about its chunk
    /// IDs, of an older generation as well, tells it nothing it was not sent already.
    fn is_committed(&self, folder: &FolderId, content: &ContentKey) -> Result<bool, StoreError>;
    /// The object ID known for a plaintext digest (object type and SHA-256 of the plaintext).
    fn object_for(
        &self,
        folder: &FolderId,
        digest: &[u8; 32],
    ) -> Result<Option<ObjectId>, StoreError>;
    /// Remembers an object ID for a plaintext digest.
    fn put_object_for(
        &mut self,
        folder: &FolderId,
        digest: &[u8; 32],
        id: &ObjectId,
    ) -> Result<(), StoreError>;
    /// The cached plaintext of a directory node or manifest.
    fn plaintext(&self, folder: &FolderId, id: &ObjectId) -> Result<Option<Vec<u8>>, StoreError>;
    /// Caches a plaintext.
    fn put_plaintext(
        &mut self,
        folder: &FolderId,
        id: &ObjectId,
        plaintext: &[u8],
    ) -> Result<(), StoreError>;
    /// Remembers the IDs of uploaded `objects` (plaintext digest and ID, as
    /// [`Self::put_object_for`]) and caches their `plaintexts`, in one write where the index
    /// can: one row at a time cost about 150 µs in the SQLite index, 27.5 s for the 185,841
    /// objects of a first sync of 184,000 files
    /// (`docs/wiki/raw/2026-12-03-stepwise-planning-measurement.md`). The IDs must all be
    /// written; the plaintexts are best effort and end at the first that does not fit (an index
    /// volume near its reserve), without an error, and never take the IDs with them.
    fn put_uploaded(
        &mut self,
        folder: &FolderId,
        objects: &[([u8; 32], ObjectId)],
        plaintexts: &[(ObjectId, &[u8])],
    ) -> Result<(), StoreError> {
        for (digest, id) in objects {
            self.put_object_for(folder, digest, id)?;
        }
        for (id, plaintext) in plaintexts {
            if self.put_plaintext(folder, id, plaintext).is_err() {
                break;
            }
        }
        Ok(())
    }
    /// Forgets the object IDs of `objects` ([`Self::put_object_for`]): the server lacks them
    /// after all (it deletes uploads no commit names after a day), so the next encoding seals
    /// them again. Their cached plaintexts stay: each is still the plaintext of its ID.
    fn forget_uploaded(
        &mut self,
        folder: &FolderId,
        objects: &[ObjectId],
    ) -> Result<(), StoreError>;
    /// [`Self::mark_committed`] for every content of `contents`, in one write where the index
    /// can.
    fn mark_committed_all(
        &mut self,
        folder: &FolderId,
        contents: &[ContentKey],
    ) -> Result<(), StoreError> {
        for content in contents {
            self.mark_committed(folder, content)?;
        }
        Ok(())
    }
    /// The content MAC of `content` in `folder` ([`crate::content_mac`]), if one is stored.
    fn content_mac(
        &self,
        folder: &FolderId,
        content: &ContentKey,
    ) -> Result<Option<[u8; 32]>, StoreError>;
    /// Stores content MACs of `folder`, replacing what a content had, in one write.
    fn put_content_macs(
        &mut self,
        folder: &FolderId,
        macs: &[(ContentKey, [u8; 32])],
    ) -> Result<(), StoreError>;
    /// Drops every content MAC of every folder: the key they were made with is gone
    /// ([`crate::content_mac::MacKey::bind`]).
    fn clear_content_macs(&mut self) -> Result<(), StoreError>;
    /// Keeps of a folder's caches only the plaintexts and object IDs of `objects` and the chunk
    /// lists and content MACs of `contents`; returns how many rows went (security review,
    /// MEDIUM 3: the caches grew without a bound). Everything dropped is a cache: a plaintext is
    /// fetched from the server again, a chunk list comes again from its manifest, and a content
    /// MAC no tree references any more names no version Drive syncs.
    fn retain_cache(
        &mut self,
        folder: &FolderId,
        objects: &std::collections::BTreeSet<ObjectId>,
        contents: &std::collections::BTreeSet<ContentKey>,
    ) -> Result<u64, StoreError>;
    /// A value of the account state (JSON), for example the verified log and the counter.
    fn account_value(&self, key: &str) -> Result<Option<Vec<u8>>, StoreError>;
    /// Stores a value of the account state.
    fn put_account_value(&mut self, key: &str, value: &[u8]) -> Result<(), StoreError>;
    /// Deletes a value of the account state; deleting what is not there is not an error.
    fn delete_account_value(&mut self, key: &str) -> Result<(), StoreError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Zeros(u8);

    impl Entropy for Zeros {
        fn fill(&mut self, buf: &mut [u8]) -> Result<(), EntropyError> {
            // First call all zeros, then ones.
            buf.fill(self.0);
            self.0 = 1;
            Ok(())
        }
    }

    #[test]
    fn random_item_ids_skip_the_root_id() {
        let id = random_item_id(&mut Zeros(0)).unwrap();
        assert_eq!(id, ItemId::from_bytes([1; 16]));
    }

    #[test]
    fn transient_errors() {
        assert!(NetError::Unreachable.is_transient());
        assert!(!NetError::PinMismatch.is_transient());
        assert!(NetError::Server(ErrorBody::new(ErrorCode::RateLimited)).is_transient());
        assert!(!NetError::Server(ErrorBody::new(ErrorCode::HeadMoved)).is_transient());
    }
}

/// Files larger than this wait while the device's conditions ask to hold large transfers
/// (UX 9, point 6): 50 MiB.
pub const LARGE_TRANSFER_BYTES: u64 = 50 * 1024 * 1024;

/// Why large transfers wait.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum HoldReason {
    /// The network is metered (a mobile hotspot, a capped connection).
    MeteredNetwork,
    /// The system's energy saver is on.
    EnergySaver,
}

/// The device's conditions for large transfers, as the platform reports them (the shell's
/// watch of the network cost and the energy saver). Asked before each file larger than
/// [`LARGE_TRANSFER_BYTES`] starts to go up or come down; transfers under way are never
/// stopped, and small files and metadata always go.
pub trait TransferConditions: Send + Sync {
    /// Why large files should wait now; `None` lets them go.
    fn hold_large(&self) -> Option<HoldReason>;
}

/// Conditions that never hold anything, the default.
#[derive(Debug, Clone, Copy, Default)]
pub struct NeverHold;

impl TransferConditions for NeverHold {
    fn hold_large(&self) -> Option<HoldReason> {
        None
    }
}

/// What the folders ask before a large transfer: the device's [`TransferConditions`], and
/// whether the person let held files go once ("Sync now").
#[derive(Clone)]
pub struct TransferGate {
    conditions: std::sync::Arc<dyn TransferConditions>,
    released: bool,
}

impl Default for TransferGate {
    fn default() -> Self {
        Self::new(std::sync::Arc::new(NeverHold))
    }
}

impl std::fmt::Debug for TransferGate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TransferGate")
            .field("released", &self.released)
            .finish_non_exhaustive()
    }
}

impl TransferGate {
    /// A gate that asks `conditions`.
    pub fn new(conditions: std::sync::Arc<dyn TransferConditions>) -> Self {
        Self {
            conditions,
            released: false,
        }
    }

    /// Why large files wait now: `None` while released or when the conditions let them go.
    /// Asked once per scan or apply step, then compared per file with [`Self::holds`].
    pub fn current(&self) -> Option<HoldReason> {
        if self.released {
            None
        } else {
            self.conditions.hold_large()
        }
    }

    /// Whether a file of `size` bytes waits under `current` (from [`Self::current`]).
    pub fn holds(current: Option<HoldReason>, size: u64) -> Option<HoldReason> {
        current.filter(|_| size > LARGE_TRANSFER_BYTES)
    }

    /// Lets every large file go until [`Self::hold_again`].
    pub fn release(&mut self) {
        self.released = true;
    }

    /// Ends a [`Self::release`].
    pub fn hold_again(&mut self) {
        self.released = false;
    }

    /// Whether a release is in effect.
    pub fn released(&self) -> bool {
        self.released
    }
}
