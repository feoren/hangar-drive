//! The object store (ADR 0001, section 3): encrypted objects on the file system behind a trait,
//! so another backend (S3 through `object_store`) can follow without touching the services.
//!
//! Layout: `<root>/<account>/<folder>/<id[0..2]>/<id[2..4]>/<id>`, all lowercase hex. Two
//! levels of 256 fan-out keep directories small (a million objects of a folder give about 16
//! per directory). An upload is written to a staging file on the same file system and installed
//! from there, durably, in one of two ways:
//!
//! - **Directly** (large objects, and every object while the log takes none): the file is
//!   flushed, renamed into place and its directory flushed.
//! - **Through the intake log** (small objects in a serving process, [`intake`]): the object is
//!   appended to a log and the log flushed, one flush for every install waiting at that moment;
//!   then the file is renamed into place without a flush. [`FsStore::maintain`] flushes the files
//!   later in the background and then deletes that part of the log. After a crash,
//!   [`FsStore::start_intake`] writes the objects still in the log again before the server
//!   takes requests, so a power failure that emptied such a file costs nothing.
//!
//! Either way a stored object is complete after a power failure. The rename alone does not make
//! it so: the entry of a directory made for it (account, folder, the two fan-out levels) must be
//! flushed into its parent as well. Directories made on the log's way are not flushed at once, so
//! the store remembers every directory whose entry may still be missing on the disk
//! ([`DirLedger`]), and a direct install flushes those on its path first.
//!
//! The trait is synchronous; the server calls it through `spawn_blocking`.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use hangar_drive_crypto::object::OBJECT_VERSION;
use hangar_drive_crypto::{Entropy, OsEntropy};
use hangar_drive_protocol::ids::{AccountId, FolderId, ObjectId};

mod intake;

pub use intake::IntakeOptions;
use intake::{Append, Found, FoundRecord, Intake, Kind, Retire, Settling};

/// Where one object lives.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ObjectKey {
    pub account: AccountId,
    pub folder: FolderId,
    pub id: ObjectId,
}

pub trait ObjectStore: Send + Sync + 'static {
    /// A fresh staging path for an upload on the store's file system. The caller writes the
    /// blob there and then calls [`ObjectStore::install`] or removes it.
    fn staging_path(&self) -> io::Result<PathBuf>;
    /// Moves a fully written staging file to `key`: once this returns, the object survives a
    /// power failure. The store does every flush itself, so the caller must not hold the
    /// database's write lock (finding M4). An existing object is replaced by identical bytes at
    /// most (IDs are keyed hashes of the plaintext). May leave the staging file behind when it
    /// fails.
    fn install(&self, staged: &Path, key: &ObjectKey) -> io::Result<()>;
    /// Opens a stored object for reading.
    fn open(&self, key: &ObjectKey) -> io::Result<fs::File>;
    /// Deletes an object; a missing one is not an error.
    fn delete(&self, key: &ObjectKey) -> io::Result<()>;
    /// Deletes every object of a folder.
    fn delete_folder(&self, account: &AccountId, folder: &FolderId) -> io::Result<()>;
    /// Deletes every object of an account.
    fn delete_account(&self, account: &AccountId) -> io::Result<()>;
    /// Calls `visit` with every stored object and its modification time (for the sweep of
    /// files the database does not know).
    fn walk(&self, visit: &mut dyn FnMut(ObjectKey, SystemTime)) -> io::Result<()>;
}

/// What a flush is for ([`FlushHook`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Flush {
    /// The intake log.
    Log,
    /// An object's file.
    File,
    /// The entries of a directory.
    Dir,
}

/// Called right before each flush with what is flushed; an error fails the flush (tests).
pub type FlushHook = Arc<dyn Fn(Flush, &Path) -> io::Result<()> + Send + Sync>;

/// Every flush of the store goes through here.
#[derive(Clone, Default)]
struct Flusher {
    hook: Option<FlushHook>,
    /// Directories whose flush failed. The kernel reports the next flush of the same directory
    /// as done although the entry may be missing on the disk, so none of them counts any more
    /// in this process.
    failed_dirs: Arc<Mutex<HashSet<PathBuf>>>,
    /// Directory flushes so far (tests count them; Windows skips the flush itself).
    dir_syncs: Arc<AtomicU64>,
}

