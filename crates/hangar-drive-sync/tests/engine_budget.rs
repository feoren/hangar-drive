//! The engine stays responsive during long work: a round stops at its work budget at a clean
//! point (between hash batches, between object uploads before the commit, between downloaded
//! files), the loop answers commands and sends progress snapshots in between, and the next
//! round carries on. Nothing is uploaded twice and no half commit is made, also when the app
//! ends in the middle of an upload and starts again.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use hangar_drive_protocol::ids::*;
use hangar_drive_sync::api::{ApiResult, BackendEvent, FolderPhase, FolderStatus, Snapshot};
use hangar_drive_sync::engine::{Engine, EngineCore, EnginePorts, EngineSettings};
use hangar_drive_sync::folder::ReanchorOutcome;
use hangar_drive_sync::memory::{
    FsCall, MemFs, MemServer, MemStore, SeededRandom, ServerState, SharedClock, SharedKeychain,
};
use hangar_drive_sync::plan_job::JobGate;
use hangar_drive_sync::ports::{ChunkList, Clock, FileSystem, ServerApi, Store};
use hangar_drive_sync::tree::{ContentKey, Node, ROOT};

type Disks = Rc<RefCell<BTreeMap<PathBuf, Arc<MemFs>>>>;

const START_MS: i64 = 1_795_651_200_000;
/// The longest a command may wait while every upload hangs for a second on the server.
const COMMAND_BOUND: Duration = Duration::from_millis(500);

struct World {
    shared: Rc<RefCell<ServerState>>,
    disks: Disks,
    clock: SharedClock,
}

impl World {
    fn new(clock: SharedClock) -> Self {
        Self {
            shared: MemServer::new_shared(),
            disks: Rc::default(),
            clock,
        }
    }

    /// An installation with its own keychain and local index; the same two make the same
    /// installation after a restart of the app.
    fn device(&self, seed: u64, keychain: &SharedKeychain, store: &MemStore) -> EngineCore {
        let server = Rc::clone(&self.shared);
        let disks = Rc::clone(&self.disks);
        let ports = EnginePorts {
            store: Box::new(store.clone()),
            keychain: Box::new(keychain.clone()),
            clock: Box::new(self.clock.clone()),
            entropy: Box::new(SeededRandom::new(seed)),
            fs: Box::new(move |path: &Path| {
                let fs = disks
                    .borrow_mut()
                    .entry(path.to_path_buf())
                    .or_insert_with(|| Arc::new(MemFs::new(true)))
                    .clone();
                let events =
                    Box::new(fs.clone()) as Box<dyn hangar_drive_sync::watch::ChangeSource>;
                Ok((Box::new(fs) as Box<dyn FileSystem>, Some(events)))
            }),
            server: Box::new(move |config, identity| {
                let device = identity.map_or(DeviceId::from_bytes([0; 16]), |i| i.device);
                Ok(
                    Box::new(MemServer::connect_pinned(&server, device, config.pin))
                        as Box<dyn ServerApi>,
                )
            }),
            roots: Box::new(|path: &Path, _existing: &[PathBuf]| Ok(path.to_path_buf())),
        };
        EngineCore::open(ports, EngineSettings::default()).unwrap()
    }

    fn disk(&self, path: &str) -> Arc<MemFs> {
        self.disks.borrow()[&PathBuf::from(path)].clone()
    }

    /// The folder's objects on the server: how often each was uploaded, how many the server
    /// holds, and how many the head's tree references.
    fn objects(&self, folder: &FolderId) -> (u64, usize, usize) {
        let s = self.shared.borrow();
        let most = s.object_puts.values().copied().max().unwrap_or(0);
        (most, s.object_count(folder), s.live_set(folder).len())
    }
}

/// A new account with its code confirmed and one folder with `files` small files of distinct
/// content; returns the folder ID.
fn account_with_files(world: &World, core: &mut EngineCore, files: usize) -> FolderId {
    let link = format!("http://localhost:8080/join#{}", base64url(&[9; 16]));
    let ApiResult::Ok(code) = core.begin_account(&link, "Laptop").unwrap() else {
        panic!("begin");
    };
    let group = code.groups[code.check_group as usize - 1].clone();
    assert!(core.confirm_recovery_group(&group).unwrap());
    let folder = core.add_folder("mem:/a/Docs", "Docs").unwrap();
    let fs = world.disk("mem:/a/Docs");
    fs.user_mkdir(&["sub".to_owned()]);
    for i in 0..files {
        let dir = if i.is_multiple_of(2) { "sub" } else { "" };
        let mut path: Vec<String> = Vec::new();
        if !dir.is_empty() {
            path.push(dir.to_owned());
        }
        path.push(format!("file-{i:04}.txt"));
        assert!(fs.user_write(&path, format!("content of file {i}").as_bytes()));
    }
    FolderId::from_hex(&folder).unwrap()
}

fn folder_status(snapshot: &Snapshot) -> FolderStatus {
    snapshot.folders[0].status
}

thread_local! {
    /// The engine thread's server, so a command can report its counters to the test thread.
    static SERVER: RefCell<Option<Rc<RefCell<ServerState>>>> = const { RefCell::new(None) };
}

