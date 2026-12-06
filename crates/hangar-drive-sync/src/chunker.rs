//! Fixed 4 MiB chunks (ADR 0001, "Chunking"), their keyed IDs, sealing for upload, and the
//! parallel hashing of many files with backpressure.
//!
//! Hashing reads each file in [`CHUNK_SIZE`] pieces and computes the keyed chunk IDs of the
//! folder's generation; it never keeps more than one chunk per worker in memory. The file is
//! read through one open file ([`FileSystem::open_read`]), opened again by its path every
//! [`REOPEN_CHUNKS`] chunks. A file whose size, modification time, file ID or change stamp
//! changes while it is read, or whose path names another file at a reopen, is reported as
//! changed and hashed again at the next scan, so a half-written file never becomes a version.
//!
//! A large file need not be hashed in one go: a job that may wait ([`HashJob::pausable`]) stops
//! between two chunks once the caller's stop condition holds (the round's budget, a waiting
//! command) and comes back as [`ChunkError::Paused`] with the chunk IDs so far. The next scan
//! goes on from there ([`HashJob::resume`]), so a 10 GB file never holds the engine thread for
//! its whole length. It goes on only while the file is provably the same (security review M3):
//! the same size, modification time and file ID, the same change stamp
//! ([`FileSystem::change_stamp`], the status change time, which a write that keeps size and
//! modification time moves as well), and within [`RESUME_WITHIN`] of the pause; a file without a
//! file ID or change stamp is hashed from its start. Otherwise a list of old prefix and new
//! suffix IDs could name a version that never existed.
//!
//! A job may name a second generation to compare with ([`HashJob::compare`]): the same pass
//! also computes each chunk's ID under it, so the caller can tell locally whether the file's
//! content is still that of its previous version, whose chunk list names IDs of that older
//! generation. Those IDs never leave the device; the file's chunk list is the one of
//! [`HashJob::generation`] (security review "chunk IDs of new content under a generation a
//! removed device knows").

use std::collections::BTreeMap;
use std::sync::mpsc::sync_channel;

use hangar_drive_crypto::object::{ObjectError, ObjectKeys, SealedObject};
use hangar_drive_crypto::Entropy;
use hangar_drive_protocol::ids::{Generation, ObjectId};
use hangar_drive_protocol::object::{ObjectType, CHUNK_SIZE};

use sha2::{Digest, Sha256};

use crate::ports::{EntryType, FileSystem, FsError, Stat};
use crate::shape::Sample;

/// Chunk length as a buffer size.
const CHUNK_LEN: usize = CHUNK_SIZE as usize;
/// Chunks a hash reads through one open file before it opens the file again by its path and
/// checks that the path still names it (64 MiB; `hash_file_from`).
const REOPEN_CHUNKS: u64 = 16;

/// Why a file was not hashed or a chunk not sealed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ChunkError {
    /// The file system failed.
    #[error(transparent)]
    Fs(#[from] FsError),
    /// The crypto layer failed.
    #[error(transparent)]
    Object(#[from] ObjectError),
    /// The file changed while it was read.
    #[error("the file changed while it was read")]
    Changed,
    /// Hashing stopped part way at the caller's stop condition; it goes on from here.
    #[error("hashing stopped part way")]
    Paused(Box<PartialHash>),
}

/// How long after a pause a hash may go on from its chunks so far.
pub const RESUME_WITHIN: std::time::Duration = std::time::Duration::from_secs(10 * 60);

/// The chunks of a file hashed so far, to go on from while the file stays as it was.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartialHash {
    /// The file's metadata when hashing started.
    pub stat: Stat,
    /// The file's change stamp when hashing started ([`FileSystem::change_stamp`]).
    pub changed: Option<u64>,
    /// When hashing started.
    pub at: std::time::Instant,
    /// The generation whose keys made the IDs.
    pub generation: u32,
    /// The IDs of the first chunks, in order.
    pub chunks: Vec<ObjectId>,
    /// The generation compared with ([`HashJob::compare`]), if any.
    pub compare: Option<u32>,
    /// The IDs of the first chunks under [`PartialHash::compare`], in order.
    pub compare_chunks: Vec<ObjectId>,
    /// The start of the file, taken from its first chunk ([`Hashed::sample`]).
    pub sample: Option<Sample>,
}

