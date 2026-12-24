//! The intake log of the object store (ADR 0001, amendment 2026-12-24 "small uploads share a
//! log"): a write ahead log for small objects, so many of them become durable with one flush.
//!
//! Without it, every stored object costs flushes of its own: the file, its directory and, for a
//! new fan-out directory, that one's parents. On a disk that needs 40 ms per flush, that alone
//! limits a server to a few small files a second. With it, an install appends the object to the
//! log, waits for the log's flush and only then renames its file into place, without any flush.
//! Installs that wait at the same moment share one flush (group commit, no timer: an install
//! alone is written at once). The files themselves are flushed later, all at once in the
//! background ([`super::FsStore::maintain`]), and only then is their part of the log deleted.
//!
//! This module knows the log only: its files (segments), the shared flush, and which objects a
//! segment still protects. Paths of objects, flushing them and writing them again after a crash
//! are the store's part.
//!
//! **Segments.** `<data>/intake/<number>.log`, written one after the other. The active one takes
//! records; once it is large, holds many records or is old, a new one takes over. A segment is
//! made and flushed (its header and its directory entry) before it takes the first record, in
//! the background, so no upload pays for it.
//!
//! The file of a segment is filled with zeros ahead of the records, [`FILL`] bytes at a time. A
//! file that grows with every flush needs the file system's journal each time as well; with
//! ext4 that queues the log's flush and the database's behind each other.
//!
//! **A failed write or flush** ends its segment: after it, nobody can say what of the last group
//! is on the disk, and a second flush may report success for pages the kernel already gave up.
//! Every install of the group gets the error, the segment takes no further record, and what
//! it confirmed earlier stays protected until its files are flushed.
//!
//! **Order.** Segments are settled strictly from the oldest on, and the deletion is flushed. For
//! an object recorded twice (stored, deleted, stored again), the later record is therefore never
//! gone while the earlier one is still there, and "the last record counts" holds at every start.
//! An object whose earlier record is still in the log and which now takes the direct way gets a
//! [`Kind::Forget`] record first, for the same reason. Segments also take records in the order of
//! their numbers: only one is made at a time ([`Intake::rotate_when`]).
//!
//! **A segment whose files could not be flushed is kept** ([`Intake::keep`]) and never settled again
//! by this process. After a failed flush Linux counts the pages as clean, so the next flush of the
//! same file reports success although the data is not on the disk (security review 2026-12-24,
//! reproduced on ext4). Only the next start, which writes the files anew, may settle it. A later
//! segment that names one of its objects stays as well, or the older record would win at that
//! start; the others are settled as usual.
//!
//! **Damage.** Each record carries how far its segment was flushed when it was written. What
//! cannot be read below that point was confirmed once and is damage: it is reported, and the
//! segment is kept as `<number>.log.damaged`. What cannot be read above it is the torn end of a
//! write that nobody confirmed. Checksums include a random salt of the segment, so bytes inside
//! an uploaded object can never pass as a record.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use hangar_drive_crypto::{Entropy, OsEntropy};
use hangar_drive_protocol::ids::{AccountId, FolderId, ObjectId};
use sha2::{Digest, Sha256};

use super::{Flush, Flusher, ObjectKey};

/// How the intake log behaves. The defaults are what a serving process uses; tests shorten the
/// times and stop flushes.
#[derive(Clone)]
pub struct IntakeOptions {
    /// Largest object that goes through the log. Larger ones are written once and flushed
    /// directly: for them the bytes cost more than the flushes.
    pub max_object: u64,
    /// The active segment is replaced once it holds this many bytes.
    pub segment_bytes: u64,
    /// ... or this many records.
    pub segment_records: usize,
    /// ... or its first record is this old.
    pub rotate_after: Duration,
    /// A replaced segment waits this long before its files are flushed: by then the kernel has
    /// usually written them by itself.
    pub settle_after: Duration,
    /// Bytes all segments together may hold; beyond it objects take the direct way.
    pub max_bytes: u64,
    /// Records all segments together may hold; beyond it objects take the direct way.
    pub max_records: usize,
    /// Bytes one account may have in all segments together; beyond it only its own objects take
    /// the direct way, so one account cannot take the log from the others.
    pub max_account_bytes: u64,
    /// Records one account may have in all segments together.
    pub max_account_records: usize,
    /// Run the background work ([`super::run_maintenance`]).
    pub job: bool,
    /// Called before every flush (tests: count, hold or fail it).
    pub flush_hook: Option<super::FlushHook>,
}

impl Default for IntakeOptions {
    fn default() -> Self {
        Self {
            max_object: 256 << 10,
            segment_bytes: 64 << 20,
            segment_records: 4096,
            rotate_after: Duration::from_secs(60),
            settle_after: Duration::from_secs(45),
            max_bytes: 256 << 20,
            max_records: 32_768,
            max_account_bytes: 128 << 20,
            max_account_records: 16_384,
            job: true,
            flush_hook: None,
        }
    }
}

const FILE_MAGIC: &[u8; 8] = b"HDINTAKE";
const VERSION: u32 = 1;
/// Magic, version, 4 reserved bytes, segment number, salt, checksum.
const FILE_HEADER: usize = 8 + 4 + 4 + 8 + SALT + SUM;
const SALT: usize = 32;
const SUM: usize = 32;
const RECORD_MAGIC: &[u8; 4] = b"HDir";
/// Magic, kind, 3 reserved bytes, own offset, flushed offset, account, folder, object, content
/// length, checksum of the content, checksum of the header (with the segment's salt).
const RECORD_HEADER: usize = 4 + 1 + 3 + 8 + 8 + 16 + 16 + 32 + 8 + SUM + SUM;
/// How far a segment's file is filled with zeros ahead (module docs).
const FILL: usize = 4 << 20;
const SUFFIX: &str = ".log";
const DAMAGED: &str = ".log.damaged";
/// How long the background work waits after a failure (a segment that could not be made or
/// deleted), so a full disk does not fill the server's log too.
const RETRY: Duration = Duration::from_secs(30);

/// What a record says about its object.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    /// The object's content follows.
    Object,
    /// Earlier records of the object no longer count: its file is stored and flushed directly.
    Forget,
}

impl Kind {
    fn byte(self) -> u8 {
        match self {
            Self::Object => 1,
            Self::Forget => 2,
        }
    }

    fn of(byte: u8) -> Option<Self> {
        match byte {
            1 => Some(Self::Object),
            2 => Some(Self::Forget),
            _ => None,
        }
    }
}

