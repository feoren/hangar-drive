//! The intake log of the object store (ADR 0001, amendment 2026-12-24 "small uploads share a
//! log"): small installs that wait together share one flush, nothing is confirmed before it, a
//! failed flush refuses its uploads, a start after a crash writes the files again, and a part
//! of the log goes only after everything it protects is flushed.

mod common;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

use common::*;
use hangar_drive_protocol::api::*;
use hangar_drive_protocol::ids::*;
use hangar_drive_protocol::object::ObjectType;
use hangar_drive_server::store::{
    Flush, FlushHook, FsStore, IntakeOptions, ObjectKey, ObjectStore,
};

/// Every flush of a store in order, and which of them fail.
#[derive(Clone, Default)]
struct Flushes {
    seen: Arc<Mutex<Vec<(Flush, PathBuf)>>>,
    fail: Arc<Mutex<Option<Flush>>>,
}

impl Flushes {
    fn hook(&self) -> FlushHook {
        let this = self.clone();
        Arc::new(move |what, path| {
            this.seen.lock().unwrap().push((what, path.to_path_buf()));
            match *this.fail.lock().unwrap() {
                Some(fail) if fail == what => Err(std::io::Error::other("no flush (test)")),
                _ => Ok(()),
            }
        })
    }

    fn fail(&self, what: Option<Flush>) {
        *self.fail.lock().unwrap() = what;
    }

    fn take(&self) -> Vec<(Flush, PathBuf)> {
        std::mem::take(&mut *self.seen.lock().unwrap())
    }

    fn count(&self, what: Flush) -> usize {
        let seen = self.seen.lock().unwrap();
        seen.iter().filter(|(w, _)| *w == what).count()
    }
}

fn options(flushes: &Flushes) -> IntakeOptions {
    IntakeOptions {
        rotate_after: Duration::ZERO,
        settle_after: Duration::ZERO,
        job: false,
        flush_hook: Some(flushes.hook()),
        ..IntakeOptions::default()
    }
}

fn root(name: &str) -> PathBuf {
    data_dir(&format!("intake-{name}"))
}

/// Opens the store as a serving process does; `rows` are the objects the database knows.
fn open(root: &Path, options: IntakeOptions, rows: &[(ObjectKey, usize)]) -> FsStore {
    open_checking(root, options, rows, &[])
}

/// [`open`] with the youngest rows, whose files the start checks.
fn open_checking(
    root: &Path,
    options: IntakeOptions,
    rows: &[(ObjectKey, usize)],
    recent: &[(ObjectKey, u64)],
) -> FsStore {
    let mut store = FsStore::open(root.join("objects"), root.join("staging")).unwrap();
    let dir = root.join("intake");
    let left = FsStore::left_over(&dir).unwrap();
    let sizes: HashMap<ObjectKey, u64> = rows.iter().map(|(k, len)| (*k, *len as u64)).collect();
    store
        .start_intake(&dir, left, &sizes, recent, options)
        .unwrap();
    store
}

fn key(n: u8) -> ObjectKey {
    ObjectKey {
        account: AccountId::from_bytes([1; 16]),
        folder: FolderId::from_bytes([2; 16]),
        id: ObjectId::from_bytes([n; 32]),
    }
}

fn install(store: &FsStore, key: &ObjectKey, body: &[u8]) -> std::io::Result<()> {
    let staged = store.staging_path()?;
    std::fs::write(&staged, body)?;
    store.install(&staged, key)
}

fn read(store: &FsStore, key: &ObjectKey) -> Vec<u8> {
    let mut body = Vec::new();
    std::io::Read::read_to_end(&mut store.open(key).unwrap(), &mut body).unwrap();
    body
}

/// The object's file (layout of `store::FsStore`).
fn file_of(root: &Path, key: &ObjectKey) -> PathBuf {
    let id = key.id.to_hex();
    root.join("objects")
        .join(key.account.to_hex())
        .join(key.folder.to_hex())
        .join(&id[0..2])
        .join(&id[2..4])
        .join(id)
}