impl PartialHash {
    /// The bytes of the file read so far: the chunks hashed, at most the file's size.
    pub fn bytes_read(&self) -> u64 {
        (self.chunks.len() as u64)
            .saturating_mul(CHUNK_SIZE)
            .min(self.stat.size)
    }

    /// Whether hashing may go on from these chunks for a file that now has `stat` and change
    /// stamp `changed` (module docs).
    fn fits(
        &self,
        stat: &Stat,
        changed: Option<u64>,
        generation: u32,
        compare: Option<u32>,
        count: u64,
    ) -> bool {
        self.generation == generation
            && self.compare == compare
            && (compare.is_none() || self.compare_chunks.len() == self.chunks.len())
            && same_file(&self.stat, stat)
            && stat.file_id.is_some()
            && changed.is_some()
            && self.changed == changed
            && self.at.elapsed() < RESUME_WITHIN
            && (self.chunks.len() as u64) < count
    }
}

/// The chunks of one file.
#[derive(Clone, PartialEq, Eq)]
pub struct Hashed {
    /// The file's metadata when it was read.
    pub stat: Stat,
    /// The chunk IDs in order.
    pub chunks: Vec<ObjectId>,
    /// The chunk IDs under the job's [`HashJob::compare`] generation, in order; only for the
    /// caller's local check, never sent anywhere.
    pub compare_chunks: Option<Vec<ObjectId>>,
    /// The start of the file from the buffer of its first chunk, for the check whether it looks
    /// encrypted ([`crate::shape`]); no extra read. `None` for an empty file.
    pub sample: Option<Sample>,
    /// The SHA-256 of the file's plaintext, from the same read ([`HashJob::plain_sha256`]):
    /// only for a job that asked for it and read the whole file in this one call. A hash that
    /// went on from a pause has none, since the bytes before the pause are not in hand any more.
    pub plain_sha256: Option<[u8; 32]>,
    /// The file's change stamp when the read started, which the end of the read found again
    /// ([`FileSystem::change_stamp`]); `None` when the platform cannot tell. A content MAC made
    /// from this read is stored only while the disk still shows it (security review N3).
    pub change_stamp: Option<u64>,
}

// The plaintext hash stays out of every print (ADR 0003, section 8: Drive never gives a hash
// away, not even in a log line or an error that formats a result).
impl std::fmt::Debug for Hashed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Hashed")
            .field("stat", &self.stat)
            .field("chunks", &self.chunks)
            .field("compare_chunks", &self.compare_chunks)
            .field("sample", &self.sample)
            .field("change_stamp", &self.change_stamp)
            .field("plain_sha256", &self.plain_sha256.map(|_| ".."))
            .finish()
    }
}

fn same_file(a: &Stat, b: &Stat) -> bool {
    a.kind == b.kind && a.size == b.size && a.mtime_ms == b.mtime_ms && a.file_id == b.file_id
}

/// Reads chunk `index` of the file at `path` into `buf` (cleared first); returns its length.
fn read_chunk(
    fs: &dyn FileSystem,
    path: &[String],
    index: u64,
    buf: &mut Vec<u8>,
) -> Result<usize, ChunkError> {
    read_chunk_with(
        |offset, dest| fs.read_at(path, offset, dest),
        index,
        CHUNK_LEN,
        buf,
    )
}

/// [`read_chunk`] through `read` (offset, buffer), reading at most `want` bytes (at most a
/// chunk). A hash knows the file's size and asks for what is left of it, so a small file does
/// not clear a whole chunk's buffer first: that clearing was most of the time a small file
/// took (1,207 against 6,894 files/s on one worker, follow-up measurement of 2026-11-30). A
/// file that grew meanwhile shows in its stat.
fn read_chunk_with(
    read: impl Fn(u64, &mut [u8]) -> Result<usize, FsError>,
    index: u64,
    want: usize,
    buf: &mut Vec<u8>,
) -> Result<usize, ChunkError> {
    let want = want.min(CHUNK_LEN);
    buf.clear();
    buf.resize(want, 0);
    let start = index * CHUNK_SIZE;
    let mut filled = 0usize;
    while filled < want {
        let n = read(start + filled as u64, &mut buf[filled..])?;
        if n == 0 {
            break;
        }
        filled += n;
    }
    buf.truncate(filled);
    Ok(filled)
}

