//! The storage overview through the engine (ADR 0001, amendment "storage overview"): the sizes
//! and the largest files come from this device's current trees, the server's numbers from
//! `GET /account/usage`, read at most once a minute and only while the server answers; a server
//! without the route still gets the overview from this device. Reading it changes nothing.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use hangar_drive_protocol::api::{AccountUsage, FolderUsage, FreeStep, FREE_STEP_MS};
use hangar_drive_protocol::ids::{base64url, DeviceId, FolderId};
use hangar_drive_sync::api::{ApiResult, StoragePlace, StorageReach};
use hangar_drive_sync::engine::{EngineCore, EnginePorts, EngineSettings};
use hangar_drive_sync::memory::{
    ManualClock, MemFs, MemKeychain, MemServer, MemStore, SeededRandom, ServerState,
};
use hangar_drive_sync::ports::{Clock, FileSystem};

const START_MS: i64 = 1_795_651_200_000;

type Disks = Rc<RefCell<BTreeMap<PathBuf, Arc<MemFs>>>>;

struct World {
    shared: Rc<RefCell<ServerState>>,
    disks: Disks,
    clock: ManualClock,
}

impl World {
    fn new() -> Self {
        Self {
            shared: MemServer::new_shared(),
            disks: Rc::default(),
            clock: ManualClock::at(START_MS),
        }
    }

    fn device(&self) -> EngineCore {
        let server = Rc::clone(&self.shared);
        let disks = Rc::clone(&self.disks);
        let ports = EnginePorts {
            store: Box::new(MemStore::new()),
            keychain: Box::new(MemKeychain::default()),
            clock: Box::new(self.clock.clone()),
            entropy: Box::new(SeededRandom::new(1)),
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
                Ok(Box::new(MemServer::connect_pinned(&server, device, config.pin)) as Box<_>)
            }),
            roots: Box::new(|path: &Path, _existing: &[PathBuf]| Ok(path.to_path_buf())),
        };
        EngineCore::open(ports, EngineSettings::default()).unwrap()
    }

    fn disk(&self, path: &str) -> Arc<MemFs> {
        self.disks.borrow()[&PathBuf::from(path)].clone()
    }

    fn usage_calls(&self) -> u64 {
        self.shared.borrow().usage_calls
    }
}

fn set_up(a: &mut EngineCore) {
    let link = format!("http://localhost:8080/join#{}", base64url(&[9; 16]));
    let ApiResult::Ok(code) = a.begin_account(&link, "Laptop").unwrap() else {
        panic!("begin");
    };
    let group = code.groups[code.check_group as usize - 1].clone();
    assert!(a.confirm_recovery_group(&group).unwrap());
}

fn p(names: &[&str]) -> Vec<String> {
    names.iter().map(|s| (*s).to_owned()).collect()
}

/// A device with the folder "Docs" holding three files of 5, 300 and 2000 bytes.
fn with_files(world: &World) -> (EngineCore, String) {
    let mut a = world.device();
    set_up(&mut a);
    let folder = a.add_folder("mem:/a/Docs", "Docs").unwrap();
    let fs = world.disk("mem:/a/Docs");
    fs.user_write(&p(&["plan.txt"]), b"12345");
    fs.user_mkdir(&p(&["sub"]));
    fs.user_write(&p(&["sub", "notes.txt"]), &[7; 300]);
    fs.user_write(&p(&["sub", "video.mp4"]), &[8; 2000]);
    for _ in 0..3 {
        world.clock.advance(20_000);
        a.tick();
    }
    assert_eq!(a.snapshot().folders[0].bytes, Some(2305));
    (a, folder)
}