fn log_files(root: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(root.join("intake"))
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

fn settle(store: &FsStore) {
    store.maintain(&AtomicBool::new(false));
}

/// Holds each flush of the log until a permit lets it through, once closed.
struct LogGate {
    closed: Arc<AtomicBool>,
    arrived: mpsc::Receiver<()>,
    go: mpsc::Sender<()>,
}

impl LogGate {
    fn new() -> (Self, FlushHook) {
        let closed = Arc::new(AtomicBool::new(false));
        let (arrive, arrived) = mpsc::channel();
        let (go, wait) = mpsc::channel::<()>();
        let (shut, ends) = (closed.clone(), Mutex::new((arrive, wait)));
        let hook: FlushHook = Arc::new(move |what, _| {
            if what == Flush::Log && shut.load(Ordering::SeqCst) {
                let ends = ends.lock().unwrap();
                let _ = ends.0.send(());
                let _ = ends.1.recv();
            }
            Ok(())
        });
        (
            Self {
                closed,
                arrived,
                go,
            },
            hook,
        )
    }
}

#[test]
fn installs_that_wait_together_share_one_flush_and_none_returns_before_it() {
    let root = root("group");
    let (gate, hook) = LogGate::new();
    let store = open(
        &root,
        IntakeOptions {
            flush_hook: Some(hook),
            job: false,
            ..IntakeOptions::default()
        },
        &[],
    );
    gate.closed.store(true, Ordering::SeqCst);
    let install = |n: u8| {
        let store = store.clone();
        std::thread::spawn(move || install(&store, &key(n), &[n; 100]).unwrap())
    };
    let first = install(1);
    gate.arrived.recv_timeout(Duration::from_secs(30)).unwrap();
    let others: Vec<_> = (2..=6).map(install).collect();
    while store.intake_queued() < 5 {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(!first.is_finished());
    assert!(!file_of(&root, &key(1)).exists(), "not in place unflushed");
    gate.go.send(()).unwrap();
    first.join().unwrap();
    // One flush for the five that waited meanwhile.
    gate.arrived.recv_timeout(Duration::from_secs(30)).unwrap();
    assert!(others.iter().all(|t| !t.is_finished()));
    gate.go.send(()).unwrap();
    for other in others {
        other.join().unwrap();
    }
    assert!(gate.arrived.try_recv().is_err(), "two flushes in all");
    for n in 1..=6 {
        assert_eq!(read(&store, &key(n)), [n; 100]);
    }
}

#[test]
fn a_small_install_costs_one_flush_and_a_large_one_the_direct_way() {
    let root = root("ways");
    let flushes = Flushes::default();
    let store = open(&root, options(&flushes), &[]);
    flushes.take();
    install(&store, &key(1), b"small").unwrap();
    assert_eq!(flushes.count(Flush::Log), 1);
    assert_eq!(flushes.take().len(), 1, "no file and no directory");
    let large = vec![7; (256 << 10) + 1];
    install(&store, &key(2), &large).unwrap();
    assert_eq!(flushes.count(Flush::Log), 0);
    assert_eq!(flushes.count(Flush::File), 1);
    assert_eq!(read(&store, &key(2)), large);
}

#[test]
fn a_failed_flush_refuses_its_installs_and_keeps_what_was_confirmed() {
    let root = root("failed");
    let flushes = Flushes::default();
    let store = open(&root, options(&flushes), &[]);
    install(&store, &key(1), b"confirmed").unwrap();
    flushes.fail(Some(Flush::Log));
    assert!(install(&store, &key(2), b"refused").is_err());
    assert!(!file_of(&root, &key(2)).exists());
    // The segment takes nothing more: until there is a new one, objects go the direct way.
    flushes.take();
    install(&store, &key(3), b"direct").unwrap();
    assert_eq!(flushes.count(Flush::Log), 0);
    assert_eq!(flushes.count(Flush::File), 1);
    assert_eq!(log_files(&root).len(), 1, "the old segment stays");
    drop(store);

    // A power failure now empties the confirmed file; the log has it.
    std::fs::write(file_of(&root, &key(1)), b"").unwrap();
    flushes.fail(None);
    let store = open(&root, options(&flushes), &[(key(1), 9), (key(3), 6)]);
    assert_eq!(read(&store, &key(1)), b"confirmed");
    assert_eq!(read(&store, &key(3)), b"direct");
    assert!(!file_of(&root, &key(2)).exists());
}

#[test]
fn a_start_after_a_power_failure_writes_the_files_again() {
    let root = root("power");
    let flushes = Flushes::default();
    let store = open(&root, options(&flushes), &[]);
    for n in 1..=4 {
        install(&store, &key(n), &[n; 300]).unwrap();
    }
    drop(store);
    std::fs::write(file_of(&root, &key(1)), b"").unwrap();
    std::fs::write(file_of(&root, &key(2)), [0; 300]).unwrap();
    let gone = file_of(&root, &key(3));
    std::fs::remove_dir_all(gone.parent().unwrap().parent().unwrap()).unwrap();
    // The fourth has no row: refused or deleted, its file already gone.
    std::fs::remove_file(file_of(&root, &key(4))).unwrap();
    flushes.take();
    let rows: Vec<_> = (1..=3).map(|n| (key(n), 300)).collect();
    let store = open(&root, options(&flushes), &rows);
    for n in 1..=3 {
        assert_eq!(read(&store, &key(n)), [n; 300]);
    }
    assert!(!file_of(&root, &key(4)).exists(), "no file without a row");
    assert_eq!(flushes.count(Flush::File), 0, "no flush per file at start");
    assert!(flushes.count(Flush::Dir) <= 2);

    // Its directories count as not flushed, so settling flushes the whole way up.
    flushes.take();
    settle(&store);
    let seen = flushes.take();
    let mut dir = file_of(&root, &key(3));
    while dir != root.join("objects") {
        dir.pop();
        assert!(seen.contains(&(Flush::Dir, dir.clone())), "{dir:?}");
    }
    assert_eq!(log_files(&root).len(), 1, "only the active segment is left");
}

#[test]
fn a_damaged_middle_is_reported_and_kept_and_the_rest_is_written() {
    let root = root("damaged");
    let flushes = Flushes::default();
    let store = open(&root, options(&flushes), &[]);
    for n in 1..=3 {
        install(&store, &key(n), &[n; 300]).unwrap();
    }
    drop(store);
    let segment = root.join("intake").join(&log_files(&root)[0]);
    let mut bytes = std::fs::read(&segment).unwrap();
    let at = bytes.windows(300).position(|w| w == [2; 300]).unwrap();
    bytes[at] = 0;
    std::fs::write(&segment, &bytes).unwrap();
    for n in 1..=3 {
        std::fs::write(file_of(&root, &key(n)), b"").unwrap();
    }
    let rows: Vec<_> = (1..=3).map(|n| (key(n), 300)).collect();
    let store = open(&root, options(&flushes), &rows);
    assert_eq!(read(&store, &key(1)), [1; 300]);
    assert_eq!(read(&store, &key(2)), b"", "left as it is");
    assert_eq!(read(&store, &key(3)), [3; 300]);
    settle(&store);
    let kept: Vec<_> = log_files(&root)
        .into_iter()
        .filter(|n| n.ends_with(".damaged"))
        .collect();
    assert_eq!(kept.len(), 1);
    drop(store);
    // Kept for the operator, not played again.
    std::fs::write(file_of(&root, &key(1)), b"later").unwrap();
    let store = open(&root, options(&flushes), &rows);
    assert_eq!(read(&store, &key(1)), b"later");
    assert!(log_files(&root).contains(&kept[0]));
}

#[test]
fn a_segment_goes_only_after_every_flush_and_a_deleted_file_is_no_error() {
    let root = root("settle");
    let flushes = Flushes::default();
    let store = open(&root, options(&flushes), &[]);
    for n in 1..=3 {
        install(&store, &key(n), b"x").unwrap();
    }
    store.delete(&key(2)).unwrap();
    let old = log_files(&root)[0].clone();
    drop(store);
    let hook = {
        let (segment, inner) = (root.join("intake").join(&old), flushes.hook());
        let hook: FlushHook = Arc::new(move |what, path: &Path| {
            if what == Flush::File
                || path.starts_with(segment.ancestors().nth(2).unwrap().join("objects"))
            {
                assert!(segment.exists(), "gone before {path:?} was flushed");
            }
            inner(what, path)
        });
        hook
    };
    let rows = [(key(1), 1), (key(3), 1)];
    let store = open(
        &root,
        IntakeOptions {
            flush_hook: Some(hook),
            ..options(&flushes)
        },
        &rows,
    );
    flushes.take();
    settle(&store);
    assert!(!log_files(&root).contains(&old));
    let seen = flushes.take();
    for n in [1, 3] {
        let file = file_of(&root, &key(n));
        assert!(seen.contains(&(Flush::Dir, file.parent().unwrap().into())));
        assert!(seen.contains(&(Flush::File, file)));
    }
}

#[test]
fn a_large_install_flushes_the_directories_the_log_left_unflushed() {
    let root = root("large-after-small");
    let flushes = Flushes::default();
    let store = open(&root, options(&flushes), &[]);
    let small = key(0xab);
    install(&store, &small, b"small").unwrap();
    flushes.take();
    let mut id = [0xab; 32];
    id[31] = 1;
    let mut large = small;
    large.id = ObjectId::from_bytes(id);
    install(&store, &large, &vec![1; 300 << 10]).unwrap();
    // Both fan-out levels, the folder and the account, then the rename.
    let leaf = file_of(&root, &large).parent().unwrap().to_path_buf();
    let mut above: Vec<_> = leaf
        .ancestors()
        .skip(1)
        .take(4)
        .map(PathBuf::from)
        .collect();
    above.push(leaf);
    let dirs = |seen: Vec<(Flush, PathBuf)>| -> Vec<PathBuf> {
        let dirs = seen.into_iter().filter(|(w, _)| *w == Flush::Dir);
        dirs.map(|(_, p)| p).collect()
    };
    assert_eq!(dirs(flushes.take()), above);
    // Once is enough.
    id[31] = 2;
    large.id = ObjectId::from_bytes(id);
    install(&store, &large, &vec![1; 300 << 10]).unwrap();
    assert_eq!(dirs(flushes.take()).len(), 1);
}

#[test]
fn a_full_log_sends_objects_the_direct_way_until_it_is_settled() {
    let root = root("full");
    let flushes = Flushes::default();
    let limits = IntakeOptions {
        max_records: 2,
        ..options(&flushes)
    };
    let store = open(&root, limits, &[]);
    flushes.take();
    for n in 1..=3 {
        install(&store, &key(n), b"x").unwrap();
    }
    assert_eq!(flushes.count(Flush::Log), 2);
    assert_eq!(
        flushes.count(Flush::File),
        1,
        "the third was flushed itself"
    );
    settle(&store);
    flushes.take();
    install(&store, &key(4), b"x").unwrap();
    assert_eq!(flushes.count(Flush::File), 0, "room again");
}

#[test]
fn an_object_stored_again_directly_is_not_overwritten_by_its_older_record() {
    let root = root("again");
    let flushes = Flushes::default();
    let limits = IntakeOptions {
        max_records: 1,
        ..options(&flushes)
    };
    let store = open(&root, limits, &[]);
    install(&store, &key(1), b"old").unwrap();
    store.delete(&key(1)).unwrap();
    install(&store, &key(1), b"new").unwrap();
    drop(store);
    let store = open(&root, options(&flushes), &[(key(1), 3)]);
    assert_eq!(read(&store, &key(1)), b"new");
}

#[cfg(unix)]
#[test]
fn the_log_is_private_to_the_servers_user() {
    use std::os::unix::fs::PermissionsExt;
    let root = root("mode");
    let store = open(&root, options(&Flushes::default()), &[]);
    install(&store, &key(1), b"x").unwrap();
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    let dir = root.join("intake");
    assert_eq!(mode(&dir), 0o700);
    assert_eq!(mode(&dir.join(&log_files(&root)[0])), 0o600);
}

/// Blob content the way the server knows it: the first byte is the format version.
fn whole(n: u8) -> [u8; 300] {
    let mut body = [n; 300];
    body[0] = 1;
    body
}

/// Every segment is due at once, also right after a failure.
fn pressed(flushes: &Flushes) -> IntakeOptions {
    IntakeOptions {
        max_records: 3,
        ..options(flushes)
    }
}

/// Security review H1: after a failed flush the kernel reports the next one of the same file as
/// done, although the data never reached the disk.
#[test]
fn a_file_whose_flush_failed_once_is_written_again_by_the_next_start() {
    let root = root("flush-failed-once");
    let flushes = Flushes::default();
    let store = open(&root, pressed(&flushes), &[]);
    install(&store, &key(1), b"one").unwrap();
    install(&store, &key(2), b"two").unwrap();
    flushes.fail(Some(Flush::File));
    settle(&store);
    flushes.fail(None);
    settle(&store);
    settle(&store);
    drop(store);
    std::fs::write(file_of(&root, &key(1)), b"").unwrap();
    let store = open(&root, options(&flushes), &[(key(1), 3), (key(2), 3)]);
    assert_eq!(read(&store, &key(1)), b"one");
    // The new process settles it: its files are new ones.
    settle(&store);
    assert_eq!(log_files(&root).len(), 1);
}

#[test]
fn later_segments_never_let_a_kept_ones_older_record_win() {
    let root = root("kept-order");
    let flushes = Flushes::default();
    let limits = IntakeOptions {
        max_records: 5,
        ..options(&flushes)
    };
    let store = open(&root, limits, &[]);
    install(&store, &key(1), b"old").unwrap();
    install(&store, &key(4), b"old").unwrap();
    install(&store, &key(5), b"x").unwrap();
    flushes.fail(Some(Flush::File));
    settle(&store);
    flushes.fail(None);
    let kept = log_files(&root).len();
    // One object of the kept segment is stored again through the log, one directly.
    store.delete(&key(1)).unwrap();
    install(&store, &key(1), b"new").unwrap();
    settle(&store);
    store.delete(&key(4)).unwrap();
    install(&store, &key(4), &vec![4; 300 << 10]).unwrap();
    settle(&store);
    assert!(log_files(&root).len() > kept, "both later segments stay");
    // One that shares nothing with it goes.
    let before = log_files(&root).len();
    install(&store, &key(9), b"other").unwrap();
    settle(&store);
    settle(&store);
    assert_eq!(log_files(&root).len(), before);
    drop(store);
    let rows = [(key(1), 3), (key(4), 300 << 10), (key(5), 1), (key(9), 5)];
    let store = open(&root, options(&flushes), &rows);
    assert_eq!(read(&store, &key(1)), b"new");
    assert_eq!(read(&store, &key(4)).len(), 300 << 10);
}

#[test]
fn a_directory_whose_flush_failed_is_not_trusted_again() {
    let root = root("dir-failed-once");
    let flushes = Flushes::default();
    // Only directories of objects fail, not the log's own: that would keep the segment from
    // being replaced and settled at all.
    let failing = Arc::new(AtomicBool::new(true));
    let fail = failing.clone();
    let limits = IntakeOptions {
        flush_hook: Some(Arc::new(move |what, path: &Path| {
            let object = path.components().any(|c| c.as_os_str() == "objects");
            if what == Flush::Dir && object && fail.load(Ordering::Relaxed) {
                return Err(std::io::Error::other("no flush (test)"));
            }
            Ok(())
        })),
        ..pressed(&flushes)
    };
    let store = open(&root, limits, &[]);
    install(&store, &key(1), b"one").unwrap();
    settle(&store);
    failing.store(false, Ordering::Relaxed);
    // The same object directory: another object of the fan-out directory of the first.
    let mut id = [1; 32];
    id[31] = 7;
    let mut beside = key(1);
    beside.id = ObjectId::from_bytes(id);
    install(&store, &beside, b"two").unwrap();
    for _ in 0..3 {
        settle(&store);
    }
    drop(store);
    for lost in [key(1), beside] {
        std::fs::remove_file(file_of(&root, &lost)).unwrap();
    }
    let store = open(&root, options(&flushes), &[(key(1), 3), (beside, 3)]);
    assert_eq!(read(&store, &key(1)), b"one");
    assert_eq!(read(&store, &beside), b"two");
}

#[test]
fn a_shutdown_while_settling_is_no_failed_flush() {
    let root = root("stop-settling");
    let flushes = Flushes::default();
    let store = open(&root, options(&flushes), &[]);
    install(&store, &key(1), b"one").unwrap();
    store.maintain(&AtomicBool::new(true));
    assert!(log_files(&root).len() > 1);
    settle(&store);
    assert_eq!(log_files(&root).len(), 1);
}

/// Security review M2.
#[test]
fn restarts_leave_no_empty_segments_behind() {
    let root = root("restarts");
    let flushes = Flushes::default();
    for _ in 0..5 {
        drop(open(&root, options(&flushes), &[]));
    }
    assert_eq!(log_files(&root).len(), 1);
}

#[test]
fn a_segment_that_cannot_be_made_leaves_no_file() {
    for what in [Flush::Log, Flush::Dir] {
        // A store of its own: after a failure the next try waits.
        let root = root("half-made");
        let flushes = Flushes::default();
        let store = open(&root, options(&flushes), &[]);
        install(&store, &key(1), b"one").unwrap();
        let before = log_files(&root);
        flushes.take();
        flushes.fail(Some(what));
        settle(&store);
        flushes.fail(None);
        assert_eq!(flushes.count(Flush::Log), 1, "{what:?}: one was tried");
        assert_eq!(log_files(&root), before, "{what:?}");
    }
}

/// Bytes the log takes on the disk.
fn log_bytes(root: &Path) -> u64 {
    let files = std::fs::read_dir(root.join("intake")).unwrap();
    files.map(|e| e.unwrap().metadata().unwrap().len()).sum()
}

#[test]
fn kept_segments_stay_below_the_limit_of_the_log() {
    let root = root("kept-limit");
    let flushes = Flushes::default();
    let limits = IntakeOptions {
        max_bytes: 20 << 20,
        ..options(&flushes)
    };
    let store = open(&root, limits, &[]);
    for n in 1..=30 {
        install(&store, &key(n), b"small").unwrap();
        flushes.fail(Some(Flush::File));
        settle(&store);
        flushes.fail(None);
        // Stored again directly: the log takes a `Forget` even when it is full.
        store.delete(&key(n)).unwrap();
        install(&store, &key(n), &vec![n; 300 << 10]).unwrap();
        let bytes = log_bytes(&root);
        assert!(bytes <= 24 << 20, "{n}: {bytes} bytes");
    }
    flushes.take();
    for _ in 0..5 {
        settle(&store);
    }
    assert_eq!(flushes.count(Flush::Log), 0, "a full log makes no segments");
    install(&store, &key(99), b"small").unwrap();
    assert_eq!(flushes.count(Flush::File), 1, "the direct way");
}

/// Security review M3: a full disk must not keep the server from starting.
#[test]
fn a_start_without_room_for_a_segment_serves_the_direct_way() {
    let root = root("no-room");
    let flushes = Flushes::default();
    flushes.fail(Some(Flush::Log));
    let store = open(&root, options(&flushes), &[]);
    flushes.fail(None);
    flushes.take();
    install(&store, &key(1), b"one").unwrap();
    assert_eq!(flushes.count(Flush::Log), 0);
    assert_eq!(flushes.count(Flush::File), 1);
    drop(store);

    // Not even the directory of the log can be made.
    std::fs::remove_dir_all(root.join("intake")).unwrap();
    std::fs::write(root.join("intake"), b"in the way").unwrap();
    let store = open(&root, options(&flushes), &[]);
    install(&store, &key(2), b"two").unwrap();
    assert_eq!(read(&store, &key(2)), b"two");
}

/// Flips a byte in the header of the last record of the only segment with records.
fn damage_last_header(intake: &Path) {
    let segment = std::fs::read_dir(intake)
        .unwrap()
        .map(|e| e.unwrap().path())
        .max()
        .unwrap();
    let mut bytes = std::fs::read(&segment).unwrap();
    let at = bytes.windows(4).rposition(|w| w == b"HDir").unwrap();
    bytes[at + 10] ^= 0xff;
    std::fs::write(&segment, &bytes).unwrap();
}

fn damaged_files(root: &Path) -> Vec<PathBuf> {
    let names = log_files(root).into_iter();
    names
        .filter(|n| n.ends_with(".damaged"))
        .map(|n| root.join("intake").join(n))
        .collect()
}

/// Security review N1: nothing in the log says that its last record was confirmed.
#[test]
fn a_lost_last_record_is_found_by_the_youngest_rows() {
    for lost in [true, false] {
        let root = root("last-record");
        let flushes = Flushes::default();
        let store = open(&root, options(&flushes), &[]);
        install(&store, &key(1), &whole(1)).unwrap();
        install(&store, &key(2), &whole(2)).unwrap();
        drop(store);
        damage_last_header(&root.join("intake"));
        if lost {
            std::fs::write(file_of(&root, &key(2)), [0; 300]).unwrap();
        }
        let rows = [(key(1), 300), (key(2), 300)];
        let recent = [(key(2), 300), (key(1), 300)];
        let store = open_checking(&root, options(&flushes), &rows, &recent);
        settle(&store);
        assert_eq!(damaged_files(&root).len(), usize::from(lost));
        assert_eq!(read(&store, &key(1)), whole(1));
    }
}

/// Security review N3.
#[test]
fn one_account_cannot_take_the_log_from_the_others() {
    let root = root("account-share");
    let flushes = Flushes::default();
    let by_records = IntakeOptions {
        max_account_records: 1,
        ..options(&flushes)
    };
    let by_bytes = IntakeOptions {
        max_account_bytes: 500,
        ..options(&flushes)
    };
    for limits in [by_records, by_bytes] {
        let store = open(&root, limits, &[]);
        flushes.take();
        let mut other = key(3);
        other.account = AccountId::from_bytes([9; 16]);
        let ways = |key: &ObjectKey| {
            install(&store, key, &whole(1)).unwrap();
            let ways = (flushes.count(Flush::Log), flushes.count(Flush::File));
            flushes.take();
            ways
        };
        assert_eq!(ways(&key(1)), (1, 0));
        assert_eq!(ways(&key(2)), (0, 1), "its share is used up");
        assert_eq!(ways(&other), (1, 0), "another account is not affected");
        settle(&store);
        flushes.take();
        assert_eq!(ways(&key(4)), (1, 0), "settled: room again");
        drop(store);
        std::fs::remove_dir_all(&root).unwrap();
    }
}

// ---------------------------------------------------------------------------------------------
// The whole server
// ---------------------------------------------------------------------------------------------

async fn rows(server: &TestServer) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM objects")
        .fetch_one(&server.app.db)
        .await
        .unwrap()
}

async fn start(name: &str, intake: IntakeOptions, keep_data: bool) -> TestServer {
    TestServer::with(
        name,
        Options {
            intake,
            keep_data,
            ..Options::default()
        },
    )
    .await
}

#[tokio::test]
async fn no_upload_is_answered_before_the_log_is_flushed() {
    let (gate, hook) = LogGate::new();
    let intake = IntakeOptions {
        flush_hook: Some(hook),
        ..IntakeOptions::default()
    };
    let mut server = start("intake-answer", intake, false).await;
    let device = Device::new();
    let account = Account::create(&server, &device, &[]).await;
    let client = account.sign_in(&server, &device).await;
    let folder = FolderId::from_bytes(random());
    gate.closed.store(true, Ordering::SeqCst);
    let sending =
        tokio::spawn(
            async move { upload(&client, &folder, &Obj::new(ObjectType::Chunk, 9)).await },
        );
    let gate = tokio::task::spawn_blocking(move || {
        gate.arrived.recv_timeout(Duration::from_secs(30)).unwrap();
        gate
    })
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!sending.is_finished());
    assert_eq!(
        rows(&server).await,
        0,
        "no row before the object is durable"
    );
    gate.closed.store(false, Ordering::SeqCst);
    gate.go.send(()).unwrap();
    assert_eq!(sending.await.unwrap().status, 201);
    assert_eq!(rows(&server).await, 1);
    server.stop().await.unwrap();
}