#[test]
fn the_engine_answers_and_reports_progress_during_a_large_upload() {
    const FILES: usize = 150;
    let (handle, events) = Engine::spawn(
        || {
            let world = World::new(SharedClock::at(START_MS));
            let mut core = world.device(1, &SharedKeychain::default(), &MemStore::new());
            account_with_files(&world, &mut core, FILES);
            // Every upload takes 100 ms of engine time (the budget sees ten per second) and
            // 15 ms of real time: the whole upload of some 300 objects takes several seconds.
            world.shared.borrow_mut().put_cost =
                Some(world.clock.cost(100, Duration::from_millis(15)));
            SERVER.with(|s| *s.borrow_mut() = Some(Rc::clone(&world.shared)));
            Ok(core)
        },
        // The app's pause between passes: with work left the loop must not wait for it.
        Duration::from_secs(5),
    )
    .unwrap();

    // The first event is the stored state, before any scan or upload.
    let first = events.recv_timeout(Duration::from_secs(5)).unwrap();
    let BackendEvent::Snapshot { snapshot } = first else {
        panic!("the first event is a snapshot");
    };
    assert_eq!(snapshot.folders.len(), 1);

    // Progress snapshots arrive while the upload runs: uploading, with bytes left going down.
    let mut seen_left: Vec<u64> = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(30);
    while seen_left.len() < 3 {
        assert!(Instant::now() < deadline, "no progress snapshots");
        let Ok(BackendEvent::Snapshot { snapshot }) = events.recv_timeout(Duration::from_secs(10))
        else {
            continue;
        };
        if let FolderStatus::Uploading { count } = folder_status(&snapshot) {
            assert_eq!(count, FILES as u64);
            assert!(snapshot.sync.pending_files >= FILES as u64);
            if snapshot.sync.bytes_left > 0 {
                seen_left.push(snapshot.sync.bytes_left);
            }
        }
    }
    assert!(
        seen_left.windows(2).all(|w| w[1] <= w[0]) && seen_left.last() < seen_left.first(),
        "bytes left go down: {seen_left:?}"
    );

    // Commands are answered within a slice, not after the whole upload.
    for _ in 0..5 {
        let asked = Instant::now();
        let snapshot = handle.call(|core| core.snapshot()).unwrap();
        let waited = asked.elapsed();
        assert!(
            waited < Duration::from_millis(1500),
            "a command waited {waited:?} during the upload"
        );
        if snapshot.folders[0].status == FolderStatus::UpToDate {
            break;
        }
    }

    // The upload ends without the loop's five second pause between slices.
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        assert!(Instant::now() < deadline, "the upload did not finish");
        let snapshot = handle.call(|core| core.snapshot()).unwrap();
        if snapshot.folders[0].status == FolderStatus::UpToDate {
            assert_eq!(snapshot.sync.pending_files, 0);
            assert_eq!(snapshot.sync.bytes_left, 0);
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    // Every object went up exactly once, and the server holds exactly the committed tree.
    let (most, uploaded, calls) = handle
        .call(|_| {
            SERVER.with(|s| {
                let s = s.borrow();
                let s = s.as_ref().unwrap().borrow();
                let most = s.object_puts.values().copied().max().unwrap_or(0);
                (most, s.object_puts.len(), s.calls)
            })
        })
        .unwrap();
    assert_eq!(most, 1, "an object was uploaded twice");
    assert!(uploaded >= 2 * FILES, "chunks and manifests: {uploaded}");
    assert!(calls > 0);
}

#[test]
fn an_upload_cut_off_by_the_end_of_the_app_resumes_after_a_restart() {
    const FILES: usize = 60;
    let world = World::new(SharedClock::at(START_MS));
    let keys = SharedKeychain::default();
    let store = MemStore::new();
    let mut core = world.device(1, &keys, &store);
    let folder = account_with_files(&world, &mut core, FILES);
    world.shared.borrow_mut().put_cost = Some(world.clock.cost(100, Duration::ZERO));

    // One pass: the scan, then uploads until the budget is spent. No commit yet.
    core.tick();
    assert!(core.has_more_work());
    let (most, stored, _) = world.objects(&folder);
    assert_eq!(most, 1);
    assert!(
        stored > 0 && stored < 2 * FILES,
        "part of the upload: {stored}"
    );
    assert_eq!(world.shared.borrow().head(&folder), None, "no commit yet");
    let snapshot = core.snapshot();
    assert_eq!(
        folder_status(&snapshot),
        FolderStatus::Uploading {
            count: FILES as u64
        }
    );
    assert!(snapshot.sync.bytes_left > 0);
    assert_eq!(snapshot.sync.last_sync, None);

    // The app ends here and starts again with the same index and keychain.
    drop(core);
    let mut core = world.device(1, &keys, &store);
    let mut passes = 0;
    loop {
        world.clock.advance(1_000);
        core.tick();
        passes += 1;
        if !core.has_more_work() && core.snapshot().folders[0].status == FolderStatus::UpToDate {
            break;
        }
        assert!(passes < 100, "the upload did not finish");
    }
    assert!(passes > 1, "the rest took more than one budget");
    let (most, stored, live) = world.objects(&folder);
    assert_eq!(most, 1, "an object was uploaded twice");
    assert_eq!(stored, live, "the server holds exactly the committed tree");
    assert!(world.shared.borrow().head(&folder).is_some());
    let snapshot = core.snapshot();
    assert_eq!(snapshot.sync.pending_files, 0);
    assert_eq!(snapshot.sync.bytes_left, 0);
    assert!(snapshot.sync.last_sync.is_some());
    let total: u64 = (0..FILES)
        .map(|i| format!("content of file {i}").len() as u64)
        .sum();
    assert_eq!(snapshot.folders[0].bytes, Some(total));
}

#[test]
fn a_large_first_scan_hashes_in_slices_and_commits_every_file() {
    const FILES: usize = 100;
    let world = World::new(SharedClock::at(START_MS));
    let keys = SharedKeychain::default();
    let store = MemStore::new();
    let mut core = world.device(1, &keys, &store);
    let folder = account_with_files(&world, &mut core, FILES);
    // Every read takes 20 ms; hashing a small file reads twice (the data, then the end), and
    // sealing it for the upload once more: all of them take several budgets.
    world
        .disk("mem:/a/Docs")
        .set_read_cost(Some(world.clock.cost(20, Duration::ZERO)));
    assert_eq!(
        core.snapshot().folders[0].file_count,
        None,
        "before the scan"
    );

    let started = world.clock.now_ms();
    core.tick();
    let took = world.clock.now_ms() - started;
    assert!(core.has_more_work(), "the scan stopped at its budget");
    // The file count does not jump: files waiting for their hash count already.
    let early = core.snapshot();
    assert_eq!(early.folders[0].file_count, Some(FILES as u64));
    // A pass cut at its budget is no full sync (security review of the budget, L1).
    assert_eq!(early.sync.last_sync, None);
    // One hash batch (32 files, 1.3 s here) plus a quarter budget of uploads at most.
    assert!(took < 2_000, "one pass took {took} ms of work");
    let first = core.snapshot();
    let FolderStatus::Uploading { count } = folder_status(&first) else {
        panic!(
            "the folder shows that it uploads: {:?}",
            folder_status(&first)
        );
    };
    // Files left unhashed at the budget count as still to upload, so a large first scan never
    // reads as up to date while it works (seen live on 2026-11-28: every folder said "up to
    // date" during a 7 GB first upload).
    assert_eq!(count, FILES as u64, "every new file counts as pending");
    let total: u64 = (0..FILES)
        .map(|i| format!("content of file {i}").len() as u64)
        .sum();
    assert_eq!(first.sync.pending_files, FILES as u64);
    // Sealed objects are padded, so what is left to send is at least the waiting plaintext.
    assert!(
        first.sync.bytes_left >= total / 2,
        "the bytes left cover the waiting files: {}",
        first.sync.bytes_left
    );

    let mut passes = 1;
    while core.has_more_work() {
        core.tick();
        passes += 1;
        assert!(passes < 100, "the scan did not finish");
    }
    // A pass without a budget cut confirms the end state.
    world.clock.advance(20_000);
    core.tick();
    let snapshot = core.snapshot();
    assert_eq!(folder_status(&snapshot), FolderStatus::UpToDate);
    assert_eq!(snapshot.sync.pending_files, 0);
    assert_eq!(snapshot.folders[0].bytes, Some(total));
    assert_eq!(snapshot.folders[0].file_count, Some(FILES as u64));
    assert!(snapshot.sync.last_sync.is_some());
    let (most, _, _) = world.objects(&folder);
    assert_eq!(most, 1, "an object was uploaded twice");
}

#[test]
fn a_large_first_scan_reports_its_preparation_until_every_file_is_hashed() {
    const FILES: usize = 100;
    let world = World::new(SharedClock::at(START_MS));
    let mut core = world.device(1, &SharedKeychain::default(), &MemStore::new());
    account_with_files(&world, &mut core, FILES);
    world
        .disk("mem:/a/Docs")
        .set_read_cost(Some(world.clock.cost(20, Duration::ZERO)));
    assert_eq!(core.snapshot().folders[0].phase, FolderPhase::Idle);
    let total: u64 = (0..FILES)
        .map(|i| format!("content of file {i}").len() as u64)
        .sum();

    core.tick();
    let FolderPhase::Preparing {
        files_done,
        files_total,
        bytes_done,
        bytes_total,
    } = core.snapshot().folders[0].phase
    else {
        panic!("the cut scan shows its preparation");
    };
    assert_eq!(files_total, FILES as u64);
    assert_eq!(bytes_total, total);
    assert!(files_done > 0 && files_done < files_total, "{files_done}");
    assert!(bytes_done > 0 && bytes_done < bytes_total, "{bytes_done}");
    // The transfer stays in the status: the files still count as uploads.
    assert!(matches!(
        folder_status(&core.snapshot()),
        FolderStatus::Uploading { .. }
    ));

    // The counters only grow while the scan goes on, and the total holds.
    let mut last = bytes_done;
    let mut passes = 1;
    while core.has_more_work() {
        core.tick();
        passes += 1;
        assert!(passes < 100, "the scan did not finish");
        match core.snapshot().folders[0].phase {
            FolderPhase::Preparing {
                bytes_done,
                bytes_total,
                ..
            } => {
                assert_eq!(bytes_total, total);
                assert!(bytes_done >= last, "{bytes_done} < {last}");
                last = bytes_done;
            }
            FolderPhase::Idle => {}
            other => panic!("unexpected phase {other:?}"),
        }
    }
    assert_eq!(core.snapshot().folders[0].phase, FolderPhase::Idle);
    let json = serde_json::to_value(core.snapshot()).unwrap();
    assert_eq!(json["folders"][0]["phase"]["kind"], "idle");
}

/// The passes that carry on a large first scan take the files waiting for their hash from the
/// last walk, with the stat it read, instead of listing their directories again: at 20,000
/// files that walk took about 0.5 s of every pass instead of 0.1 s
/// (`docs/wiki/raw/2026-11-30-sync-throughput-measurement.md`). A waiting file the
/// person deletes meanwhile drops out, one changed meanwhile still goes up, and no object is
/// sent twice.
#[test]
fn passes_after_a_cut_first_scan_list_no_directory_again() {
    const FILES: usize = 100;
    let world = World::new(SharedClock::at(START_MS));
    let mut core = world.device(1, &SharedKeychain::default(), &MemStore::new());
    let folder = account_with_files(&world, &mut core, FILES);
    let fs = world.disk("mem:/a/Docs");
    fs.set_read_cost(Some(world.clock.cost(20, Duration::ZERO)));
    core.tick();
    assert!(core.has_more_work(), "the first scan stopped at its budget");
    let lists = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = Arc::clone(&lists);
    fs.set_call_hook(Some(Box::new(move |_, call| {
        if call == FsCall::List {
            counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    })));
    core.tick();
    assert!(core.has_more_work(), "still hashing");
    // The one listing left is the reserved directory's (files a crash left parked there);
    // before, the root and `sub` were listed again as well.
    assert_eq!(
        lists.load(std::sync::atomic::Ordering::Relaxed),
        1,
        "a pass that only carries on the scan lists no directory of the folder"
    );
    fs.set_call_hook(None);
    // The person deletes one file and rewrites another while the scan goes on; the watcher
    // reports both, so their directory is listed again.
    let sub = |name: &str| vec!["sub".to_owned(), name.to_owned()];
    assert!(fs.user_delete(&sub("file-0098.txt")));
    assert!(fs.user_write(&sub("file-0096.txt"), b"rewritten while it waited"));
    let mut passes = 2;
    while core.has_more_work() {
        core.tick();
        passes += 1;
        assert!(passes < 100, "the scan did not finish");
    }
    world.clock.advance(20_000);
    core.tick();
    let snapshot = core.snapshot();
    assert_eq!(folder_status(&snapshot), FolderStatus::UpToDate);
    assert_eq!(snapshot.folders[0].file_count, Some(FILES as u64 - 1));
    let id = folder.to_string();
    let head = core.get_timeline(&id, 1).unwrap().entries[0].id.clone();
    let paths: std::collections::BTreeSet<String> = core
        .get_tree_at(&id, &head)
        .unwrap()
        .nodes
        .into_iter()
        .map(|n| n.path)
        .collect();
    assert!(!paths.contains("sub/file-0098.txt"), "the deleted file");
    assert!(paths.contains("sub/file-0096.txt"), "the rewritten file");
    assert_eq!(
        paths.iter().filter(|p| p.ends_with(".txt")).count(),
        FILES - 1
    );
    let (most, _, _) = world.objects(&folder);
    assert_eq!(most, 1, "an object was uploaded twice");
}

fn p(names: &[&str]) -> Vec<String> {
    names.iter().map(|s| (*s).to_owned()).collect()
}

/// `b` joins the account of `a` through a pairing offer.
fn pair(world: &World, a: &mut EngineCore, b: &mut EngineCore) {
    let offer = a.create_pairing_offer().unwrap();
    assert!(matches!(
        b.start_pairing(&offer.link, "Desktop").unwrap(),
        ApiResult::Ok(_)
    ));
    let request = a
        .tick()
        .into_iter()
        .find_map(|e| match e {
            BackendEvent::PairRequest { request } => Some(request),
            _ => None,
        })
        .expect("pair request");
    a.answer_pair_request(&request.offer_id, true).unwrap();
    world.clock.advance(1_000);
    assert!(
        b.tick().into_iter().any(|e| matches!(
            e,
            BackendEvent::PairResult {
                result: hangar_drive_sync::api::PairResult::Joined { .. }
            }
        )),
        "joined"
    );
}

/// Runs `core` until its first scan and upload are done and the folder is up to date.
fn finish(world: &World, core: &mut EngineCore) {
    let mut passes = 0;
    while core.has_more_work() {
        core.tick();
        passes += 1;
        assert!(passes < 200, "the scan did not finish");
    }
    world.clock.advance(20_000);
    core.tick();
    assert_eq!(folder_status(&core.snapshot()), FolderStatus::UpToDate);
}

/// The bytes of `path` as a second device, paired now, downloads them.
fn as_second_device_sees(
    world: &World,
    a: &mut EngineCore,
    folder: &FolderId,
    path: &[&str],
) -> Option<Vec<u8>> {
    let mut b = world.device(2, &SharedKeychain::default(), &MemStore::new());
    pair(world, a, &mut b);
    b.add_account_folder(&folder.to_string(), "mem:/b/Docs")
        .unwrap();
    for _ in 0..20 {
        world.clock.advance(20_000);
        a.tick();
        b.tick();
    }
    let path: Vec<String> = path.iter().map(|s| (*s).to_owned()).collect();
    world.disk("mem:/b/Docs").read_all(&path)
}

/// A file waiting for its hash that changes without the watcher reporting it (a missed event)
/// goes up as it is now: the hash reads its current size and content through the open file,
/// not the stat the walk carried over (acceptance of the throughput change). A second device
/// gets exactly the new bytes.
#[test]
fn a_waiting_file_changed_without_a_report_goes_up_as_it_is_now() {
    const FILES: usize = 100;
    let world = World::new(SharedClock::at(START_MS));
    let mut core = world.device(1, &SharedKeychain::default(), &MemStore::new());
    let folder = account_with_files(&world, &mut core, FILES);
    let fs = world.disk("mem:/a/Docs");
    fs.set_read_cost(Some(world.clock.cost(20, Duration::ZERO)));
    core.tick();
    assert!(core.has_more_work(), "the first scan stopped at its budget");
    // The last file in the hash order (the longest paths come last, `sub/` after the root):
    // still waiting, and nothing of the folder is on the server yet.
    let waiting = ["sub", "file-0098.txt"];
    assert!(
        matches!(core.snapshot().folders[0].phase, FolderPhase::Preparing { files_done, files_total, .. } if files_done < files_total),
        "files still wait for their hash"
    );
    assert_eq!(world.shared.borrow().head(&folder), None, "no commit yet");
    let new = b"rewritten while it waited, and the watcher missed it".to_vec();
    assert_ne!(new.len(), "content of file 98".len());
    assert!(fs.user_write(&p(&waiting), &new));
    let _ = fs.take_events();
    finish(&world, &mut core);
    let (most, _, _) = world.objects(&folder);
    assert_eq!(most, 1, "an object was uploaded twice");
    assert_eq!(
        as_second_device_sees(&world, &mut core, &folder, &waiting),
        Some(new),
        "the second device has the bytes on disk now"
    );
}

/// A waiting file replaced by another file without a report (deleted and written anew: a new
/// file ID): the hash reads the new file, whose ID is not the one the walk carried over, so
/// nothing of it is taken from that walk; the directory is listed again and the new file goes
/// up from there (security review of the throughput change, N1).
#[test]
fn a_waiting_file_replaced_without_a_report_is_listed_again() {
    const FILES: usize = 100;
    let world = World::new(SharedClock::at(START_MS));
    let mut core = world.device(1, &SharedKeychain::default(), &MemStore::new());
    let folder = account_with_files(&world, &mut core, FILES);
    let fs = world.disk("mem:/a/Docs");
    fs.set_read_cost(Some(world.clock.cost(20, Duration::ZERO)));
    core.tick();
    assert!(core.has_more_work(), "the first scan stopped at its budget");
    let waiting = ["sub", "file-0098.txt"];
    let old_id = fs.stat(&p(&waiting)).unwrap().unwrap().file_id;
    assert!(fs.user_delete(&p(&waiting)));
    let new = b"a new file under the old name".to_vec();
    assert!(fs.user_write(&p(&waiting), &new));
    assert_ne!(fs.stat(&p(&waiting)).unwrap().unwrap().file_id, old_id);
    let _ = fs.take_events();
    let lists = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = Arc::clone(&lists);
    fs.set_call_hook(Some(Box::new(move |_, call| {
        if call == FsCall::List {
            counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    })));
    finish(&world, &mut core);
    fs.set_call_hook(None);
    // Besides the reserved directory once per scan, `sub` and the root above it were listed.
    assert!(
        lists.load(std::sync::atomic::Ordering::Relaxed) >= 3,
        "the directory of the replaced file was listed again"
    );
    let (most, _, _) = world.objects(&folder);
    assert_eq!(most, 1, "an object was uploaded twice");
    assert_eq!(
        as_second_device_sees(&world, &mut core, &folder, &waiting),
        Some(new)
    );
}

/// A file renamed over while it is hashed (security review of the throughput change, N3): the
/// open file keeps reading the file it opened, so the hash is of the old file as a whole; the
/// upload reads by path, finds other bytes than the hashed ones and refuses them, and the next
/// scan takes the new file, which is what the server ends up with. The watcher misses the save,
/// so only that refusal brings the new file up.
#[test]
fn a_file_replaced_while_it_is_hashed_goes_up_as_the_new_one() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let world = World::new(SharedClock::at(START_MS));
    let mut core = world.device(1, &SharedKeychain::default(), &MemStore::new());
    let link = format!("http://localhost:8080/join#{}", base64url(&[9; 16]));
    let ApiResult::Ok(code) = core.begin_account(&link, "Laptop").unwrap() else {
        panic!("begin");
    };
    let group = code.groups[code.check_group as usize - 1].clone();
    assert!(core.confirm_recovery_group(&group).unwrap());
    let folder = FolderId::from_hex(&core.add_folder("mem:/a/Docs", "Docs").unwrap()).unwrap();
    let fs = world.disk("mem:/a/Docs");
    let path = ["doc.txt"];
    assert!(fs.user_write(&p(&path), b"the old content of the document"));
    let _ = fs.take_events();
    let new = b"the new content, saved by renaming a temporary file over it".to_vec();
    let replaced = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&replaced);
    let walked = AtomicBool::new(false);
    let content = new.clone();
    // At the first read after the walk, which is the hash's (a read before it is the root
    // marker's), another program saves the document anew: a new file renamed over the name,
    // which the watcher misses.
    fs.set_call_hook(Some(Box::new(move |fs, call| {
        if call == FsCall::List {
            walked.store(true, Ordering::SeqCst);
        }
        if call == FsCall::Read
            && walked.load(Ordering::SeqCst)
            && !flag.swap(true, Ordering::SeqCst)
        {
            assert!(fs.user_delete(&["doc.txt".to_owned()]));
            assert!(fs.user_write(&["doc.txt".to_owned()], &content));
            let _ = fs.take_events();
        }
    })));
    for _ in 0..10 {
        world.clock.advance(20_000);
        core.tick();
    }
    fs.set_call_hook(None);
    assert!(replaced.load(Ordering::SeqCst), "the file was replaced");
    finish(&world, &mut core);
    let (most, _, _) = world.objects(&folder);
    assert_eq!(most, 1, "an object was uploaded twice");
    assert_eq!(
        as_second_device_sees(&world, &mut core, &folder, &path),
        Some(new)
    );
}

#[test]
fn a_paused_folder_shows_no_preparation() {
    let world = World::new(SharedClock::at(START_MS));
    let mut core = world.device(1, &SharedKeychain::default(), &MemStore::new());
    let folder = account_with_files(&world, &mut core, 100);
    world
        .disk("mem:/a/Docs")
        .set_read_cost(Some(world.clock.cost(20, Duration::ZERO)));
    core.tick();
    assert!(matches!(
        core.snapshot().folders[0].phase,
        FolderPhase::Preparing { .. }
    ));
    core.set_folder_paused(&folder.to_string(), true).unwrap();
    assert_eq!(core.snapshot().folders[0].phase, FolderPhase::Idle);
    assert_eq!(folder_status(&core.snapshot()), FolderStatus::Paused);
}

#[test]
fn a_large_download_writes_files_in_slices() {
    const FILES: usize = 60;
    let world = World::new(SharedClock::at(START_MS));
    let keys = SharedKeychain::default();
    let store = MemStore::new();
    let mut core = world.device(1, &keys, &store);
    let folder = account_with_files(&world, &mut core, FILES);
    let hex = folder.to_hex();
    core.tick();
    core.tick();
    assert_eq!(folder_status(&core.snapshot()), FolderStatus::UpToDate);

    // The folder is synced again at an empty place: every file comes from the server, and
    // every object fetched takes 100 ms.
    core.stop_folder(&hex).unwrap();
    core.add_account_folder(&hex, "mem:/a/Copy").unwrap();
    world.shared.borrow_mut().get_cost = Some(world.clock.cost(100, Duration::ZERO));
    core.tick();
    assert!(core.has_more_work(), "the download stopped at its budget");
    let copy = world.disk("mem:/a/Copy");
    let name = |i: usize| -> Vec<String> {
        let mut path = Vec::new();
        if i.is_multiple_of(2) {
            path.push("sub".to_owned());
        }
        path.push(format!("file-{i:04}.txt"));
        path
    };
    let written = (0..FILES)
        .filter(|i| copy.read_all(&name(*i)).is_some())
        .count();
    assert!(
        written > 0 && written < FILES,
        "part of the files: {written}"
    );
    let snapshot = core.snapshot();
    let FolderStatus::Downloading { count } = folder_status(&snapshot) else {
        panic!("downloading: {:?}", folder_status(&snapshot));
    };
    assert_eq!(count, (FILES - written) as u64);
    assert!(snapshot.sync.bytes_left > 0);

    let mut passes = 1;
    while core.has_more_work() {
        core.tick();
        passes += 1;
        assert!(passes < 100, "the download did not finish");
    }
    for i in 0..FILES {
        assert_eq!(
            copy.read_all(&name(i)).unwrap(),
            format!("content of file {i}").as_bytes()
        );
    }
    let snapshot = core.snapshot();
    assert_eq!(folder_status(&snapshot), FolderStatus::UpToDate);
    assert_eq!(snapshot.sync.bytes_left, 0);
    let most = world
        .shared
        .borrow()
        .object_gets
        .values()
        .copied()
        .max()
        .unwrap_or(0);
    assert_eq!(most, 1, "an object was downloaded twice");
}

#[test]
fn the_file_count_serializes_and_follows_the_disk() {
    let world = World::new(SharedClock::at(START_MS));
    let mut core = world.device(1, &SharedKeychain::default(), &MemStore::new());
    account_with_files(&world, &mut core, 3);
    let json = serde_json::to_value(core.snapshot()).unwrap();
    assert!(
        json["folders"][0]["fileCount"].is_null(),
        "null before the scan"
    );
    core.tick();
    let json = serde_json::to_value(core.snapshot()).unwrap();
    // Files only: the directory `sub` and the folder's own marker do not count.
    assert_eq!(json["folders"][0]["fileCount"], 3);
    world
        .disk("mem:/a/Docs")
        .user_write(&["new.txt".to_owned()], b"one more");
    world.clock.advance(20_000);
    core.tick();
    assert_eq!(core.snapshot().folders[0].file_count, Some(4));
}

#[test]
fn a_snapshot_of_an_unchanged_folder_walks_no_tree() {
    const FILES: usize = 2_000;
    let world = World::new(SharedClock::at(START_MS));
    let mut core = world.device(1, &SharedKeychain::default(), &MemStore::new());
    account_with_files(&world, &mut core, FILES);
    core.set_work_budget(None);
    core.tick();
    core.tick();
    let first = core.snapshot();
    assert_eq!(folder_status(&first), FolderStatus::UpToDate);
    let before = EngineCore::folder_sums_computed();
    for _ in 0..50 {
        assert_eq!(core.snapshot(), first);
    }
    assert_eq!(
        EngineCore::folder_sums_computed(),
        before,
        "an unchanged folder was summed again"
    );
    // A change on disk shows in the next snapshot after its pass.
    world
        .disk("mem:/a/Docs")
        .user_write(&["late.txt".to_owned()], b"late");
    world.clock.advance(20_000);
    core.tick();
    let after = core.snapshot();
    assert_eq!(after.folders[0].file_count, Some(FILES as u64 + 1));
    assert!(EngineCore::folder_sums_computed() > before);
}

#[test]
fn a_command_shows_in_a_snapshot_before_the_next_pass() {
    let (handle, events) = Engine::spawn(
        || {
            let world = World::new(SharedClock::at(START_MS));
            let mut core = world.device(1, &SharedKeychain::default(), &MemStore::new());
            account_with_files(&world, &mut core, 60);
            core.pause(hangar_drive_sync::api::PauseDuration::Manual, None)
                .unwrap();
            // Once resumed, a pass uploads for a whole second of real time.
            world.shared.borrow_mut().put_cost =
                Some(world.clock.cost(100, Duration::from_millis(100)));
            SERVER.with(|s| *s.borrow_mut() = Some(Rc::clone(&world.shared)));
            Ok(core)
        },
        Duration::from_secs(5),
    )
    .unwrap();
    let Ok(BackendEvent::Snapshot { snapshot }) = events.recv_timeout(Duration::from_secs(5))
    else {
        panic!("the first event is a snapshot");
    };
    assert!(snapshot.sync.pause.is_some());
    while events.try_recv().is_ok() {}
    let asked = Instant::now();
    handle.call(|core| core.resume()).unwrap().unwrap();
    loop {
        let Ok(BackendEvent::Snapshot { snapshot }) = events.recv_timeout(Duration::from_secs(5))
        else {
            panic!("no snapshot after the command");
        };
        if snapshot.sync.pause.is_none() {
            break;
        }
    }
    let waited = asked.elapsed();
    assert!(
        waited < Duration::from_millis(600),
        "the resumed state showed after {waited:?}, behind a pass"
    );
}

#[test]
fn a_server_that_keeps_nothing_does_not_drive_the_loop_without_a_pause() {
    const FILES: usize = 60;
    let world = World::new(SharedClock::at(START_MS));
    let mut core = world.device(1, &SharedKeychain::default(), &MemStore::new());
    account_with_files(&world, &mut core, FILES);
    {
        let mut s = world.shared.borrow_mut();
        s.put_cost = Some(world.clock.cost(100, Duration::ZERO));
        s.forget_puts = true;
    }
    core.tick();
    assert!(core.has_more_work(), "the first cut asks for the next pass");
    world.clock.advance(1_000);
    core.tick();
    assert!(
        !core.has_more_work(),
        "an upload that made no progress waits for the loop's pause"
    );
    // A server that keeps what it gets again is finished as usual.
    world.shared.borrow_mut().forget_puts = false;
    for _ in 0..100 {
        world.clock.advance(20_000);
        core.tick();
        if core.snapshot().folders[0].status == FolderStatus::UpToDate {
            return;
        }
    }
    panic!("the upload did not finish");
}

/// Rounds of one folder on two devices without the engine, as the security review's probes
/// ran them (security review of the budget, H1 and L1).
mod rounds {
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::time::Duration;

    use hangar_drive_crypto::devicelog::LogDevice;
    use hangar_drive_crypto::identity::DeviceIdentity;
    use hangar_drive_protocol::ids::{AccountId, DeviceId, FolderId, InviteToken};
    use hangar_drive_sync::account::Account;
    use hangar_drive_sync::chunker::DynEntropy;
    use hangar_drive_sync::folder::{Ctx, FolderSettings, FolderSync, RoundReport};
    use hangar_drive_sync::memory::{
        MemFs, MemKeychain, MemServer, MemStore, SeededRandom, ServerState, SharedClock,
    };
    use hangar_drive_sync::ports::Clock;

    const ACCOUNT: AccountId = AccountId::from_bytes([0xac; 16]);
    const FOLDER: FolderId = FolderId::from_bytes([0xf0; 16]);

    struct Dev {
        fs: MemFs,
        store: MemStore,
        keychain: MemKeychain,
        server: MemServer,
        account: Account,
        folder: FolderSync,
        rng: SeededRandom,
    }

    fn p(s: &str) -> Vec<String> {
        s.split('/').map(str::to_owned).collect()
    }

    fn setup(clock: &SharedClock) -> (Rc<RefCell<ServerState>>, Dev, Dev) {
        let server = MemServer::new_shared();
        let now = clock.now_ms() as u64;
        let id0 = DeviceId::from_bytes([1; 16]);
        let id1 = DeviceId::from_bytes([2; 16]);
        let mut s0 = MemServer::connect(&server, id0);
        let mut k0 = MemKeychain::default();
        let mut st0 = MemStore::new();
        let mut r0 = SeededRandom::new(7);
        let mut account = Account::create(
            &mut s0,
            &mut k0,
            &mut st0,
            &mut r0,
            now,
            InviteToken::from_bytes([9; 16]),
            ACCOUNT,
            id0,
            "Dev0",
            None,
        )
        .unwrap();
        account
            .create_folder(&mut s0, &mut st0, FOLDER, "Docs", &mut r0)
            .unwrap();
        let mut r1 = SeededRandom::new(8);
        let identity = DeviceIdentity::generate(&mut DynEntropy(&mut r1)).unwrap();
        let device = LogDevice::of(&identity, &ACCOUNT, id1, false);
        account
            .add_device(&mut s0, &mut st0, device, "Dev1", now, &mut r0)
            .unwrap();
        let mut s1 = MemServer::connect(&server, id1);
        let mut k1 = MemKeychain::default();
        let mut st1 = MemStore::new();
        let mut a1 = Account::join(
            &mut s1,
            &mut k1,
            &mut st1,
            identity,
            ACCOUNT,
            id1,
            "Dev1",
            &[],
        )
        .unwrap();
        account.refresh(&mut s0, &mut k0, &mut st0).unwrap();
        a1.refresh(&mut s1, &mut k1, &mut st1).unwrap();
        let f0 = FolderSync::new(&account, FOLDER, "Docs");
        let f1 = FolderSync::new(&a1, FOLDER, "Docs");
        let fs0 = MemFs::new(true);
        let fs1 = MemFs::new(true);
        f0.write_marker(&fs0).unwrap();
        f1.write_marker(&fs1).unwrap();
        (
            Rc::clone(&server),
            Dev {
                fs: fs0,
                store: st0,
                keychain: k0,
                server: s0,
                account,
                folder: f0,
                rng: r0,
            },
            Dev {
                fs: fs1,
                store: st1,
                keychain: k1,
                server: s1,
                account: a1,
                folder: f1,
                rng: r1,
            },
        )
    }

    fn round(d: &mut Dev, clock: &SharedClock, budget: Option<i64>) -> RoundReport {
        let settings = FolderSettings {
            hash_threads: 1,
            work_budget_ms: budget,
            ..FolderSettings::default()
        };
        let events = d.fs.take_events();
        d.folder.note_changes(events);
        d.account
            .refresh(&mut d.server, &mut d.keychain, &mut d.store)
            .unwrap();
        let mut cx = Ctx {
            account: &mut d.account,
            server: &mut d.server,
            keychain: &mut d.keychain,
            fs: &d.fs,
            store: &mut d.store,
            clock,
            entropy: &mut d.rng,
            settings: &settings,
        };
        d.folder.round(&mut cx).unwrap()
    }

    /// The files below the root with their contents, without the reserved directory.
    fn files(fs: &MemFs) -> Vec<(String, Vec<u8>)> {
        fs.snapshot()
            .into_iter()
            .filter(|(k, _)| !k[0].starts_with('.'))
            .filter_map(|(k, v)| v.map(|v| (k.join("/"), v)))
            .collect()
    }

    fn same_files(d0: &mut Dev, d1: &mut Dev) {
        for i in 0..40 {
            let name = p(&format!("f{i:02}.txt"));
            d0.fs.user_write(&name, format!("same {i}").as_bytes());
            d1.fs.user_write(&name, format!("same {i}").as_bytes());
        }
    }

    /// Device 1 joins a folder it already holds the same 40 files of, with the budget on and
    /// slow reads, so most of its files wait for their hash while the server's arrive.
    fn join(budget: Option<i64>) -> (SharedClock, Dev, Dev) {
        let clock = SharedClock::at(1_795_651_200_000);
        let (_server, mut d0, mut d1) = setup(&clock);
        same_files(&mut d0, &mut d1);
        for _ in 0..3 {
            round(&mut d0, &clock, None);
            clock.advance(20_000);
        }
        d1.fs.set_read_cost(Some(clock.cost(50, Duration::ZERO)));
        for _ in 0..10 {
            round(&mut d1, &clock, budget);
            clock.advance(20_000);
            round(&mut d0, &clock, None);
            clock.advance(20_000);
        }
        d1.fs.set_read_cost(None);
        (clock, d0, d1)
    }

    fn assert_joined(d0: &Dev, d1: &Dev) {
        assert!(
            d1.folder.cannot_sync().is_empty(),
            "files marked cannot sync: {:?}",
            d1.folder.cannot_sync()
        );
        let (f0, f1) = (files(&d0.fs), files(&d1.fs));
        assert_eq!(f1.len(), 40, "no conflict copies on device 1: {f1:?}");
        assert_eq!(f0, f1);
    }

    #[test]
    fn a_join_with_the_budget_leaves_no_file_unsynced() {
        let (_clock, d0, d1) = join(Some(1000));
        assert_joined(&d0, &d1);
        assert!(d1.folder.in_sync());
    }

    #[test]
    fn a_join_without_the_budget_leaves_no_file_unsynced() {
        let (_clock, d0, d1) = join(None);
        assert_joined(&d0, &d1);
    }

    #[test]
    fn edits_after_a_join_with_the_budget_reach_both_devices() {
        let (clock, mut d0, mut d1) = join(Some(1000));
        // The last files in hash order are the ones that waited longest.
        d1.fs.user_write(&p("f38.txt"), b"edited on dev1");
        d0.fs.user_write(&p("f39.txt"), b"edited on dev0");
        for _ in 0..5 {
            round(&mut d1, &clock, None);
            clock.advance(20_000);
            round(&mut d0, &clock, None);
            clock.advance(20_000);
        }
        assert_eq!(d0.fs.read_all(&p("f38.txt")).unwrap(), b"edited on dev1");
        assert_eq!(d1.fs.read_all(&p("f39.txt")).unwrap(), b"edited on dev0");
        assert_joined(&d0, &d1);
    }

    #[test]
    fn a_new_file_waiting_for_its_hash_meets_a_remote_file_of_its_name() {
        let clock = SharedClock::at(1_795_651_200_000);
        let (_server, mut d0, mut d1) = setup(&clock);
        // The hashed part has nothing to upload: its contents are on the server already.
        d0.fs.user_mkdir(&p("copy"));
        for i in 0..32 {
            d0.fs.user_write(
                &p(&format!("copy/n{i:02}.txt")),
                format!("dev1 {i}").as_bytes(),
            );
        }
        for _ in 0..2 {
            round(&mut d0, &clock, None);
            clock.advance(20_000);
            round(&mut d1, &clock, None);
            clock.advance(20_000);
        }
        for i in 0..40 {
            d1.fs
                .user_write(&p(&format!("n{i:02}.txt")), format!("dev1 {i}").as_bytes());
        }
        d0.fs.user_write(&p("n39.txt"), b"dev0 39");
        round(&mut d0, &clock, None);
        clock.advance(20_000);
        d1.fs.set_read_cost(Some(clock.cost(50, Duration::ZERO)));
        for _ in 0..10 {
            round(&mut d1, &clock, Some(1000));
            clock.advance(20_000);
        }
        assert!(
            d1.folder.cannot_sync().is_empty(),
            "files marked cannot sync: {:?}",
            d1.folder.cannot_sync()
        );
        // Both versions of n39 are kept, one of them as the conflict copy.
        let contents: Vec<Vec<u8>> = files(&d1.fs).into_iter().map(|(_, v)| v).collect();
        assert!(contents.contains(&b"dev0 39".to_vec()));
        assert!(contents.contains(&b"dev1 39".to_vec()));
    }

    #[test]
    fn a_round_with_files_waiting_for_their_hash_is_not_in_sync() {
        let clock = SharedClock::at(1_795_651_200_000);
        let (_server, mut d0, mut d1) = setup(&clock);
        // Every content device 1 will hash is on the server already, so its upload seals no
        // chunk and its commit goes through within the budget, while files still wait.
        d0.fs.user_mkdir(&p("copy"));
        for i in 0..40 {
            d0.fs.user_write(
                &p(&format!("copy/x{i:02}.txt")),
                format!("x {i}").as_bytes(),
            );
        }
        for _ in 0..2 {
            round(&mut d0, &clock, None);
            clock.advance(20_000);
            round(&mut d1, &clock, None);
            clock.advance(20_000);
        }
        for i in 0..40 {
            d1.fs
                .user_write(&p(&format!("x{i:02}.txt")), format!("x {i}").as_bytes());
        }
        d1.fs.set_read_cost(Some(clock.cost(50, Duration::ZERO)));
        let report = round(&mut d1, &clock, Some(1000));
        assert!(report.more);
        assert!(report.published, "the hashed part went out");
        assert!(!report.in_sync, "in sync while files wait for their hash");
    }

    /// The nodes and manifests of an upload across rounds are in the index once they land, not
    /// only with the commit, so the encoding of the next plan finds them there and seals none
    /// of them again; the upload ends with every object sent once (acceptance review of the
    /// stepwise planning, N4).
    #[test]
    fn landed_objects_are_in_the_index_before_the_commit_and_the_next_plan_seals_none_again() {
        use hangar_drive_protocol::ids::ObjectId;
        use std::collections::BTreeSet;
        let clock = SharedClock::at(1_795_651_200_000);
        let (server, mut d0, _d1) = setup(&clock);
        for i in 0..60 {
            d0.fs
                .user_write(&p(&format!("f{i:02}.txt")), format!("file {i}").as_bytes());
        }
        server.borrow_mut().put_cost = Some(clock.cost(100, Duration::ZERO));
        let mut rounds = 0;
        while d0.store.object_ids(&FOLDER).is_empty() {
            round(&mut d0, &clock, Some(1000));
            clock.advance(1_000);
            rounds += 1;
            assert!(rounds < 100, "no node or manifest landed");
        }
        assert_eq!(server.borrow().head(&FOLDER), None, "before the commit");
        let landed = d0.store.object_ids(&FOLDER);
        let uploaded: BTreeSet<ObjectId> = server.borrow().object_puts.keys().copied().collect();
        assert!(landed.is_subset(&uploaded));
        let crypto = d0.account.folder_crypto(&FOLDER, None).unwrap();
        let encoded =
            hangar_drive_sync::codec::encode(d0.folder.local(), &crypto, &d0.store, &mut d0.rng)
                .unwrap();
        assert!(landed.iter().all(|id| encoded.reachable.contains(id)));
        assert!(
            landed.iter().all(|id| !encoded.sealed.contains_key(id)),
            "the next plan seals landed objects again"
        );
        server.borrow_mut().put_cost = None;
        while server.borrow().head(&FOLDER).is_none() {
            round(&mut d0, &clock, Some(1000));
            clock.advance(1_000);
            rounds += 1;
            assert!(rounds < 200, "the upload did not finish");
        }
        let most = server
            .borrow()
            .object_puts
            .values()
            .copied()
            .max()
            .unwrap_or(0);
        assert_eq!(most, 1, "an object was uploaded twice");
    }
}

/// A server that takes a second per object (measured on a slow server, 2026-11-28): the
/// engine takes a command within half a second while every upload worker waits for it, a
/// pause stops new uploads at once while those in flight finish, and after the resume the
/// upload ends with every object sent once. The bound ([`COMMAND_BOUND`]) is about ten times
/// what a desktop measured (some 50 ms) and half of one upload, so a slow CI runner passes
/// while a command that waits for an upload still fails.
#[test]
fn a_command_is_taken_at_once_while_uploads_hang_on_a_slow_server() {
    const FILES: usize = 40;
    let (uploads_tx, uploads_rx) = std::sync::mpsc::channel();
    let (handle, events) = Engine::spawn(
        move || {
            let world = World::new(SharedClock::at(START_MS));
            let mut core = world.device(1, &SharedKeychain::default(), &MemStore::new());
            account_with_files(&world, &mut core, FILES);
            let uploads = world.shared.borrow_mut().enable_parallel_uploads();
            uploads.lock().delay = Duration::from_millis(1_000);
            let _ = uploads_tx.send(uploads);
            SERVER.with(|s| *s.borrow_mut() = Some(Rc::clone(&world.shared)));
            Ok(core)
        },
        Duration::from_secs(5),
    )
    .unwrap();
    let uploads = uploads_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    // Drained in the background, as the app's event thread does.
    std::thread::spawn(move || for _ in events {});

    let deadline = Instant::now() + Duration::from_secs(30);
    while uploads.lock().accepted < 2 {
        assert!(Instant::now() < deadline, "the upload did not start");
        std::thread::sleep(Duration::from_millis(10));
    }

    let asked = Instant::now();
    handle
        .call(|core| core.pause(hangar_drive_sync::api::PauseDuration::Manual, None))
        .unwrap()
        .unwrap();
    let waited = asked.elapsed();
    eprintln!("the pause was taken after {waited:?} with every upload worker waiting");
    assert!(
        waited < COMMAND_BOUND,
        "the pause waited {waited:?} for uploads in flight"
    );
    let asked = Instant::now();
    let snapshot = handle.call(|core| core.snapshot()).unwrap();
    assert!(snapshot.sync.pause.is_some(), "the pause shows");
    assert!(asked.elapsed() < COMMAND_BOUND);

    // What was in flight finishes; nothing new goes up while paused, and no upload worker
    // waits idle meanwhile.
    std::thread::sleep(Duration::from_millis(1_500));
    let settled = uploads.lock().accepted;
    std::thread::sleep(Duration::from_millis(1_500));
    assert_eq!(
        uploads.lock().accepted,
        settled,
        "uploads went on while paused"
    );
    let open = handle.call(|core| core.open_transfer_lanes()).unwrap();
    assert_eq!(open, 0, "a paused folder keeps upload workers");

    handle.call(|core| core.resume()).unwrap().unwrap();
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        assert!(Instant::now() < deadline, "the upload did not finish");
        let asked = Instant::now();
        let snapshot = handle.call(|core| core.snapshot()).unwrap();
        let waited = asked.elapsed();
        assert!(
            waited < COMMAND_BOUND,
            "a command waited {waited:?} during the upload"
        );
        if snapshot.folders[0].status == FolderStatus::UpToDate {
            break;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    let most = handle
        .call(|_| {
            SERVER.with(|s| {
                let s = s.borrow();
                let s = s.as_ref().unwrap().borrow();
                s.object_puts.values().copied().max().unwrap_or(0)
            })
        })
        .unwrap();
    assert_eq!(most, 1, "an object was uploaded twice");
}

/// Passes that only carry on a long upload read the account feed once per
/// `CONTINUATION_REFRESH_MS`, not once per slice: each read is a round trip on the engine
/// thread. A pass after a command still reads it at once.
#[test]
fn passes_that_carry_on_an_upload_read_the_feed_only_now_and_then() {
    const FILES: usize = 60;
    let world = World::new(SharedClock::at(START_MS));
    let mut core = world.device(1, &SharedKeychain::default(), &MemStore::new());
    account_with_files(&world, &mut core, FILES);
    world.shared.borrow_mut().put_cost = Some(world.clock.cost(100, Duration::ZERO));
    core.tick();
    assert!(core.has_more_work());
    let feed = |world: &World| world.shared.borrow().feed_calls;
    let before = feed(&world);
    // Four slices of a second each: within the interval, no feed read.
    for _ in 0..4 {
        core.note_continuation();
        core.tick();
        assert!(core.has_more_work(), "the upload is still under way");
    }
    assert_eq!(feed(&world), before, "a continuation read the feed");
    // A pass that is no continuation (a command ran) reads it.
    core.tick();
    assert_eq!(feed(&world), before + 1);
    // Past the interval a continuation reads it again.
    world
        .clock
        .advance(hangar_drive_sync::engine::CONTINUATION_REFRESH_MS);
    core.note_continuation();
    core.tick();
    assert_eq!(feed(&world), before + 2);
    // The upload still finishes with every object sent once.
    for _ in 0..200 {
        core.note_continuation();
        core.tick();
        if !core.has_more_work() && folder_status(&core.snapshot()) == FolderStatus::UpToDate {
            let (most, _, _) =
                world.objects(&FolderId::from_hex(&core.snapshot().folders[0].id).unwrap());
            assert_eq!(most, 1, "an object was uploaded twice");
            return;
        }
    }
    panic!("the upload did not finish");
}

/// A question that only reads (`EngineHandle::query`) runs no pass, so asking often (another
/// app's status requests) never makes the engine read the account feed from the server; a
/// command (`EngineHandle::call`) is still followed by a pass, which does.
#[test]
fn read_only_questions_do_not_ask_the_server() {
    let (handle, events) = Engine::spawn(
        || {
            let world = World::new(SharedClock::at(START_MS));
            let mut core = world.device(1, &SharedKeychain::default(), &MemStore::new());
            account_with_files(&world, &mut core, 3);
            SERVER.with(|s| *s.borrow_mut() = Some(Rc::clone(&world.shared)));
            Ok(core)
        },
        Duration::from_secs(3_600),
    )
    .unwrap();
    std::thread::spawn(move || for _ in events {});
    let feed = |handle: &hangar_drive_sync::engine::EngineHandle| {
        handle
            .query(|_| {
                SERVER.with(|s| {
                    let s = s.borrow();
                    let n = s.as_ref().unwrap().borrow().feed_calls;
                    n
                })
            })
            .unwrap()
    };
    // Questions until the folder's work is done: a command would run one more pass after it,
    // which could count after `before` is read.
    let deadline = Instant::now() + Duration::from_secs(30);
    while handle.query(|core| core.has_more_work()).unwrap() {
        assert!(Instant::now() < deadline, "the work did not end");
        std::thread::sleep(Duration::from_millis(5));
    }
    let before = feed(&handle);
    for _ in 0..20 {
        handle.query(|core| core.snapshot()).unwrap();
    }
    assert_eq!(feed(&handle), before, "a question made a pass");
    handle.call(|core| core.snapshot()).unwrap();
    // A question sent right after the command's answer can still be taken before the pass
    // that follows the command, so this waits for the pass instead of asking once.
    let deadline = Instant::now() + Duration::from_secs(10);
    while feed(&handle) == before {
        assert!(Instant::now() < deadline, "a command is followed by a pass");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(
        feed(&handle),
        before + 1,
        "a command is followed by one pass"
    );
    drop(handle);
}

/// Questions that come faster than the pause between two passes do not put the next pass off.
#[test]
fn frequent_questions_do_not_hold_the_regular_pass_back() {
    let (handle, events) = Engine::spawn(
        || {
            let world = World::new(SharedClock::at(START_MS));
            let mut core = world.device(1, &SharedKeychain::default(), &MemStore::new());
            account_with_files(&world, &mut core, 3);
            SERVER.with(|s| *s.borrow_mut() = Some(Rc::clone(&world.shared)));
            Ok(core)
        },
        Duration::from_millis(300),
    )
    .unwrap();
    std::thread::spawn(move || for _ in events {});
    let deadline = Instant::now() + Duration::from_secs(30);
    while handle.call(|core| core.has_more_work()).unwrap() {
        assert!(Instant::now() < deadline, "the work did not end");
    }
    let feed = || {
        handle
            .query(|_| SERVER.with(|s| s.borrow().as_ref().unwrap().borrow().feed_calls))
            .unwrap()
    };
    let before = feed();
    let deadline = Instant::now() + Duration::from_secs(10);
    while feed() == before {
        assert!(
            Instant::now() < deadline,
            "no pass ran between the questions"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A call that gives way to a waiting command is no lost connection: wherever in a pass it
/// happens, the next pass follows at once and the window does not show an offline server.
#[test]
fn a_call_that_gave_way_to_a_command_is_not_offline() {
    let mut cut_somewhere = 0;
    for skip in 0..40 {
        let world = World::new(SharedClock::at(START_MS));
        let mut core = world.device(1, &SharedKeychain::default(), &MemStore::new());
        account_with_files(&world, &mut core, 3);
        world.clock.advance(10 * 60 * 1000);
        {
            let mut s = world.shared.borrow_mut();
            s.interrupt_after_feed = true;
            s.interrupt_skip = skip;
        }
        core.tick();
        let served = world.shared.borrow().interrupts_served;
        if served == 0 {
            continue;
        }
        cut_somewhere += 1;
        assert!(
            core.has_more_work(),
            "skip {skip}: the next pass is due at once"
        );
        assert_eq!(
            core.snapshot().sync.connection,
            hangar_drive_sync::api::Connection::Online,
            "skip {skip}"
        );
        world.shared.borrow_mut().interrupted = false;
        for _ in 0..10 {
            core.tick();
        }
        assert_eq!(folder_status(&core.snapshot()), FolderStatus::UpToDate);
    }
    assert!(
        cut_somewhere > 3,
        "the cut hit too few places: {cut_somewhere}"
    );
}

/// A pass yields to a waiting command before it starts a folder's round (scan, hashing,
/// downloads, uploads), and the next pass carries on; without a command it works as before.
#[test]
fn a_pass_yields_to_a_waiting_command_before_a_round() {
    const FILES: usize = 30;
    let world = World::new(SharedClock::at(START_MS));
    let mut core = world.device(1, &SharedKeychain::default(), &MemStore::new());
    let folder = account_with_files(&world, &mut core, FILES);
    let waiting = core.interrupt().raise();
    core.tick();
    assert!(core.has_more_work(), "the yielded work is still due");
    assert_eq!(world.objects(&folder).1, 0, "nothing was uploaded");
    assert_eq!(world.shared.borrow().head(&folder), None);
    drop(waiting);
    for _ in 0..20 {
        core.tick();
        if !core.has_more_work() && folder_status(&core.snapshot()) == FolderStatus::UpToDate {
            assert!(world.shared.borrow().head(&folder).is_some());
            return;
        }
        world.clock.advance(1_000);
    }
    panic!("the folder did not get up to date");
}

/// Live progress: while the rounds of a long upload work, snapshots with fewer bytes left
/// arrive several times per second, not only once per pass, but no more than the throttle lets
/// through.
#[test]
fn progress_arrives_several_times_per_second_within_a_round() {
    const FILES: usize = 80;
    let (handle, events) = Engine::spawn(
        || {
            let world = World::new(SharedClock::at(START_MS));
            let mut core = world.device(1, &SharedKeychain::default(), &MemStore::new());
            account_with_files(&world, &mut core, FILES);
            // Each upload takes 120 ms of real time and 50 ms of the budget: a pass of a second
            // takes about 20 uploads, some 600 ms with four workers.
            let uploads = world.shared.borrow_mut().enable_parallel_uploads();
            uploads.lock().delay = Duration::from_millis(120);
            world.shared.borrow_mut().put_cost = Some(world.clock.cost(50, Duration::ZERO));
            Ok(core)
        },
        Duration::from_secs(5),
    )
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    // Wait for the upload to start.
    loop {
        assert!(Instant::now() < deadline, "the upload did not start");
        if let Ok(BackendEvent::Snapshot { snapshot }) = events.recv_timeout(Duration::from_secs(5))
        {
            if matches!(folder_status(&snapshot), FolderStatus::Uploading { .. }) {
                break;
            }
        }
    }
    let window = Duration::from_secs(2);
    let started = Instant::now();
    let mut left = Vec::new();
    while started.elapsed() < window {
        if let Ok(BackendEvent::Snapshot { snapshot }) =
            events.recv_timeout(Duration::from_millis(100))
        {
            left.push(snapshot.sync.bytes_left);
        }
    }
    eprintln!("{} snapshots in {window:?}: {left:?}", left.len());
    assert!(left.len() >= 6, "too few progress snapshots: {left:?}");
    assert!(
        left.len() <= 20,
        "more snapshots than the throttle allows: {left:?}"
    );
    assert!(
        left.windows(2).all(|w| w[1] <= w[0]) && left.last() < left.first(),
        "bytes left go down: {left:?}"
    );
    drop(handle);
}

#[test]
fn the_first_walk_of_a_folder_shows_at_once_as_scanning() {
    let (handle, events) = Engine::spawn(
        || {
            let world = World::new(SharedClock::at(START_MS));
            let mut core = world.device(1, &SharedKeychain::default(), &MemStore::new());
            account_with_files(&world, &mut core, 40);
            Ok(core)
        },
        Duration::from_secs(5),
    )
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut seen = Vec::new();
    loop {
        assert!(
            Instant::now() < deadline,
            "no live snapshot of the walk: {seen:?}"
        );
        if let Ok(BackendEvent::Snapshot { snapshot }) = events.recv_timeout(Duration::from_secs(5))
        {
            let phase = snapshot.folders[0].phase;
            seen.push(phase);
            if phase == FolderPhase::Scanning {
                break;
            }
        }
    }
    // The walk ends within the pass: the snapshot after it shows no walk any more.
    loop {
        assert!(Instant::now() < deadline, "the walk never ended: {seen:?}");
        if let Ok(BackendEvent::Snapshot { snapshot }) = events.recv_timeout(Duration::from_secs(5))
        {
            if snapshot.folders[0].phase != FolderPhase::Scanning {
                break;
            }
        }
    }
    drop(handle);
}

#[test]
fn live_snapshots_after_the_first_walk_no_longer_show_it() {
    let world = World::new(SharedClock::at(START_MS));
    let mut core = world.device(1, &SharedKeychain::default(), &MemStore::new());
    account_with_files(&world, &mut core, 8);
    // The uploads after the walk take real time, so the pass sends live snapshots of its bytes.
    let uploads = world.shared.borrow_mut().enable_parallel_uploads();
    uploads.lock().delay = Duration::from_millis(250);
    let (tx, events) = std::sync::mpsc::channel();
    core.send_live_events(tx);
    let _ = core.first_snapshot();
    core.tick();
    let phases: Vec<FolderPhase> = events
        .try_iter()
        .filter_map(|e| match e {
            BackendEvent::Snapshot { snapshot } => Some(snapshot.folders[0].phase),
            _ => None,
        })
        .collect();
    assert_eq!(phases.first(), Some(&FolderPhase::Scanning), "{phases:?}");
    assert!(
        phases.len() >= 2,
        "no live snapshot during the uploads: {phases:?}"
    );
    // The walk ended before the uploads: their snapshots must not say it still runs.
    assert!(
        phases[1..].iter().all(|p| *p != FolderPhase::Scanning),
        "{phases:?}"
    );
}

type Counter = Arc<std::sync::atomic::AtomicUsize>;
type Raised = Arc<std::sync::Mutex<Option<hangar_drive_sync::interrupt::Waiting>>>;

fn count(counter: &Counter) -> usize {
    counter.load(std::sync::atomic::Ordering::Relaxed)
}

/// A folder of `dirs` directories with two small files each, and a counter for the directory
/// listings its disk serves.
fn folder_of_directories(dirs: usize) -> (World, EngineCore, FolderId, Arc<MemFs>, Counter) {
    folder_of_directories_in(dirs, &MemStore::new())
}

/// [`folder_of_directories`] with the local index `store`.
fn folder_of_directories_in(
    dirs: usize,
    store: &MemStore,
) -> (World, EngineCore, FolderId, Arc<MemFs>, Counter) {
    let world = World::new(SharedClock::at(START_MS));
    let mut core = world.device(1, &SharedKeychain::default(), store);
    // Stops at the first clean point a waiting command meets, however short the work so far.
    core.set_scan_yield_ms(0);
    let folder = account_with_files(&world, &mut core, 0);
    let fs = world.disk("mem:/a/Docs");
    for d in 0..dirs {
        let dir = format!("d{d:02}");
        assert!(fs.user_mkdir(std::slice::from_ref(&dir)));
        for f in 0..2 {
            let content = format!("file {f} of directory {d}");
            assert!(fs.user_write(&[dir.clone(), format!("f{f}.txt")], content.as_bytes()));
        }
    }
    (world, core, folder, fs, Counter::default())
}

/// Counts the listings of `fs` in `lists`, and raises a waiting command on `core`'s thread at
/// the `at`th call of `kind`, kept in the returned slot until the test drops it.
fn raise_at(fs: &MemFs, core: &EngineCore, lists: &Counter, kind: FsCall, at: usize) -> Raised {
    let slot = Raised::default();
    let (raised, counter, interrupt) = (Arc::clone(&slot), Arc::clone(lists), core.interrupt());
    let mut calls = 0usize;
    fs.set_call_hook(Some(Box::new(move |_, call| {
        if call == FsCall::List {
            counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        if call == kind {
            calls += 1;
            if calls == at {
                *raised.lock().unwrap() = Some(interrupt.raise());
            }
        }
    })));
    slot
}

/// Runs passes until the folder is up to date with nothing left to do.
fn sync_to_the_end(world: &World, core: &mut EngineCore) {
    let mut passes = 0;
    while core.has_more_work() {
        core.tick();
        passes += 1;
        assert!(passes < 200, "the sync did not finish");
    }
    world.clock.advance(20_000);
    core.tick();
    assert_eq!(folder_status(&core.snapshot()), FolderStatus::UpToDate);
}

/// The first walk of a large folder stops between two directories for a waiting command, and the
/// next pass goes on where it stopped: no directory is listed twice, nothing of the half walk
/// goes out, and every file goes up in the end. Before, the walk of a folder of 184,000 files
/// held every command for 5 to 7 s
/// (`docs/wiki/raw/2026-12-01-command-latency-measurement.md`).
#[test]
fn a_waiting_command_stops_the_first_walk_between_directories() {
    const DIRS: usize = 30;
    // The listings of a walk that no command stops.
    let (world, mut core, _, fs, lists) = folder_of_directories(DIRS);
    let _never = raise_at(&fs, &core, &lists, FsCall::List, usize::MAX);
    core.tick();
    sync_to_the_end(&world, &mut core);
    let whole = count(&lists);

    let (world, mut core, folder, fs, lists) = folder_of_directories(DIRS);
    // The walk lists the reserved directory and the root, then looks into each new directory
    // among the root's entries (`holds_only_ignored`). The command waits from the first of those
    // on, and the walk stops at the root's next entry.
    let waiting = raise_at(&fs, &core, &lists, FsCall::List, 3);
    core.tick();
    assert!(core.has_more_work(), "the walk goes on in the next pass");
    assert_eq!(
        count(&lists),
        3,
        "the walk stopped at the next entry once the command waited (of {whole} listings)"
    );
    assert!(core.scan_pending(&folder.to_string()));
    assert_eq!(
        core.snapshot().folders[0].phase,
        FolderPhase::Scanning,
        "the window still shows the first walk"
    );
    assert_eq!(
        world.shared.borrow().head(&folder),
        None,
        "nothing went out"
    );
    drop(waiting.lock().unwrap().take());
    sync_to_the_end(&world, &mut core);
    assert!(!core.scan_pending(&folder.to_string()));
    assert_eq!(count(&lists), whole, "no directory was listed twice");
    assert_eq!(core.snapshot().folders[0].file_count, Some(2 * DIRS as u64));
    assert_eq!(world.objects(&folder).0, 1, "an object was uploaded twice");
}

/// A command that comes while files are hashed stops the hashing; the next pass goes on with the
/// files left instead of walking and identifying the folder again. The first pass is also the
/// folder's hourly one, which prunes the index's caches after its round: the chunk lists of the
/// files the kept scan hashed already must survive that, or the publish fails.
#[test]
fn a_waiting_command_stops_hashing_and_the_next_pass_goes_on_without_a_walk() {
    const DIRS: usize = 30;
    let (world, mut core, folder, fs, lists) = folder_of_directories(DIRS);
    // The first reads are the root marker's; the tenth falls into the hashing.
    let waiting = raise_at(&fs, &core, &lists, FsCall::Read, 10);
    core.tick();
    assert!(core.scan_pending(&folder.to_string()), "the scan waits");
    let walked = count(&lists);
    assert!(walked > DIRS, "the walk was through: {walked}");
    assert!(matches!(
        core.snapshot().folders[0].phase,
        FolderPhase::Preparing { .. }
    ));
    // The files of the kept scan are in no tree yet: they count as waiting meanwhile, so the
    // folder never reads as up to date while it is prepared.
    assert_eq!(
        folder_status(&core.snapshot()),
        FolderStatus::Uploading {
            count: 2 * DIRS as u64
        }
    );
    drop(waiting.lock().unwrap().take());
    core.tick();
    assert_eq!(
        count(&lists),
        walked,
        "the pass after the command lists no directory again"
    );
    sync_to_the_end(&world, &mut core);
    assert_eq!(core.snapshot().folders[0].file_count, Some(2 * DIRS as u64));
    assert_eq!(world.objects(&folder).0, 1, "an object was uploaded twice");
}

/// The person's change to a folder drops a scan kept part way: the next scan starts afresh, so
/// nothing it read before the change is taken, and nothing is lost.
#[test]
fn a_persons_change_drops_a_kept_scan_and_nothing_is_lost() {
    const DIRS: usize = 30;
    let (world, mut core, folder, fs, lists) = folder_of_directories(DIRS);
    let waiting = raise_at(&fs, &core, &lists, FsCall::List, 10);
    core.tick();
    let id = folder.to_string();
    assert!(core.scan_pending(&id));
    drop(waiting.lock().unwrap().take());
    core.set_folder_paused(&id, true).unwrap();
    assert!(!core.scan_pending(&id), "a pause lets the scan go");
    core.set_folder_paused(&id, false).unwrap();
    // A file comes while the folder was paused; the new scan reads it.
    assert!(fs.user_write(&["late.txt".to_owned()], b"written during the pause"));
    core.tick();
    sync_to_the_end(&world, &mut core);
    assert_eq!(
        core.snapshot().folders[0].file_count,
        Some(2 * DIRS as u64 + 1)
    );
    let head = core.get_timeline(&id, 1).unwrap().entries[0].id.clone();
    let files = core
        .get_tree_at(&id, &head)
        .unwrap()
        .nodes
        .into_iter()
        .filter(|n| n.path.ends_with(".txt"))
        .count();
    assert_eq!(files, 2 * DIRS + 1, "every file is on the server");
}

/// A command that comes while a scan builds the tree ends the round at that clean point: the
/// scan is stored, and nothing is planned, encoded or sent for the command to wait for. The next
/// pass goes on with the plan.
#[test]
fn a_waiting_command_ends_the_round_after_its_scan_before_the_plan() {
    let world = World::new(SharedClock::at(START_MS));
    let mut core = world.device(1, &SharedKeychain::default(), &MemStore::new());
    // Stops at the first clean point a waiting command meets, however short the work so far.
    core.set_scan_yield_ms(0);
    let folder = account_with_files(&world, &mut core, 6);
    let fs = world.disk("mem:/a/Docs");
    // All six files are one hash batch: the command comes during it, after the walk.
    let waiting = raise_at(&fs, &core, &Counter::default(), FsCall::Read, 3);
    core.tick();
    assert!(!core.scan_pending(&folder.to_string()), "the scan ended");
    assert_eq!(core.snapshot().folders[0].file_count, Some(6));
    assert!(core.has_more_work(), "the plan follows in the next pass");
    assert_eq!(world.objects(&folder).1, 0, "nothing was sent");
    assert_eq!(world.shared.borrow().head(&folder), None);
    drop(waiting.lock().unwrap().take());
    sync_to_the_end(&world, &mut core);
    assert!(world.shared.borrow().head(&folder).is_some());
}

/// Files that change while a scan is kept part way go up as they are now, whether the kept scan
/// hashed them before the change or not: the watcher's reports wait for the next scan, which reads
/// them again, and a second device gets exactly the new bytes (acceptance of the resumable scan).
#[test]
fn files_changed_while_a_scan_is_kept_go_up_as_they_are_now() {
    const DIRS: usize = 30;
    let (world, mut core, folder, fs, lists) = folder_of_directories(DIRS);
    let waiting = raise_at(&fs, &core, &lists, FsCall::Read, 10);
    core.tick();
    let id = folder.to_string();
    assert!(core.scan_pending(&id), "the scan waits while it hashes");
    let changed = |d: usize, f: usize| format!("changed file {f} of directory {d}, longer now");
    for d in 0..DIRS {
        for f in 0..2 {
            let path = [format!("d{d:02}"), format!("f{f}.txt")];
            assert!(fs.user_write(&path, changed(d, f).as_bytes()));
        }
    }
    drop(waiting.lock().unwrap().take());
    sync_to_the_end(&world, &mut core);
    assert!(!core.scan_pending(&id));
    // One second device for all of them: it pairs once.
    assert_eq!(
        as_second_device_sees(&world, &mut core, &folder, &["d00", "f0.txt"]),
        Some(changed(0, 0).into_bytes())
    );
    let b = world.disk("mem:/b/Docs");
    for d in 0..DIRS {
        for f in 0..2 {
            let path = [format!("d{d:02}"), format!("f{f}.txt")];
            assert_eq!(
                b.read_all(&path),
                Some(changed(d, f).into_bytes()),
                "{path:?} has the bytes on disk now"
            );
        }
    }
}

/// A file changed in a directory the kept walk listed already, with the watcher's report lost,
/// goes up as it is now: the hash reads its current bytes, not what the listing saw.
#[test]
fn a_file_changed_behind_a_kept_walk_without_a_report_goes_up_as_it_is_now() {
    const DIRS: usize = 30;
    let (world, mut core, folder, fs, lists) = folder_of_directories(DIRS);
    let waiting = raise_at(&fs, &core, &lists, FsCall::List, 10);
    core.tick();
    assert!(core.scan_pending(&folder.to_string()), "the walk waits");
    let new = b"rewritten behind the walk, and the watcher missed it".to_vec();
    // The walk lists the root's directories from the last one on: d29 is behind it.
    assert!(fs.user_write(&p(&["d29", "f0.txt"]), &new));
    let _ = fs.take_events();
    drop(waiting.lock().unwrap().take());
    sync_to_the_end(&world, &mut core);
    assert_eq!(
        as_second_device_sees(&world, &mut core, &folder, &["d29", "f0.txt"]),
        Some(new)
    );
}

/// Commands that keep coming, one in every pass while it works, hold neither the scan nor the
/// uploads back: the scan gets on in every pass, the round after a stop before the plan goes on to
/// it, and the folder ends up to date with every file on the server.
#[test]
fn commands_that_keep_coming_never_starve_the_sync() {
    const DIRS: usize = 30;
    let (world, mut core, folder, fs, _lists) = folder_of_directories(DIRS);
    // A command arrives at the first disk access of every pass and waits until the pass is over,
    // when the engine runs it (here: the test drops it).
    let slot = Raised::default();
    let (raised, interrupt) = (Arc::clone(&slot), core.interrupt());
    fs.set_call_hook(Some(Box::new(move |_, _| {
        let mut waiting = raised.lock().unwrap();
        if waiting.is_none() {
            *waiting = Some(interrupt.raise());
        }
    })));
    let mut passes = 0;
    while core.has_more_work() || world.shared.borrow().head(&folder).is_none() {
        core.tick();
        drop(slot.lock().unwrap().take());
        passes += 1;
        // With the scan stopping at its first clean point (yield 0 ms), a pass walks one entry or
        // directory, hashes one batch or sends one object: slow, but it never stands still.
        assert!(
            passes < 3_000,
            "the sync starved under commands that keep coming"
        );
    }
    fs.set_call_hook(None);
    sync_to_the_end(&world, &mut core);
    assert_eq!(core.snapshot().folders[0].file_count, Some(2 * DIRS as u64));
    assert_eq!(world.objects(&folder).0, 1, "an object was uploaded twice");
}

/// A chunk list in `store` that no file of any tree and no scan names, as one of a scan dropped
/// long ago leaves behind.
fn orphan_chunk_list(store: &MemStore, folder: &FolderId, seed: u8) -> ContentKey {
    let content = ContentKey([seed; 32]);
    let list = ChunkList {
        generation: Some(1),
        chunks: vec![ObjectId::from_bytes([seed; 32])],
    };
    let mut store = store.clone();
    store.put_chunk_list(folder, &content, &list).unwrap();
    content
}

/// The hourly pruning of the index's caches runs also in a pass whose scan is kept part way, as it
/// is in every hourly pass of a large folder: it drops chunk lists nothing names and keeps those of
/// the files the kept scan hashed, so the publish after the scan still finds them (security
/// review M1 of the resumable scan; before, the pruning left such a folder out every hour and its
/// cache grew without a bound).
#[test]
fn the_hourly_pruning_runs_while_a_scan_is_kept_and_keeps_its_hashes() {
    const DIRS: usize = 30;
    let store = MemStore::new();
    let (world, mut core, folder, fs, lists) = folder_of_directories_in(DIRS, &store);
    let orphan = orphan_chunk_list(&store, &folder, 7);
    // The first pass of a folder is its hourly one; the command comes while it hashes.
    let waiting = raise_at(&fs, &core, &lists, FsCall::Read, 10);
    core.tick();
    assert!(
        core.scan_pending(&folder.to_string()),
        "the scan waits while it hashes"
    );
    assert_eq!(
        store.chunk_list(&folder, &orphan).unwrap(),
        None,
        "the pruning ran and dropped what nothing names"
    );
    drop(waiting.lock().unwrap().take());
    sync_to_the_end(&world, &mut core);
    assert_eq!(core.snapshot().folders[0].file_count, Some(2 * DIRS as u64));
    assert!(
        world.shared.borrow().head(&folder).is_some(),
        "the publish went out"
    );
    assert_eq!(world.objects(&folder).0, 1, "an object was uploaded twice");

    // The next hour: the pruning goes on dropping what no one names.
    let later = orphan_chunk_list(&store, &folder, 8);
    world.clock.advance(60 * 60 * 1000);
    sync_to_the_end(&world, &mut core);
    assert_eq!(store.chunk_list(&folder, &later).unwrap(), None);
}

/// The chunk lists of a scan the person's change dropped are no one's: the next hourly pruning
/// drops them, while the files the scan hashed and that are still there come back with the next
/// scan.
#[test]
fn the_hashes_of_a_dropped_scan_go_with_the_next_pruning() {
    const DIRS: usize = 30;
    let store = MemStore::new();
    let (world, mut core, folder, fs, lists) = folder_of_directories_in(DIRS, &store);
    let waiting = raise_at(&fs, &core, &lists, FsCall::Read, 10);
    core.tick();
    let id = folder.to_string();
    assert!(core.scan_pending(&id));
    drop(waiting.lock().unwrap().take());
    let hashed = store.cache_rows().2;
    assert!(
        hashed > 0,
        "the kept scan stored the lists of what it hashed"
    );
    // Every file goes before the scan goes on; the pause drops the kept scan.
    for d in 0..DIRS {
        assert!(fs.user_delete(&p(&[&format!("d{d:02}")])));
    }
    core.set_folder_paused(&id, true).unwrap();
    core.set_folder_paused(&id, false).unwrap();
    assert!(!core.scan_pending(&id));
    sync_to_the_end(&world, &mut core);
    world.clock.advance(60 * 60 * 1000);
    sync_to_the_end(&world, &mut core);
    assert_eq!(
        store.cache_rows().2,
        0,
        "no file is left, so no chunk list of the dropped scan stays"
    );
}

/// A re-anchor the person confirms reads the disk as it is then (a scan kept from before would
/// be dropped), so a file changed meanwhile goes into the re-anchor commit with its new bytes and
/// the re-anchor does not end in "the disk changed" (security review L3 of the resumable scan).
#[test]
fn a_reanchor_reads_the_disk_afresh_instead_of_a_kept_scan() {
    let world = World::new(SharedClock::at(START_MS));
    let mut core = world.device(1, &SharedKeychain::default(), &MemStore::new());
    core.set_scan_yield_ms(0);
    let folder = account_with_files(&world, &mut core, 40);
    let id = folder.to_string();
    let fs = world.disk("mem:/a/Docs");
    sync_to_the_end(&world, &mut core);
    // The server goes back to an older state; the device has not pulled it yet.
    let older = world.shared.borrow().folder_sequence(&folder);
    assert!(fs.user_write(&p(&["file-0001.txt"]), b"a second version"));
    sync_to_the_end(&world, &mut core);
    world.shared.borrow_mut().rewind_folder(&folder, older);
    // Only a folder that waits for it re-anchors (security review S3): the device pulls the
    // older state and stops for it.
    for _ in 0..10 {
        if core.check_older_state(&id).unwrap() {
            break;
        }
        world.clock.advance(20_000);
        core.tick();
    }
    assert!(core.check_older_state(&id).unwrap());
    // Many files change on disk meanwhile; a folder that waits keeps no scan of them.
    for i in 0..40 {
        let name = if i % 2 == 0 {
            vec!["sub".to_owned(), format!("file-{i:04}.txt")]
        } else {
            vec![format!("file-{i:04}.txt")]
        };
        assert!(fs.user_write(&name, format!("third version of {i}").as_bytes()));
    }
    core.tick();
    assert!(!core.scan_pending(&id));
    // The file changes once more before the person confirms.
    let newest = b"changed again right before the re-anchor".to_vec();
    assert!(fs.user_write(&p(&["file-0001.txt"]), &newest));
    let _ = fs.take_events();
    assert_eq!(core.reanchor(&id).unwrap(), ReanchorOutcome::Reanchored);
    assert!(!core.scan_pending(&id));
    sync_to_the_end(&world, &mut core);
    assert_eq!(
        as_second_device_sees(&world, &mut core, &folder, &["file-0001.txt"]),
        Some(newest)
    );
}

/// A file that cannot be read counts as one failure per scan that ended: a scan dropped before
/// its end and read again counts it once, not twice (security review I3 of the resumable scan).
#[test]
fn a_dropped_scan_counts_no_failed_hash() {
    const DIRS: usize = 30;
    let (_world, mut core, folder, fs, lists) = folder_of_directories(DIRS);
    let id = folder.to_string();
    // The first file the scan hashes is locked.
    fs.set_locked(&p(&["d00", "f0.txt"]), true);
    let waiting = raise_at(&fs, &core, &lists, FsCall::Read, 10);
    core.tick();
    assert!(
        core.scan_pending(&id),
        "the scan waits after it tried the locked file"
    );
    drop(waiting.lock().unwrap().take());
    assert_eq!(
        core.hash_failures(&id),
        0,
        "nothing counts before the scan ends"
    );
    // The person's pause drops the kept scan; the next scan tries the file once more.
    core.set_folder_paused(&id, true).unwrap();
    core.set_folder_paused(&id, false).unwrap();
    core.tick();
    assert!(!core.scan_pending(&id));
    assert_eq!(core.hash_failures(&id), 1, "one scan ended, one failure");
}

/// Raises a command at the first disk access of every pass of `core`, which waits until the test
/// takes it from the returned slot (the engine runs it then).
fn a_command_in_every_pass(fs: &MemFs, core: &EngineCore) -> Raised {
    let slot = Raised::default();
    let (raised, interrupt) = (Arc::clone(&slot), core.interrupt());
    fs.set_call_hook(Some(Box::new(move |_, _| {
        let mut waiting = raised.lock().unwrap();
        if waiting.is_none() {
            *waiting = Some(interrupt.raise());
        }
    })));
    slot
}

/// A folder of `dirs` directories whose first round stopped in its plan for a waiting command,
/// with a command still raised in every pass.
fn stopped_in_its_plan(dirs: usize) -> (World, EngineCore, FolderId, Arc<MemFs>, Raised) {
    let (world, mut core, folder, fs, _) = folder_of_directories(dirs);
    core.set_thread_items(0);
    let slot = a_command_in_every_pass(&fs, &core);
    let id = folder.to_string();
    let mut passes = 0;
    while !core.plan_pending(&id) {
        core.tick();
        drop(slot.lock().unwrap().take());
        passes += 1;
        assert!(passes < 2_000, "the round never got to its plan");
    }
    assert!(!core.scan_pending(&id), "the scan ended before the plan");
    (world, core, folder, fs, slot)
}

/// A command that comes while a round plans a large folder stops the plan at once (the merge
/// goes on on its thread, the encoding stops after a directory or a slice of entries), with
/// nothing sent; the next passes go on with the kept plan instead of planning again, so the
/// folder gets up to date while commands keep coming. Before, the plan and encoding of 140,000
/// items held a command for 3 to 7 s
/// (`docs/wiki/raw/2026-12-01-command-latency-measurement.md`).
#[test]
fn a_waiting_command_stops_the_plan_and_the_next_passes_go_on_with_it() {
    const DIRS: usize = 30;
    let (world, mut core, folder, fs, slot) = stopped_in_its_plan(DIRS);
    assert_eq!(
        world.shared.borrow().head(&folder),
        None,
        "nothing went out"
    );
    assert_eq!(world.objects(&folder).1, 0, "nothing was uploaded");
    assert!(core.has_more_work(), "the plan goes on in the next pass");
    // A pass encodes at least a directory of the kept plan: a plan made afresh in every pass
    // would never get past the first one.
    let mut passes = 0;
    while world.shared.borrow().head(&folder).is_none() {
        core.tick();
        drop(slot.lock().unwrap().take());
        passes += 1;
        assert!(passes < 2_000, "the kept plan did not get on");
    }
    fs.set_call_hook(None);
    sync_to_the_end(&world, &mut core);
    assert!(!core.plan_pending(&folder.to_string()));
    assert_eq!(core.snapshot().folders[0].file_count, Some(2 * DIRS as u64));
    assert_eq!(world.objects(&folder).0, 1, "an object was uploaded twice");
}

/// The person's change drops a plan kept part way (here: pausing the folder), and the plan made
/// afresh takes what changed meanwhile: nothing planned from the old state goes out, nothing is
/// lost.
#[test]
fn a_persons_change_drops_a_kept_plan_and_nothing_is_lost() {
    const DIRS: usize = 30;
    let (world, mut core, folder, fs, slot) = stopped_in_its_plan(DIRS);
    let id = folder.to_string();
    fs.set_call_hook(None);
    drop(slot.lock().unwrap().take());
    core.set_folder_paused(&id, true).unwrap();
    assert!(!core.plan_pending(&id), "a pause lets the plan go");
    core.set_folder_paused(&id, false).unwrap();
    assert!(fs.user_write(&p(&["late.txt"]), b"written during the pause"));
    assert!(fs.user_delete(&p(&["d03", "f1.txt"])));
    sync_to_the_end(&world, &mut core);
    let head = core.get_timeline(&id, 1).unwrap().entries[0].id.clone();
    let paths: Vec<String> = core
        .get_tree_at(&id, &head)
        .unwrap()
        .nodes
        .into_iter()
        .map(|n| n.path)
        .filter(|p| p.ends_with(".txt"))
        .collect();
    assert_eq!(paths.len(), 2 * DIRS, "{paths:?}");
    assert!(paths.iter().any(|p| p.ends_with("late.txt")));
    assert!(!paths
        .iter()
        .any(|p| p.contains("d03") && p.ends_with("f1.txt")));
}

/// Files that change on disk while a plan is kept go up as they are now: the kept plan goes out
/// as planned, and the scan of the round after it reads the changes (the executor never
/// overwrites or deletes what changed since the scan). A second device gets the new bytes, and
/// a file deleted meanwhile is gone there too.
#[test]
fn files_changed_while_a_plan_is_kept_go_up_as_they_are_now() {
    const DIRS: usize = 30;
    let (world, mut core, folder, fs, slot) = stopped_in_its_plan(DIRS);
    let new = b"rewritten while the plan was kept".to_vec();
    assert!(fs.user_write(&p(&["d07", "f0.txt"]), &new));
    assert!(fs.user_delete(&p(&["d08", "f1.txt"])));
    fs.set_call_hook(None);
    drop(slot.lock().unwrap().take());
    sync_to_the_end(&world, &mut core);
    assert_eq!(
        as_second_device_sees(&world, &mut core, &folder, &["d07", "f0.txt"]),
        Some(new)
    );
    let b = world.disk("mem:/b/Docs");
    assert_eq!(b.read_all(&p(&["d08", "f1.txt"])), None);
    assert_eq!(
        b.read_all(&p(&["d08", "f0.txt"])),
        Some(b"file 0 of directory 8".to_vec())
    );
}

/// One pass of `core` with a command raised at its first file system call
/// ([`a_command_in_every_pass`]).
fn tick_with_a_command(core: &mut EngineCore, slot: &Raised) {
    core.tick();
    drop(slot.lock().unwrap().take());
}

/// The files and directories of the folder's newest timeline entry, by path.
fn paths_at_head(core: &mut EngineCore, folder: &FolderId) -> Vec<String> {
    let id = folder.to_string();
    let head = core.get_timeline(&id, 1).unwrap().entries[0].id.clone();
    let mut paths: Vec<String> = core
        .get_tree_at(&id, &head)
        .unwrap()
        .nodes
        .into_iter()
        .map(|n| n.path)
        .collect();
    paths.sort();
    paths
}

/// A folder of `dirs` directories whose first scan stopped for a waiting command while its items
/// are identified on their thread, held there by the closed gate it returns, with a command
/// still raised in every pass.
fn stopped_in_its_identification(
    dirs: usize,
) -> (World, EngineCore, FolderId, Arc<MemFs>, Raised, JobGate) {
    let (world, mut core, folder, fs, _) = folder_of_directories(dirs);
    let gate = JobGate::closed();
    core.set_job_gate(gate.clone());
    core.set_thread_items(0);
    let slot = a_command_in_every_pass(&fs, &core);
    let id = folder.to_string();
    let mut passes = 0;
    while !core.identify_pending(&id) {
        tick_with_a_command(&mut core, &slot);
        passes += 1;
        assert!(passes < 2_000, "the scan never got to its identification");
    }
    (world, core, folder, fs, slot, gate)
}

/// The items of a scan are identified on a thread of their own while commands keep coming: the
/// scan is kept at its identification across passes with nothing sent, and once the thread is
/// through the folder goes up exactly as one whose items were identified in the round that
/// walked it. Before, identifying 184,000 entries held a command for 0.5 to 1.3 s
/// (`docs/wiki/raw/2026-12-03-stepwise-planning-measurement.md`).
#[test]
fn items_identified_on_their_thread_across_passes_are_the_items_identified_at_once() {
    const DIRS: usize = 30;
    let (world, mut core, folder, _, _) = folder_of_directories(DIRS);
    sync_to_the_end(&world, &mut core);
    let at_once = paths_at_head(&mut core, &folder);
    let files = at_once.iter().filter(|p| p.ends_with(".txt")).count();
    assert_eq!(files, 2 * DIRS);

    let (world, mut core, folder, fs, slot, gate) = stopped_in_its_identification(DIRS);
    let id = folder.to_string();
    for _ in 0..5 {
        tick_with_a_command(&mut core, &slot);
        assert!(core.identify_pending(&id), "the identification is kept");
    }
    assert_eq!(
        world.shared.borrow().head(&folder),
        None,
        "nothing went out"
    );
    fs.set_call_hook(None);
    gate.open();
    sync_to_the_end(&world, &mut core);
    assert!(!core.scan_pending(&id));
    assert_eq!(paths_at_head(&mut core, &folder), at_once);
    assert_eq!(world.objects(&folder).0, 1, "an object was uploaded twice");
    assert_eq!(
        as_second_device_sees(&world, &mut core, &folder, &["d12", "f1.txt"]),
        Some(b"file 1 of directory 12".to_vec())
    );
}

/// The person's change drops an identification kept part way (here: pausing the folder), and
/// its result, which comes after, is never taken: the scan starts afresh and takes what changed
/// meanwhile, nothing of the old state goes out, nothing is lost.
#[test]
fn a_persons_change_drops_a_kept_identification_and_nothing_is_lost() {
    const DIRS: usize = 30;
    let (world, mut core, folder, fs, _, gate) = stopped_in_its_identification(DIRS);
    let id = folder.to_string();
    fs.set_call_hook(None);
    core.set_folder_paused(&id, true).unwrap();
    assert!(
        !core.identify_pending(&id) && !core.scan_pending(&id),
        "a pause lets the identification go"
    );
    core.set_folder_paused(&id, false).unwrap();
    assert!(fs.user_write(&p(&["late.txt"]), b"written during the pause"));
    assert!(fs.user_delete(&p(&["d03", "f1.txt"])));
    // The dropped thread finishes now, after the change; its result has no one to go to.
    gate.open();
    sync_to_the_end(&world, &mut core);
    let paths = paths_at_head(&mut core, &folder);
    let files: Vec<&String> = paths.iter().filter(|p| p.ends_with(".txt")).collect();
    assert_eq!(files.len(), 2 * DIRS, "{files:?}");
    assert!(files.iter().any(|p| p.ends_with("late.txt")));
    assert!(!files
        .iter()
        .any(|p| p.contains("d03") && p.ends_with("f1.txt")));
    assert_eq!(world.objects(&folder).0, 1, "an object was uploaded twice");
}

/// Every item of a stored tree has its directory, and no directory holds two items of one name
/// (case folded).
fn assert_a_valid_tree(nodes: &[(ItemId, Node)]) {
    let ids: std::collections::BTreeSet<ItemId> = nodes.iter().map(|(id, _)| *id).collect();
    let mut names = std::collections::BTreeSet::new();
    for (id, node) in nodes {
        assert!(
            node.parent == ROOT || ids.contains(&node.parent),
            "{id:?} without its directory"
        );
        assert!(
            names.insert((node.parent, node.name.to_lowercase())),
            "two items named {} in one directory",
            node.name
        );
    }
}

/// A folder of `dirs` directories of two files on a device of `world` with the index `store`,
/// whose first scan stopped between two transactions that store its new items ahead of its
/// local tree, with a command still raised in every pass.
fn stopped_while_its_scan_end_stores(
    world: &World,
    keys: &SharedKeychain,
    store: &MemStore,
    dirs: usize,
) -> (EngineCore, FolderId, Arc<MemFs>, Raised) {
    let mut core = world.device(1, keys, store);
    core.set_scan_yield_ms(0);
    core.set_save_step_items(8);
    core.set_thread_items(0);
    let folder = account_with_files(world, &mut core, 0);
    let fs = world.disk("mem:/a/Docs");
    for d in 0..dirs {
        let dir = format!("d{d:02}");
        assert!(fs.user_mkdir(std::slice::from_ref(&dir)));
        for f in 0..2 {
            let content = format!("file {f} of directory {d}");
            assert!(fs.user_write(&[dir.clone(), format!("f{f}.txt")], content.as_bytes()));
        }
    }
    let slot = a_command_in_every_pass(&fs, &core);
    let id = folder.to_string();
    let mut passes = 0;
    loop {
        tick_with_a_command(&mut core, &slot);
        if let Some((written, all)) = core.scan_end_pending(&id) {
            if written > 0 && written < all {
                break;
            }
        }
        passes += 1;
        assert!(passes < 2_000, "the scan never stored part of its tree");
    }
    (core, folder, fs, slot)
}

/// The end of a large scan stores the new items of its tree in short transactions across
/// passes, before it takes the tree. The app ending between two leaves an index whose local
/// tree is valid (every item below its directory, no name twice), and the restart syncs every
/// file exactly once. Before, the end of a scan of 184,000 files stored the tree in one
/// transaction of about 1 s on the engine thread
/// (`docs/wiki/raw/2026-12-03-stepwise-planning-measurement.md`).
#[test]
fn an_app_that_ends_while_a_scan_stores_its_tree_leaves_a_valid_index() {
    const DIRS: usize = 30;
    let world = World::new(SharedClock::at(START_MS));
    let keys = SharedKeychain::default();
    let store = MemStore::new();
    let (core, folder, fs, _slot) = stopped_while_its_scan_end_stores(&world, &keys, &store, DIRS);
    assert_eq!(
        world.shared.borrow().head(&folder),
        None,
        "nothing went out"
    );
    // The app ends here, without the save after the scan.
    drop(core);
    fs.set_call_hook(None);
    let stored = store.load_folder(&folder).unwrap().unwrap();
    assert_a_valid_tree(&stored.local);
    assert!(
        !stored.local.is_empty() && stored.local.len() < 3 * DIRS,
        "part of the tree: {}",
        stored.local.len()
    );

    let mut core = world.device(1, &keys, &store);
    sync_to_the_end(&world, &mut core);
    let paths = paths_at_head(&mut core, &folder);
    assert_eq!(
        paths.iter().filter(|p| p.ends_with(".txt")).count(),
        2 * DIRS
    );
    assert_eq!(world.objects(&folder).0, 1, "an object was uploaded twice");
    let stored = store.load_folder(&folder).unwrap().unwrap();
    assert_a_valid_tree(&stored.local);
    assert_eq!(stored.local.len(), paths.len());
}

/// A scan end whose next piece the index refuses keeps nothing, and the files the watcher
/// reported for that scan still go up in the next rounds: the scan took their paths, and a
/// failed round makes the folder's next scan a full one (`EngineCore::tick`, finding E2E-2).
/// Without that, they would wait for the hourly full scan (acceptance review of the stepwise
/// planning, follow-up).
#[test]
fn a_piece_the_index_refuses_leaves_the_reported_paths_for_the_next_scan() {
    const DIRS: usize = 30;
    let world = World::new(SharedClock::at(START_MS));
    let keys = SharedKeychain::default();
    let store = MemStore::new();
    let mut core = world.device(1, &keys, &store);
    let folder = account_with_files(&world, &mut core, 2);
    let id = folder.to_string();
    sync_to_the_end(&world, &mut core);
    core.set_scan_yield_ms(0);
    core.set_save_step_items(8);
    core.set_thread_items(0);
    let fs = world.disk("mem:/a/Docs");
    for d in 0..DIRS {
        let dir = format!("d{d:02}");
        assert!(fs.user_mkdir(std::slice::from_ref(&dir)));
        for f in 0..2 {
            let content = format!("file {f} of directory {d}");
            assert!(fs.user_write(&[dir.clone(), format!("f{f}.txt")], content.as_bytes()));
        }
    }
    let slot = a_command_in_every_pass(&fs, &core);
    let mut passes = 0;
    loop {
        tick_with_a_command(&mut core, &slot);
        if let Some((written, all)) = core.scan_end_pending(&id) {
            if written > 0 && written < all {
                break;
            }
        }
        passes += 1;
        assert!(passes < 2_000, "the scan never stored part of its tree");
    }
    fs.set_call_hook(None);
    drop(slot.lock().unwrap().take());
    store.fail_folder_saves(1);
    core.tick();
    assert_eq!(core.scan_end_pending(&id), None, "the failed end was kept");
    world.clock.advance(20_000);
    core.tick();
    sync_to_the_end(&world, &mut core);
    let paths = paths_at_head(&mut core, &folder);
    assert_eq!(
        paths.iter().filter(|p| p.ends_with(".txt")).count(),
        2 + 2 * DIRS,
        "the reported files did not go up"
    );
    let stored = store.load_folder(&folder).unwrap().unwrap();
    assert_a_valid_tree(&stored.local);
}

/// The person's change drops a scan end that stored part of its tree ahead (here: pausing the
/// folder): those rows leave the index with its next write, so the scan made afresh, which
/// finds the same files as new items again, never meets them there.
#[test]
fn a_dropped_scan_end_leaves_nothing_of_its_tree_in_the_index() {
    const DIRS: usize = 30;
    let world = World::new(SharedClock::at(START_MS));
    let keys = SharedKeychain::default();
    let store = MemStore::new();
    let (mut core, folder, fs, _slot) =
        stopped_while_its_scan_end_stores(&world, &keys, &store, DIRS);
    let id = folder.to_string();
    fs.set_call_hook(None);
    core.set_folder_paused(&id, true).unwrap();
    assert_eq!(core.scan_end_pending(&id), None, "a pause lets the scan go");
    core.set_folder_paused(&id, false).unwrap();
    let stored = store.load_folder(&folder).unwrap().unwrap();
    assert!(
        stored.local.is_empty(),
        "{} rows stayed",
        stored.local.len()
    );
    sync_to_the_end(&world, &mut core);
    let stored = store.load_folder(&folder).unwrap().unwrap();
    assert_a_valid_tree(&stored.local);
    // The tree the person sees, item for item: no row of the dropped scan stayed beside it.
    assert_eq!(stored.local.len(), paths_at_head(&mut core, &folder).len());
    assert_eq!(world.objects(&folder).0, 1, "an object was uploaded twice");
}

/// The person's change drops a scan end that stored part of its tree ahead (here: pausing the
/// folder), and the write that stores the change takes those rows out of the index with it: an
/// app that ends right after leaves none of them (security review of the stepwise planning,
/// N1). Before, they stayed until the folder's next write.
#[test]
fn a_persons_change_takes_the_rows_of_a_dropped_scan_end_out_in_its_own_write() {
    const DIRS: usize = 30;
    let world = World::new(SharedClock::at(START_MS));
    let keys = SharedKeychain::default();
    let store = MemStore::new();
    let (mut core, folder, fs, _slot) =
        stopped_while_its_scan_end_stores(&world, &keys, &store, DIRS);
    fs.set_call_hook(None);
    let before = store.load_folder(&folder).unwrap().unwrap().local.len();
    assert!(before > 0, "part of the tree is stored ahead");
    core.set_folder_paused(&folder.to_string(), true).unwrap();
    // The app ends here.
    drop(core);
    let stored = store.load_folder(&folder).unwrap().unwrap();
    assert!(
        stored.local.is_empty(),
        "{} of {before} rows stayed",
        stored.local.len()
    );
}

/// A document's start: a ZIP signature and text.
fn document() -> Vec<u8> {
    let mut bytes = b"PK\x03\x04".to_vec();
    bytes.extend("a document with some words ".repeat(200).bytes());
    bytes
}

/// Bytes that look random: a fixed pseudo random stream, nothing else.
fn noise(len: usize) -> Vec<u8> {
    let mut x = 0x9E37_79B9_7F4A_7C15u64;
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 24) as u8
        })
        .collect()
}

/// A copy that looks encrypted next to a synced document is held back also when the app ends
/// while the scan that found it stores its tree in pieces: the file is never stored ahead of
/// its verdict, so the scan after the restart finds it new, judges it again and holds it
/// (security review of the stepwise planning, M2). Before, its row was in the first piece, the
/// restart took it as known and unchanged, and it went out.
#[test]
fn a_file_that_looks_encrypted_stays_held_when_the_app_ends_while_its_scan_stores_its_tree() {
    const DIRS: usize = 30;
    let world = World::new(SharedClock::at(START_MS));
    let keys = SharedKeychain::default();
    let store = MemStore::new();
    let mut core = world.device(1, &keys, &store);
    core.set_scan_yield_ms(0);
    core.set_save_step_items(8);
    core.set_thread_items(0);
    let folder = account_with_files(&world, &mut core, 0);
    let id = folder.to_string();
    let fs = world.disk("mem:/a/Docs");
    assert!(fs.user_write(&p(&["a.docx"]), &document()));
    sync_to_the_end(&world, &mut core);
    // The encrypted copy first in the scan's order, then many new files.
    assert!(fs.user_write(&p(&["a.docx.locked"]), &noise(4096)));
    for d in 0..DIRS {
        let dir = format!("d{d:02}");
        assert!(fs.user_mkdir(std::slice::from_ref(&dir)));
        for f in 0..2 {
            let content = format!("file {f} of directory {d}");
            assert!(fs.user_write(&[dir.clone(), format!("f{f}.txt")], content.as_bytes()));
        }
    }
    let slot = a_command_in_every_pass(&fs, &core);
    let mut passes = 0;
    loop {
        tick_with_a_command(&mut core, &slot);
        if let Some((written, all)) = core.scan_end_pending(&id) {
            if written > 0 && written < all {
                break;
            }
        }
        passes += 1;
        assert!(passes < 2_000, "the scan never stored part of its tree");
    }
    // The app ends between two pieces.
    drop(core);
    fs.set_call_hook(None);
    let mut core = world.device(1, &keys, &store);
    sync_to_the_end(&world, &mut core);
    let paths = paths_at_head(&mut core, &folder);
    assert_eq!(
        paths.iter().filter(|p| p.ends_with(".txt")).count(),
        2 * DIRS,
        "the other files went up"
    );
    assert!(
        !paths.iter().any(|p| p.ends_with("a.docx.locked")),
        "the encrypted copy went out"
    );
    assert_eq!(core.snapshot().folders[0].held_count, 1);
}

/// Nodes and manifests of an upload are remembered in the index once they land. The server
/// deletes uploads no commit names after a day; an app that starts again later finds them in
/// the index, the server lacks them, and the upload seals them again instead of scanning again
/// and again without ever committing (security review of the stepwise planning, M1).
#[test]
fn an_upload_whose_objects_the_server_dropped_after_a_day_goes_up_after_a_restart() {
    const FILES: usize = 60;
    let world = World::new(SharedClock::at(START_MS));
    let keys = SharedKeychain::default();
    let store = MemStore::new();
    let mut core = world.device(1, &keys, &store);
    let folder = account_with_files(&world, &mut core, FILES);
    world.shared.borrow_mut().put_cost = Some(world.clock.cost(100, Duration::ZERO));
    let mut passes = 0;
    while store.object_ids(&folder).is_empty() {
        core.tick();
        world.clock.advance(1_000);
        passes += 1;
        assert!(passes < 100, "no node or manifest landed");
    }
    assert_eq!(world.shared.borrow().head(&folder), None, "no commit yet");
    // The app ends; a day later the server deleted every upload no commit names.
    drop(core);
    world.clock.advance(25 * 60 * 60 * 1000);
    {
        let mut s = world.shared.borrow_mut();
        let uploaded: std::collections::BTreeSet<ObjectId> =
            s.object_puts.keys().copied().collect();
        s.delete_objects(&folder, &uploaded);
        s.put_cost = None;
    }
    assert_eq!(world.objects(&folder).1, 0);
    let mut core = world.device(1, &keys, &store);
    let mut passes = 0;
    loop {
        world.clock.advance(1_000);
        core.tick();
        passes += 1;
        if !core.has_more_work() && core.snapshot().folders[0].status == FolderStatus::UpToDate {
            break;
        }
        assert!(passes < 100, "the upload never got to its commit");
    }
    let (_, stored, live) = world.objects(&folder);
    assert_eq!(stored, live, "the server holds exactly the committed tree");
    let paths = paths_at_head(&mut core, &folder);
    assert_eq!(paths.iter().filter(|p| p.ends_with(".txt")).count(), FILES);
}

/// An undo while a plan is kept part way runs a whole round: it scans first, so a change on the
/// disk goes out before the undo, and the kept plan goes (acceptance review of the stepwise
/// planning, N1). Before, the round skipped the scan for the kept plan and kept it after.
#[test]
fn an_undo_while_a_plan_is_kept_scans_first_and_lets_the_plan_go() {
    const DIRS: usize = 30;
    let (world, mut core, folder, fs, _) = folder_of_directories(DIRS);
    let id = folder.to_string();
    sync_to_the_end(&world, &mut core);
    assert!(fs.user_write(&p(&["d00", "f0.txt"]), b"second version"));
    sync_to_the_end(&world, &mut core);
    let first = core
        .get_timeline(&id, 20)
        .unwrap()
        .entries
        .last()
        .unwrap()
        .id
        .clone();
    let hangar_drive_sync::api::RestoreOutcome::Done {
        undo_token: Some(token),
        ..
    } = core.restore_file(&id, &first, "d00/f0.txt").unwrap()
    else {
        panic!("restore");
    };
    sync_to_the_end(&world, &mut core);
    // A plan held on its thread, kept across passes.
    let gate = JobGate::closed();
    core.set_plan_gate(gate.clone());
    core.set_thread_items(0);
    assert!(fs.user_write(&p(&["d01", "f0.txt"]), b"changed"));
    let slot = a_command_in_every_pass(&fs, &core);
    let mut passes = 0;
    while !core.plan_pending(&id) {
        world.clock.advance(1_000);
        tick_with_a_command(&mut core, &slot);
        passes += 1;
        assert!(passes < 2_000, "the round never got to its plan");
    }
    // A pass notes the change on the disk and goes on with the kept plan.
    assert!(fs.user_write(&p(&["late.txt"]), b"written before the undo"));
    world.clock.advance(1_000);
    tick_with_a_command(&mut core, &slot);
    assert!(core.plan_pending(&id));
    fs.set_call_hook(None);
    drop(slot.lock().unwrap().take());
    core.undo(&token).unwrap();
    assert!(!core.plan_pending(&id), "the kept plan stayed");
    assert!(
        paths_at_head(&mut core, &folder)
            .iter()
            .any(|p| p == "late.txt"),
        "the change on the disk did not go out first"
    );
    gate.open();
}

/// A kept plan that another device's commits drop again and again does not keep the scan from
/// running: the round that drops it ends, the next one scans, and after the second drop in a row
/// the plan is made at once, so a file of this device goes up within a bounded number of passes
/// while the other device commits in every one (acceptance review of the stepwise planning,
/// N2). Before, every pass dropped the kept plan, planned afresh on a thread and kept that one,
/// and never scanned or published.
#[test]
fn a_plan_dropped_by_another_devices_commits_in_every_pass_still_lets_a_file_go_up() {
    const DIRS: usize = 30;
    let (world, mut a, folder, fs, _) = folder_of_directories(DIRS);
    let id = folder.to_string();
    sync_to_the_end(&world, &mut a);
    let mut b = world.device(2, &SharedKeychain::default(), &MemStore::new());
    pair(&world, &mut a, &mut b);
    b.add_account_folder(&id, "mem:/b/Docs").unwrap();
    for _ in 0..10 {
        world.clock.advance(20_000);
        a.tick();
        b.tick();
    }
    let b_disk = world.disk("mem:/b/Docs");
    // Plans of `a` are held on their threads, so each is kept until a commit of `b` drops it;
    // the clock runs, so a round that waits for one ends at its small budget.
    let gate = JobGate::closed();
    a.set_plan_gate(gate.clone());
    a.set_thread_items(0);
    a.set_work_budget(Some(50));
    let running = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let ticker = {
        let (clock, running) = (world.clock.clone(), Arc::clone(&running));
        std::thread::spawn(move || {
            while running.load(std::sync::atomic::Ordering::Relaxed) {
                clock.advance(1);
                std::thread::sleep(Duration::from_millis(1));
            }
        })
    };
    assert!(fs.user_write(&p(&["mine.txt"]), b"from the first device"));
    let mut passes = 0;
    while !paths_at_head(&mut a, &folder)
        .iter()
        .any(|p| p == "mine.txt")
    {
        // `b` commits a file of its own.
        assert!(b_disk.user_write(&p(&[&format!("b{passes:03}.txt")]), b"from the second"));
        for _ in 0..3 {
            world.clock.advance(20_000);
            b.tick();
        }
        world.clock.advance(20_000);
        a.tick();
        passes += 1;
        assert!(passes < 60, "the file did not go up");
    }
    running.store(false, std::sync::atomic::Ordering::Relaxed);
    ticker.join().unwrap();
    gate.open();
}

/// The job of a new upload made across rounds goes on in a round that asks the server nothing
/// more for a slice of its queue only, and stops for a waiting command (acceptance review of
/// the stepwise planning, N3). Before, such a round made the rest of the queue in one piece.
#[test]
fn a_continued_upload_job_stops_after_a_slice_of_its_queue() {
    const DIRS: usize = 600;
    let (_world, mut core, folder, fs, _) = folder_of_directories(DIRS);
    let id = folder.to_string();
    let slot = a_command_in_every_pass(&fs, &core);
    let mut passes = 0;
    let looked = loop {
        tick_with_a_command(&mut core, &slot);
        if let Some((true, looked)) = core.job_build_progress(&id) {
            if looked > 0 {
                break looked;
            }
        }
        passes += 1;
        assert!(passes < 5_000, "the upload's queue never began");
    };
    loop {
        tick_with_a_command(&mut core, &slot);
        let Some((_, now)) = core.job_build_progress(&id) else {
            panic!("the rest of the queue was made in one pass after {looked} items");
        };
        if now > looked {
            break;
        }
        passes += 1;
        assert!(passes < 5_000, "the queue did not go on");
    }
    fs.set_call_hook(None);
}

/// Switches the hold of large transfers for a test.
#[derive(Default)]
struct HoldSwitch(std::sync::Mutex<Option<hangar_drive_sync::ports::HoldReason>>);

impl hangar_drive_sync::ports::TransferConditions for HoldSwitch {
    fn hold_large(&self) -> Option<hangar_drive_sync::ports::HoldReason> {
        *self.0.lock().unwrap()
    }
}

/// An identification made before the hold of large transfers was switched on is dropped when
/// its thread is through, and the scan starts afresh with the hold: the large file waits, every
/// other file goes up exactly once, and the large one follows once the hold ends (acceptance
/// review of the stepwise planning, N4).
#[test]
fn an_identification_made_before_a_hold_switched_on_is_dropped_and_nothing_is_lost() {
    use hangar_drive_sync::ports::{HoldReason, LARGE_TRANSFER_BYTES};
    const DIRS: usize = 30;
    let (world, mut core, folder, fs, _) = folder_of_directories(DIRS);
    let id = folder.to_string();
    let large = vec![7u8; usize::try_from(LARGE_TRANSFER_BYTES).unwrap() + 1];
    assert!(fs.user_write(&p(&["big.bin"]), &large));
    let hold = Arc::new(HoldSwitch::default());
    core.set_transfer_conditions(hold.clone());
    let gate = JobGate::closed();
    core.set_job_gate(gate.clone());
    core.set_thread_items(0);
    let slot = a_command_in_every_pass(&fs, &core);
    let mut passes = 0;
    while !core.identify_pending(&id) {
        tick_with_a_command(&mut core, &slot);
        passes += 1;
        assert!(passes < 2_000, "the scan never got to its identification");
    }
    *hold.0.lock().unwrap() = Some(HoldReason::MeteredNetwork);
    fs.set_call_hook(None);
    drop(slot.lock().unwrap().take());
    gate.open();
    sync_to_the_end(&world, &mut core);
    let paths = paths_at_head(&mut core, &folder);
    assert_eq!(
        paths.iter().filter(|p| p.ends_with(".txt")).count(),
        2 * DIRS
    );
    assert!(
        !paths.iter().any(|p| p == "big.bin"),
        "the large file went up while held"
    );
    assert_eq!(world.objects(&folder).0, 1, "an object was uploaded twice");
    *hold.0.lock().unwrap() = None;
    world.clock.advance(20_000);
    core.tick();
    sync_to_the_end(&world, &mut core);
    assert!(paths_at_head(&mut core, &folder)
        .iter()
        .any(|p| p == "big.bin"));
}

/// A plan begun on its thread under the old rules of the ignore file is never taken under new
/// ones (ADR 0001, amendments "large folders planned in steps" and "ignore file per folder"): a
/// rule that matches only what the server holds changes none of the trees, so the rules are
/// part of the plan's key. The plan is dropped once the gate opens, and the entry the new rule
/// names never comes down. Before, the kept plan of the old rules was taken.
#[test]
fn a_plan_begun_under_old_ignore_rules_is_not_taken_under_new_ones() {
    const DIRS: usize = 30;
    let (world, mut a, folder, fs, _) = folder_of_directories(DIRS);
    let id = folder.to_string();
    sync_to_the_end(&world, &mut a);
    let mut b = world.device(2, &SharedKeychain::default(), &MemStore::new());
    pair(&world, &mut a, &mut b);
    b.add_account_folder(&id, "mem:/b/Docs").unwrap();
    for _ in 0..10 {
        world.clock.advance(20_000);
        a.tick();
        b.tick();
    }
    // Another device puts build output on the server.
    let b_disk = world.disk("mem:/b/Docs");
    assert!(b_disk.user_mkdir(&p(&["build"])));
    assert!(b_disk.user_write(&p(&["build", "out.bin"]), b"generated"));
    for _ in 0..3 {
        world.clock.advance(20_000);
        b.tick();
    }
    // This device plans the download on a held thread.
    let gate = JobGate::closed();
    a.set_plan_gate(gate.clone());
    a.set_thread_items(0);
    let slot = a_command_in_every_pass(&fs, &a);
    let mut passes = 0;
    while !a.plan_pending(&id) {
        world.clock.advance(1_000);
        tick_with_a_command(&mut a, &slot);
        passes += 1;
        assert!(passes < 2_000, "the round never got to its plan");
    }
    // The person writes a rule for it; the next pass takes the rule in and lets the plan of
    // the old rules go, though no tree changed.
    assert!(fs.user_write(&p(&[".hangarignore"]), b"build/\n"));
    world.clock.advance(1_000);
    tick_with_a_command(&mut a, &slot);
    assert!(!a.plan_pending(&id), "the plan of the old rules was kept");
    fs.set_call_hook(None);
    drop(slot.lock().unwrap().take());
    gate.open();
    for _ in 0..20 {
        world.clock.advance(20_000);
        a.tick();
    }
    assert!(
        fs.read_all(&p(&["build", "out.bin"])).is_none(),
        "the plan of the old rules brought it down"
    );
    assert!(fs.read_all(&p(&["build"])).is_none());
}

/// A scan kept across passes, walked and identified under the old rules of the ignore file, is
/// not taken under new ones (ADR 0001, amendments "large folders planned in steps" and "ignore
/// file per folder"): the next pass starts the scan again, and what the new rule names is never
/// read nor goes up. Before, the kept scan went on hashing the files its walk had found under
/// the old rules.
#[test]
fn a_scan_kept_under_old_ignore_rules_starts_again_under_new_ones() {
    const DIRS: usize = 30;
    let (world, mut core, folder, fs, lists) = folder_of_directories(DIRS);
    let id = folder.to_string();
    // A file the scan hashes late cannot be read: reading it is a failure the scan counts.
    fs.set_locked(&p(&["d29", "f0.txt"]), true);
    // The first reads are the root marker's; the tenth falls into the hashing.
    let waiting = raise_at(&fs, &core, &lists, FsCall::Read, 10);
    core.tick();
    assert!(core.scan_pending(&id), "the scan waits");
    drop(waiting.lock().unwrap().take());
    // The person ignores that directory while the scan waits.
    assert!(fs.user_write(&p(&[".hangarignore"]), b"d29/\n"));
    sync_to_the_end(&world, &mut core);
    assert_eq!(
        core.hash_failures(&id),
        0,
        "the kept scan of the old rules read a file of the new rule"
    );
    let head = paths_at_head(&mut core, &folder);
    assert!(head.iter().any(|p| p == "d28/f0.txt"));
    assert!(
        !head.iter().any(|p| p.starts_with("d29")),
        "an entry of the new rule went up: {head:?}"
    );
}

/// The global list ends a kept plan the same way a folder's file does (ADR 0001, amendment
/// "global ignore file"): it is a file of the app, so no tree of the folder changes when it does,
/// and the counter of rule changes alone drops the plan. Counter-check: with the list unchanged
/// the same plan is kept and the entry comes down.
#[test]
fn a_plan_begun_under_the_old_global_list_is_not_taken_under_a_new_one() {
    for change in [true, false] {
        const DIRS: usize = 30;
        let (world, mut a, folder, fs, _) = folder_of_directories(DIRS);
        let id = folder.to_string();
        sync_to_the_end(&world, &mut a);
        let mut b = world.device(2, &SharedKeychain::default(), &MemStore::new());
        pair(&world, &mut a, &mut b);
        b.add_account_folder(&id, "mem:/b/Docs").unwrap();
        for _ in 0..10 {
            world.clock.advance(20_000);
            a.tick();
            b.tick();
        }
        let b_disk = world.disk("mem:/b/Docs");
        assert!(b_disk.user_mkdir(&p(&["build"])));
        assert!(b_disk.user_write(&p(&["build", "out.bin"]), b"generated"));
        for _ in 0..3 {
            world.clock.advance(20_000);
            b.tick();
        }
        let gate = JobGate::closed();
        a.set_plan_gate(gate.clone());
        a.set_thread_items(0);
        let slot = a_command_in_every_pass(&fs, &a);
        let mut passes = 0;
        while !a.plan_pending(&id) {
            world.clock.advance(1_000);
            tick_with_a_command(&mut a, &slot);
            passes += 1;
            assert!(passes < 2_000, "the round never got to its plan");
        }
        if change {
            a.global_ignore().set(Some("build/\n"));
        }
        world.clock.advance(1_000);
        tick_with_a_command(&mut a, &slot);
        assert_eq!(a.plan_pending(&id), !change, "change: {change}");
        fs.set_call_hook(None);
        drop(slot.lock().unwrap().take());
        gate.open();
        for _ in 0..20 {
            world.clock.advance(20_000);
            a.tick();
        }
        assert_eq!(
            fs.read_all(&p(&["build", "out.bin"])).is_none(),
            change,
            "change: {change}"
        );
    }
}

/// A scan kept across passes under the old global list starts again under a new one, and what
/// the new list names is never read nor goes up. Counter-check: without a new list the scan
/// reads the locked file and counts its failure.
#[test]
fn a_scan_kept_under_the_old_global_list_starts_again_under_a_new_one() {
    for change in [true, false] {
        const DIRS: usize = 30;
        let (world, mut core, folder, fs, lists) = folder_of_directories(DIRS);
        let id = folder.to_string();
        fs.set_locked(&p(&["d29", "f0.txt"]), true);
        let waiting = raise_at(&fs, &core, &lists, FsCall::Read, 10);
        core.tick();
        assert!(core.scan_pending(&id), "the scan waits");
        drop(waiting.lock().unwrap().take());
        if change {
            core.global_ignore().set(Some("d29/\n"));
        }
        sync_to_the_end(&world, &mut core);
        assert_eq!(core.hash_failures(&id) == 0, change, "change: {change}");
        let head = paths_at_head(&mut core, &folder);
        assert!(head.iter().any(|p| p == "d28/f0.txt"));
        assert_eq!(
            head.iter().any(|p| p.starts_with("d29")),
            !change,
            "{head:?}"
        );
    }
}