/// Outcome of [`Intake::append`].
pub(super) enum Append {
    /// In the log and flushed. The guard keeps the segment until the file is in place.
    Logged(Placing),
    /// The log takes nothing now (full, or no segment to write to): use the direct way.
    Direct,
}

/// An object in the log whose file is not in place yet. While it exists, its segment is not
/// settled: a file still missing would look like a deleted one.
pub(super) struct Placing {
    intake: Arc<Intake>,
    number: u64,
}

impl Drop for Placing {
    fn drop(&mut self) {
        let mut state = self.intake.state();
        if let Some(segment) = state.segment(self.number) {
            segment.placing = segment.placing.saturating_sub(1);
        }
    }
}

/// A record waiting for the next group.
struct Waiting {
    ticket: u64,
    key: ObjectKey,
    kind: Kind,
    body: Vec<u8>,
    body_sum: [u8; SUM],
}

impl Waiting {
    fn len(&self) -> u64 {
        (RECORD_HEADER + self.body.len()) as u64
    }
}

/// How a group ended for one of its records.
enum Done {
    Logged(u64),
    NoSegment,
    Failed(io::ErrorKind, String),
}

/// Bytes and records of one account.
#[derive(Debug, Clone, Copy, Default)]
struct Usage {
    bytes: u64,
    records: usize,
}

impl Usage {
    fn add(&mut self, bytes: u64) {
        self.bytes += bytes;
        self.records += 1;
    }

    fn take(&mut self, other: Usage) {
        self.bytes = self.bytes.saturating_sub(other.bytes);
        self.records = self.records.saturating_sub(other.records);
    }
}

/// One segment and what it protects.
struct Segment {
    number: u64,
    path: PathBuf,
    len: u64,
    /// What it takes on the disk: its records and the zeros written ahead.
    size: u64,
    /// The object of each record, also of a group whose flush failed: such a record may have
    /// reached the disk.
    keys: Vec<ObjectKey>,
    accounts: HashMap<AccountId, Usage>,
    placing: usize,
    /// Part of it could not be read at the start: it is kept instead of deleted.
    damaged: bool,
}

struct Active {
    segment: Segment,
    file: Arc<fs::File>,
    salt: [u8; SALT],
    first_record: Option<Instant>,
}

struct Closed {
    segment: Segment,
    due: Instant,
    /// Not settled any more by this process (module docs).
    kept: bool,
}

#[derive(Default)]
struct State {
    active: Option<Active>,
    /// Oldest first.
    closed: VecDeque<Closed>,
    queue: Vec<Waiting>,
    done: HashMap<u64, Done>,
    /// A thread writes a group now.
    writing: bool,
    next_ticket: u64,
    next_number: u64,
    /// Making a segment failed: not again before this moment.
    retry_at: Option<Instant>,
    /// Records per object in all segments.
    pending: HashMap<ObjectKey, u32>,
    /// The size of all segments on the disk plus the records in the queue, and the number of
    /// records in both.
    bytes: u64,
    records: usize,
    /// The same per account.
    accounts: HashMap<AccountId, Usage>,
}

impl State {
    fn release_account(&mut self, account: &AccountId, usage: Usage) {
        if let Some(left) = self.accounts.get_mut(account) {
            left.take(usage);
            if left.records == 0 {
                self.accounts.remove(account);
            }
        }
    }

    fn segment(&mut self, number: u64) -> Option<&mut Segment> {
        if let Some(active) = &mut self.active {
            if active.segment.number == number {
                return Some(&mut active.segment);
            }
        }
        self.closed
            .iter_mut()
            .map(|c| &mut c.segment)
            .find(|s| s.number == number)
    }

    fn protect(&mut self, keys: &[ObjectKey]) {
        for key in keys {
            *self.pending.entry(*key).or_insert(0) += 1;
        }
    }

    fn release(&mut self, segment: &Segment) {
        for key in &segment.keys {
            if let Some(count) = self.pending.get_mut(key) {
                *count -= 1;
                if *count == 0 {
                    self.pending.remove(key);
                }
            }
        }
        self.bytes = self.bytes.saturating_sub(segment.size);
        self.records = self.records.saturating_sub(segment.keys.len());
        for (account, usage) in &segment.accounts {
            self.release_account(account, *usage);
        }
    }

    /// The active segment takes no further record.
    fn close_active(&mut self, settle_after: Duration) {
        if let Some(active) = self.active.take() {
            self.closed.push_back(Closed {
                segment: active.segment,
                due: Instant::now() + settle_after,
                kept: false,
            });
        }
    }
}

/// The oldest replaced segment, ready to be settled.
pub(super) struct Settling {
    pub number: u64,
    pub keys: Vec<ObjectKey>,
}

/// The log of a serving process.
pub(super) struct Intake {
    dir: PathBuf,
    options: IntakeOptions,
    flusher: Flusher,
    state: Mutex<State>,
    turn: Condvar,
    /// Held while a segment is made and becomes the active one; taken before `state`.
    rotating: Mutex<()>,
}

impl Intake {
    /// Takes over the segments found at the start and makes a new one to write to. Without room
    /// for one the server starts all the same: objects take the direct way until the background
    /// work could make a segment.
    pub fn start(
        dir: PathBuf,
        options: IntakeOptions,
        flusher: Flusher,
        found: Vec<Found>,
    ) -> io::Result<Arc<Self>> {
        let mut state = State {
            next_number: next_number(&dir)?,
            ..State::default()
        };
        for segment in found {
            let mut accounts: HashMap<AccountId, Usage> = HashMap::new();
            for record in &segment.records {
                let len = record.len.saturating_add(RECORD_HEADER as u64);
                accounts.entry(record.key.account).or_default().add(len);
            }
            for (account, usage) in &accounts {
                let sum = state.accounts.entry(*account).or_default();
                sum.bytes = sum.bytes.saturating_add(usage.bytes);
                sum.records += usage.records;
            }
            let segment = Segment {
                number: segment.number,
                path: segment.path,
                len: segment.len,
                size: segment.len,
                keys: segment.records.iter().map(|r| r.key).collect(),
                accounts,
                placing: 0,
                damaged: segment.damage.is_some(),
            };
            state.protect(&segment.keys);
            state.bytes += segment.size;
            state.records += segment.keys.len();
            state.closed.push_back(Closed {
                segment,
                due: Instant::now() + options.settle_after,
                kept: false,
            });
        }
        let intake = Arc::new(Self {
            dir,
            options,
            flusher,
            state: Mutex::new(state),
            turn: Condvar::new(),
            rotating: Mutex::new(()),
        });
        if let Err(error) = intake.rotate_when(|_| true) {
            let until = if intake.dir_failed() {
                "the server is restarted"
            } else {
                "one can be made"
            };
            tracing::error!(
                %error,
                "operator warning: no segment for the intake log could be made (is the disk \
                 full?); small uploads take the slower direct way until {until}"
            );
        }
        Ok(intake)
    }

