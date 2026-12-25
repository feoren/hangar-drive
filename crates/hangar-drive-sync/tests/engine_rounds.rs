//! What a round costs when it has little to do (second performance review): a round cut at its
//! budget goes on uploading without asking the server about every object again (A), a large
//! upload commits the files complete so far as it goes (C), an idle folder is skipped and pulls
//! only when the change feed names a new head (F), a change on disk wakes the engine before its
//! pause ends (N), and chunks go up in the order of their files (H).

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use hangar_drive_protocol::ids::*;
use hangar_drive_sync::api::{ApiResult, BackendEvent, FolderStatus, StopReasonApi};
use hangar_drive_sync::engine::{Engine, EngineCore, EnginePorts, EngineSettings};
use hangar_drive_sync::memory::{
    MemFs, MemServer, MemStore, SeededRandom, ServerState, SharedClock, SharedKeychain,
};
use hangar_drive_sync::ports::{FileSystem, ServerApi};

type Disks = Rc<RefCell<BTreeMap<PathBuf, Arc<MemFs>>>>;

const START_MS: i64 = 1_795_651_200_000;
const DOCS: &str = "mem:/a/Docs";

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
}

/// A new account with one folder of `files` small files of distinct content.
fn account_with_files(world: &World, core: &mut EngineCore, files: usize) -> FolderId {
    let link = format!("http://localhost:8080/join#{}", base64url(&[9; 16]));
    let ApiResult::Ok(code) = core.begin_account(&link, "Laptop").unwrap() else {
        panic!("begin");
    };
    let group = code.groups[code.check_group as usize - 1].clone();
    assert!(core.confirm_recovery_group(&group).unwrap());
    let folder = core.add_folder(DOCS, "Docs").unwrap();
    let fs = world.disk(DOCS);
    for i in 0..files {
        assert!(fs.user_write(
            &[format!("file-{i:04}.txt")],
            format!("content of file {i}").as_bytes()
        ));
    }
    FolderId::from_hex(&folder).unwrap()
}

fn sync_up(world: &World, core: &mut EngineCore) {
    for _ in 0..200 {
        world.clock.advance(1_000);
        core.tick();
        if !core.has_more_work() && core.snapshot().folders[0].status == FolderStatus::UpToDate {
            return;
        }
    }
    panic!("the folder did not get up to date");
}

// A: a round cut at its budget goes on with its queue: the server is asked about each object
// about once (the first ask, the check of what the last round sent, the ask before the commit),
// not in every round, and no round pulls the folder's commits for nothing.
#[test]
fn a_cut_upload_goes_on_without_asking_about_every_object_again() {
    const FILES: usize = 60;
    let world = World::new(SharedClock::at(START_MS));
    let mut core = world.device(1, &SharedKeychain::default(), &MemStore::new());
    account_with_files(&world, &mut core, FILES);
    world.shared.borrow_mut().put_cost = Some(world.clock.cost(100, Duration::ZERO));
    let pages_before = world.shared.borrow().delta_pages;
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
    let s = world.shared.borrow();
    let objects = s.object_puts.len() as u64;
    assert!(passes > 5, "the upload took several passes: {passes}");
    assert_eq!(
        s.object_puts.values().max(),
        Some(&1),
        "an object went up twice"
    );
    assert!(
        s.missing_ids <= 3 * objects + 10,
        "asked about {} IDs for {objects} objects in {passes} passes",
        s.missing_ids
    );
    assert!(
        s.delta_pages - pages_before <= 2,
        "{} delta pulls during the upload",
        s.delta_pages - pages_before
    );
}

// F: an idle folder costs the change feed only: no pull, no scan, no save.
#[test]
fn an_idle_folder_costs_only_the_feed() {
    let world = World::new(SharedClock::at(START_MS));
    let store = MemStore::new();
    let mut core = world.device(1, &SharedKeychain::default(), &store);
    account_with_files(&world, &mut core, 20);
    sync_up(&world, &mut core);
    world.clock.advance(5_000);
    core.tick();
    let (calls, pages, saves) = {
        let s = world.shared.borrow();
        (s.calls, s.delta_pages, store.saves())
    };
    for _ in 0..20 {
        world.clock.advance(5_000);
        core.tick();
    }
    let s = world.shared.borrow();
    assert_eq!(s.delta_pages, pages, "an idle folder pulled");
    assert_eq!(store.saves(), saves, "an idle folder was saved");
    assert!(
        s.calls - calls <= 20,
        "{} server calls in 20 idle passes",
        s.calls - calls
    );
    drop(s);
    assert_eq!(core.snapshot().folders[0].status, FolderStatus::UpToDate);
    assert!(core.snapshot().sync.last_sync.is_some());
}

fn older_state(core: &EngineCore) -> bool {
    core.snapshot().folders[0].status
        == FolderStatus::Stopped {
            reason: StopReasonApi::OlderState,
        }
}

/// A folder with two commits, synced and idle.
fn two_commits() -> (World, EngineCore, FolderId) {
    let world = World::new(SharedClock::at(START_MS));
    let mut core = world.device(1, &SharedKeychain::default(), &MemStore::new());
    let folder = account_with_files(&world, &mut core, 5);
    sync_up(&world, &mut core);
    world
        .disk(DOCS)
        .user_write(&["late.txt".to_owned()], b"late");
    sync_up(&world, &mut core);
    assert_eq!(world.shared.borrow().folder_sequence(&folder), 2);
    (world, core, folder)
}

// F: a head the change feed reports is pulled in the next pass (here an older state, which the
// pull notices and stops the folder for).
#[test]
fn a_head_the_feed_reports_is_pulled_in_the_next_pass() {
    let (world, mut core, folder) = two_commits();
    world.shared.borrow_mut().rewind_folder(&folder, 1);
    world.clock.advance(5_000);
    core.tick();
    assert!(older_state(&core), "the reported head was not pulled");
}

// F: a head the feed never reports is still pulled within the hour.
#[test]
fn a_head_the_feed_missed_is_pulled_within_the_hour() {
    let (world, mut core, folder) = two_commits();
    {
        let mut s = world.shared.borrow_mut();
        let first: Vec<_> = s
            .folder_commits(&folder)
            .into_iter()
            .filter(|c| c.sequence <= 1)
            .collect();
        s.set_folder_commits(&folder, first);
    }
    for _ in 0..5 {
        world.clock.advance(5_000);
        core.tick();
    }
    assert!(!older_state(&core), "pulled without a feed entry");
    world
        .clock
        .advance(hangar_drive_sync::engine::FULL_SCAN_INTERVAL_MS);
    core.tick();
    assert!(older_state(&core), "the hourly pull did not run");
}

thread_local! {
    static SERVER: RefCell<Option<Rc<RefCell<ServerState>>>> = const { RefCell::new(None) };
}

// N: a file written while the loop waits for its pause is synced well before the pause ends.
#[test]
fn a_change_on_disk_wakes_the_engine_before_its_pause() {
    let disk = Arc::new(MemFs::new(true));
    let engine_disk = Arc::clone(&disk);
    let clock = SharedClock::at(START_MS);
    let engine_clock = clock.clone();
    let (handle, events) = Engine::spawn(
        move || {
            let world = World::new(engine_clock);
            world
                .disks
                .borrow_mut()
                .insert(PathBuf::from(DOCS), engine_disk);
            let mut core = world.device(1, &SharedKeychain::default(), &MemStore::new());
            account_with_files(&world, &mut core, 3);
            SERVER.with(|s| *s.borrow_mut() = Some(Rc::clone(&world.shared)));
            Ok(core)
        },
        // Far longer than the test waits.
        Duration::from_secs(120),
    )
    .unwrap();
    let up_to_date = |deadline: Duration, files: u64| {
        let until = Instant::now() + deadline;
        while Instant::now() < until {
            if let Ok(BackendEvent::Snapshot { snapshot }) =
                events.recv_timeout(Duration::from_millis(100))
            {
                let f = &snapshot.folders[0];
                if f.status == FolderStatus::UpToDate && f.file_count == Some(files) {
                    return true;
                }
            }
        }
        false
    };
    // A command runs a pass: the first upload.
    handle.call(|_| ()).unwrap();
    assert!(up_to_date(Duration::from_secs(20), 3), "the first upload");
    // Time passes as it would between edits (the manual clock does not move by itself), so the
    // publish interval after the first upload is over.
    clock.advance(hangar_drive_sync::folder::PUBLISH_INTERVAL_MS);
    let written = Instant::now();
    assert!(disk.user_write(&["new.txt".to_owned()], b"new"));
    assert!(
        up_to_date(Duration::from_secs(10), 4),
        "the new file was not synced before the loop's pause"
    );
    let took = written.elapsed();
    assert!(took >= Duration::from_millis(300), "debounced: {took:?}");
    let heads = handle
        .call(|_| {
            SERVER.with(|s| {
                let s = s.borrow();
                let s = s.as_ref().unwrap().borrow();
                s.object_puts.len()
            })
        })
        .unwrap();
    assert!(heads > 0);
}

