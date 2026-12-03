//! A folder that does not open when the engine starts keeps no other folder from syncing
//! (ADR 0001, amendment "suspicious local changes", "A stop reason of a newer version"): a
//! folder whose place is gone shows as missing and can be found again, and a folder whose
//! stored state a newer version stopped shows as stopped, takes no command and keeps its stored
//! state byte for byte; removing a device goes on without it.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use hangar_drive_protocol::api::Notice;
use hangar_drive_protocol::ids::{base64url, DeviceId, FolderId};
use hangar_drive_sync::api::{
    ApiResult, BackendEvent, FolderStatus, PairResult, StopReasonApi, Warning,
};
use hangar_drive_sync::engine::{EngineCore, EnginePorts, EngineSettings};
use hangar_drive_sync::error::SyncError;
use hangar_drive_sync::memory::{
    ManualClock, MemFs, MemServer, MemStore, SeededRandom, ServerState, SharedKeychain,
};
use hangar_drive_sync::ports::{FileSystem, FsError, SaveBatch, Store};
use hangar_drive_sync::removal::load_job;

type Disks = Rc<RefCell<BTreeMap<PathBuf, Arc<MemFs>>>>;

/// One server, the disks by path, and the paths whose place is gone.
struct World {
    shared: Rc<RefCell<ServerState>>,
    disks: Disks,
    gone: Rc<RefCell<BTreeSet<PathBuf>>>,
    clock: ManualClock,
}

/// What a device keeps across a restart.
#[derive(Clone)]
struct Kept {
    store: MemStore,
    keychain: SharedKeychain,
}

impl World {
    fn new() -> Self {
        Self {
            shared: MemServer::new_shared(),
            disks: Rc::default(),
            gone: Rc::default(),
            clock: ManualClock::at(1_795_651_200_000),
        }
    }