    pub fn max_object(&self) -> u64 {
        self.options.max_object
    }

    fn state(&self) -> MutexGuard<'_, State> {
        // Every change under the lock is complete before anything in it can panic.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn wait<'a>(&self, state: MutexGuard<'a, State>) -> MutexGuard<'a, State> {
        self.turn
            .wait(state)
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether a record of `key` is still in the log.
    pub fn holds(&self, key: &ObjectKey) -> bool {
        self.state().pending.contains_key(key)
    }

    /// Appends one record and returns once it is flushed. Whoever finds no group under way writes
    /// every record waiting at that moment and flushes once for all of them.
    pub fn append(
        self: &Arc<Self>,
        key: ObjectKey,
        kind: Kind,
        body: Vec<u8>,
    ) -> io::Result<Append> {
        let body_sum = Sha256::digest(&body).into();
        // The retry of an upload whose flush just failed needs its `Forget` now, not once the
        // background work made the next segment.
        if kind == Kind::Forget && self.state().active.is_none() {
            self.rotate_when(|state| state.active.is_none())?;
        }
        let mut state = self.state();
        let len = (RECORD_HEADER + body.len()) as u64;
        // A `Forget` is needed for the direct way itself, so the limit does not hold it back.
        let account = state.accounts.get(&key.account).copied();
        let account = account.unwrap_or_default();
        let full = state.bytes + len > self.options.max_bytes
            || state.records >= self.options.max_records
            || account.bytes + len > self.options.max_account_bytes
            || account.records >= self.options.max_account_records
            // Overdue, so no other can be made: a start reads a segment as a whole, and one of
            // the size of the whole log could be more than the memory it may use.
            || state
                .active
                .as_ref()
                .is_some_and(|a| a.segment.len >= self.options.segment_bytes.saturating_mul(2));
        if state.active.is_none() || (full && kind == Kind::Object) {
            return Ok(Append::Direct);
        }
        let ticket = state.next_ticket;
        state.next_ticket += 1;
        state.bytes += len;
        state.records += 1;
        state.accounts.entry(key.account).or_default().add(len);
        state.queue.push(Waiting {
            ticket,
            key,
            kind,
            body,
            body_sum,
        });
        loop {
            match state.done.remove(&ticket) {
                Some(Done::Logged(number)) => {
                    return Ok(Append::Logged(Placing {
                        intake: self.clone(),
                        number,
                    }))
                }
                Some(Done::NoSegment) => return Ok(Append::Direct),
                Some(Done::Failed(kind, message)) => return Err(io::Error::new(kind, message)),
                None => {}
            }
            if state.writing {
                state = self.wait(state);
            } else {
                state = self.write_group(state);
            }
        }
    }

    /// Writes and flushes everything queued, without the lock while the disk works.
    fn write_group<'a>(&'a self, mut state: MutexGuard<'a, State>) -> MutexGuard<'a, State> {
        let group = std::mem::take(&mut state.queue);
        let Some(active) = &state.active else {
            for waiting in group {
                state.bytes = state.bytes.saturating_sub(waiting.len());
                state.records = state.records.saturating_sub(1);
                let mut usage = Usage::default();
                usage.add(waiting.len());
                state.release_account(&waiting.key.account, usage);
                state.done.insert(waiting.ticket, Done::NoSegment);
            }
            self.turn.notify_all();
            return state;
        };
        let (file, salt, filled) = (active.file.clone(), active.salt, active.segment.size);
        let (start, path) = (active.segment.len, active.segment.path.clone());
        state.writing = true;
        drop(state);

        // Ends the group as failed should anything below panic: the others must not wait forever.
        let mut turn = Turn {
            intake: self,
            group,
            filled,
            result: Err(io::Error::other("writing the intake log did not finish")),
        };
        turn.result = (|| {
            let mut bytes =
                Vec::with_capacity(turn.group.iter().map(|w| w.len() as usize).sum::<usize>());
            for waiting in &turn.group {
                let offset = start + bytes.len() as u64;
                bytes.extend_from_slice(&record_header(&salt, waiting, offset, start));
                bytes.extend_from_slice(&waiting.body);
            }
            let end = start + bytes.len() as u64;
            if end > filled {
                bytes.resize(bytes.len() + FILL, 0);
                turn.filled = end + FILL as u64;
            }
            (&*file).seek(SeekFrom::Start(start))?;
            (&*file).write_all(&bytes)?;
            self.flusher.file(Flush::Log, &path, &file)
        })();
        drop(turn);
        self.state()
    }

    /// Hands the group its result (see [`Turn`]).
    fn end_group(&self, group: Vec<Waiting>, filled: u64, result: &io::Result<()>) {
        let mut state = self.state();
        state.writing = false;
        let keys: Vec<ObjectKey> = group.iter().map(|w| w.key).collect();
        state.protect(&keys);
        let Some(active) = &mut state.active else {
            // Not reachable: only a finished group or `rotate`, which waits for it, takes the
            // active segment away. Nothing was confirmed.
            for waiting in group {
                let failed = Done::Failed(io::ErrorKind::Other, "no intake segment".into());
                state.done.insert(waiting.ticket, failed);
            }
            self.turn.notify_all();
            return;
        };
        let number = active.segment.number;
        let path = active.segment.path.clone();
        let written = group.iter().map(Waiting::len).sum::<u64>();
        let grown = filled.saturating_sub(active.segment.size);
        active.segment.len += written;
        active.segment.size = filled;
        active.segment.keys.extend(&keys);
        for waiting in &group {
            let accounts = &mut active.segment.accounts;
            let usage = accounts.entry(waiting.key.account).or_default();
            usage.add(waiting.len());
        }
        active.first_record.get_or_insert_with(Instant::now);
        if result.is_ok() {
            active.segment.placing += group.len();
        }
        // The records leave the queue and lie in the zeros written ahead, which count already.
        state.bytes = state.bytes.saturating_sub(written) + grown;
        match result {
            Ok(()) => {
                for waiting in group {
                    state.done.insert(waiting.ticket, Done::Logged(number));
                }
            }
            Err(error) => {
                tracing::error!(
                    segment = %path.display(),
                    uploads = group.len(),
                    %error,
                    "writing the intake log failed; its uploads are refused and the segment \
                     takes no further one"
                );
                for waiting in group {
                    state.done.insert(
                        waiting.ticket,
                        Done::Failed(error.kind(), format!("intake log: {error}")),
                    );
                }
                state.close_active(self.options.settle_after);
            }
        }
        self.turn.notify_all();
    }