#[test]
fn without_the_report_the_overview_comes_from_this_device() {
    let world = World::new();
    let (mut a, id) = with_files(&world);
    let view = a.storage_overview().unwrap();
    assert_eq!(view.reach, StorageReach::Unsupported);
    assert!(view.server.is_none());
    assert_eq!(view.folders.len(), 1);
    assert_eq!(view.folders[0].id, id);
    assert_eq!(view.folders[0].place, StoragePlace::Here);
    assert_eq!(
        (view.folders[0].current, view.folders[0].older),
        (2305, None)
    );
    assert_eq!(
        view.largest
            .iter()
            .map(|f| (f.path.as_str(), f.name.as_str(), f.size))
            .collect::<Vec<_>>(),
        [
            ("sub/video.mp4", "video.mp4", 2000),
            ("sub/notes.txt", "notes.txt", 300),
            ("plan.txt", "plan.txt", 5),
        ]
    );
    // A file that changes is in the next overview once its change reached the server: the
    // overview shows the folder as the server keeps it.
    world
        .disk("mem:/a/Docs")
        .user_delete(&p(&["sub", "video.mp4"]));
    for _ in 0..4 {
        world.clock.advance(20_000);
        a.tick();
    }
    let view = a.storage_overview().unwrap();
    assert_eq!(view.folders[0].current, 305);
    assert_eq!(view.largest[0].name, "notes.txt");
}

#[test]
fn the_report_is_read_at_most_once_a_minute_and_only_while_the_server_answers() {
    let world = World::new();
    let (mut a, id) = with_files(&world);
    let folder = FolderId::from_hex(&id).unwrap();
    let now = u64::try_from(START_MS).unwrap();
    world.shared.borrow_mut().usage = Some(AccountUsage {
        quota_bytes: 10_000,
        live_bytes: 2_400,
        retention_days: 14,
        min_commits: 10,
        folders: vec![FolderUsage {
            folder,
            live_bytes: 2_400,
            retained_bytes: 700,
            retired: false,
            frees: vec![
                FreeStep {
                    by_ms: now + 3 * FREE_STEP_MS,
                    bytes: 500,
                },
                FreeStep {
                    by_ms: now + 12 * FREE_STEP_MS,
                    bytes: 100,
                },
            ],
            kept_bytes: 100,
        }],
    });
    let view = a.storage_overview().unwrap();
    assert_eq!(world.usage_calls(), 1);
    assert_eq!(view.reach, StorageReach::Server);
    let server = view.server.expect("the server's numbers");
    assert_eq!(
        (server.quota, server.current, server.free),
        (10_000, 2_400, 7_600)
    );
    assert_eq!(
        (server.older, server.older_soon, server.older_kept),
        (700, 500, 100)
    );
    assert_eq!(
        server.older_all_by,
        Some(i64::try_from(now + 12 * FREE_STEP_MS).unwrap())
    );
    // The server's padded count wins over this device's plaintext sizes.
    assert_eq!(
        (view.folders[0].current, view.folders[0].older),
        (2_400, Some(700))
    );
    // The window the server reports replaces the default in the snapshot.
    assert_eq!(a.snapshot().account.unwrap().retention_days, 14);

    // Opened again within the minute: no second read.
    a.storage_overview().unwrap();
    assert_eq!(world.usage_calls(), 1);
    world.clock.advance(61_000);
    a.storage_overview().unwrap();
    assert_eq!(world.usage_calls(), 2);

    // A failed read keeps the last numbers and waits before it asks again.
    world.shared.borrow_mut().online = false;
    world.clock.advance(61_000);
    let view = a.storage_overview().unwrap();
    assert_eq!(view.reach, StorageReach::Server);
    assert_eq!(view.server.map(|s| s.older), Some(700));
    assert_eq!(view.largest.len(), 3);
    let calls = world.shared.borrow().calls;
    a.storage_overview().unwrap();
    assert_eq!(world.shared.borrow().calls, calls, "no second try at once");

    // Once the engine counts the server as silent, nothing is asked at all.
    for _ in 0..8 {
        world.clock.advance(20_000);
        a.tick();
    }
    world.clock.advance(61_000);
    let calls = world.shared.borrow().calls;
    let view = a.storage_overview().unwrap();
    assert_eq!(
        world.shared.borrow().calls,
        calls,
        "no call while the server is silent"
    );
    assert_eq!(view.reach, StorageReach::Server, "the last numbers stay");
    // Not for long: ten minutes after the last answer the overview says the server is away and
    // shows this device's sizes, never free space and dates that may have passed.
    world.clock.advance(10 * 60_000);
    let view = a.storage_overview().unwrap();
    assert_eq!(view.reach, StorageReach::Offline);
    assert!(view.server.is_none());
    assert_eq!(
        (view.folders[0].current, view.folders[0].older),
        (2305, None)
    );
    assert_eq!(view.largest.len(), 3);
}