impl Flusher {
    fn file(&self, what: Flush, path: &Path, file: &fs::File) -> io::Result<()> {
        if let Some(hook) = &self.hook {
            hook(what, path)?;
        }
        // The content and the size, which is all a reader needs; times may be lost.
        file.sync_data()
    }

    fn failed_dirs(&self) -> MutexGuard<'_, HashSet<PathBuf>> {
        // Each change is a single insert, so a poisoned set is still right.
        self.failed_dirs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether a flush of `dir` failed since the start.
    fn has_failed(&self, dir: &Path) -> bool {
        self.failed_dirs().contains(dir)
    }

    fn dir(&self, dir: &Path) -> io::Result<()> {
        if self.has_failed(dir) {
            return Err(io::Error::other(
                "an earlier flush of this directory failed; restart the server",
            ));
        }
        self.dir_syncs.fetch_add(1, Ordering::Relaxed);
        // One that could not even be opened (gone, too many open files) was not flushed at all,
        // so its next flush still counts.
        let open = open_dir(dir)?;
        let hooked = self.hook.as_ref().map_or(Ok(()), |h| h(Flush::Dir, dir));
        let flushed = hooked.and_then(|()| open.map_or(Ok(()), |open| open.sync_all()));
        if let Err(error) = &flushed {
            // Once per directory: every later attempt is refused above.
            if self.failed_dirs().insert(dir.to_path_buf()) {
                tracing::error!(
                    dir = %dir.display(),
                    %error,
                    "operator warning: the disk failed to store a change in this directory. The \
                     server does not rely on it again in this run: check the disk, then restart \
                     the server"
                );
            }
        }
        flushed
    }
}

/// Directories made here whose entry in their parent may not be on the disk yet, each with a
/// token of its own: a directory removed and made again while its parent was being flushed has a
/// new token, so the finished flush of the old one does not count for it.
#[derive(Default)]
struct DirLedger {
    next: u64,
    unflushed: HashMap<PathBuf, u64>,
}

impl DirLedger {
    fn mark(&mut self, dir: &Path) {
        self.next += 1;
        self.unflushed.insert(dir.to_path_buf(), self.next);
    }

    fn flushed(&mut self, dirs: &[(PathBuf, u64)]) {
        for (dir, token) in dirs {
            if self.unflushed.get(dir) == Some(token) {
                self.unflushed.remove(dir);
            }
        }
    }
}

/// Threads that flush files and directories at the same time when a log segment is settled. The
/// disk joins flushes that wait together; more threads would only crowd out the uploads.
const SETTLE_THREADS: usize = 4;

/// The file system store.
#[derive(Clone)]
pub struct FsStore {
    root: PathBuf,
    staging: PathBuf,
    dirs: Arc<Mutex<DirLedger>>,
    flusher: Flusher,
    /// Only in a serving process ([`FsStore::start_intake`]).
    intake: Option<Arc<Intake>>,
}

/// What an earlier process left in the intake log ([`FsStore::left_over`]).
pub struct LeftOver {
    segments: Vec<Found>,
}

impl LeftOver {
    /// The objects in the log; the caller looks up which of them the database knows.
    pub fn keys(&self) -> Vec<ObjectKey> {
        let keys: HashSet<ObjectKey> = self
            .segments
            .iter()
            .flat_map(|s| s.records.iter().map(|r| r.key))
            .collect();
        keys.into_iter().collect()
    }

    /// Segments, also those with nothing readable.
    pub fn segments(&self) -> usize {
        self.segments.len()
    }
}

/// A damaged part of the intake log kept for the operator ([`FsStore::old_damaged`]).
pub struct OldDamaged {
    pub path: PathBuf,
    /// The objects its readable records name.
    pub keys: Vec<ObjectKey>,
    /// Part of it cannot be read, so it may hold an object nobody can name.
    pub unreadable: bool,
}