// Security review of the client changes, MEDIUM 1: a file rewritten every half second (a log,
// a database) makes at most one commit per publish interval, while the first change after a
// quiet spell goes out in its own pass.
#[test]
fn a_file_rewritten_all_the_time_makes_few_commits() {
    let world = World::new(SharedClock::at(START_MS));
    let mut core = world.device(1, &SharedKeychain::default(), &MemStore::new());
    let folder = account_with_files(&world, &mut core, 3);
    sync_up(&world, &mut core);
    world.clock.advance(60_000);
    core.tick();
    let sequence = |world: &World| world.shared.borrow().folder_sequence(&folder);
    let before = sequence(&world);
    let disk = world.disk(DOCS);
    let log = vec!["app.log".to_owned()];
    assert!(disk.user_write(&log, b"line 0"));
    core.tick();
    assert_eq!(
        sequence(&world),
        before + 1,
        "the first change waits for nothing"
    );
    for i in 1..60 {
        assert!(disk.user_write(&log, format!("line {i}").as_bytes()));
        world.clock.advance(500);
        core.tick();
    }
    let made = sequence(&world) - before;
    // A burst of three, then one per five seconds.
    assert!(made <= 9, "{made} commits in 30 s of changes");
    // The last version goes out once its time has come.
    world
        .clock
        .advance(hangar_drive_sync::folder::PUBLISH_INTERVAL_MS);
    core.tick();
    core.tick();
    assert_eq!(core.snapshot().folders[0].status, FolderStatus::UpToDate);
    assert_eq!(world.disk(DOCS).read_all(&log).unwrap(), b"line 59");
}

/// A commit held back by the publish interval while the clock goes back a day (a wrong time
/// corrected): it goes out one interval after the next pass, not once the clock has caught up.
#[test]
fn a_held_commit_does_not_wait_for_a_clock_set_back() {
    let world = World::new(SharedClock::at(START_MS));
    let mut core = world.device(1, &SharedKeychain::default(), &MemStore::new());
    let folder = account_with_files(&world, &mut core, 3);
    sync_up(&world, &mut core);
    world.clock.advance(60_000);
    core.tick();
    let disk = world.disk(DOCS);
    let log = vec!["app.log".to_owned()];
    // A burst spends the commits of the interval, so the last version is held.
    for i in 0..10 {
        assert!(disk.user_write(&log, format!("line {i}").as_bytes()));
        world.clock.advance(100);
        core.tick();
    }
    let held = world.shared.borrow().folder_sequence(&folder);
    assert_ne!(core.snapshot().folders[0].status, FolderStatus::UpToDate);
    world.clock.advance(-86_400_000);
    core.tick();
    world
        .clock
        .advance(hangar_drive_sync::folder::PUBLISH_INTERVAL_MS);
    core.tick();
    core.tick();
    assert!(world.shared.borrow().folder_sequence(&folder) > held);
    assert_eq!(core.snapshot().folders[0].status, FolderStatus::UpToDate);
    assert_eq!(world.disk(DOCS).read_all(&log).unwrap(), b"line 9");
}

// MEDIUM 1: the commits of all folders of the device stay within its budget per minute, well
// below the server's limit of 30.
#[test]
fn the_folders_of_a_device_share_one_commit_budget() {
    let world = World::new(SharedClock::at(START_MS));
    let mut core = world.device(1, &SharedKeychain::default(), &MemStore::new());
    let first = account_with_files(&world, &mut core, 1);
    let mut folders = vec![(first, DOCS.to_owned())];
    for name in ["B", "C", "D"] {
        let path = format!("mem:/a/{name}");
        let id = core.add_folder(&path, name).unwrap();
        folders.push((FolderId::from_hex(&id).unwrap(), path));
    }
    for _ in 0..5 {
        world.clock.advance(1_000);
        core.tick();
    }
    world.clock.advance(120_000);
    core.tick();
    let total = |world: &World| -> u64 {
        let s = world.shared.borrow();
        folders.iter().map(|(id, _)| s.folder_sequence(id)).sum()
    };
    let before = total(&world);
    let log = vec!["app.log".to_owned()];
    for i in 0..60 {
        for (_, path) in &folders {
            assert!(world
                .disk(path)
                .user_write(&log, format!("line {i}").as_bytes()));
        }
        world.clock.advance(1_000);
        core.tick();
    }
    let made = total(&world) - before;
    assert!(
        (10..=u64::from(hangar_drive_sync::engine::DEVICE_COMMITS_PER_MINUTE)).contains(&made),
        "{made} commits of four folders in one minute"
    );
}

/// Rounds of one folder on two devices without the engine.
mod rounds {
    use std::cell::RefCell;
    use std::collections::BTreeSet;
    use std::rc::Rc;
    use std::time::Duration;

    use hangar_drive_crypto::devicelog::LogDevice;
    use hangar_drive_crypto::identity::DeviceIdentity;
    use hangar_drive_crypto::object::NONCE_LEN;
    use hangar_drive_crypto::{Entropy, EntropyError};
    use hangar_drive_protocol::api::ErrorCode;
    use hangar_drive_protocol::ids::{AccountId, DeviceId, FolderId, InviteToken, ObjectId};
    use hangar_drive_sync::account::Account;
    use hangar_drive_sync::chunker::DynEntropy;
    use hangar_drive_sync::error::SyncError;
    use hangar_drive_sync::folder::{Ctx, FolderSettings, FolderSync, RoundReport};
    use hangar_drive_sync::memory::{
        MemFs, MemKeychain, MemServer, MemStore, SeededRandom, ServerState, SharedClock,
    };
    use hangar_drive_sync::ports::{Clock, Store};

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

    fn round(d: &mut Dev, clock: &SharedClock, settings: &FolderSettings) -> RoundReport {
        try_round(d, clock, settings).unwrap()
    }