    /// Whether a flush of the log's own directory failed. No segment is made then until the next
    /// start, since nobody could tell whether its entry reached the disk.
    pub fn dir_failed(&self) -> bool {
        self.flusher.has_failed(&self.dir)
    }

    /// Whether the kept segments alone use up the log. They only go with the next start, so each
    /// further segment would grow it beyond its limit.
    fn blocked(&self, state: &State) -> bool {
        let kept = state.closed.iter().filter(|closed| closed.kept);
        let (bytes, records) = kept.fold((0, 0), |(bytes, records), closed| {
            let segment = &closed.segment;
            (bytes + segment.size, records + segment.keys.len())
        });
        bytes + (FILE_HEADER + FILL) as u64 > self.options.max_bytes
            || records >= self.options.max_records
    }

    /// Replaces the active segment if it is due, or makes one if a failure left none.
    pub fn rotate_if_due(&self) -> io::Result<()> {
        if self.dir_failed() {
            return Ok(());
        }
        self.rotate_when(|state| {
            let wait = state.retry_at.is_some_and(|at| Instant::now() < at);
            !wait
                && !self.blocked(state)
                && state.active.as_ref().is_none_or(|active| {
                    active.segment.len >= self.options.segment_bytes
                        || active.segment.keys.len() >= self.options.segment_records
                        || active
                            .first_record
                            .is_some_and(|at| at.elapsed() >= self.options.rotate_after)
                })
        })
    }

    /// Makes the next segment and lets it take over if `due` says so. One at a time, from the
    /// number to the takeover: two at once could become active in the wrong order, and at the
    /// next start the older record of an object would count (security review 2026-12-24, M1).
    /// `due` is asked under that lock, since another thread may just have made one.
    fn rotate_when(&self, due: impl FnOnce(&State) -> bool) -> io::Result<()> {
        // The guarded value is empty, so a panic while it was held left nothing half done.
        let _one = self.rotating.lock().unwrap_or_else(PoisonError::into_inner);
        let number = {
            let mut state = self.state();
            if !due(&state) {
                return Ok(());
            }
            state.next_number += 1;
            state.next_number - 1
        };
        // Made without the lock of the state: uploads go on into the old segment meanwhile.
        let fresh = match create_segment(&self.dir, number, &self.flusher) {
            Ok(fresh) => fresh,
            Err(error) => {
                self.state().retry_at = Some(Instant::now() + RETRY);
                return Err(error);
            }
        };
        let mut state = self.state();
        state.retry_at = None;
        while state.writing {
            state = self.wait(state);
        }
        state.close_active(self.options.settle_after);
        state.bytes += fresh.segment.size;
        state.active = Some(fresh);
        Ok(())
    }

    /// The oldest replaced segment not kept, if its time has come and all its files are in place.
    /// While the log holds more than half of what it, or one account in it, may hold, the wait is
    /// cut short.
    pub fn next_due(&self) -> Option<Settling> {
        let mut state = self.state();
        let options = &self.options;
        let pressed = state.bytes > options.max_bytes / 2
            || state.records > options.max_records / 2
            || state.accounts.values().any(|account| {
                account.bytes > options.max_account_bytes / 2
                    || account.records > options.max_account_records / 2
            });
        // A segment that names an object of a kept one stays too (module docs).
        let mut held: HashSet<ObjectKey> = HashSet::new();
        for closed in &mut state.closed {
            if !closed.kept {
                closed.kept = closed.segment.keys.iter().any(|key| held.contains(key));
            }
            if !closed.kept {
                break;
            }
            held.extend(&closed.segment.keys);
        }
        let oldest = state.closed.iter().find(|closed| !closed.kept)?;
        let due = pressed || oldest.due <= Instant::now();
        (due && oldest.segment.placing == 0).then(|| Settling {
            number: oldest.segment.number,
            keys: oldest.segment.keys.clone(),
        })
    }

    /// Deletes the oldest segment, whose files are all flushed now. The deletion is flushed
    /// before its objects count as gone from the log: a segment that came back after a power
    /// failure would otherwise write old content over newer files.
    pub fn retire(&self, number: u64) -> Result<(), Retire> {
        let (path, damaged) = {
            let mut state = self.state();
            let Some(segment) = state.segment(number) else {
                return Ok(());
            };
            (segment.path.clone(), segment.damaged)
        };
        let gone = if damaged {
            // Its 30 days start now (`retention::clear_damaged`), however old it is. Only the time
            // depends on it, so an error does not keep the segment.
            let file = fs::OpenOptions::new().write(true).open(&path);
            if let Err(error) = file.and_then(|file| file.set_modified(SystemTime::now())) {
                tracing::warn!(%error, "setting the time of a damaged intake segment failed");
            }
            fs::rename(&path, self.dir.join(format!("{number:016x}{DAMAGED}")))
        } else {
            fs::remove_file(&path)
        };
        super::not_found_ok(gone).map_err(Retire::StillThere)?;
        self.flusher.dir(&self.dir).map_err(Retire::NotFlushed)?;
        let mut state = self.state();
        let at = state.closed.iter().position(|c| c.segment.number == number);
        if let Some(closed) = at.and_then(|at| state.closed.remove(at)) {
            state.release(&closed.segment);
        }
        Ok(())
    }

    /// The segment is flushed but its file could not be deleted: try again later.
    pub fn postpone(&self, number: u64) {
        self.change_closed(number, |closed| closed.due = Instant::now() + RETRY);
    }

    /// Something of the segment could not be flushed: only a new start may settle it.
    pub fn keep(&self, number: u64) {
        self.change_closed(number, |closed| closed.kept = true);
    }