impl FsStore {
    /// A store under `root`, staging under `staging` (same file system, so the rename is
    /// atomic). Leaves the staging area as it is: admin commands open the store beside a running
    /// server, whose uploads are in there. For the same reason it does not touch the intake log;
    /// without [`FsStore::start_intake`] every install takes the direct way.
    pub fn open(root: PathBuf, staging: PathBuf) -> io::Result<Self> {
        fs::create_dir_all(&root)?;
        fs::create_dir_all(&staging)?;
        Ok(Self {
            root,
            staging,
            dirs: Arc::default(),
            flusher: Flusher::default(),
            intake: None,
        })
    }

    /// Directory flushes so far.
    pub fn dir_syncs(&self) -> u64 {
        self.flusher.dir_syncs.load(Ordering::Relaxed)
    }

    /// Reads the intake log in `dir`, which it makes if needed. Only for the serving process,
    /// under the lock of the data folder.
    pub fn left_over(dir: &Path) -> io::Result<LeftOver> {
        if let Err(error) = intake::prepare(dir) {
            if dir.is_dir() {
                return Err(error);
            }
            // No directory, so no log either: the server starts without one (`Intake::start`).
            tracing::error!(%error, "making the directory of the intake log failed");
            return Ok(LeftOver {
                segments: Vec::new(),
            });
        }
        Ok(LeftOver {
            segments: intake::scan(dir)?,
        })
    }

    /// Writes the objects an earlier process left in the log again and starts a log to write to.
    /// `sizes` holds the size of every one of these objects the database knows, `recent` the
    /// objects stored last with their sizes.
    ///
    /// Each such file is written anew, never trusted: after a power failure it may be missing,
    /// empty or full of zeros. An object without a row was refused, deleted or never confirmed;
    /// it is left alone. Nothing is flushed here, which would take minutes on a slow disk: the
    /// segments stay and are settled in the background like any other.
    ///
    /// Nothing in the log says that its very last group was confirmed, so damage there looks like
    /// a write that never finished. The files of `recent` tell: if one is not whole, the segments
    /// that end like this (or else the newest) are kept as damaged.
    pub fn start_intake(
        &mut self,
        dir: &Path,
        left: LeftOver,
        sizes: &HashMap<ObjectKey, u64>,
        recent: &[(ObjectKey, u64)],
        options: IntakeOptions,
    ) -> io::Result<()> {
        self.flusher.hook.clone_from(&options.flush_hook);
        // The entries of `objects` and `intake`, should this start have made them.
        if let Some(parent) = dir.parent() {
            self.flusher.dir(parent)?;
        }
        let mut segments = left.segments;
        let mut latest: HashMap<ObjectKey, (usize, FoundRecord)> = HashMap::new();
        for (i, segment) in segments.iter().enumerate() {
            for record in &segment.records {
                latest.insert(record.key, (i, *record));
            }
        }
        // Whatever these records made directories for may still be missing on the disk, also
        // where the object itself is gone.
        {
            let mut dirs = self.dirs();
            for key in latest.keys() {
                for dir in self.ancestors(&self.object_dir(key)) {
                    if !dirs.unflushed.contains_key(&dir) && dir.is_dir() {
                        dirs.mark(&dir);
                    }
                }
            }
        }
        let mut wanted: Vec<Vec<FoundRecord>> = vec![Vec::new(); segments.len()];
        for (key, (i, record)) in latest {
            let Some(size) = sizes.get(&key) else {
                continue;
            };
            if record.kind == Kind::Forget {
                continue;
            }
            let problem = if !record.intact {
                Some("its content cannot be read")
            } else if record.len != *size {
                Some("its size is not the stored object's")
            } else {
                None
            };
            match problem {
                Some(problem) => {
                    tracing::error!(
                        segment = %segments[i].path.display(),
                        account = %key.account,
                        folder = %key.folder,
                        object = %key.id,
                        problem,
                        "operator warning: a stored object cannot be written again from the \
                         intake log; its file is left as it is"
                    );
                    segments[i].damage.get_or_insert_with(|| problem.into());
                }
                None => wanted[i].push(record),
            }
        }
        let objects: usize = wanted.iter().map(Vec::len).sum();
        if !segments.is_empty() {
            tracing::info!(
                segments = segments.len(),
                objects,
                "writing the objects of the intake log again; the server answers after that"
            );
        }
        let mut written = 0u64;
        for (segment, mut records) in segments.iter().zip(wanted) {
            if records.is_empty() {
                continue;
            }
            records.sort_by_key(|r| r.at);
            let mut file = fs::File::open(&segment.path)?;
            for record in records {
                let body = intake::read_content(&mut file, &record)?;
                let staged = self.staging_path()?;
                fs::write(&staged, body)?;
                self.place(&staged, &record.key)?;
                written += 1;
            }
        }
        if !segments.is_empty() {
            let mut lost = false;
            for (key, size) in recent {
                if self.is_whole(key, *size) {
                    continue;
                }
                lost = true;
                tracing::error!(
                    account = %key.account,
                    folder = %key.folder,
                    object = %key.id,
                    "operator warning: the file of an object stored shortly before the last stop \
                     is missing or damaged, and the intake log does not have it"
                );
            }
            if lost {
                let torn = segments.iter().any(|s| s.unreadable);
                let newest = segments.len() - 1;
                for (i, segment) in segments.iter_mut().enumerate() {
                    if segment.unreadable || (!torn && i == newest) {
                        let why = || "the file of a recent object is not whole".into();
                        segment.damage.get_or_insert_with(why);
                    }
                }
            }
        }
        for segment in &segments {
            if let Some(damage) = &segment.damage {
                tracing::error!(
                    segment = %segment.path.display(),
                    damage = damage.as_str(),
                    "operator warning: the intake log is damaged; confirmed uploads may be \
                     affected. Check the disk. The segment is kept with the ending .damaged"
                );
            }
        }
        if !segments.is_empty() {
            tracing::info!(
                segments = segments.len(),
                objects = written,
                "wrote the objects of the intake log again"
            );
        }
        self.intake = Some(Intake::start(
            dir.to_path_buf(),
            options,
            self.flusher.clone(),
            segments,
        )?);
        Ok(())
    }