#[test]
fn a_busy_server_keeps_the_last_report_and_is_not_shown_as_away() {
    // Security re-check N2: a server that refuses the report for now (`rate_limited`) answered;
    // the overview keeps its last numbers and asks again a little later, never "offline".
    let world = World::new();
    let (mut a, id) = with_files(&world);
    let folder = FolderId::from_hex(&id).unwrap();
    world.shared.borrow_mut().usage = Some(AccountUsage {
        quota_bytes: 10_000,
        live_bytes: 2_400,
        retention_days: 30,
        min_commits: 10,
        folders: vec![FolderUsage {
            folder,
            live_bytes: 2_400,
            retained_bytes: 300,
            retired: false,
            frees: vec![],
            kept_bytes: 300,
        }],
    });
    assert_eq!(a.storage_overview().unwrap().reach, StorageReach::Server);

    world.shared.borrow_mut().usage_busy = true;
    world.clock.advance(61_000);
    let calls = world.shared.borrow().calls;
    let view = a.storage_overview().unwrap();
    assert_eq!(world.shared.borrow().calls, calls + 1, "asked once");
    assert_eq!(view.reach, StorageReach::Server);
    assert_eq!(view.server.map(|s| s.older), Some(300));
    // Not again at once, and again after the short wait.
    a.storage_overview().unwrap();
    assert_eq!(world.shared.borrow().calls, calls + 1);
    world.clock.advance(16_000);
    a.storage_overview().unwrap();
    assert_eq!(world.shared.borrow().calls, calls + 2);
    // Busy for longer than a report counts as fresh while the server is away: still not away.
    world.clock.advance(11 * 60_000);
    let view = a.storage_overview().unwrap();
    assert_eq!(view.reach, StorageReach::Server);
    assert_eq!(view.server.map(|s| s.older), Some(300));

    // Once it answers again, the numbers are new.
    world.shared.borrow_mut().usage_busy = false;
    world.clock.advance(16_000);
    a.storage_overview().unwrap();
    assert_eq!(world.usage_calls(), 2);
}

#[test]
fn a_server_busy_before_its_first_report_is_shown_as_busy_not_away() {
    // Two devices open the overview at once and the server refuses the first read for now: it
    // answered, so the overview says it is busy and shows this device's sizes meanwhile.
    let world = World::new();
    let (mut a, id) = with_files(&world);
    let folder = FolderId::from_hex(&id).unwrap();
    world.shared.borrow_mut().usage = Some(AccountUsage {
        quota_bytes: 10_000,
        live_bytes: 2_400,
        retention_days: 30,
        min_commits: 10,
        folders: vec![FolderUsage {
            folder,
            live_bytes: 2_400,
            retained_bytes: 300,
            retired: false,
            frees: vec![],
            kept_bytes: 300,
        }],
    });
    world.shared.borrow_mut().usage_busy = true;
    let view = a.storage_overview().unwrap();
    assert_eq!(view.reach, StorageReach::Busy);
    assert!(view.server.is_none());
    assert_eq!(
        (view.folders[0].current, view.folders[0].older),
        (2305, None)
    );
    // Opened again before the next read is due: still busy, not away.
    assert_eq!(a.storage_overview().unwrap().reach, StorageReach::Busy);

    world.shared.borrow_mut().usage_busy = false;
    world.clock.advance(16_000);
    let view = a.storage_overview().unwrap();
    assert_eq!(view.reach, StorageReach::Server);
    assert_eq!(view.folders[0].current, 2_400);
}