    fn change_closed(&self, number: u64, change: impl FnOnce(&mut Closed)) {
        let mut state = self.state();
        let mut closed = state.closed.iter_mut();
        if let Some(closed) = closed.find(|c| c.segment.number == number) {
            change(closed);
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn queued(&self) -> usize {
        self.state().queue.len()
    }

    /// Segments still on the disk, the active one included.
    pub fn segments(&self) -> usize {
        let state = self.state();
        state.closed.len() + usize::from(state.active.is_some())
    }
}

/// Why a settled segment was not deleted.
pub(super) enum Retire {
    /// Its file could not be removed; trying again is safe.
    StillThere(io::Error),
    /// It is removed (or set aside as damaged), but that could not be flushed. It counts as part
    /// of the log until the next start, since a power failure could bring it back.
    NotFlushed(io::Error),
}

/// The right to write one group; hands out its result when dropped.
struct Turn<'a> {
    intake: &'a Intake,
    group: Vec<Waiting>,
    filled: u64,
    result: io::Result<()>,
}

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        self.intake
            .end_group(std::mem::take(&mut self.group), self.filled, &self.result);
    }
}

fn record_header(
    salt: &[u8; SALT],
    waiting: &Waiting,
    offset: u64,
    flushed: u64,
) -> [u8; RECORD_HEADER] {
    let mut header = Vec::with_capacity(RECORD_HEADER);
    header.extend_from_slice(RECORD_MAGIC);
    header.extend_from_slice(&[waiting.kind.byte(), 0, 0, 0]);
    header.extend_from_slice(&offset.to_le_bytes());
    header.extend_from_slice(&flushed.to_le_bytes());
    header.extend_from_slice(waiting.key.account.as_bytes());
    header.extend_from_slice(waiting.key.folder.as_bytes());
    header.extend_from_slice(waiting.key.id.as_bytes());
    header.extend_from_slice(&(waiting.body.len() as u64).to_le_bytes());
    header.extend_from_slice(&waiting.body_sum);
    let sum = salted(salt, &header);
    let mut out = [0u8; RECORD_HEADER];
    out[..RECORD_HEADER - SUM].copy_from_slice(&header);
    out[RECORD_HEADER - SUM..].copy_from_slice(&sum);
    out
}

fn salted(salt: &[u8], bytes: &[u8]) -> [u8; SUM] {
    Sha256::new()
        .chain_update(salt)
        .chain_update(bytes)
        .finalize()
        .into()
}

fn create_segment(dir: &Path, number: u64, flusher: &Flusher) -> io::Result<Active> {
    let mut salt = [0u8; SALT];
    OsEntropy
        .fill(&mut salt)
        .map_err(|_| io::Error::other("no randomness for an intake segment"))?;
    let mut header = Vec::with_capacity(FILE_HEADER);
    header.extend_from_slice(FILE_MAGIC);
    header.extend_from_slice(&VERSION.to_le_bytes());
    header.extend_from_slice(&[0; 4]);
    header.extend_from_slice(&number.to_le_bytes());
    header.extend_from_slice(&salt);
    let sum = salted(&[], &header);
    header.extend_from_slice(&sum);

    // Missing only if the start had no room for it.
    prepare(dir)?;
    let path = dir.join(format!("{number:016x}{SUFFIX}"));
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(&path)?;
    let len = header.len() as u64;
    header.resize(header.len() + FILL, 0);
    let written = (&file)
        .write_all(&header)
        .and_then(|()| flusher.file(Flush::Log, &path, &file))
        .and_then(|()| flusher.dir(dir));
    if let Err(error) = written {
        // Or every try on a full disk would leave some of it behind.
        drop(file);
        let _ = fs::remove_file(&path);
        return Err(error);
    }
    Ok(Active {
        segment: Segment {
            number,
            path,
            len,
            size: len + FILL as u64,
            keys: Vec::new(),
            accounts: HashMap::new(),
            placing: 0,
            damaged: false,
        },
        file: Arc::new(file),
        salt,
        first_record: None,
    })
}

/// Makes the directory of the log, private to the server's user.
pub(super) fn prepare(dir: &Path) -> io::Result<()> {
    if !dir.is_dir() {
        fs::create_dir_all(dir)?;
    }
    crate::private_dir(dir)
}

/// The number in a segment's file name, and whether it is a kept damaged one.
fn number_of(name: &str) -> Option<(u64, bool)> {
    let (number, damaged) = match name.strip_suffix(DAMAGED) {
        Some(number) => (number, true),
        None => (name.strip_suffix(SUFFIX)?, false),
    };
    Some((u64::from_str_radix(number, 16).ok()?, damaged))
}

fn next_number(dir: &Path) -> io::Result<u64> {
    let mut next = 1;
    if !dir.is_dir() {
        return Ok(next);
    }
    for entry in fs::read_dir(dir)? {
        if let Some((number, _)) = number_of(&entry?.file_name().to_string_lossy()) {
            next = next.max(number.saturating_add(1));
        }
    }
    Ok(next)
}

/// A record found at the start.
#[derive(Debug, Clone, Copy)]
pub(super) struct FoundRecord {
    pub key: ObjectKey,
    pub kind: Kind,
    /// Where the content begins in the segment's file.
    pub at: u64,
    pub len: u64,
    /// The content matches its checksum.
    pub intact: bool,
}

/// A segment found at the start.
#[derive(Debug)]
pub(super) struct Found {
    pub number: u64,
    pub path: PathBuf,
    pub len: u64,
    pub records: Vec<FoundRecord>,
    /// What of the confirmed part could not be read.
    pub damage: Option<String>,
    /// Some part, confirmed or not, could not be read: nobody can say whose content it is.
    pub unreadable: bool,
}

/// Reads every segment an earlier process left behind, oldest first. One that never took a
/// record is deleted, or each start would leave one more: a file that ends within its own header
/// or holds only zeros (being made when the process ended), and one with a header and nothing
/// but zeros behind it.
pub(super) fn scan(dir: &Path) -> io::Result<Vec<Found>> {
    let mut numbers = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if let Some((number, false)) = number_of(&entry.file_name().to_string_lossy()) {
            numbers.push((number, entry.path()));
        }
    }
    numbers.sort();
    let mut found = Vec::new();
    for (number, path) in numbers {
        match read_segment(number, &path)? {
            Some(s) if !s.records.is_empty() || s.unreadable => found.push(s),
            _ => fs::remove_file(&path)?,
        }
    }
    Ok(found)
}

fn read_segment(number: u64, path: &Path) -> io::Result<Option<Found>> {
    let bytes =
        fs::read(path).map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", path.display())))?;
    scan_segment(number, path, &bytes)
}

/// The damaged segments in `dir` that were set aside before `before`.
pub(super) fn old_damaged(dir: &Path, before: SystemTime) -> io::Result<Vec<Found>> {
    let mut found = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let Some((number, true)) = number_of(&entry.file_name().to_string_lossy()) else {
            continue;
        };
        if entry.metadata()?.modified()? < before {
            // Nothing but zeros holds nothing.
            found.extend(read_segment(number, &entry.path())?);
        }
    }
    Ok(found)
}