    /// The background work of the intake log: replaces the active segment when it is due, then
    /// settles the replaced ones, oldest first. One with a failed flush is kept for the next start
    /// ([`intake`]); the others go on.
    pub fn maintain(&self, stop: &AtomicBool) {
        let Some(intake) = &self.intake else {
            return;
        };
        self.rotate(intake);
        while let Some(settling) = intake.next_due() {
            let started = Instant::now();
            let flushed = self.settle(intake, &settling, stop);
            if flushed.is_err() && stop.load(Ordering::Relaxed) {
                // Not settled, whether a flush failed or was not tried: the next start does it.
                return;
            }
            if let Err(error) = flushed {
                tracing::error!(
                    %error,
                    segment = settling.number,
                    "operator warning: the disk failed to store files of confirmed uploads. Check \
                     the disk, then restart the server: it keeps this part of the intake log until \
                     then and writes the files again from it"
                );
                intake.keep(settling.number);
                continue;
            }
            match intake.retire(settling.number) {
                Ok(()) => tracing::debug!(
                    objects = settling.keys.len(),
                    ms = started.elapsed().as_millis() as u64,
                    "intake segment settled"
                ),
                Err(Retire::NotFlushed(error)) => {
                    tracing::error!(
                        %error,
                        segment = settling.number,
                        "the files of this intake segment are stored and it was removed, but the \
                         removal could not be flushed; the log makes no further segment until the \
                         server is restarted, and small uploads take the slower direct way once \
                         the current one is full"
                    );
                    intake.keep(settling.number);
                }
                Err(Retire::StillThere(error)) => {
                    tracing::error!(%error, "deleting an intake segment failed; tried again shortly");
                    intake.postpone(settling.number);
                    return;
                }
            }
            if stop.load(Ordering::Relaxed) {
                return;
            }
        }
    }