    fn try_round(
        d: &mut Dev,
        clock: &SharedClock,
        settings: &FolderSettings,
    ) -> Result<RoundReport, SyncError> {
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
            settings,
        };
        d.folder.round(&mut cx)
    }

    fn files(fs: &MemFs) -> Vec<(String, Vec<u8>)> {
        fs.snapshot()
            .into_iter()
            .filter(|(k, _)| !k[0].starts_with('.'))
            .filter_map(|(k, v)| v.map(|v| (k.join("/"), v)))
            .collect()
    }

    /// Settings of a budgeted round whose upload commits every eight small files.
    fn staged() -> FolderSettings {
        FolderSettings {
            hash_threads: 1,
            work_budget_ms: Some(1_000),
            stage_bytes: 8 * 1_000,
            stage_interval_ms: 0,
            ..FolderSettings::default()
        }
    }

    fn whole() -> FolderSettings {
        FolderSettings {
            hash_threads: 1,
            ..FolderSettings::default()
        }
    }

    const FILES: usize = 40;

    fn write_files(fs: &MemFs) {
        for i in 0..FILES {
            let body = format!("{i:04}").repeat(250);
            fs.user_write(&[format!("f{i:02}.txt")], body.as_bytes());
        }
    }

    // C: a large first upload commits the files complete so far as it goes, so the other
    // device sees a part of them long before the end; every stage is a whole tree, and every
    // object goes up once.
    #[test]
    fn a_large_upload_commits_as_it_goes_and_the_other_device_sees_a_part() {
        let clock = SharedClock::at(1_795_651_200_000);
        let (server, mut d0, mut d1) = setup(&clock);
        write_files(&d0.fs);
        server.borrow_mut().put_cost = Some(clock.cost(100, Duration::ZERO));
        let mut partial = BTreeSet::new();
        let mut rounds = 0;
        loop {
            let report = round(&mut d0, &clock, &staged());
            clock.advance(1_000);
            round(&mut d1, &clock, &whole());
            let seen = files(&d1.fs).len();
            if seen > 0 && seen < FILES {
                partial.insert(seen);
            }
            rounds += 1;
            if !report.more && d0.folder.in_sync() {
                break;
            }
            assert!(rounds < 200, "the upload did not finish");
        }
        round(&mut d1, &clock, &whole());
        let commits = server.borrow().folder_sequence(&FOLDER);
        assert!(commits >= 3, "intermediate commits: {commits}");
        assert!(
            partial.len() >= 2,
            "the other device saw the upload grow: {partial:?}"
        );
        assert_eq!(files(&d0.fs), files(&d1.fs));
        assert_eq!(files(&d1.fs).len(), FILES);
        assert_eq!(server.borrow().object_puts.values().max(), Some(&1));
    }

    /// Counts the nonces drawn: one per object sealed.
    struct CountingNonces<'a> {
        inner: &'a mut SeededRandom,
        nonces: usize,
    }

    impl Entropy for CountingNonces<'_> {
        fn fill(&mut self, dest: &mut [u8]) -> Result<(), EntropyError> {
            self.nonces += usize::from(dest.len() == NONCE_LEN);
            self.inner.fill(dest)
        }
    }

    /// [`FILES`] files in eight directories, so a stage encodes several directory nodes.
    fn write_directories(fs: &MemFs) {
        for dir in 0..8 {
            assert!(fs.user_mkdir(&path(&format!("d{dir}"))));
        }
        for i in 0..FILES {
            let body = format!("{i:04}").repeat(250);
            let file = path(&format!("d{}/f{i:02}.txt", i % 8));
            assert!(fs.user_write(&file, body.as_bytes()));
        }
    }

    /// Rounds of `d0` until it is in sync, without moving the clock past the settings' pace.
    fn until_in_sync(d: &mut Dev, clock: &SharedClock, settings: &FolderSettings) {
        for _ in 0..2_000 {
            let report = round(d, clock, settings);
            clock.advance(1_000);
            if !report.more && d.folder.in_sync() {
                return;
            }
        }
        panic!("the folder did not get in sync");
    }

    /// Settings of [`staged`] with a command that waits for every round.
    fn interrupted() -> (FolderSettings, hangar_drive_sync::interrupt::Waiting) {
        let settings = FolderSettings {
            scan_yield_ms: 0,
            ..staged()
        };
        let waiting = settings.interrupt.raise();
        (settings, waiting)
    }

    /// Rounds of `d0` until `done` says so.
    fn rounds_until(
        d: &mut Dev,
        clock: &SharedClock,
        settings: &FolderSettings,
        done: impl Fn(&Dev) -> bool,
    ) {
        for _ in 0..2_000 {
            round(d, clock, settings);
            clock.advance(1_000);
            if done(d) {
                return;
            }
        }
        panic!("the expected state never came");
    }

    /// Another device publishes a change while a stage is kept, after `position` rounds that
    /// left one: a new file, or with `synced` a change of a file it already received. Its
    /// change must hold after every further round of the first device. `false` when the upload
    /// ends before that position, or there is no received file to change.
    fn change_during_a_kept_stage(position: usize, synced: bool) -> bool {
        let clock = SharedClock::at(1_795_651_200_000);
        let (server, mut d0, mut d1) = setup(&clock);
        write_directories(&d0.fs);
        server.borrow_mut().put_cost = Some(clock.cost(100, Duration::ZERO));
        let (settings, _waiting) = interrupted();
        let mut held = 0;
        for _ in 0..2_000 {
            let report = round(&mut d0, &clock, &settings);
            clock.advance(1_000);
            if d0.folder.publish_memory().0 {
                if held == position {
                    break;
                }
                held += 1;
            }
            if !report.more && d0.folder.in_sync() {
                return false;
            }
        }
        until_in_sync(&mut d1, &clock, &whole());
        let file = if synced {
            match names(&d1.fs).first() {
                Some(name) => path(name),
                None => return false,
            }
        } else {
            path("other.txt")
        };
        assert!(d1.fs.user_write(&file, b"theirs"));
        until_in_sync(&mut d1, &clock, &whole());
        let theirs = (file.join("/"), b"theirs".to_vec());
        for after in 0.. {
            d0.folder.request_pull();
            let report = round(&mut d0, &clock, &settings);
            clock.advance(1_000);
            round(&mut d1, &clock, &whole());
            assert!(
                files(&d1.fs).contains(&theirs),
                "position {position}, synced {synced}: lost {after} rounds after the change"
            );
            if !report.more && d0.folder.in_sync() {
                break;
            }
            assert!(after < 2_000, "the upload did not finish");
        }
        assert!(files(&d0.fs).contains(&theirs));
        true
    }

    // C: a kept stage belongs to the head it was made on: after another device's commit it is
    // dropped, never committed over that device's change.
    #[test]
    fn a_kept_stage_never_undoes_what_another_device_published_meanwhile() {
        for synced in [false, true] {
            // Spread over the whole upload, before and after its intermediate commits.
            let checked = [0, 23, 46, 69, 92, 115, 138]
                .into_iter()
                .filter(|&position| change_during_a_kept_stage(position, synced))
                .count();
            assert!(checked >= 5, "synced {synced}: {checked} positions");
        }
    }

    // C: the release of leftover uploads takes the parts of a given up intermediate commit; the
    // same files put back go up again and arrive whole.
    #[test]
    fn a_released_stage_goes_up_again_when_the_files_come_back() {
        let clock = SharedClock::at(1_795_651_200_000);
        let (server, mut d0, mut d1) = setup(&clock);
        write_directories(&d0.fs);
        let written = files(&d0.fs);
        server.borrow_mut().put_cost = Some(clock.cost(100, Duration::ZERO));
        let (settings, _waiting) = interrupted();
        rounds_until(&mut d0, &clock, &settings, |d| d.folder.publish_memory().0);
        assert_eq!(server.borrow().folder_sequence(&FOLDER), 0);
        assert!(server.borrow().object_count(&FOLDER) > 0);
        for (name, _) in &written {
            assert!(d0.fs.user_delete(&path(name)));
        }
        until_in_sync(&mut d0, &clock, &settings);
        assert!(!server.borrow().release_calls.is_empty());
        {
            // Only what the commit of the emptied directories names is left.
            let s = server.borrow();
            assert_eq!(
                s.object_count(&FOLDER),
                s.live_set(&FOLDER).len(),
                "released"
            );
        }
        assert_eq!(d0.folder.publish_memory(), (false, false));
        for (name, data) in &written {
            assert!(d0.fs.user_write(&path(name), data));
        }
        until_in_sync(&mut d0, &clock, &settings);
        until_in_sync(&mut d1, &clock, &whole());
        assert_eq!(files(&d0.fs), written);
        assert_eq!(files(&d1.fs), written);
    }

    // C: what a publish keeps for its next round is freed once nothing needs it: after a final
    // commit that overtook a stage, when nothing is left to commit, when the folder stops
    // running, and after a commit whose reply was lost.
    #[test]
    fn a_publish_that_ends_frees_what_it_kept() {
        let kept_stage = |clock: &SharedClock| {
            let (server, mut d0, d1) = setup(clock);
            write_directories(&d0.fs);
            server.borrow_mut().put_cost = Some(clock.cost(100, Duration::ZERO));
            let (settings, waiting) = interrupted();
            rounds_until(&mut d0, clock, &settings, |d| d.folder.publish_memory().0);
            (server, d0, d1, settings, waiting)
        };

        // Only one commit left in the allowance: the final commit passes the stage by.
        let clock = SharedClock::at(1_795_651_200_000);
        let (_server, mut d0, _d1, settings, _waiting) = kept_stage(&clock);
        let last = FolderSettings {
            commit_allowance: Some(1),
            ..settings
        };
        until_in_sync(&mut d0, &clock, &last);
        assert_eq!(d0.folder.publish_memory(), (false, false), "allowance");

        // Every file deleted before the first commit: nothing to publish.
        let clock = SharedClock::at(1_795_651_200_000);
        let (server, mut d0, _d1, settings, _waiting) = kept_stage(&clock);
        assert_eq!(server.borrow().folder_sequence(&FOLDER), 0);
        for name in names(&d0.fs) {
            assert!(d0.fs.user_delete(&path(&name)));
        }
        for dir in 0..8 {
            assert!(d0.fs.user_delete(&path(&format!("d{dir}"))));
        }
        until_in_sync(&mut d0, &clock, &settings);
        assert_eq!(d0.folder.publish_memory(), (false, false), "deleted");

        // Paused, and its transfers released as the engine does for a folder that does not run.
        let clock = SharedClock::at(1_795_651_200_000);
        let (_server, mut d0, _d1, settings, _waiting) = kept_stage(&clock);
        rounds_until(&mut d0, &clock, &settings, |d| d.folder.publish_memory().1);
        d0.folder.set_paused(true, &mut d0.store).unwrap();
        d0.folder.release_transfers();
        assert_eq!(d0.folder.publish_memory(), (false, false), "paused");

        // The reply of a commit is lost: the pull finds it, and nothing is left to publish.
        let clock = SharedClock::at(1_795_651_200_000);
        let (server, mut d0, _d1) = setup(&clock);
        write_files(&d0.fs);
        until_in_sync(&mut d0, &clock, &whole());
        d0.fs.user_write(&path("f00.txt"), b"changed");
        server.borrow_mut().lose_next_commit_reply = true;
        let _ = try_round(&mut d0, &clock, &whole());
        assert!(!server.borrow().lose_next_commit_reply);
        assert!(d0.folder.publish_memory().1, "nothing was kept to free");
        until_in_sync(&mut d0, &clock, &whole());
        assert_eq!(d0.folder.publish_memory(), (false, false), "lost reply");
    }

    /// What a whole first upload with intermediate commits cost.
    struct Staged {
        nonces: usize,
        part_encoded: usize,
        commits: u64,
        plaintext_reads: u64,
    }

    /// Uploads files of eight directories in rounds; with `command_waits` every round meets a
    /// waiting command, which lets it encode one directory or send one object at a time.
    fn upload_in_directories(command_waits: bool) -> Staged {
        let clock = SharedClock::at(1_795_651_200_000);
        let (server, mut d0, mut d1) = setup(&clock);
        write_directories(&d0.fs);
        server.borrow_mut().put_cost = Some(clock.cost(100, Duration::ZERO));
        let settings = FolderSettings {
            scan_yield_ms: 0,
            ..staged()
        };
        let _waiting = command_waits.then(|| settings.interrupt.raise());
        let (mut rounds, mut nonces, mut part_encoded) = (0, 0, 0);
        loop {
            d0.account
                .refresh(&mut d0.server, &mut d0.keychain, &mut d0.store)
                .unwrap();
            let mut entropy = CountingNonces {
                inner: &mut d0.rng,
                nonces: 0,
            };
            let mut cx = Ctx {
                account: &mut d0.account,
                server: &mut d0.server,
                keychain: &mut d0.keychain,
                fs: &d0.fs,
                store: &mut d0.store,
                clock: &clock,
                entropy: &mut entropy,
                settings: &settings,
            };
            let report = d0.folder.round(&mut cx).unwrap();
            nonces += entropy.nonces;
            part_encoded += usize::from(
                d0.folder
                    .stage_progress()
                    .is_some_and(|(done, all)| done > 0 && done < all),
            );
            clock.advance(1_000);
            rounds += 1;
            if !report.more && d0.folder.in_sync() {
                break;
            }
            assert!(rounds < 2_000, "the upload did not finish");
        }
        let plaintext_reads = d0.store.plaintext_reads();
        round(&mut d1, &clock, &whole());
        assert_eq!(files(&d0.fs), files(&d1.fs));
        assert_eq!(files(&d1.fs).len(), FILES);
        assert_eq!(server.borrow().object_puts.values().max(), Some(&1));
        let commits = server.borrow().folder_sequence(&FOLDER);
        Staged {
            nonces,
            part_encoded,
            commits,
            plaintext_reads,
        }
    }

    // C: an intermediate commit that gives way to a waiting command, in its encoding or in the
    // upload of its nodes, is gone on with and not made again: the encoding spans rounds, and
    // no more objects are sealed than without a command.
    #[test]
    fn a_stage_that_gives_way_to_a_command_is_gone_on_with() {
        let calm = upload_in_directories(false);
        let waited = upload_in_directories(true);
        assert!(waited.commits >= 3, "{} commits", waited.commits);
        assert!(
            waited.part_encoded > 0,
            "no stage encoding spanned two rounds"
        );
        assert!(
            waited.nonces <= calm.nonces,
            "{} objects sealed with a command waiting, {} without",
            waited.nonces,
            calm.nonces
        );
        // The heads this device commits itself are not read back from the index.
        assert!(
            waited.plaintext_reads < FILES as u64,
            "{} objects read back",
            waited.plaintext_reads
        );
    }

    // C: an app that ends after an intermediate commit goes on from the stored state: no
    // conflict copy of a file the commit already holds, nothing uploaded twice.
    #[test]
    fn a_restart_after_an_intermediate_commit_goes_on() {
        let clock = SharedClock::at(1_795_651_200_000);
        let (server, mut d0, mut d1) = setup(&clock);
        write_files(&d0.fs);
        server.borrow_mut().put_cost = Some(clock.cost(100, Duration::ZERO));
        let mut rounds = 0;
        while server.borrow().folder_sequence(&FOLDER) == 0 {
            let report = round(&mut d0, &clock, &staged());
            assert!(
                report.more,
                "the upload is not finished at its first commit"
            );
            clock.advance(1_000);
            rounds += 1;
            assert!(rounds < 50, "no intermediate commit");
        }
        // The app ends and starts again with the same index.
        d0.folder = FolderSync::load(&d0.account, FOLDER, &d0.store)
            .unwrap()
            .unwrap();
        loop {
            let report = round(&mut d0, &clock, &staged());
            clock.advance(1_000);
            rounds += 1;
            if !report.more && d0.folder.in_sync() {
                break;
            }
            assert!(rounds < 200, "the upload did not finish");
        }
        round(&mut d1, &clock, &whole());
        assert_eq!(files(&d0.fs).len(), FILES, "no conflict copies");
        assert_eq!(files(&d0.fs), files(&d1.fs));
        assert_eq!(server.borrow().object_puts.values().max(), Some(&1));
    }

    /// Rounds of `d0` until the server holds `want` commits.
    fn rounds_until_stage(
        d0: &mut Dev,
        clock: &SharedClock,
        server: &Rc<RefCell<ServerState>>,
        want: u64,
    ) {
        let mut rounds = 0;
        while server.borrow().folder_sequence(&FOLDER) < want {
            round(d0, clock, &staged());
            clock.advance(1_000);
            rounds += 1;
            assert!(rounds < 100, "no intermediate commit");
        }
        assert!(!d0.folder.in_sync(), "the upload finished too early");
    }

    /// Rounds of `d0` until it is in sync, then one of `d1`.
    fn finish(d0: &mut Dev, d1: &mut Dev, clock: &SharedClock) {
        let mut rounds = 0;
        loop {
            let report = round(d0, clock, &staged());
            clock.advance(60_000);
            rounds += 1;
            if !report.more && d0.folder.in_sync() {
                break;
            }
            assert!(rounds < 300, "the upload did not finish");
        }
        round(d1, clock, &whole());
    }

    fn names(fs: &MemFs) -> Vec<String> {
        files(fs).into_iter().map(|(n, _)| n).collect()
    }

    fn path(name: &str) -> Vec<String> {
        name.split('/').map(str::to_owned).collect()
    }

    /// Uploads until the first intermediate commit, lets `edit` change the disk, then goes on
    /// until the folder is in sync and brings the second device up to date.
    fn edit_after_a_stage(edit: impl Fn(&MemFs)) -> (Dev, Dev) {
        let clock = SharedClock::at(1_795_651_200_000);
        let (server, mut d0, mut d1) = setup(&clock);
        write_files(&d0.fs);
        server.borrow_mut().put_cost = Some(clock.cost(100, Duration::ZERO));
        rounds_until_stage(&mut d0, &clock, &server, 1);
        edit(&d0.fs);
        finish(&mut d0, &mut d1, &clock);
        (d0, d1)
    }

    // A file an intermediate commit took up and the person then deletes stays deleted: the
    // server's version is this device's own, not news from another one.
    #[test]
    fn a_file_deleted_after_its_intermediate_commit_stays_deleted() {
        let (d0, d1) = edit_after_a_stage(|fs| {
            assert!(fs.user_delete(&["f00.txt".to_owned()]));
        });
        let names: Vec<String> = files(&d0.fs).into_iter().map(|(n, _)| n).collect();
        assert!(!names.contains(&"f00.txt".to_owned()), "{names:?}");
        assert_eq!(names.len(), FILES - 1);
        assert_eq!(files(&d0.fs), files(&d1.fs));
    }

    // A file changed again after its intermediate commit meets only its own older version: one
    // device alone never makes a conflict copy.
    #[test]
    fn a_file_changed_after_its_intermediate_commit_makes_no_conflict_copy() {
        let (d0, d1) = edit_after_a_stage(|fs| {
            assert!(fs.user_write(&["f00.txt".to_owned()], b"changed again"));
        });
        let held = files(&d0.fs);
        assert_eq!(held.len(), FILES, "{:?}", held.iter().map(|(n, _)| n));
        assert!(held.contains(&("f00.txt".to_owned(), b"changed again".to_vec())));
        assert_eq!(held, files(&d1.fs));
    }

    /// Deletes `f00.txt` and changes `f01.txt`, both of the first intermediate commit.
    fn delete_and_change(fs: &MemFs) {
        assert!(fs.user_delete(&path("f00.txt")));
        assert!(fs.user_write(&path("f01.txt"), b"changed again"));
    }

    fn assert_deleted_and_changed(d0: &Dev, d1: &Dev) {
        let held = files(&d0.fs);
        assert_eq!(held.len(), FILES - 1, "{:?}", names(&d0.fs));
        assert!(!names(&d0.fs).contains(&"f00.txt".to_owned()));
        assert!(held.contains(&("f01.txt".to_owned(), b"changed again".to_vec())));
        assert_eq!(held, files(&d1.fs));
    }

    // The server took the first intermediate commit, but its reply was lost: the pull finds the
    // device's own commit and takes its files as synced, also when the person changed them
    // before that pull, after a restart, or only after the next intermediate commit.
    #[test]
    fn an_intermediate_commit_with_a_lost_reply_is_still_this_devices_own() {
        for (repeated, restart, stages) in [
            (false, false, 1),
            (false, true, 1),
            (false, false, 2),
            (true, false, 1),
        ] {
            let clock = SharedClock::at(1_795_651_200_000);
            let (server, mut d0, mut d1) = setup(&clock);
            write_files(&d0.fs);
            server.borrow_mut().put_cost = Some(clock.cost(100, Duration::ZERO));
            server.borrow_mut().lose_next_commit_reply = !repeated;
            server.borrow_mut().repeat_next_commit = repeated;
            rounds_until_stage(&mut d0, &clock, &server, stages);
            assert!(!server.borrow().lose_next_commit_reply);
            assert!(!server.borrow().repeat_next_commit);
            if restart {
                d0.folder = FolderSync::load(&d0.account, FOLDER, &d0.store)
                    .unwrap()
                    .unwrap();
            }
            delete_and_change(&d0.fs);
            finish(&mut d0, &mut d1, &clock);
            assert_deleted_and_changed(&d0, &d1);
        }
    }

    // The same for the commit of the whole folder, which most publishes are: a file deleted after
    // it came back, and one changed after it became a conflict copy (fault simulation with an
    // excluded directory, seeds 2156 and 3693: a file moved during the scan came down again next
    // to itself).
    #[test]
    fn a_commit_with_a_lost_reply_is_still_this_devices_own() {
        for (repeated, restart) in [(false, false), (false, true), (true, false)] {
            let clock = SharedClock::at(1_795_651_200_000);
            let (server, mut d0, mut d1) = setup(&clock);
            write_files(&d0.fs);
            server.borrow_mut().lose_next_commit_reply = !repeated;
            server.borrow_mut().repeat_next_commit = repeated;
            // A repeated commit is settled in its own round.
            round(&mut d0, &clock, &whole());
            assert_eq!(server.borrow().folder_sequence(&FOLDER), 1);
            assert_eq!(d0.folder.in_sync(), repeated);
            if restart {
                d0.folder = FolderSync::load(&d0.account, FOLDER, &d0.store)
                    .unwrap()
                    .unwrap();
            }
            delete_and_change(&d0.fs);
            finish(&mut d0, &mut d1, &clock);
            assert_deleted_and_changed(&d0, &d1);
            assert!(d0.folder.meta().in_flight.is_empty());
        }
    }

    /// Rounds of `d0` while the server refuses every commit with `code`; a round may fail.
    fn refused_rounds(
        d0: &mut Dev,
        clock: &SharedClock,
        server: &Rc<RefCell<ServerState>>,
        code: ErrorCode,
    ) {
        server.borrow_mut().refuse_commits = Some(code);
        for _ in 0..30 {
            let _ = try_round(d0, clock, &staged());
            clock.advance(1_000);
        }
        server.borrow_mut().refuse_commits = None;
    }

    // A server that refuses every intermediate commit does not grow the stored state: a clear
    // refusal leaves no record, an unclear failure one for all its tries, and the first commit
    // that lands takes it along.
    #[test]
    fn refused_intermediate_commits_do_not_pile_up() {
        for (code, left) in [
            (ErrorCode::QuotaExceeded, 0),
            (ErrorCode::DiskReserve, 0),
            (ErrorCode::RateLimited, 1),
            (ErrorCode::Internal, 1),
        ] {
            let clock = SharedClock::at(1_795_651_200_000);
            let (server, mut d0, mut d1) = setup(&clock);
            write_files(&d0.fs);
            server.borrow_mut().put_cost = Some(clock.cost(100, Duration::ZERO));
            refused_rounds(&mut d0, &clock, &server, code);
            assert_eq!(server.borrow().folder_sequence(&FOLDER), 0);
            assert_eq!(d0.folder.meta().in_flight.len(), left, "{code:?}");
            finish(&mut d0, &mut d1, &clock);
            assert!(d0.folder.meta().in_flight.is_empty(), "{code:?}");
            assert_eq!(files(&d0.fs).len(), FILES);
            assert_eq!(files(&d0.fs), files(&d1.fs));
        }
    }

    // A server that keeps failing unclearly while the person goes on working: the tries before
    // the last few give up what they would bring in sync, so the stored state stays small, and
    // a commit that landed with its reply lost is still this device's own (security review
    // 2026-12-22, M2).
    #[test]
    fn changed_tries_do_not_pile_up_what_they_bring_in_sync() {
        let clock = SharedClock::at(1_795_651_200_000);
        let (server, mut d0, mut d1) = setup(&clock);
        write_files(&d0.fs);
        server.borrow_mut().refuse_commits = Some(ErrorCode::Internal);
        for i in 0..30 {
            assert!(d0
                .fs
                .user_write(&path("edit.txt"), format!("v{i}").as_bytes()));
            let _ = try_round(&mut d0, &clock, &whole());
            clock.advance(600_000);
            assert!(d0.folder.meta().in_flight.len() <= 8);
        }
        assert_eq!(d0.folder.meta().in_flight.len(), 8);
        assert!(d0.fs.user_delete(&path("edit.txt")));
        server.borrow_mut().refuse_commits = None;
        server.borrow_mut().lose_next_commit_reply = true;
        round(&mut d0, &clock, &whole());
        delete_and_change(&d0.fs);
        finish(&mut d0, &mut d1, &clock);
        assert_deleted_and_changed(&d0, &d1);
        assert!(d0.folder.meta().in_flight.is_empty());
    }

    // The same for a device that joins with files the folder already has: every try carries the
    // new IDs of all of them, and the older tries share one record (security review
    // 2026-12-22, second pass, M1).
    #[test]
    fn changed_tries_of_a_join_do_not_pile_up_its_rekeys() {
        let clock = SharedClock::at(1_795_651_200_000);
        let (server, mut d0, mut d1) = setup(&clock);
        for i in 0..40 {
            for d in [&d0, &d1] {
                assert!(d
                    .fs
                    .user_write(&path(&format!("f{i}.txt")), format!("same {i}").as_bytes()));
            }
        }
        round(&mut d0, &clock, &whole());
        server.borrow_mut().refuse_commits = Some(ErrorCode::Internal);
        let mut most = 0;
        for i in 0..30 {
            assert!(d1
                .fs
                .user_write(&path("edit.txt"), format!("v{i}").as_bytes()));
            let _ = try_round(&mut d1, &clock, &whole());
            clock.advance(600_000);
            let flying = &d1.folder.meta().in_flight;
            most = most.max(flying.iter().map(|r| r.rekeys.len()).sum());
        }
        assert!(most >= 40, "the join has rekeys: {most}");
        assert!(most <= 9 * 40, "{most} rekeys");
        server.borrow_mut().refuse_commits = None;
        finish(&mut d1, &mut d0, &clock);
        assert!(d1.folder.meta().in_flight.is_empty());
    }

    // Two devices changed the same files differently, and the server fails at every commit: the
    // conflict copies keep their IDs over all tries, so these share one record. The try that
    // lands with its reply lost is still this device's own.
    #[test]
    fn failed_tries_of_a_merge_do_not_pile_up_its_conflict_copies() {
        const BOTH: usize = 40;
        for settings in [whole(), staged()] {
            let clock = SharedClock::at(1_795_651_200_000);
            let (server, mut d0, mut d1) = setup(&clock);
            let write = |fs: &MemFs, body: &str| {
                for i in 0..BOTH {
                    let body = format!("{body} {i}");
                    assert!(fs.user_write(&path(&format!("f{i:02}.txt")), body.as_bytes()));
                }
            };
            write(&d0.fs, "base");
            finish(&mut d0, &mut d1, &clock);
            write(&d1.fs, "from the other device");
            round(&mut d1, &clock, &whole());
            write(&d0.fs, "from this device");
            server.borrow_mut().refuse_commits = Some(ErrorCode::Internal);
            let mut most = 0;
            for _ in 0..30 {
                let _ = try_round(&mut d0, &clock, &settings);
                clock.advance(600_000);
                let flying = &d0.folder.meta().in_flight;
                most = most.max(flying.iter().map(|r| r.rekeys.len()).sum());
            }
            assert_eq!(most, BOTH);
            server.borrow_mut().refuse_commits = None;
            server.borrow_mut().lose_next_commit_reply = true;
            finish(&mut d0, &mut d1, &clock);
            assert!(d0.folder.meta().in_flight.is_empty());
            let held = files(&d0.fs);
            assert_eq!(held.len(), 2 * BOTH, "{:?}", names(&d0.fs));
            assert_eq!(held, files(&d1.fs));
        }
    }

    // Tries that failed unclearly, then one that landed with its reply lost: the pull still
    // finds the commit in the record the tries share.
    #[test]
    fn a_lost_reply_after_failed_tries_is_still_settled() {
        let clock = SharedClock::at(1_795_651_200_000);
        let (server, mut d0, mut d1) = setup(&clock);
        write_files(&d0.fs);
        server.borrow_mut().put_cost = Some(clock.cost(100, Duration::ZERO));
        refused_rounds(&mut d0, &clock, &server, ErrorCode::Internal);
        server.borrow_mut().lose_next_commit_reply = true;
        rounds_until_stage(&mut d0, &clock, &server, 1);
        delete_and_change(&d0.fs);
        finish(&mut d0, &mut d1, &clock);
        assert_deleted_and_changed(&d0, &d1);
        assert!(d0.folder.meta().in_flight.is_empty());
    }

    // A merge that makes a conflict copy lands, its reply is lost and the connection's retry
    // finds the head moved, by that very commit: the pull takes the copy's new ID over, so the
    // next merge does not copy the same version a second time.
    #[test]
    fn a_repeated_commit_makes_no_second_conflict_copy() {
        let clock = SharedClock::at(1_795_651_200_000);
        let (server, mut d0, mut d1) = setup(&clock);
        d0.fs.user_write(&path("x.txt"), b"base");
        finish(&mut d0, &mut d1, &clock);
        d1.fs.user_write(&path("x.txt"), b"from the other device");
        round(&mut d1, &clock, &whole());
        d0.fs.user_write(&path("x.txt"), b"from this device");
        server.borrow_mut().repeat_next_commit = true;
        finish(&mut d0, &mut d1, &clock);
        assert!(!server.borrow().repeat_next_commit);
        let held = files(&d0.fs);
        assert_eq!(held.len(), 2, "{:?}", names(&d0.fs));
        assert_eq!(held, files(&d1.fs));
        assert!(d0.folder.meta().in_flight.is_empty());
    }

    // Build output deleted after an intermediate commit took up a part of it stays deleted, with
    // all its directories, in a first upload and in a folder that was in sync before.
    #[test]
    fn nested_directories_deleted_after_an_intermediate_commit_stay_deleted() {
        for synced_before in [false, true] {
            let clock = SharedClock::at(1_795_651_200_000);
            let (server, mut d0, mut d1) = setup(&clock);
            d0.fs.user_write(&path("keep.txt"), b"keep");
            if synced_before {
                finish(&mut d0, &mut d1, &clock);
            }
            for dir in ["target", "target/debug", "target/debug/build"] {
                d0.fs.user_mkdir(&path(dir));
            }
            for i in 0..FILES {
                let dir = format!("target/debug/build/p{i:02}");
                d0.fs.user_mkdir(&path(&dir));
                d0.fs.user_mkdir(&path(&format!("{dir}/out")));
                let body = format!("{i:04}").repeat(250);
                d0.fs
                    .user_write(&path(&format!("{dir}/out/lib.rs")), body.as_bytes());
            }
            server.borrow_mut().put_cost = Some(clock.cost(100, Duration::ZERO));
            let before = server.borrow().folder_sequence(&FOLDER);
            rounds_until_stage(&mut d0, &clock, &server, before + 1);
            assert!(d0.fs.user_delete(&path("target")));
            finish(&mut d0, &mut d1, &clock);
            for d in [&d0, &d1] {
                let left: Vec<String> =
                    d.fs.snapshot()
                        .into_keys()
                        .filter(|k| !k[0].starts_with('.'))
                        .map(|k| k.join("/"))
                        .collect();
                assert_eq!(left, ["keep.txt"], "synced before: {synced_before}");
            }
        }
    }

    // Files that were in sync, changed, went out in an intermediate commit and then change again
    // or go: the synced tree holds the version of that commit, not the one before it.
    #[test]
    fn a_synced_file_changed_around_an_intermediate_commit_makes_no_conflict_copy() {
        let clock = SharedClock::at(1_795_651_200_000);
        let (server, mut d0, mut d1) = setup(&clock);
        write_files(&d0.fs);
        finish(&mut d0, &mut d1, &clock);
        for i in 0..FILES {
            let body = format!("{:04}", i + 5_000).repeat(250);
            d0.fs
                .user_write(&path(&format!("f{i:02}.txt")), body.as_bytes());
        }
        server.borrow_mut().put_cost = Some(clock.cost(100, Duration::ZERO));
        let before = server.borrow().folder_sequence(&FOLDER);
        rounds_until_stage(&mut d0, &clock, &server, before + 1);
        delete_and_change(&d0.fs);
        finish(&mut d0, &mut d1, &clock);
        assert_deleted_and_changed(&d0, &d1);
    }

    /// Device 1 publishes `docs/deep` with two files; device 0 then joins with directories of the
    /// same names, one of those files in the same version and `FILES` more, and uploads until an
    /// intermediate commit took up a part of them. `lost`: the commit's reply is lost, and with
    /// `restart` the process ends right after. `edit` then changes the disk of device 0 before
    /// the upload goes on to its end.
    fn edit_after_a_joined_stage(lost: bool, restart: bool, edit: impl Fn(&MemFs)) -> (Dev, Dev) {
        let clock = SharedClock::at(1_795_651_200_000);
        let (server, mut d0, mut d1) = setup(&clock);
        for d in [&d0, &d1] {
            d.fs.user_mkdir(&path("docs"));
            d.fs.user_mkdir(&path("docs/deep"));
            d.fs.user_write(&path("docs/deep/same.txt"), b"the same on both");
        }
        d1.fs.user_write(&path("docs/deep/theirs.txt"), b"theirs");
        round(&mut d1, &clock, &whole());
        for i in 0..FILES {
            let body = format!("{i:04}").repeat(250);
            d0.fs
                .user_write(&path(&format!("docs/deep/f{i:02}.txt")), body.as_bytes());
        }
        server.borrow_mut().put_cost = Some(clock.cost(100, Duration::ZERO));
        server.borrow_mut().lose_next_commit_reply = lost;
        let before = server.borrow().folder_sequence(&FOLDER);
        rounds_until_stage(&mut d0, &clock, &server, before + 1);
        if restart {
            d0.folder = FolderSync::load(&d0.account, FOLDER, &d0.store)
                .unwrap()
                .unwrap();
        }
        edit(&d0.fs);
        finish(&mut d0, &mut d1, &clock);
        round(&mut d0, &clock, &whole());
        (d0, d1)
    }

    const JOINED_STAGES: [(bool, bool); 4] =
        [(false, false), (false, true), (true, false), (true, true)];

    // A folder joined with directories the server has under the same names: what an intermediate
    // commit took up below them is in sync like everything else, so a file deleted or changed
    // before the final commit neither comes back nor becomes a conflict copy of itself.
    #[test]
    fn files_below_a_joined_directory_changed_after_a_stage_make_no_conflict_copy() {
        for (lost, restart) in JOINED_STAGES {
            let (d0, d1) = edit_after_a_joined_stage(lost, restart, |fs| {
                assert!(fs.user_delete(&path("docs/deep/f00.txt")));
                assert!(fs.user_write(&path("docs/deep/f01.txt"), b"changed again"));
                assert!(fs.user_write(&path("docs/deep/same.txt"), b"changed as well"));
            });
            let mut want: Vec<String> = (1..FILES)
                .map(|i| format!("docs/deep/f{i:02}.txt"))
                .collect();
            want.push("docs/deep/same.txt".to_owned());
            want.push("docs/deep/theirs.txt".to_owned());
            assert_eq!(names(&d0.fs), want, "lost {lost}, restart {restart}");
            let held = files(&d0.fs);
            for (name, body) in [
                ("docs/deep/f01.txt", &b"changed again"[..]),
                ("docs/deep/same.txt", b"changed as well"),
            ] {
                assert!(held.contains(&(name.to_owned(), body.to_vec())), "{name}");
            }
            assert_eq!(held, files(&d1.fs));
        }
    }

    // A joined directory moved away or deleted after an intermediate commit: every file is there
    // once, and what the other device had there before the join is not deleted with it: its file
    // this device never held, and the one both had, whose time this device has not taken yet.
    #[test]
    fn a_joined_directory_moved_or_deleted_after_a_stage_loses_nothing_of_the_other_device() {
        for (lost, restart) in JOINED_STAGES {
            let (d0, d1) = edit_after_a_joined_stage(lost, restart, |fs| {
                assert!(fs.user_rename(&path("docs/deep"), &path("moved")));
            });
            let held = names(&d0.fs);
            assert_eq!(
                held.len(),
                FILES + 2,
                "lost {lost}, restart {restart}: {held:?}"
            );
            assert!(held.iter().any(|n| n.ends_with("theirs.txt")));
            assert_eq!(files(&d0.fs), files(&d1.fs));

            let (d0, d1) = edit_after_a_joined_stage(lost, restart, |fs| {
                assert!(fs.user_delete(&path("docs")));
            });
            assert_eq!(
                names(&d0.fs),
                ["docs/deep/same.txt", "docs/deep/theirs.txt"],
                "lost {lost}, restart {restart}"
            );
            assert_eq!(files(&d0.fs), files(&d1.fs));
        }
    }

    // The conflict copy sits on the disk at a name the synced tree still gives to another item,
    // which the person renamed away.
    #[test]
    fn a_conflict_copy_at_a_name_another_item_gave_up_is_not_made_twice() {
        let clock = SharedClock::at(1_795_651_200_000);
        let (server, mut d0, mut d1) = setup(&clock);
        write_files(&d0.fs);
        d0.fs.user_write(&path("a.txt"), b"base a");
        d0.fs.user_write(&path("b.txt"), b"base b");
        finish(&mut d0, &mut d1, &clock);
        round(&mut d0, &clock, &whole());
        d1.fs.user_write(&path("a.txt"), b"theirs");
        round(&mut d1, &clock, &whole());
        assert!(d0.fs.user_rename(&path("b.txt"), &path("c.txt")));
        assert!(d0.fs.user_rename(&path("a.txt"), &path("b.txt")));
        assert!(d0.fs.user_write(&path("b.txt"), b"mine"));
        for i in 0..FILES {
            let body = format!("{:04}", i + 5_000).repeat(250);
            d0.fs
                .user_write(&path(&format!("f{i:02}.txt")), body.as_bytes());
        }
        server.borrow_mut().put_cost = Some(clock.cost(100, Duration::ZERO));
        let before = server.borrow().folder_sequence(&FOLDER);
        rounds_until_stage(&mut d0, &clock, &server, before + 2);
        d0.fs.user_write(&path("other.txt"), b"any other change");
        finish(&mut d0, &mut d1, &clock);
        round(&mut d0, &clock, &whole());
        let held = files(&d0.fs);
        let mine = held.iter().filter(|(_, body)| body == b"mine").count();
        assert_eq!(mine, 1, "{:?}", names(&d0.fs));
        assert_eq!(held, files(&d1.fs));
    }

    // Files below a directory that joins one whose name differs only in case make none either.
    #[test]
    fn files_below_a_directory_joined_in_another_case_make_no_conflict_copy() {
        let clock = SharedClock::at(1_795_651_200_000);
        let (server, mut d0, mut d1) = setup(&clock);
        d1.fs.user_mkdir(&path("Docs"));
        d1.fs.user_write(&path("Docs/theirs.txt"), b"theirs");
        round(&mut d1, &clock, &whole());
        d0.fs.user_mkdir(&path("docs"));
        for i in 0..FILES {
            let body = format!("{i:04}").repeat(250);
            d0.fs
                .user_write(&path(&format!("docs/f{i:02}.txt")), body.as_bytes());
        }
        server.borrow_mut().put_cost = Some(clock.cost(100, Duration::ZERO));
        let before = server.borrow().folder_sequence(&FOLDER);
        rounds_until_stage(&mut d0, &clock, &server, before + 1);
        assert!(d0.fs.user_delete(&path("docs/f00.txt")));
        assert!(d0.fs.user_write(&path("docs/f01.txt"), b"changed again"));
        finish(&mut d0, &mut d1, &clock);
        round(&mut d0, &clock, &whole());
        let held = files(&d0.fs);
        assert_eq!(held.len(), FILES, "{:?}", names(&d0.fs));
        assert!(held.iter().any(|(_, body)| body == b"changed again"));
        assert!(!names(&d0.fs).iter().any(|n| n.ends_with("f00.txt")));
        assert_eq!(held, files(&d1.fs));
    }

    // Both devices changed the same files, and intermediate commits take up the conflict copies:
    // a change of any file before the final commit makes the device plan again, and the copies
    // the server already has must not be made a second time.
    #[test]
    fn conflict_copies_of_an_intermediate_commit_are_not_made_twice() {
        const BOTH: usize = 5;
        for (lost, restart) in JOINED_STAGES {
            let clock = SharedClock::at(1_795_651_200_000);
            let (server, mut d0, mut d1) = setup(&clock);
            write_files(&d0.fs);
            finish(&mut d0, &mut d1, &clock);
            for i in 0..BOTH {
                d1.fs.user_write(
                    &path(&format!("f{i:02}.txt")),
                    format!("theirs {i}").as_bytes(),
                );
            }
            round(&mut d1, &clock, &whole());
            for i in 0..FILES {
                let body = format!("{:04}", i + 5_000).repeat(250);
                d0.fs
                    .user_write(&path(&format!("f{i:02}.txt")), body.as_bytes());
            }
            server.borrow_mut().put_cost = Some(clock.cost(100, Duration::ZERO));
            server.borrow_mut().lose_next_commit_reply = lost;
            let before = server.borrow().folder_sequence(&FOLDER);
            rounds_until_stage(&mut d0, &clock, &server, before + 2);
            if restart {
                d0.folder = FolderSync::load(&d0.account, FOLDER, &d0.store)
                    .unwrap()
                    .unwrap();
            }
            d0.fs.user_write(&path("other.txt"), b"any other change");
            d0.fs.user_write(&path("f00.txt"), b"changed again");
            finish(&mut d0, &mut d1, &clock);
            round(&mut d0, &clock, &whole());
            let held = files(&d0.fs);
            assert_eq!(
                held.len(),
                FILES + BOTH + 1,
                "lost {lost}, restart {restart}: {:?}",
                names(&d0.fs)
            );
            for i in 0..BOTH {
                let theirs = (format!("f{i:02}.txt"), format!("theirs {i}").into_bytes());
                assert!(held.contains(&theirs), "lost {lost}, restart {restart}");
            }
            assert!(held.iter().any(|(_, body)| body == b"changed again"));
            assert_eq!(held, files(&d1.fs));
        }
    }

    // Files only an intermediate commit brought to the server count for the mass delete guard:
    // deleting a hundred of them asks first, and the server keeps them until the answer.
    #[test]
    fn a_mass_delete_after_intermediate_commits_is_still_asked_about() {
        const MANY: usize = 240;
        let clock = SharedClock::at(1_795_651_200_000);
        let (server, mut d0, _d1) = setup(&clock);
        for i in 0..MANY {
            let body = format!("{i:04}").repeat(250);
            d0.fs
                .user_write(&path(&format!("f{i:03}.txt")), body.as_bytes());
        }
        server.borrow_mut().put_cost = Some(clock.cost(100, Duration::ZERO));
        rounds_until_stage(&mut d0, &clock, &server, 16);
        for i in 0..110 {
            assert!(d0.fs.user_delete(&path(&format!("f{i:03}.txt"))));
        }
        let mut held = 0;
        for _ in 0..60 {
            held = held.max(round(&mut d0, &clock, &staged()).held.len());
            clock.advance(60_000);
        }
        assert!(held >= 100, "held: {held}");
        let kept = d0.folder.remote().iter().filter(|(_, n)| !n.is_dir());
        assert_eq!(kept.count(), MANY, "the server keeps them until the answer");
    }

    // H: chunks go up in the order of their files' paths and, within a file, of their index,
    // so the disk is read from front to back, not in the random order of the object IDs.
    #[test]
    fn chunks_go_up_in_path_and_chunk_order() {
        let clock = SharedClock::at(1_795_651_200_000);
        let (server, mut d0, _d1) = setup(&clock);
        let chunk = hangar_drive_protocol::object::CHUNK_SIZE as usize;
        d0.fs.user_mkdir(&["m".to_owned()]);
        for name in [
            "z.txt", "b.txt", "m/k.txt", "a.txt", "q.txt", "c.txt", "m/a.txt",
        ] {
            let path: Vec<String> = name.split('/').map(str::to_owned).collect();
            d0.fs.user_write(&path, format!("small {name}").as_bytes());
        }
        let mut large = vec![1u8; chunk + 100];
        large[chunk] = 2;
        d0.fs.user_write(&["k.bin".to_owned()], &large);
        round(&mut d0, &clock, &whole());
        let tree = d0.folder.local().clone();
        let mut expected: Vec<(Vec<String>, usize, ObjectId)> = Vec::new();
        for (id, node) in tree.iter() {
            let Some(v) = node.kind.file() else {
                continue;
            };
            let list = d0.store.chunk_list(&FOLDER, &v.content).unwrap().unwrap();
            for (index, c) in list.chunks.iter().enumerate() {
                expected.push((tree.path(id).unwrap(), index, *c));
            }
        }
        expected.sort();
        let want: Vec<ObjectId> = expected.iter().map(|(_, _, c)| *c).collect();
        let chunks: BTreeSet<ObjectId> = want.iter().copied().collect();
        let sent: Vec<ObjectId> = server
            .borrow()
            .put_log
            .iter()
            .filter(|id| chunks.contains(id))
            .copied()
            .collect();
        assert_eq!(want.len(), 9);
        assert_eq!(sent, want);
    }

    // Security review of the client changes, LOW 3: files that wait for their hash are hashed
    // first, so a folder that keeps changing in front of them (in path order) cannot starve
    // them.
    #[test]
    fn files_waiting_for_their_hash_are_not_starved_by_constant_changes() {
        let clock = SharedClock::at(1_795_651_200_000);
        let (_server, mut d0, _d1) = setup(&clock);
        for i in 0..60 {
            d0.fs
                .user_write(&[format!("f{i:03}.txt")], format!("waiting {i}").as_bytes());
        }
        d0.fs.set_read_cost(Some(clock.cost(50, Duration::ZERO)));
        let settings = FolderSettings {
            hash_threads: 1,
            work_budget_ms: Some(1_000),
            ..FolderSettings::default()
        };
        let waiting_in_tree = |d: &Dev| {
            d.folder
                .local()
                .iter()
                .filter(|(_, n)| n.name.starts_with('f'))
                .count()
        };
        for round_no in 0..30 {
            // Forty files in front of the waiting ones change before every round.
            for i in 0..40 {
                d0.fs.user_write(
                    &[format!("a{i:03}.txt")],
                    format!("churn {round_no} {i}").as_bytes(),
                );
            }
            round(&mut d0, &clock, &settings);
            clock.advance(1_000);
        }
        assert_eq!(
            waiting_in_tree(&d0),
            60,
            "files waiting for their hash starved"
        );
    }
}