    fn start(&self, seed: u64, kept: &Kept) -> EngineCore {
        let server = Rc::clone(&self.shared);
        let disks = Rc::clone(&self.disks);
        let gone = Rc::clone(&self.gone);
        let ports = EnginePorts {
            store: Box::new(kept.store.clone()),
            keychain: Box::new(kept.keychain.clone()),
            clock: Box::new(self.clock.clone()),
            entropy: Box::new(SeededRandom::new(seed)),
            fs: Box::new(move |path: &Path| {
                if gone.borrow().contains(path) {
                    return Err(FsError::NotFound);
                }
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

    fn settle(&self, devices: &mut [&mut EngineCore]) {
        for _ in 0..4 {
            self.clock.advance(20_000);
            for d in devices.iter_mut() {
                d.tick();
            }
        }
    }
}

fn kept() -> Kept {
    Kept {
        store: MemStore::new(),
        keychain: SharedKeychain::default(),
    }
}

fn p(names: &[&str]) -> Vec<String> {
    names.iter().map(|s| (*s).to_owned()).collect()
}

fn set_up(a: &mut EngineCore) {
    let link = format!("http://localhost:8080/join#{}", base64url(&[9; 16]));
    let ApiResult::Ok(code) = a.begin_account(&link, "Laptop").unwrap() else {
        panic!("begin");
    };
    let group = code.groups[code.check_group as usize - 1].clone();
    assert!(a.confirm_recovery_group(&group).unwrap());
}

/// A with two folders "One" and "Two", each holding a file.
fn two_folders(world: &World, keep: &Kept) -> (EngineCore, String, String) {
    let mut a = world.start(1, keep);
    set_up(&mut a);
    let one = a.add_folder("mem:/a/One", "One").unwrap();
    let two = a.add_folder("mem:/a/Two", "Two").unwrap();
    world.disk("mem:/a/One").user_write(&p(&["one.txt"]), b"1");
    world.disk("mem:/a/Two").user_write(&p(&["two.txt"]), b"2");
    world.settle(&mut [&mut a]);
    (a, one, two)
}

fn status(core: &EngineCore, folder: &str) -> Option<FolderStatus> {
    core.snapshot()
        .folders
        .into_iter()
        .find(|f| f.id == folder)
        .map(|f| f.status)
}

/// The stored metadata of `folder` with its state set to a stop reason of a newer version.
fn stop_as_newer_version(store: &mut MemStore, folder: &str) -> Vec<u8> {
    let id = FolderId::from_hex(folder).unwrap();
    let stored = store.load_folder(&id).unwrap().unwrap();
    let mut meta: serde_json::Value = serde_json::from_slice(&stored.meta).unwrap();
    meta["state"] = serde_json::json!({ "Stopped": "SomethingNewer" });
    let bytes = serde_json::to_vec(&meta).unwrap();
    store
        .save_folder(
            &id,
            &SaveBatch {
                meta: Some(bytes.clone()),
                ..SaveBatch::default()
            },
        )
        .unwrap();
    bytes
}

fn stored_meta(store: &MemStore, folder: &str) -> Vec<u8> {
    store
        .load_folder(&FolderId::from_hex(folder).unwrap())
        .unwrap()
        .unwrap()
        .meta
}

#[test]
fn a_folder_whose_place_is_gone_shows_as_missing_and_the_other_syncs_on() {
    let world = World::new();
    let keep = kept();
    let (a, one, two) = two_folders(&world, &keep);
    drop(a);
    world.gone.borrow_mut().insert(PathBuf::from("mem:/a/One"));
    let mut a = world.start(1, &keep);
    assert_eq!(
        status(&a, &one),
        Some(FolderStatus::Stopped {
            reason: StopReasonApi::Missing
        })
    );
    assert!(a
        .snapshot()
        .warnings
        .iter()
        .any(|w| matches!(w, Warning::MissingFolder { folder_id, .. } if *folder_id == one)));
    // The other folder syncs: a new file there goes out, and the folder is up to date.
    world
        .disk("mem:/a/Two")
        .user_write(&p(&["more.txt"]), b"more");
    world.settle(&mut [&mut a]);
    assert_eq!(status(&a, &two), Some(FolderStatus::UpToDate));
    assert!(a.get_timeline(&two, 20).unwrap().entries.len() >= 2);
    // Found at its new place, the folder syncs again.
    let moved = world.disk("mem:/a/One");
    world.gone.borrow_mut().clear();
    let id = FolderId::from_hex(&one).unwrap();
    let new_place = Arc::new(MemFs::new(true));
    let marker = hangar_drive_sync::folder::marker_path();
    if let Some((_, dir)) = marker.split_last() {
        assert!(new_place.user_mkdir(dir));
    }
    assert!(new_place.user_write(&marker, id.to_hex().as_bytes()));
    assert!(new_place.user_write(&p(&["one.txt"]), &moved.read_all(&p(&["one.txt"])).unwrap()));
    world
        .disks
        .borrow_mut()
        .insert(PathBuf::from("mem:/b/One"), new_place);
    assert!(a.relocate_folder(&one, "mem:/b/One").unwrap());
    world.settle(&mut [&mut a]);
    assert_eq!(status(&a, &one), Some(FolderStatus::UpToDate));
}

#[test]
fn a_folder_a_newer_version_stopped_takes_no_command_and_keeps_its_state() {
    let world = World::new();
    let mut keep = kept();
    let (a, one, two) = two_folders(&world, &keep);
    drop(a);
    let written = stop_as_newer_version(&mut keep.store, &one);
    let mut a = world.start(1, &keep);
    assert_eq!(
        status(&a, &one),
        Some(FolderStatus::Stopped {
            reason: StopReasonApi::Unknown
        })
    );
    assert!(a.set_folder_paused(&one, true).is_err());
    assert!(a.list_not_synced(&one).is_err());
    world.settle(&mut [&mut a]);
    assert_eq!(stored_meta(&keep.store, &one), written, "nothing rewritten");
    // The other folder works as before.
    a.set_folder_paused(&two, true).unwrap();
    assert_eq!(status(&a, &two), Some(FolderStatus::Paused));
}

#[test]
fn removing_a_device_goes_on_past_a_folder_that_did_not_open() {
    let world = World::new();
    let mut keep = kept();
    let (mut a, one, _two) = two_folders(&world, &keep);
    // B joins the account.
    let mut b = world.start(2, &kept());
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
    assert!(b.tick().into_iter().any(|e| matches!(
        e,
        BackendEvent::PairResult {
            result: PairResult::Joined { .. }
        }
    )));
    world.settle(&mut [&mut a, &mut b]);
    drop(a);
    let original = stored_meta(&keep.store, &one);
    let written = stop_as_newer_version(&mut keep.store, &one);
    let mut a = world.start(1, &keep);
    a.tick();
    let b_id = a
        .list_devices()
        .unwrap()
        .devices
        .into_iter()
        .find(|d| !d.is_this)
        .unwrap()
        .id;
    a.remove_device(&b_id).unwrap();
    assert_eq!(stored_meta(&keep.store, &one), written);
    assert!(a.list_devices().unwrap().devices.iter().all(|d| d.is_this));
    // The folder's barrier is due once it opens again (after the update, say).
    let job = load_job(&keep.store).unwrap().expect("the job");
    let id = FolderId::from_hex(&one).unwrap();
    assert!(job.later.contains(&id));
    drop(a);
    keep.store
        .save_folder(
            &id,
            &SaveBatch {
                meta: Some(original),
                ..SaveBatch::default()
            },
        )
        .unwrap();
    let mut a = world.start(1, &keep);
    let job = load_job(&keep.store).unwrap().expect("the job");
    assert!(
        job.later.is_empty(),
        "the barrier was written at the opening"
    );
    world.settle(&mut [&mut a]);
    assert_eq!(status(&a, &one), Some(FolderStatus::UpToDate));
}

#[test]
fn a_stop_for_a_place_that_did_not_open_is_not_stored() {
    let world = World::new();
    let keep = kept();
    let (a, one, _two) = two_folders(&world, &keep);
    drop(a);
    world.gone.borrow_mut().insert(PathBuf::from("mem:/a/One"));
    let mut a = world.start(1, &keep);
    assert_eq!(
        status(&a, &one),
        Some(FolderStatus::Stopped {
            reason: StopReasonApi::Missing
        })
    );
    // A command that stores the folder stores it as it was before the stop.
    a.set_folder_paused(&one, true).unwrap();
    world.settle(&mut [&mut a]);
    drop(a);
    world.gone.borrow_mut().clear();
    let mut a = world.start(1, &keep);
    world.settle(&mut [&mut a]);
    assert_eq!(status(&a, &one), Some(FolderStatus::UpToDate));
}

#[test]
fn a_stop_after_the_place_was_found_again_is_stored() {
    let world = World::new();
    let keep = kept();
    let (a, one, _two) = two_folders(&world, &keep);
    drop(a);
    world.gone.borrow_mut().insert(PathBuf::from("mem:/a/One"));
    let mut a = world.start(1, &keep);
    world.gone.borrow_mut().clear();
    assert!(a.relocate_folder(&one, "mem:/a/One").unwrap());
    world.settle(&mut [&mut a]);
    assert_eq!(status(&a, &one), Some(FolderStatus::UpToDate));
    // The marker goes away while the app runs: this stop is the folder's own, not the one of
    // the start, so it is stored as it is.
    let marker = hangar_drive_sync::folder::marker_path();
    assert!(world.disk("mem:/a/One").user_delete(&marker));
    world.settle(&mut [&mut a]);
    assert_eq!(
        status(&a, &one),
        Some(FolderStatus::Stopped {
            reason: StopReasonApi::Missing
        })
    );
    let meta: serde_json::Value = serde_json::from_slice(&stored_meta(&keep.store, &one)).unwrap();
    assert_eq!(
        meta["state"],
        serde_json::json!({ "Stopped": "MarkerMissing" })
    );
}

#[test]
fn damaged_metadata_shows_as_unreadable_and_is_kept() {
    let world = World::new();
    let mut keep = kept();
    let (a, one, two) = two_folders(&world, &keep);
    drop(a);
    let id = FolderId::from_hex(&one).unwrap();
    keep.store
        .save_folder(
            &id,
            &SaveBatch {
                meta: Some(b"not json".to_vec()),
                ..SaveBatch::default()
            },
        )
        .unwrap();
    let mut a = world.start(1, &keep);
    assert_eq!(
        status(&a, &one),
        Some(FolderStatus::Stopped {
            reason: StopReasonApi::Unreadable
        })
    );
    assert!(a.set_folder_paused(&one, true).is_err());
    world.settle(&mut [&mut a]);
    assert_eq!(stored_meta(&keep.store, &one), b"not json");
    assert_eq!(status(&a, &two), Some(FolderStatus::UpToDate));
}

/// The server pins the state before a burst of changes in a folder that did not open here. The
/// "suspect" warning still names it, so the person learns of the burst, but it names no device:
/// this device cannot read the folder's history, which is also why the folder's history takes no
/// command. The window lists the folder (stopped), so it must not offer "view the state before
/// the changes" for it; it shows where else to bring the state back instead.
#[test]
fn a_suspect_warning_for_a_folder_that_did_not_open_names_no_device_and_offers_no_history() {
    let world = World::new();
    let mut keep = kept();
    let (a, one, _two) = two_folders(&world, &keep);
    drop(a);
    stop_as_newer_version(&mut keep.store, &one);
    let mut a = world.start(1, &keep);
    let id = FolderId::from_hex(&one).unwrap();
    let head = world.shared.borrow().head(&id).unwrap();
    world.shared.borrow_mut().push_notice(Notice::AnomalyPin {
        folder: id,
        commit: head,
        until_ms: 1_795_651_200_000 + 90 * 24 * 60 * 60 * 1000,
    });
    world.settle(&mut [&mut a]);
    let snapshot = a.snapshot();
    let warning = snapshot
        .warnings
        .iter()
        .find(|w| matches!(w, Warning::Suspect { folder_id, .. } if *folder_id == one))
        .cloned();
    let Some(Warning::Suspect {
        id: warning_id,
        device_id,
        device_name,
        folder_name,
        ..
    }) = warning
    else {
        panic!("no suspect warning for the folder: {:?}", snapshot.warnings);
    };
    assert_eq!(folder_name, "One");
    assert!(device_id.is_empty() && device_name.is_empty());
    // The folder is listed, stopped for a reason a newer version knows.
    assert_eq!(
        status(&a, &one),
        Some(FolderStatus::Stopped {
            reason: StopReasonApi::Unknown
        })
    );
    // Its history is not there on this device.
    assert!(matches!(
        a.get_timeline(&one, 20),
        Err(SyncError::Invalid("unknown folder"))
    ));
    // "That was me" works without the folder.
    a.dismiss_warning(&warning_id).unwrap();
    assert!(!a
        .snapshot()
        .warnings
        .iter()
        .any(|w| matches!(w, Warning::Suspect { .. })));
}