/// Hashes one file under `keys` (module docs).
pub fn hash_file(
    fs: &dyn FileSystem,
    path: &[String],
    keys: &ObjectKeys,
) -> Result<Hashed, ChunkError> {
    hash_file_from(fs, path, keys, 0, None, None, false, &|| false)
}

/// [`hash_file`], going on from `resume` when the file is still what it was then, and stopping
/// between two chunks once `stop` holds ([`ChunkError::Paused`]); at least one chunk is hashed
/// per call, so every call moves the file on. With `compare`, each chunk's ID under that
/// generation's keys is computed from the same read as well ([`Hashed::compare_chunks`]), and with
/// `plain` the SHA-256 of the plaintext ([`Hashed::plain_sha256`]).
#[allow(clippy::too_many_arguments)]
fn hash_file_from(
    fs: &dyn FileSystem,
    path: &[String],
    keys: &ObjectKeys,
    generation: u32,
    compare: Option<(u32, &ObjectKeys)>,
    resume: Option<&PartialHash>,
    plain: bool,
    stop: &dyn Fn() -> bool,
) -> Result<Hashed, ChunkError> {
    let compare_generation = compare.map(|(g, _)| g);
    // One open for the stats and the content ([`FileSystem::open_read`]): a write while the
    // file is read moves its size or modification time, which the stat after the read sees.
    let mut file = fs.open_read(path)?;
    let before = file.stat()?;
    if before.kind != EntryType::File {
        return Err(ChunkError::Changed);
    }
    let count = before.size.div_ceil(CHUNK_SIZE);
    // The stamp before any content is read: a change after it moves the stamp, which the end
    // of this read compares (a write that keeps size and modification time), and so does the
    // next resume.
    let stamp = file.change_stamp();
    let changed = if count > 1 { stamp } else { None };
    let (first, mut chunks, mut compare_chunks, started, changed, mut sample) = match resume {
        Some(p) if p.fits(&before, changed, generation, compare_generation, count) => (
            p.chunks.len() as u64,
            p.chunks.clone(),
            p.compare_chunks.clone(),
            p.at,
            p.changed,
            p.sample,
        ),
        _ => (
            0,
            Vec::with_capacity(usize::try_from(count).unwrap_or(0)),
            Vec::new(),
            std::time::Instant::now(),
            changed,
            None,
        ),
    };
    // The plaintext hash needs every byte from the start: none for a hash that goes on.
    let mut plain_hash = (plain && first == 0).then(Sha256::new);
    let mut buf = Vec::with_capacity(CHUNK_LEN);
    // Every chunk before `first` was a whole one.
    let mut total = first.saturating_mul(CHUNK_SIZE);
    for index in first..count {
        if index > first && stop() {
            return Err(ChunkError::Paused(Box::new(PartialHash {
                stat: before,
                changed,
                at: started,
                generation,
                chunks,
                compare: compare_generation,
                compare_chunks,
                sample,
            })));
        }
        // A long read gives the file back now and then and opens it again by its path, which
        // must still name the same file: a file renamed over this one, or this one moved away,
        // ends the hash here instead of after the whole old file (security review of the
        // throughput change, N2). It also keeps a handle from holding a file for minutes.
        if index > first && (index - first).is_multiple_of(REOPEN_CHUNKS) {
            drop(file);
            file = fs.open_read(path)?;
            if !same_file(&before, &file.stat()?) || file.change_stamp() != stamp {
                return Err(ChunkError::Changed);
            }
        }
        let want = usize::try_from(before.size - index * CHUNK_SIZE).unwrap_or(CHUNK_LEN);
        let n = read_chunk_with(
            |offset, dest| file.read_at(offset, dest),
            index,
            want,
            &mut buf,
        )?;
        if n == 0 {
            return Err(ChunkError::Changed);
        }
        total += n as u64;
        if index == 0 {
            sample = Some(Sample::of(&buf));
        }
        if let Some(h) = &mut plain_hash {
            h.update(&buf);
        }
        chunks.push(keys.object_id(ObjectType::Chunk, &buf)?);
        if let Some((_, old)) = compare {
            compare_chunks.push(old.object_id(ObjectType::Chunk, &buf)?);
        }
    }
    let after = file.stat()?;
    if !same_file(&before, &after) || total != before.size || file.change_stamp() != stamp {
        return Err(ChunkError::Changed);
    }
    Ok(Hashed {
        stat: before,
        chunks,
        compare_chunks: compare.map(|_| compare_chunks),
        sample,
        plain_sha256: plain_hash.map(|h| h.finalize().into()),
        change_stamp: stamp,
    })
}