#[tokio::test]
async fn an_upload_whose_log_flush_fails_is_refused_without_row_or_file() {
    let flushes = Flushes::default();
    let intake = IntakeOptions {
        flush_hook: Some(flushes.hook()),
        ..IntakeOptions::default()
    };
    let mut server = start("intake-refused", intake, false).await;
    let device = Device::new();
    let account = Account::create(&server, &device, &[]).await;
    let client = account.sign_in(&server, &device).await;
    let folder = FolderId::from_bytes(random());
    let obj = Obj::new(ObjectType::Chunk, 9);
    flushes.fail(Some(Flush::Log));
    assert_eq!(upload(&client, &folder, &obj).await.status, 500);
    assert_eq!(rows(&server).await, 0);
    flushes.fail(None);
    assert_eq!(upload(&client, &folder, &obj).await.status, 201, "again");
    let reply = client.get(&object_path(&folder, &obj.id)).await;
    assert_eq!(reply.body, obj.blob);
    server.stop().await.unwrap();
}

#[tokio::test]
async fn a_restarted_server_serves_confirmed_uploads_a_power_failure_emptied() {
    let name = "intake-restart";
    let mut server = start(name, IntakeOptions::default(), false).await;
    let device = Device::new();
    let account = Account::create(&server, &device, &[]).await;
    let client = account.sign_in(&server, &device).await;
    let folder = FolderId::from_bytes(random());
    let objects: Vec<Obj> = (0..5).map(|_| Obj::new(ObjectType::Chunk, 500)).collect();
    for obj in &objects {
        assert_eq!(upload(&client, &folder, obj).await.status, 201);
    }
    server.stop().await.unwrap();
    let file = |obj: &Obj| {
        let key = ObjectKey {
            account: account.id,
            folder,
            id: obj.id,
        };
        file_of(&data_dir_of(name), &key)
    };
    for obj in &objects {
        std::fs::write(file(obj), b"").unwrap();
    }
    // The last one was deleted before the crash.
    let db = hangar_drive_server::db::connect(&data_dir_of(name).join("drive.sqlite3"))
        .await
        .unwrap();
    sqlx::query("DELETE FROM objects WHERE object_id = ?")
        .bind(objects[4].id.as_bytes().as_slice())
        .execute(&db)
        .await
        .unwrap();
    db.close().await;
    std::fs::remove_file(file(&objects[4])).unwrap();

    let quick = IntakeOptions {
        rotate_after: Duration::ZERO,
        settle_after: Duration::ZERO,
        ..IntakeOptions::default()
    };
    let mut server = start(name, quick, true).await;
    let client = account.sign_in(&server, &device).await;
    for obj in &objects[..4] {
        let reply = client.get(&object_path(&folder, &obj.id)).await;
        assert_eq!((reply.status, &reply.body), (200, &obj.blob));
    }
    assert!(!file(&objects[4]).exists());
    // The background work settles what the first server left.
    let log = data_dir_of(name).join("intake");
    for _ in 0..500 {
        if std::fs::read_dir(&log).unwrap().count() == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(std::fs::read_dir(&log).unwrap().count(), 1);
    server.stop().await.unwrap();
}

/// Security review M2: a server that cannot start for another reason leaves the log alone.
#[tokio::test]
async fn a_start_that_fails_on_its_certificate_or_port_does_not_touch_the_log() {
    let dir = data_dir("intake-no-start");
    let config = hangar_drive_server::config::Config::from_lookup(|name| match name {
        "HANGAR_DRIVE_DATA_DIR" => Some(dir.clone().into_os_string()),
        "HANGAR_DRIVE_PUBLIC_URL" => Some("https://drive.example.org/".into()),
        "HANGAR_DRIVE_TLS_CERT" => Some(dir.join("missing.pem").into_os_string()),
        "HANGAR_DRIVE_TLS_KEY" => Some(dir.join("missing.key").into_os_string()),
        _ => None,
    })
    .unwrap();
    let deps = hangar_drive_server::Deps {
        gc_job: false,
        ..Default::default()
    };
    let failed = hangar_drive_server::build(&config, deps).await;
    assert!(matches!(
        failed.err(),
        Some(hangar_drive_server::StartError::Tls(_))
    ));
    assert!(!dir.join("intake").exists());

    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = taken.local_addr().unwrap().port().to_string();
    let mut server = std::process::Command::new(env!("CARGO_BIN_EXE_hangar-drive-server"))
        .arg("serve")
        .env("HANGAR_DRIVE_DATA_DIR", &dir)
        .env("HANGAR_DRIVE_PORT", &port)
        .env("HANGAR_DRIVE_PUBLIC_URL", "https://drive.example.org/")
        .env_remove("HANGAR_DRIVE_BIND")
        .env_remove("HANGAR_DRIVE_TLS_CERT")
        .env_remove("HANGAR_DRIVE_TLS_KEY")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    for _ in 0..500 {
        if server.try_wait().unwrap().is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let ended = server.try_wait().unwrap();
    let _ = server.kill();
    assert!(!ended.expect("it ends by itself").success());
    assert!(!dir.join("intake").exists());
}

/// Security review N1, through the server: the start looks up the youngest rows itself.
#[tokio::test]
async fn a_restarted_server_checks_the_files_of_the_youngest_rows() {
    let name = "intake-youngest";
    let mut server = start(name, IntakeOptions::default(), false).await;
    let device = Device::new();
    let account = Account::create(&server, &device, &[]).await;
    let client = account.sign_in(&server, &device).await;
    let folder = FolderId::from_bytes(random());
    let objects = [(); 3].map(|()| Obj::new(ObjectType::Chunk, 500));
    for obj in &objects {
        assert_eq!(upload(&client, &folder, obj).await.status, 201);
    }
    server.stop().await.unwrap();
    let root = data_dir_of(name);
    damage_last_header(&root.join("intake"));
    let key = ObjectKey {
        account: account.id,
        folder,
        id: objects[2].id,
    };
    std::fs::write(file_of(&root, &key), b"").unwrap();
    let quick = IntakeOptions {
        rotate_after: Duration::ZERO,
        settle_after: Duration::ZERO,
        ..IntakeOptions::default()
    };
    let mut server = start(name, quick, true).await;
    for _ in 0..500 {
        if !damaged_files(&root).is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(damaged_files(&root).len(), 1);
    server.stop().await.unwrap();
}

/// Security review N2: encrypted content of deleted objects must not stay for ever, but a part
/// that may hold the only copy of an object does.
#[tokio::test]
async fn an_old_damaged_part_goes_unless_an_object_may_need_it() {
    let name = "intake-old-damaged";
    let mut server = start(name, IntakeOptions::default(), false).await;
    let device = Device::new();
    let account = Account::create(&server, &device, &[]).await;
    let client = account.sign_in(&server, &device).await;
    let folder = FolderId::from_bytes(random());
    let obj = Obj::new(ObjectType::Chunk, 500);
    assert_eq!(upload(&client, &folder, &obj).await.status, 201);
    server.stop().await.unwrap();

    let root = data_dir_of(name);
    let segment = root.join("intake").join(&log_files(&root)[0]);
    let kept = root.join("intake").join("00000000000000ff.log.damaged");
    let file = file_of(
        &root,
        &ObjectKey {
            account: account.id,
            folder,
            id: obj.id,
        },
    );
    let mut server = start(name, IntakeOptions::default(), true).await;
    let store = {
        let mut store = FsStore::open(root.join("objects"), root.join("staging")).unwrap();
        let dir = data_dir("intake-old-damaged-log");
        let left = FsStore::left_over(&dir).unwrap();
        store
            .start_intake(&dir, left, &HashMap::new(), &[], IntakeOptions::default())
            .unwrap();
        // The service looks into the directory of its store's log.
        (store, dir)
    };
    let (store, dir) = store;
    let kept_there = dir.join(kept.file_name().unwrap());
    let day = Duration::from_secs(86_400);
    let written = std::fs::metadata(&segment).unwrap().modified().unwrap();
    let clear = async |days: u32| {
        hangar_drive_server::service::retention::clear_damaged(
            &server.app.db,
            &store,
            written + day * days,
        )
        .await
        .unwrap()
    };
    let bytes = std::fs::read(&segment).unwrap();
    let put = |bytes: &[u8]| {
        std::fs::write(&kept_there, bytes).unwrap();
        let file = std::fs::File::options()
            .write(true)
            .open(&kept_there)
            .unwrap();
        file.set_modified(written).unwrap();
    };

    put(&bytes);
    assert_eq!(clear(29).await, 0);
    assert!(kept_there.exists(), "not old enough");
    let whole = std::fs::read(&file).unwrap();
    std::fs::write(&file, vec![0; whole.len()]).unwrap();
    assert_eq!(clear(31).await, 0);
    assert!(kept_there.exists(), "may be the only copy");
    std::fs::write(&file, &whole).unwrap();
    let mut unreadable = bytes.clone();
    let at = bytes.windows(4).rposition(|w| w == b"HDir").unwrap();
    unreadable[at + 10] ^= 0xff;
    put(&unreadable);
    assert_eq!(clear(31).await, 0);
    assert!(kept_there.exists(), "nobody can say whose content it is");
    put(&bytes);
    assert_eq!(clear(31).await, 1);
    assert!(!kept_there.exists());
    server.stop().await.unwrap();
}