fn scan_segment(number: u64, path: &Path, bytes: &[u8]) -> io::Result<Option<Found>> {
    let mut found = Found {
        number,
        path: path.to_path_buf(),
        len: bytes.len() as u64,
        records: Vec::new(),
        damage: None,
        unreadable: false,
    };
    let header = bytes.get(..FILE_HEADER);
    let valid = header.filter(|h| salted(&[], &h[..FILE_HEADER - SUM]) == h[FILE_HEADER - SUM..]);
    let Some(header) = valid else {
        // Zeros only: the size reached the disk, the first flush did not. No record was taken.
        if bytes.len() <= FILE_HEADER || bytes.iter().all(|b| *b == 0) {
            return Ok(None);
        }
        found.damage = Some("its header cannot be read".into());
        found.unreadable = true;
        return Ok(Some(found));
    };
    if header[8..12] != VERSION.to_le_bytes() {
        return Err(io::Error::other(format!(
            "{}: written by a newer server; start that version again",
            path.display()
        )));
    }
    let salt = &header[24..24 + SALT];

    // Unreadable parts by their offset; which of them are damage is known at the end.
    let mut broken = Vec::new();
    let mut flushed = FILE_HEADER as u64;
    let mut end = bytes.len() as u64;
    let mut pos = FILE_HEADER;
    while pos < bytes.len() {
        let Some((record, mark)) = read_header(salt, bytes, pos) else {
            if bytes[pos..].iter().all(|b| *b == 0) {
                // Filled ahead, not used yet.
                end = pos as u64;
                break;
            }
            broken.push(pos as u64);
            found.unreadable = true;
            // The next readable record, if any.
            match (pos + 1..bytes.len()).find(|&at| read_header(salt, bytes, at).is_some()) {
                Some(next) => {
                    pos = next;
                    continue;
                }
                None => break,
            }
        };
        flushed = flushed.max(mark);
        if !record.intact {
            broken.push(pos as u64);
        }
        found.records.push(record);
        // A content cut off by the end of the file ends the loop here.
        pos = usize::try_from(record.at.saturating_add(record.len)).unwrap_or(usize::MAX);
    }
    if end < flushed {
        // Zeros where a later record says there was a confirmed one.
        broken.push(end);
    }
    let damaged: Vec<u64> = broken.iter().copied().filter(|at| *at < flushed).collect();
    if let Some(first) = damaged.first() {
        found.damage = Some(format!(
            "{} confirmed part(s) cannot be read, the first at byte {first}",
            damaged.len()
        ));
    } else if let Some(torn) = broken.first() {
        tracing::info!(
            segment = %path.display(),
            from = torn,
            "the intake log ends in a write that was never confirmed; it is left out"
        );
    }
    Ok(Some(found))
}

/// The record at `pos` and how far the segment was flushed when it was written, if its header is
/// readable and belongs exactly there.
fn read_header(salt: &[u8], bytes: &[u8], pos: usize) -> Option<(FoundRecord, u64)> {
    let header = bytes.get(pos..pos.checked_add(RECORD_HEADER)?)?;
    if &header[..4] != RECORD_MAGIC {
        return None;
    }
    let (fields, sum) = header.split_at(RECORD_HEADER - SUM);
    if salted(salt, fields) != sum {
        return None;
    }
    let number = |at: usize| Some(u64::from_le_bytes(fields.get(at..at + 8)?.try_into().ok()?));
    if number(8)? != pos as u64 {
        return None;
    }
    let len = number(88)?;
    let at = (pos + RECORD_HEADER) as u64;
    let end = usize::try_from(at.checked_add(len)?).ok()?;
    let body_sum = &fields[96..96 + SUM];
    let intact = bytes
        .get(pos + RECORD_HEADER..end)
        .is_some_and(|body| Sha256::digest(body).as_slice() == body_sum);
    let record = FoundRecord {
        key: ObjectKey {
            account: AccountId::from_slice(&fields[24..40])?,
            folder: FolderId::from_slice(&fields[40..56])?,
            id: ObjectId::from_slice(&fields[56..88])?,
        },
        kind: Kind::of(fields[4])?,
        at,
        len,
        intact,
    };
    Some((record, number(16)?))
}