/// Seals chunk `index` of the file at `path` for upload; refuses a chunk whose ID is no longer
/// `expected` (the file changed since it was hashed).
pub fn seal_chunk(
    fs: &dyn FileSystem,
    path: &[String],
    index: u64,
    expected: &ObjectId,
    keys: &ObjectKeys,
    entropy: &mut dyn Entropy,
) -> Result<SealedObject, ChunkError> {
    let mut buf = Vec::with_capacity(CHUNK_LEN);
    read_chunk(fs, path, index, &mut buf)?;
    let sealed = keys.seal(ObjectType::Chunk, &buf, &mut DynEntropy(entropy))?;
    if sealed.id != *expected {
        return Err(ChunkError::Changed);
    }
    Ok(sealed)
}

/// Adapts a `&mut dyn Entropy` to the crypto crate's `impl Entropy` parameters.
pub struct DynEntropy<'a>(pub &'a mut dyn Entropy);

impl Entropy for DynEntropy<'_> {
    fn fill(&mut self, dest: &mut [u8]) -> Result<(), hangar_drive_crypto::EntropyError> {
        self.0.fill(dest)
    }
}

/// One file to hash, and the generation whose keys to use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HashJob {
    /// The path below the root.
    pub path: Vec<String>,
    /// The generation.
    pub generation: Generation,
    /// An older generation to compute each chunk's ID under as well, for a local check only
    /// (module docs).
    pub compare: Option<Generation>,
    /// Whether hashing may stop part way ([`ChunkError::Paused`]); only for a file the scan
    /// may leave for later.
    pub pausable: bool,
    /// The chunks an earlier scan hashed, to go on from.
    pub resume: Option<PartialHash>,
    /// Whether the read also computes the SHA-256 of the plaintext ([`Hashed::plain_sha256`]):
    /// only for folders of the notes profile, whose content MACs need it (ADR 0003, section 8),
    /// so every other folder pays nothing for it.
    pub plain_sha256: bool,
}

impl HashJob {
    /// A job that hashes the whole file.
    pub fn whole(path: Vec<String>, generation: Generation) -> Self {
        Self {
            path,
            generation,
            compare: None,
            pausable: false,
            resume: None,
            plain_sha256: false,
        }
    }
}

/// The most hashing workers a folder uses by default ([`default_hash_threads`]). Measured on
/// 24 logical CPUs (`docs/wiki/raw/2026-11-30-sync-throughput-follow-up-measurement.md`):
/// small files go from 13,499 files/s at 4 workers to 16,128 at 8 and 17,732 at 16, so beyond 8
/// the gain is about a tenth for another 4 MiB buffer per worker and cores the window and the
/// other programs then lack; large files reach the memory and disk bandwidth at 4.
pub const MAX_HASH_THREADS: usize = 8;

/// Hashing workers for this device: one per logical CPU but one, which stays free for the
/// window and the engine thread, and at most [`MAX_HASH_THREADS`]. A device with one or two
/// CPUs hashes on one.
pub fn default_hash_threads() -> usize {
    hash_threads_for(std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get))
}