    /// Whether the object's file has its size and begins like an object: after a power failure a
    /// file that was never flushed is missing, empty or full of zeros.
    pub fn is_whole(&self, key: &ObjectKey, size: u64) -> bool {
        let first = || -> io::Result<u8> {
            let mut file = fs::File::open(self.path(key))?;
            if file.metadata()?.len() != size {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            let mut first = [0];
            io::Read::read_exact(&mut file, &mut first)?;
            Ok(first[0])
        };
        first().is_ok_and(|byte| byte == OBJECT_VERSION)
    }

    /// Damaged parts of the intake log set aside before `before`.
    pub fn old_damaged(&self, before: SystemTime) -> io::Result<Vec<OldDamaged>> {
        let Some(intake) = &self.intake else {
            return Ok(Vec::new());
        };
        if !intake.dir().is_dir() {
            return Ok(Vec::new());
        }
        let found = intake::old_damaged(intake.dir(), before)?;
        let old = found.into_iter().map(|segment| OldDamaged {
            path: segment.path,
            keys: segment.records.iter().map(|r| r.key).collect(),
            unreadable: segment.unreadable,
        });
        Ok(old.collect())
    }

    /// Segments of the intake log on the disk (tests).
    pub fn intake_segments(&self) -> usize {
        self.intake.as_ref().map_or(0, |intake| intake.segments())
    }

    /// Installs waiting for the next group of the intake log (tests).
    pub fn intake_queued(&self) -> usize {
        self.intake.as_ref().map_or(0, |intake| intake.queued())
    }

    fn rotate(&self, intake: &Intake) {
        if let Err(error) = intake.rotate_if_due() {
            if intake.dir_failed() {
                tracing::error!(
                    %error,
                    "making an intake segment failed; there is no further one until the server is \
                     restarted, and small uploads take the slower direct way once the current one \
                     is full"
                );
            } else {
                tracing::error!(%error, "making an intake segment failed; tried again shortly");
            }
        }
    }

    /// Flushes the files of a segment, their directories, and the entries of every directory on
    /// the way that may still be missing on the disk. A file or directory that is gone was
    /// deleted since (its segment has every file in place, [`Intake::next_due`]).
    fn settle(&self, intake: &Intake, settling: &Settling, stop: &AtomicBool) -> io::Result<()> {
        let files: BTreeSet<PathBuf> = settling.keys.iter().map(|k| self.path(k)).collect();
        let dirs: BTreeSet<PathBuf> = settling.keys.iter().map(|k| self.object_dir(k)).collect();
        self.flush_all(intake, stop, files, |path| self.flush_file(path))?;
        let entries: Vec<(PathBuf, u64)> = {
            let ledger = self.dirs();
            let chain: BTreeSet<PathBuf> = dirs.iter().flat_map(|d| self.ancestors(d)).collect();
            chain
                .into_iter()
                .filter_map(|dir| {
                    ledger
                        .unflushed
                        .get(&dir)
                        .map(|token| (dir.clone(), *token))
                })
                .collect()
        };
        let mut all = dirs;
        all.extend(
            entries
                .iter()
                .filter_map(|(dir, _)| dir.parent().map(Path::to_path_buf)),
        );
        self.flush_all(intake, stop, all, |dir| self.flusher.dir(dir))?;
        self.dirs().flushed(&entries);
        Ok(())
    }

    /// Runs `flush` for each path on a few threads; a missing one counts as done. The active
    /// segment is still replaced in time while this runs.
    fn flush_all(
        &self,
        intake: &Intake,
        stop: &AtomicBool,
        paths: BTreeSet<PathBuf>,
        flush: impl Fn(&Path) -> io::Result<()> + Sync,
    ) -> io::Result<()> {
        let paths: Vec<PathBuf> = paths.into_iter().collect();
        let next = AtomicUsize::new(0);
        let (done, results) = mpsc::channel();
        std::thread::scope(|scope| {
            for _ in 0..SETTLE_THREADS.min(paths.len()) {
                let (done, next, paths, flush) = (done.clone(), &next, &paths, &flush);
                scope.spawn(move || {
                    let mut result = Ok(());
                    while let Some(path) = paths.get(next.fetch_add(1, Ordering::Relaxed)) {
                        if stop.load(Ordering::Relaxed) {
                            result = Err(io::ErrorKind::Interrupted.into());
                        } else {
                            result = not_found_ok(flush(path)).map_err(|e| {
                                io::Error::new(e.kind(), format!("{}: {e}", path.display()))
                            });
                        }
                        if result.is_err() {
                            // The others stop at their next path.
                            next.store(paths.len(), Ordering::Relaxed);
                            break;
                        }
                    }
                    let _ = done.send(result);
                });
            }
            drop(done);
            let mut all = Ok(());
            loop {
                match results.recv_timeout(Duration::from_millis(500)) {
                    Ok(result) => all = all.and(result),
                    Err(mpsc::RecvTimeoutError::Timeout) => self.rotate(intake),
                    Err(mpsc::RecvTimeoutError::Disconnected) => return all,
                }
            }
        })
    }

    fn flush_file(&self, path: &Path) -> io::Result<()> {
        // Windows flushes only through a handle that may write.
        let file = fs::OpenOptions::new().read(true).write(true).open(path)?;
        self.flusher.file(Flush::File, path, &file)
    }

    fn dirs(&self) -> MutexGuard<'_, DirLedger> {
        // Each change is a single insert or remove, so a poisoned ledger is still right.
        self.dirs.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `dir` and its parents below the root, deepest first.
    fn ancestors(&self, dir: &Path) -> Vec<PathBuf> {
        dir.ancestors()
            .take_while(|d| *d != self.root)
            .map(Path::to_path_buf)
            .collect()
    }

    /// Makes `dir` and every missing parent below the root and notes them in the ledger. Under
    /// its lock, so no install finds a directory present that is not noted yet.
    fn create_dirs(&self, dir: &Path) -> io::Result<()> {
        let mut ledger = self.dirs();
        let mut missing = false;
        for made in self.ancestors(dir) {
            if made.is_dir() {
                break;
            }
            ledger.mark(&made);
            missing = true;
        }
        if missing {
            fs::create_dir_all(dir)?;
        }
        Ok(())
    }

    /// Flushes the entry of `dir` and of each parent into the directory above it, where that has
    /// not happened yet.
    fn flush_entries(&self, dir: &Path) -> io::Result<()> {
        let chain = self.ancestors(dir);
        let entries: Vec<(PathBuf, u64)> = {
            let ledger = self.dirs();
            chain
                .into_iter()
                .filter_map(|dir| {
                    ledger
                        .unflushed
                        .get(&dir)
                        .map(|token| (dir.clone(), *token))
                })
                .collect()
        };
        for (made, _) in &entries {
            let parent = made
                .parent()
                .ok_or_else(|| io::Error::other("object directory without parent"))?;
            self.flusher.dir(parent)?;
        }
        self.dirs().flushed(&entries);
        Ok(())
    }

    /// Removes the directory tree `dir` and forgets which of its entries were not flushed. One
    /// that an upload made again meanwhile has a new token and stays noted.
    fn remove_tree(&self, dir: &Path) -> io::Result<()> {
        let inside: Vec<(PathBuf, u64)> = self
            .dirs()
            .unflushed
            .iter()
            .filter(|(path, _)| path.starts_with(dir))
            .map(|(path, token)| (path.clone(), *token))
            .collect();
        not_found_ok(fs::remove_dir_all(dir))?;
        self.dirs().flushed(&inside);
        Ok(())
    }

    /// Renames `staged` to its place without a flush.
    fn place(&self, staged: &Path, key: &ObjectKey) -> io::Result<()> {
        self.create_dirs(&self.object_dir(key))?;
        fs::rename(staged, self.path(key))
    }

    /// Appends the object to the intake log and puts it in place; `false` if it has to take the
    /// direct way.
    fn install_logged(
        &self,
        intake: &Arc<Intake>,
        staged: &Path,
        key: &ObjectKey,
    ) -> io::Result<bool> {
        if fs::metadata(staged)?.len() > intake.max_object() {
            return Ok(false);
        }
        match intake.append(*key, Kind::Object, fs::read(staged)?)? {
            Append::Logged(_placing) => self.place(staged, key).map(|()| true),
            Append::Direct => Ok(false),
        }
    }

    fn install_directly(&self, staged: &Path, key: &ObjectKey) -> io::Result<()> {
        let dir = self.object_dir(key);
        self.flush_file(staged)?;
        self.create_dirs(&dir)?;
        self.flush_entries(&dir)?;
        fs::rename(staged, self.path(key))?;
        self.flusher.dir(&dir)
    }

    fn folder_dir(&self, account: &AccountId, folder: &FolderId) -> PathBuf {
        self.root.join(account.to_hex()).join(folder.to_hex())
    }

    fn object_dir(&self, key: &ObjectKey) -> PathBuf {
        let id = key.id.to_hex();
        self.folder_dir(&key.account, &key.folder)
            .join(&id[0..2])
            .join(&id[2..4])
    }

    fn path(&self, key: &ObjectKey) -> PathBuf {
        self.object_dir(key).join(key.id.to_hex())
    }
}

/// How often the background work of the intake log looks for something to do.
const MAINTAIN_INTERVAL: Duration = Duration::from_secs(1);

/// Runs [`FsStore::maintain`] until shutdown, and returns only once it ended: the caller holds
/// the lock of the data folder until then.
pub async fn run_maintenance(store: FsStore, mut shutdown: tokio::sync::watch::Receiver<bool>) {
    let stop = Arc::new(AtomicBool::new(false));
    loop {
        tokio::select! {
            () = tokio::time::sleep(MAINTAIN_INTERVAL) => {}
            _ = shutdown.wait_for(|stop| *stop) => return,
        }
        let (store, stopping) = (store.clone(), stop.clone());
        let mut work = tokio::task::spawn_blocking(move || store.maintain(&stopping));
        let ending = tokio::select! {
            _ = &mut work => false,
            _ = async { shutdown.wait_for(|stop| *stop).await.map(|_| ()) } => true,
        };
        if ending {
            // What is not settled stays in the log for the next start.
            stop.store(true, Ordering::Relaxed);
            let _ = work.await;
            return;
        }
    }
}

/// Opens a directory to flush its entries (rename, create). `None` on Windows, which cannot open
/// directories as files; NTFS journals the rename itself, so there the flush is skipped.
fn open_dir(dir: &Path) -> io::Result<Option<fs::File>> {
    #[cfg(unix)]
    {
        fs::File::open(dir).map(Some)
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
        Ok(None)
    }
}

fn not_found_ok(result: io::Result<()>) -> io::Result<()> {
    match result {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

impl ObjectStore for FsStore {
    fn staging_path(&self) -> io::Result<PathBuf> {
        let mut name = [0u8; 16];
        OsEntropy
            .fill(&mut name)
            .map_err(|_| io::Error::other("no randomness for a staging name"))?;
        let name: String = name.iter().map(|b| format!("{b:02x}")).collect();
        Ok(self.staging.join(format!("{name}.part")))
    }

    fn install(&self, staged: &Path, key: &ObjectKey) -> io::Result<()> {
        if let Some(intake) = &self.intake {
            if self.install_logged(intake, staged, key)? {
                return Ok(());
            }
            if intake.holds(key) {
                // The log still has an older upload of this object, deleted since. Without this
                // record, a start after a crash would write that one over this file.
                match intake.append(*key, Kind::Forget, Vec::new())? {
                    Append::Logged(_placing) => {}
                    Append::Direct => {
                        return Err(io::Error::other("the intake log takes no record now"))
                    }
                }
            }
        }
        self.install_directly(staged, key)
    }

    fn open(&self, key: &ObjectKey) -> io::Result<fs::File> {
        fs::File::open(self.path(key))
    }

    fn delete(&self, key: &ObjectKey) -> io::Result<()> {
        not_found_ok(fs::remove_file(self.path(key)))
    }

    fn delete_folder(&self, account: &AccountId, folder: &FolderId) -> io::Result<()> {
        self.remove_tree(&self.folder_dir(account, folder))
    }

    fn delete_account(&self, account: &AccountId) -> io::Result<()> {
        self.remove_tree(&self.root.join(account.to_hex()))
    }

    fn walk(&self, visit: &mut dyn FnMut(ObjectKey, SystemTime)) -> io::Result<()> {
        for account in fs::read_dir(&self.root)? {
            let account = account?;
            let Ok(account_id) = AccountId::from_hex(&account.file_name().to_string_lossy()) else {
                continue;
            };
            for folder in read_dir_if_there(&account.path())? {
                let Ok(folder_id) = FolderId::from_hex(&folder.file_name().to_string_lossy())
                else {
                    continue;
                };
                for a in read_dir_if_there(&folder.path())? {
                    if !a.file_type()?.is_dir() {
                        continue;
                    }
                    for b in read_dir_if_there(&a.path())? {
                        if !b.file_type()?.is_dir() {
                            continue;
                        }
                        for object in read_dir_if_there(&b.path())? {
                            let Ok(id) = ObjectId::from_hex(&object.file_name().to_string_lossy())
                            else {
                                continue;
                            };
                            // Deleted since the directory was read: nothing to visit.
                            let modified = match object.metadata() {
                                Ok(meta) => meta.modified()?,
                                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                                Err(e) => return Err(e),
                            };
                            visit(
                                ObjectKey {
                                    account: account_id,
                                    folder: folder_id,
                                    id,
                                },
                                modified,
                            );
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

/// The entries of `dir`, none when it was deleted meanwhile: the walk runs beside uploads and
/// deletions, and one that stopped at the first missing directory would leave orphans for a day.
fn read_dir_if_there(dir: &Path) -> io::Result<Vec<fs::DirEntry>> {
    match fs::read_dir(dir) {
        Ok(entries) => entries.collect(),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(name: &str) -> PathBuf {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/.tmp/server-unit")
            .join(name);
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn install_open_walk_and_delete() {
        let root = temp_root("store");
        let store = FsStore::open(root.join("objects"), root.join("staging")).unwrap();
        let key = ObjectKey {
            account: AccountId::from_bytes([1; 16]),
            folder: FolderId::from_bytes([2; 16]),
            id: ObjectId::from_bytes([0xab; 32]),
        };
        let staged = store.staging_path().unwrap();
        fs::write(&staged, b"blob").unwrap();
        store.install(&staged, &key).unwrap();
        assert!(!staged.exists(), "the staging file moved");
        let path = store.path(&key);
        let parts: Vec<String> = path
            .strip_prefix(root.join("objects"))
            .unwrap()
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            parts,
            [
                "01".repeat(16),
                "02".repeat(16),
                "ab".into(),
                "ab".into(),
                "ab".repeat(32)
            ]
        );
        let mut text = String::new();
        io::Read::read_to_string(&mut store.open(&key).unwrap(), &mut text).unwrap();
        assert_eq!(text, "blob");
        let mut seen = Vec::new();
        store.walk(&mut |k, _| seen.push(k)).unwrap();
        assert_eq!(seen, vec![key]);
        store.delete(&key).unwrap();
        store.delete(&key).unwrap();
        assert!(store.open(&key).is_err());
        store.delete_folder(&key.account, &key.folder).unwrap();
        store.delete_account(&key.account).unwrap();
    }

    #[test]
    fn new_directories_are_flushed_into_their_parents_once() {
        let root = temp_root("dir-sync");
        let store = FsStore::open(root.join("objects"), root.join("staging")).unwrap();
        let account = AccountId::from_bytes([1; 16]);
        let folder = FolderId::from_bytes([2; 16]);
        let install = |id: [u8; 32]| {
            let key = ObjectKey {
                account,
                folder,
                id: ObjectId::from_bytes(id),
            };
            let staged = store.staging_path().unwrap();
            fs::write(&staged, b"blob").unwrap();
            let before = store.dir_syncs();
            store.install(&staged, &key).unwrap();
            assert!(store.path(&key).is_file());
            store.dir_syncs() - before
        };
        // Account, folder and both fan-out levels are new: four parents, then the directory
        // that received the rename.
        assert_eq!(install([0xab; 32]), 5);
        // Same directory: only the rename's flush.
        let mut id = [0xab; 32];
        id[31] = 0x01;
        assert_eq!(install(id), 1);
        // A new second level under a known first level: its parent, then the rename's flush.
        let mut id = [0xab; 32];
        id[1] = 0xcd;
        assert_eq!(install(id), 2);
        // After the folder's directory was removed (the folder was deleted), it is made and
        // flushed again: folder and both levels, then the rename's flush.
        store.delete_folder(&account, &folder).unwrap();
        assert_eq!(install([0xab; 32]), 4);
        let _ = fs::remove_dir_all(&root);
    }
}