/// Reads the content of `record` again from its segment.
pub(super) fn read_content(segment: &mut fs::File, record: &FoundRecord) -> io::Result<Vec<u8>> {
    segment.seek(SeekFrom::Start(record.at))?;
    let mut body = Vec::new();
    let read = Read::take(&mut *segment, record.len).read_to_end(&mut body)?;
    if read as u64 != record.len {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/.tmp/server-unit/intake")
            .join(name);
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn key(n: u8) -> ObjectKey {
        ObjectKey {
            account: AccountId::from_bytes([1; 16]),
            folder: FolderId::from_bytes([2; 16]),
            id: ObjectId::from_bytes([n; 32]),
        }
    }

    fn start(dir: &Path, options: IntakeOptions) -> Arc<Intake> {
        Intake::start(dir.into(), options, Flusher::default(), scan(dir).unwrap()).unwrap()
    }

    fn rotate(log: &Intake) {
        log.rotate_when(|_| true).unwrap();
    }

    fn at_once() -> IntakeOptions {
        IntakeOptions {
            settle_after: Duration::ZERO,
            ..IntakeOptions::default()
        }
    }

    fn append(log: &Arc<Intake>, n: u8, body: &[u8]) -> Placing {
        match log.append(key(n), Kind::Object, body.to_vec()).unwrap() {
            Append::Logged(placing) => placing,
            Append::Direct => panic!("the log takes records"),
        }
    }

    fn contents(segment: &Found) -> Vec<(ObjectKey, Vec<u8>)> {
        let mut file = fs::File::open(&segment.path).unwrap();
        segment
            .records
            .iter()
            .filter(|r| r.intact)
            .map(|r| (r.key, read_content(&mut file, r).unwrap()))
            .collect()
    }

    #[test]
    fn records_read_back_in_order() {
        let dir = dir("read-back");
        let log = start(&dir, at_once());
        append(&log, 1, b"one");
        append(&log, 2, b"");
        append(&log, 1, b"one again");
        let found = scan(&dir).unwrap();
        assert_eq!(found.len(), 1);
        assert!(found[0].damage.is_none());
        assert_eq!(
            contents(&found[0]),
            [
                (key(1), b"one".to_vec()),
                (key(2), Vec::new()),
                (key(1), b"one again".to_vec())
            ]
        );
    }

    #[test]
    fn a_segment_is_not_settled_while_a_file_is_still_being_placed() {
        // The file is not there yet; settling now would take it for a deleted one and drop the
        // only durable copy.
        let dir = dir("placing");
        let log = start(&dir, at_once());
        let placing = append(&log, 1, b"one");
        let other = append(&log, 2, b"two");
        rotate(&log);
        assert!(log.next_due().is_none());
        drop(other);
        assert!(log.next_due().is_none());
        drop(placing);
        let due = log.next_due().unwrap();
        assert_eq!(due.keys, [key(1), key(2)]);
        assert!(log.holds(&key(1)));
        assert!(log.retire(due.number).is_ok());
        assert!(!log.holds(&key(1)));
        let files = fs::read_dir(&dir).unwrap().count();
        assert_eq!((log.segments(), files), (1, 1));
    }

    #[test]
    fn a_segment_counts_until_its_deletion_is_flushed() {
        let dir = dir("deletion");
        let armed = Arc::new(Mutex::new(None::<PathBuf>));
        let gone_first = Arc::new(Mutex::new(None::<bool>));
        let (path, seen, intake) = (armed.clone(), gone_first.clone(), dir.clone());
        let hook: super::super::FlushHook = Arc::new(move |what, flushed| {
            if what == Flush::Dir && flushed == intake {
                if let Some(segment) = &*path.lock().unwrap() {
                    *seen.lock().unwrap() = Some(!segment.exists());
                    return Err(io::Error::other("no flush (test)"));
                }
            }
            Ok(())
        });
        let flusher = Flusher {
            hook: Some(hook),
            ..Flusher::default()
        };
        let log = Intake::start(dir.clone(), at_once(), flusher, Vec::new()).unwrap();
        append(&log, 1, b"one");
        rotate(&log);
        let due = log.next_due().unwrap();
        *armed.lock().unwrap() = Some(dir.join(format!("{:016x}{SUFFIX}", due.number)));
        assert!(log.retire(due.number).is_err());
        assert_eq!(*gone_first.lock().unwrap(), Some(true), "flushed after it");
        assert!(log.holds(&key(1)), "it may come back after a power failure");
        assert_eq!(log.segments(), 2);
    }

    #[test]
    fn the_time_of_a_damaged_segment_starts_when_it_is_set_aside() {
        let dir = dir("damaged-age");
        append(&start(&dir, at_once()), 1, b"one");
        let mut found = scan(&dir).unwrap();
        found[0].damage = Some("test".into());
        let day = Duration::from_secs(86_400);
        let file = fs::File::options().write(true).open(&found[0].path);
        let written = SystemTime::now() - day * 40;
        file.unwrap().set_modified(written).unwrap();
        let log = Intake::start(dir.clone(), at_once(), Flusher::default(), found).unwrap();
        let due = log.next_due().unwrap();
        assert!(log.retire(due.number).is_ok());
        let old = |days: u32| {
            old_damaged(&dir, SystemTime::now() - day * days)
                .unwrap()
                .len()
        };
        assert_eq!(old(30), 0);
        let soon = SystemTime::now() + day;
        assert_eq!(old_damaged(&dir, soon).unwrap().len(), 1);
    }

    #[test]
    fn no_segment_is_tried_after_a_failed_flush_of_the_directory() {
        let dir = dir("dir-failed");
        let made = Arc::new(Mutex::new(0));
        let failing = Arc::new(Mutex::new(false));
        let (count, fail) = (made.clone(), failing.clone());
        let hook: super::super::FlushHook = Arc::new(move |what, path| {
            if what == Flush::Log && path.to_string_lossy().ends_with(SUFFIX) {
                *count.lock().unwrap() += 1;
            }
            match what == Flush::Dir && *fail.lock().unwrap() {
                true => Err(io::Error::other("no flush (test)")),
                false => Ok(()),
            }
        });
        let flusher = Flusher {
            hook: Some(hook),
            ..Flusher::default()
        };
        let options = IntakeOptions {
            rotate_after: Duration::ZERO,
            ..at_once()
        };
        let log = Intake::start(dir, options, flusher, Vec::new()).unwrap();
        append(&log, 1, b"one");
        *failing.lock().unwrap() = true;
        assert!(log.rotate_if_due().is_err());
        *failing.lock().unwrap() = false;
        *made.lock().unwrap() = 0;
        // The wait after a failure is over.
        log.state().retry_at = None;
        assert!(log.rotate_if_due().is_ok(), "nothing to report again");
        assert_eq!(*made.lock().unwrap(), 0);
        append(&log, 2, b"two");
    }

    #[test]
    fn a_segment_that_cannot_be_replaced_does_not_grow_for_ever() {
        // A start reads each segment as a whole, so one must stay well below the memory.
        let options = IntakeOptions {
            segment_bytes: 1000,
            ..at_once()
        };
        let log = start(&dir("no-replacement"), options);
        let mut logged = 0;
        for n in 0..20 {
            match log.append(key(n), Kind::Object, vec![n; 300]).unwrap() {
                Append::Logged(_) => logged += 1,
                Append::Direct => break,
            }
        }
        assert!((3..8).contains(&logged), "{logged}");
    }

    #[test]
    fn the_log_counts_what_its_files_take_on_the_disk() {
        let dir = dir("size");
        let log = start(&dir, at_once());
        let on_disk = || -> u64 {
            let files = fs::read_dir(&dir).unwrap();
            files.map(|e| e.unwrap().metadata().unwrap().len()).sum()
        };
        assert_eq!(log.state().bytes, on_disk());
        // More than the zeros written ahead hold.
        for n in 0..20 {
            append(&log, n, &vec![n; 256 << 10]);
            assert_eq!(log.state().bytes, on_disk(), "{n}");
        }
        rotate(&log);
        assert_eq!(log.state().bytes, on_disk());
        let due = log.next_due().unwrap();
        assert!(log.retire(due.number).is_ok());
        assert_eq!(log.state().bytes, on_disk());
        assert_eq!(log.state().records, 0);
        assert!(log.state().accounts.is_empty());
    }

    #[test]
    fn segments_go_strictly_oldest_first() {
        let dir = dir("order");
        let log = start(&dir, at_once());
        let first = append(&log, 1, b"old");
        rotate(&log);
        drop(append(&log, 1, b"new"));
        rotate(&log);
        assert!(log.next_due().is_none(), "the newer one waits as well");
        drop(first);
        let oldest = log.next_due().unwrap();
        assert!(log.retire(oldest.number).is_ok());
        assert!(log.holds(&key(1)), "the newer record still counts");
        let left = scan(&dir).unwrap();
        assert_eq!(contents(&left[0]), [(key(1), b"new".to_vec())]);
    }

    #[test]
    fn segments_become_active_in_the_order_of_their_numbers() {
        // The first of two rotations at once is held in the flush of its new segment.
        let dir = dir("rotations");
        let held = Arc::new(Mutex::new(None::<u64>));
        let (arrive, arrived) = std::sync::mpsc::channel();
        let (go, wait) = std::sync::mpsc::channel::<()>();
        let ends = Mutex::new((arrive, wait));
        let which = held.clone();
        let hook: super::super::FlushHook = Arc::new(move |what, path| {
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            let number = number_of(&name).map(|(number, _)| number);
            let here = number.is_some() && *which.lock().unwrap() == number;
            if what == Flush::Log && here {
                // Only the flush that makes it, not those of its records.
                *which.lock().unwrap() = None;
                let ends = ends.lock().unwrap();
                let _ = ends.0.send(());
                let _ = ends.1.recv_timeout(Duration::from_secs(30));
            }
            Ok(())
        });
        let flusher = Flusher {
            hook: Some(hook),
            ..Flusher::default()
        };
        let log = Intake::start(dir.clone(), at_once(), flusher, Vec::new()).unwrap();
        *held.lock().unwrap() = Some(2);
        let start_rotating = |log: &Arc<Intake>| {
            let log = log.clone();
            std::thread::spawn(move || rotate(&log))
        };
        let first = start_rotating(&log);
        arrived.recv_timeout(Duration::from_secs(30)).unwrap();
        let second = start_rotating(&log);
        // Long enough for the second to overtake the first, if it can.
        std::thread::sleep(Duration::from_millis(300));
        append(&log, 1, b"old");
        go.send(()).unwrap();
        first.join().unwrap();
        second.join().unwrap();
        append(&log, 1, b"new");
        let last = scan(&dir).unwrap().iter().flat_map(contents).next_back();
        assert_eq!(last, Some((key(1), b"new".to_vec())));
    }

    #[test]
    fn a_torn_end_is_left_out_without_an_alarm() {
        let dir = dir("torn");
        let log = start(&dir, at_once());
        append(&log, 1, b"one");
        let whole = log.state().active.as_ref().unwrap().segment.len as usize;
        append(&log, 2, b"two");
        let path = scan(&dir).unwrap()[0].path.clone();
        let mut bytes = fs::read(&path).unwrap();
        bytes.truncate(whole + RECORD_HEADER + 3);
        for cut in [whole + 1, whole + RECORD_HEADER, bytes.len() - 1] {
            let found = scan_segment(1, &path, &bytes[..cut]).unwrap().unwrap();
            assert!(found.damage.is_none(), "cut at {cut}");
            assert_eq!(found.records.iter().filter(|r| r.intact).count(), 1);
        }
        // The size reached the disk, the content did not.
        let mut zeros = bytes.clone();
        zeros[whole..].fill(0);
        let found = scan_segment(1, &path, &zeros).unwrap().unwrap();
        assert!(found.damage.is_none());
        assert_eq!(found.records.len(), 1);
    }

    #[test]
    fn damage_below_the_flushed_point_is_reported_and_costs_no_other_record() {
        let dir = dir("damage");
        let log = start(&dir, at_once());
        for n in 1..=3 {
            append(&log, n, &[n; 50]);
        }
        let path = scan(&dir).unwrap()[0].path.clone();
        let bytes = fs::read(&path).unwrap();
        let second = FILE_HEADER + RECORD_HEADER + 50;
        for (at, records) in [(second + 10, 2), (second + RECORD_HEADER + 5, 3)] {
            let mut bad = bytes.clone();
            bad[at] ^= 0xff;
            let found = scan_segment(1, &path, &bad).unwrap().unwrap();
            assert!(found.damage.is_some(), "a flipped byte at {at}");
            assert_eq!(found.records.len(), records);
            let intact: Vec<_> = found.records.iter().filter(|r| r.intact).collect();
            assert_eq!(
                intact.iter().map(|r| r.key).collect::<Vec<_>>(),
                [key(1), key(3)]
            );
        }
        let mut bad = bytes.clone();
        bad[0] ^= 0xff;
        let found = scan_segment(1, &path, &bad).unwrap().unwrap();
        assert!(found.damage.is_some(), "an unreadable header");
    }

    #[test]
    fn bytes_inside_an_object_never_pass_as_a_record() {
        // A whole valid record of another segment as content, met while the scan looks for the
        // next record behind a damaged header.
        let other = dir("inside-other");
        append(&start(&other, at_once()), 9, b"not a record here");
        let record = fs::read(&scan(&other).unwrap()[0].path).unwrap()[FILE_HEADER..].to_vec();
        let dir = dir("inside");
        let log = start(&dir, at_once());
        append(&log, 1, &record);
        append(&log, 2, b"two");
        let path = scan(&dir).unwrap()[0].path.clone();
        let mut bytes = fs::read(&path).unwrap();
        bytes[FILE_HEADER] ^= 0xff;
        let found = scan_segment(1, &path, &bytes).unwrap().unwrap();
        assert_eq!(
            found.records.iter().map(|r| r.key).collect::<Vec<_>>(),
            [key(2)]
        );
        assert!(found.damage.is_some());
    }

    #[test]
    fn a_segment_of_a_newer_server_is_refused_and_a_half_made_one_goes() {
        let dir = dir("version");
        // With a record: one without goes, whoever made it.
        append(&start(&dir, at_once()), 1, b"one");
        let path = scan(&dir).unwrap()[0].path.clone();
        let mut bytes = fs::read(&path).unwrap();
        fs::write(dir.join("0000000000000007.log"), &bytes[..20]).unwrap();
        assert_eq!(scan(&dir).unwrap().len(), 1);
        assert!(!dir.join("0000000000000007.log").exists());
        bytes[8] = 2;
        let sum = salted(&[], &bytes[..FILE_HEADER - SUM]);
        bytes[FILE_HEADER - SUM..FILE_HEADER].copy_from_slice(&sum);
        fs::write(&path, &bytes).unwrap();
        let error = scan(&dir).unwrap_err().to_string();
        assert!(error.contains("newer server"), "{error}");
    }
}