/// [`default_hash_threads`] for a device with `cpus` logical CPUs.
fn hash_threads_for(cpus: usize) -> usize {
    cpus.saturating_sub(1).clamp(1, MAX_HASH_THREADS)
}

/// Hashes many files on `threads` workers. Jobs and results pass through channels of bounded
/// size, so a large scan holds at most a few chunks per worker in memory and the caller sees
/// results as they come (backpressure). Results come back in job order. A pausable job stops
/// part way once `stop` holds.
pub fn hash_many(
    fs: &dyn FileSystem,
    jobs: &[HashJob],
    keys: &BTreeMap<u32, ObjectKeys>,
    threads: usize,
    stop: &(dyn Fn() -> bool + Sync),
) -> Vec<Result<Hashed, ChunkError>> {
    let threads = threads.clamp(1, 16);
    let mut out: Vec<Option<Result<Hashed, ChunkError>>> = vec![None; jobs.len()];
    if threads == 1 || jobs.len() < 2 {
        for (slot, job) in out.iter_mut().zip(jobs) {
            *slot = Some(hash_one(fs, job, keys, stop));
        }
        return out.into_iter().flatten().collect();
    }
    let (job_tx, job_rx) = sync_channel::<(usize, &HashJob)>(threads * 2);
    let job_rx = std::sync::Mutex::new(job_rx);
    std::thread::scope(|scope| {
        let (res_tx, res_rx) = sync_channel::<(usize, Result<Hashed, ChunkError>)>(threads * 2);
        for _ in 0..threads {
            let res_tx = res_tx.clone();
            let job_rx = &job_rx;
            scope.spawn(move || loop {
                let next = match job_rx.lock() {
                    Ok(rx) => rx.recv(),
                    Err(_) => return,
                };
                let Ok((index, job)) = next else {
                    return;
                };
                if res_tx.send((index, hash_one(fs, job, keys, stop))).is_err() {
                    return;
                }
            });
        }
        drop(res_tx);
        scope.spawn(move || {
            for item in jobs.iter().enumerate() {
                if job_tx.send(item).is_err() {
                    return;
                }
            }
        });
        for (index, result) in res_rx {
            if let Some(slot) = out.get_mut(index) {
                *slot = Some(result);
            }
        }
    });
    out.into_iter()
        .map(|slot| slot.unwrap_or(Err(ChunkError::Changed)))
        .collect()
}