#[test]
fn a_server_away_stays_away_until_the_next_read_is_due() {
    // A read that failed for the network counts until the next read is due: opened again in
    // those 15 seconds, the overview must not show a report older than ten minutes as current.
    let world = World::new();
    let (mut a, id) = with_files(&world);
    let folder = FolderId::from_hex(&id).unwrap();
    world.shared.borrow_mut().usage = Some(AccountUsage {
        quota_bytes: 10_000,
        live_bytes: 2_400,
        retention_days: 30,
        min_commits: 10,
        folders: vec![FolderUsage {
            folder,
            live_bytes: 2_400,
            retained_bytes: 300,
            retired: false,
            frees: vec![],
            kept_bytes: 300,
        }],
    });
    assert_eq!(a.storage_overview().unwrap().reach, StorageReach::Server);

    // No tick: the engine still counts the server as online, so the overview asks it.
    world.shared.borrow_mut().online = false;
    world.clock.advance(11 * 60_000);
    let calls = world.shared.borrow().calls;
    let view = a.storage_overview().unwrap();
    assert_eq!(world.shared.borrow().calls, calls + 1, "asked once");
    assert_eq!(view.reach, StorageReach::Offline);
    let view = a.storage_overview().unwrap();
    assert_eq!(world.shared.borrow().calls, calls + 1, "not again at once");
    assert_eq!(view.reach, StorageReach::Offline);
    assert!(view.server.is_none(), "no stale numbers as current");
}

#[test]
fn a_deleted_folder_counts_the_days_the_operator_keeps_it() {
    // Security review L1: the operator keeps deleted folders 7 days, not the 30 this app
    // assumes, so the days left come from the server's report once it was read.
    const DAY: i64 = 86_400_000;
    let world = World::new();
    let (mut a, id) = with_files(&world);
    let folder = FolderId::from_hex(&id).unwrap();
    a.delete_folder_everywhere(&id).unwrap();
    assert_eq!(a.snapshot().deleted_folders[0].days_left, 30);

    world.clock.advance(2 * DAY + 1_000);
    let mut usage = AccountUsage {
        quota_bytes: 10_000,
        live_bytes: 0,
        retention_days: 7,
        min_commits: 10,
        folders: vec![FolderUsage {
            folder,
            live_bytes: 0,
            retained_bytes: 2_400,
            retired: true,
            frees: vec![],
            kept_bytes: 2_400,
        }],
    };
    world.shared.borrow_mut().usage = Some(usage.clone());
    let deleted = |view: &hangar_drive_sync::api::StorageOverview| {
        let entry = view
            .folders
            .iter()
            .find(|f| f.id == id)
            .expect("the deleted folder is listed");
        assert_eq!(entry.place, StoragePlace::Deleted);
        entry.days_left
    };
    // No step for it: the operator's window, counted from the deletion.
    let view = a.storage_overview().unwrap();
    assert_eq!(deleted(&view), Some(5));
    assert_eq!(a.snapshot().deleted_folders[0].days_left, 5);

    // With a step, the day its last bytes come free.
    world.clock.advance(61_000);
    let now = u64::try_from(world.clock.now_ms()).unwrap();
    usage.folders[0].frees = vec![FreeStep {
        by_ms: now + 3 * FREE_STEP_MS + 10,
        bytes: 2_400,
    }];
    usage.folders[0].kept_bytes = 0;
    world.shared.borrow_mut().usage = Some(usage);
    let view = a.storage_overview().unwrap();
    assert_eq!(deleted(&view), Some(3));
    assert_eq!(a.snapshot().deleted_folders[0].days_left, 3);
}

#[test]
fn reading_the_overview_changes_nothing_and_walks_an_unchanged_folder_once() {
    let world = World::new();
    let (mut a, id) = with_files(&world);
    let folder = FolderId::from_hex(&id).unwrap();
    let before = world.disk("mem:/a/Docs").snapshot();
    let state = |w: &World| {
        let s = w.shared.borrow();
        (s.folder_sequence(&folder), s.object_count(&folder))
    };
    let server = state(&world);
    let walks = hangar_drive_sync::storage::walks_on_this_thread();
    a.storage_overview().unwrap();
    a.storage_overview().unwrap();
    // An unchanged folder is walked once, not at every opening.
    assert_eq!(
        hangar_drive_sync::storage::walks_on_this_thread(),
        walks + 1
    );
    assert_eq!(world.disk("mem:/a/Docs").snapshot(), before);
    assert_eq!(state(&world), server);
}