fn hash_one(
    fs: &dyn FileSystem,
    job: &HashJob,
    keys: &BTreeMap<u32, ObjectKeys>,
    stop: &(dyn Fn() -> bool + Sync),
) -> Result<Hashed, ChunkError> {
    let find = |g: Generation| keys.get(&g.0).ok_or(ObjectError::UnknownGeneration(g.0));
    let own = find(job.generation)?;
    let compare = match job.compare {
        Some(g) if g != job.generation => Some((g.0, find(g)?)),
        _ => None,
    };
    let never = || false;
    let stop: &dyn Fn() -> bool = if job.pausable { stop } else { &never };
    hash_file_from(
        fs,
        &job.path,
        own,
        job.generation.0,
        compare,
        job.resume.as_ref(),
        job.plain_sha256,
        stop,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::MemFs;

    struct Fixed;
    impl Entropy for Fixed {
        fn fill(&mut self, dest: &mut [u8]) -> Result<(), hangar_drive_crypto::EntropyError> {
            dest.fill(5);
            Ok(())
        }
    }

    fn keys() -> ObjectKeys {
        let account = hangar_drive_protocol::ids::AccountId::from_bytes([1; 16]);
        let ring = hangar_drive_crypto::folder_keys::FolderKeyRing::new(
            hangar_drive_protocol::ids::FolderId::from_bytes([2; 16]),
            1,
            &mut Fixed,
        )
        .unwrap();
        ObjectKeys::from_ring(&account, &ring, Generation(1)).unwrap()
    }

    fn content(tag: u8) -> Vec<u8> {
        let mut data = vec![tag; 3 * CHUNK_LEN];
        data[0] = 0x10;
        data[CHUNK_LEN] = 0x11;
        data[2 * CHUNK_LEN] = 0x12;
        data
    }

    fn path() -> Vec<String> {
        vec!["big.bin".to_owned()]
    }

    /// A hash paused after its first chunk.
    fn paused(fs: &dyn FileSystem, keys: &ObjectKeys) -> PartialHash {
        match hash_file_from(fs, &path(), keys, 1, None, None, false, &|| true) {
            Err(ChunkError::Paused(p)) => *p,
            other => panic!("not paused: {other:?}"),
        }
    }

    /// Security review M3: a writer that changes the part already hashed but keeps size,
    /// modification time and file ID (a container that keeps its time stamp, a mapped file)
    /// moves the change stamp, so the hash starts over and names the new content only.
    #[test]
    fn a_change_that_keeps_size_and_time_starts_the_hash_over() {
        let fs = MemFs::new(true);
        let keys = keys();
        assert!(fs.user_write(&path(), &content(1)));
        let partial = paused(&fs, &keys);
        assert_eq!(partial.chunks.len(), 1);
        fs.overwrite_in_place(&path(), &content(2));
        let resumed = hash_file_from(&fs, &path(), &keys, 1, None, Some(&partial), false, &|| {
            false
        })
        .unwrap();
        let fresh = hash_file(&fs, &path(), &keys).unwrap();
        assert_eq!(
            resumed.chunks, fresh.chunks,
            "a list of old and new chunk IDs"
        );
        // Unchanged, it goes on from the chunks so far.
        let partial = paused(&fs, &keys);
        let resumed = hash_file_from(&fs, &path(), &keys, 1, None, Some(&partial), false, &|| {
            false
        })
        .unwrap();
        assert_eq!(resumed.chunks, fresh.chunks);
        assert_eq!(resumed.chunks[0], partial.chunks[0]);
    }

    /// A long hash opens the file again by its path every [`REOPEN_CHUNKS`] chunks: a file
    /// renamed over it meanwhile ends the hash as changed instead of a hash of the old file to
    /// its end (security review of the throughput change, N2). Unchanged, the same file hashes
    /// as one read would.
    #[test]
    fn a_long_hash_notices_a_file_renamed_over_it_at_the_next_reopen() {
        let fs = MemFs::new(true);
        let keys = keys();
        let len = (REOPEN_CHUNKS as usize + 1) * CHUNK_LEN + 1;
        let mut data = vec![7u8; len];
        data[0] = 1;
        assert!(fs.user_write(&path(), &data));
        let whole = hash_file(&fs, &path(), &keys).unwrap();
        assert_eq!(whole.chunks.len(), REOPEN_CHUNKS as usize + 2);
        let reads = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = std::sync::Arc::clone(&reads);
        fs.set_call_hook(Some(Box::new(move |fs, call| {
            if call == crate::memory::FsCall::Read
                && count.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 1
            {
                // Another file of the same size under the same name.
                assert!(fs.user_delete(&path()));
                assert!(fs.user_write(&path(), &vec![9u8; len]));
            }
        })));
        assert_eq!(
            hash_file(&fs, &path(), &keys).err(),
            Some(ChunkError::Changed)
        );
        fs.set_call_hook(None);
    }

    /// A write between two chunks of one read that keeps size, modification time and file ID
    /// (the time set back) moves the change stamp, which the end of the read compares: the
    /// hash is refused instead of naming a mix of old and new bytes.
    #[test]
    fn a_write_during_the_read_that_keeps_size_and_time_is_refused() {
        let fs = MemFs::new(true);
        let keys = keys();
        let data = content(1);
        assert!(fs.user_write(&path(), &data));
        let reads = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = std::sync::Arc::clone(&reads);
        fs.set_call_hook(Some(Box::new(move |fs, call| {
            if call == crate::memory::FsCall::Read
                && count.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 1
            {
                // After the first chunk: other bytes of the same length, the time set back.
                let old = fs.stat(&path()).unwrap().unwrap();
                assert!(fs.user_write(&path(), &content(2)));
                let new = fs.stat(&path()).unwrap().unwrap();
                fs.set_meta(
                    &path(),
                    old.mtime_ms,
                    old.executable,
                    crate::ports::Expect {
                        size: new.size,
                        mtime_ms: new.mtime_ms,
                        file_id: new.file_id,
                    },
                )
                .unwrap();
                assert_eq!(
                    fs.stat(&path()).unwrap().unwrap(),
                    old,
                    "size and time kept"
                );
            }
        })));
        assert_eq!(
            hash_file(&fs, &path(), &keys).err(),
            Some(ChunkError::Changed)
        );
        fs.set_call_hook(None);
        assert!(reads.load(std::sync::atomic::Ordering::SeqCst) >= 2);
    }

    /// One worker per logical CPU but one, at least one and at most [`MAX_HASH_THREADS`].
    #[test]
    fn hashing_uses_the_cpus_but_one_within_the_cap() {
        for (cpus, threads) in [(0, 1), (1, 1), (2, 1), (3, 2), (8, 7), (9, 8), (24, 8)] {
            assert_eq!(hash_threads_for(cpus), threads, "{cpus} logical CPUs");
        }
        assert!((1..=MAX_HASH_THREADS).contains(&default_hash_threads()));
    }

    /// No resume without a change stamp or a file ID, nor after [`RESUME_WITHIN`].
    #[test]
    fn a_hash_goes_on_only_while_the_file_is_provably_the_same() {
        let fs = MemFs::new(true);
        let keys = keys();
        assert!(fs.user_write(&path(), &content(3)));
        let partial = paused(&fs, &keys);
        let size = 3 * CHUNK_SIZE;
        let stat = fs.stat(&path()).unwrap().unwrap();
        let stamp = fs.change_stamp(&path());
        assert!(
            partial.fits(&stat, stamp, 1, None, 3),
            "an unchanged file goes on"
        );
        assert!(!partial.fits(&stat, None, 1, None, 3), "no change stamp");
        let no_id = Stat {
            file_id: None,
            ..stat
        };
        let mut without = partial.clone();
        without.stat.file_id = None;
        assert!(!without.fits(&no_id, stamp, 1, None, 3), "no file ID");
        if let Some(long_ago) = std::time::Instant::now().checked_sub(RESUME_WITHIN * 2) {
            let mut old = partial.clone();
            old.at = long_ago;
            assert!(!old.fits(&stat, stamp, 1, None, 3), "past the time limit");
        }
        assert!(
            !partial.fits(&stat, stamp, 2, None, 3),
            "another generation"
        );
        assert_eq!(stat.size, size);
    }

    /// The plaintext hash of a notes file comes from the same read, over every chunk; a job
    /// that did not ask for it or a hash that goes on from a pause has none, and no print of
    /// the result holds it.
    #[test]
    fn the_plaintext_hash_comes_from_the_same_read_and_stays_out_of_prints() {
        let fs = MemFs::new(true);
        let keys = keys();
        let data = content(3);
        assert!(fs.user_write(&path(), &data));
        let expected: [u8; 32] = Sha256::digest(&data).into();
        let with = hash_file_from(&fs, &path(), &keys, 1, None, None, true, &|| false).unwrap();
        assert_eq!(with.plain_sha256, Some(expected));
        assert_eq!(with.chunks, hash_file(&fs, &path(), &keys).unwrap().chunks);
        assert_eq!(hash_file(&fs, &path(), &keys).unwrap().plain_sha256, None);
        let partial = paused(&fs, &keys);
        let resumed = hash_file_from(&fs, &path(), &keys, 1, None, Some(&partial), true, &|| {
            false
        })
        .unwrap();
        assert_eq!(resumed.plain_sha256, None);
        let printed = format!("{with:?}");
        let hex: String = expected.iter().map(|b| format!("{b:02x}")).collect();
        assert!(!printed.contains(&hex[..16]));
        let decimal = format!(
            "{}, {}, {}, {}",
            expected[0], expected[1], expected[2], expected[3]
        );
        assert!(!printed.contains(&decimal), "{printed}");
        assert!(printed.contains("plain_sha256: Some(\"..\")"), "{printed}");
    }
}
