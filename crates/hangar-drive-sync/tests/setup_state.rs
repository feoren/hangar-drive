//! The setup's states as the snapshot reports them (ux-concept 4.2): `Needed` without an account,
//! `Folder` once a new account came into being through the setup and no folder is there yet,
//! `Done` after the first folder. The window shows the setup's last step for `Folder`, so the
//! state is kept across a restart; a paired device and an account of an earlier version, which
//! never knew the state, are set up.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use hangar_drive_protocol::ids::{base64url, DeviceId};
use hangar_drive_sync::api::{ApiResult, BackendEvent, PairResult, SetupState};
use hangar_drive_sync::engine::{EngineCore, EnginePorts, EngineSettings};
use hangar_drive_sync::memory::{
    ManualClock, MemFs, MemServer, MemStore, SeededRandom, ServerState, SharedKeychain,
};
use hangar_drive_sync::ports::{FileSystem, Store};

type Disks = Rc<RefCell<BTreeMap<PathBuf, Arc<MemFs>>>>;

/// One server and the disks by path.
struct World {
    shared: Rc<RefCell<ServerState>>,
    disks: Disks,
    clock: ManualClock,
}

/// What a device keeps across a restart.
#[derive(Clone, Default)]
struct Kept {
    store: MemStore,
    keychain: SharedKeychain,
}

impl World {
    fn new() -> Self {
        Self {
            shared: MemServer::new_shared(),
            disks: Rc::default(),
            clock: ManualClock::at(1_795_651_200_000),
        }
    }

    fn start(&self, seed: u64, kept: &Kept) -> EngineCore {
        let server = Rc::clone(&self.shared);
        let disks = Rc::clone(&self.disks);
        let ports = EnginePorts {
            store: Box::new(kept.store.clone()),
            keychain: Box::new(kept.keychain.clone()),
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
                Ok(Box::new(MemServer::connect_pinned(&server, device, config.pin)) as Box<_>)
            }),
            roots: Box::new(|path: &Path, _existing: &[PathBuf]| Ok(path.to_path_buf())),
        };
        EngineCore::open(ports, EngineSettings::default()).unwrap()
    }
}

/// A new account on `a` through the setup, up to the confirmed code group.
fn new_account(a: &mut EngineCore) {
    let link = format!("http://localhost:8080/join#{}", base64url(&[9; 16]));
    let ApiResult::Ok(code) = a.begin_account(&link, "Laptop").unwrap() else {
        panic!("begin");
    };
    assert_eq!(a.snapshot().setup, SetupState::Needed, "nothing sent yet");
    let group = code.groups[code.check_group as usize - 1].clone();
    assert!(!a.confirm_recovery_group("0000").unwrap());
    assert_eq!(a.snapshot().setup, SetupState::Needed, "a wrong group");
    assert!(a.confirm_recovery_group(&group).unwrap());
}

#[test]
fn a_new_account_goes_from_needed_to_folder_to_done_across_a_restart() {
    let world = World::new();
    let kept = Kept::default();
    let mut a = world.start(1, &kept);
    assert_eq!(a.snapshot().setup, SetupState::Needed);
    new_account(&mut a);
    assert_eq!(a.snapshot().setup, SetupState::Folder);
    // The app ends in step 3 and starts again: the step is still open.
    drop(a);
    let mut a = world.start(1, &kept);
    assert_eq!(a.snapshot().setup, SetupState::Folder);
    assert!(a.snapshot().account.is_some());
    a.add_folder("mem:/a/Hangar Drive", "Hangar Drive").unwrap();
    assert_eq!(a.snapshot().setup, SetupState::Done);
    // And stays finished after a restart, also once the folder is stopped again.
    drop(a);
    let mut a = world.start(1, &kept);
    assert_eq!(a.snapshot().setup, SetupState::Done);
    let id = a.snapshot().folders[0].id.clone();
    a.stop_folder(&id).unwrap();
    assert_eq!(a.snapshot().setup, SetupState::Done);
    // A reset starts over from the welcome.
    a.reset_device().unwrap();
    assert_eq!(a.snapshot().setup, SetupState::Needed);
}

/// The engine's stored state on `kept`, changed by `change`.
fn edit_stored(
    kept: &mut Kept,
    change: impl FnOnce(&mut serde_json::Map<String, serde_json::Value>),
) {
    let bytes = kept.store.account_value("engine").unwrap().expect("stored");
    let mut value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    change(value.as_object_mut().expect("an object"));
    kept.store
        .put_account_value("engine", &serde_json::to_vec(&value).unwrap())
        .unwrap();
}

// Any first folder ends the step, also an account folder joined ("Hierher holen"), not only the
// folder of `finish_setup`.
#[test]
fn an_account_folder_ends_the_open_step_too() {
    let world = World::new();
    let mut kept = Kept::default();
    let mut a = world.start(1, &kept);
    new_account(&mut a);
    // An account folder this device does not sync, with the step still open: the folder is
    // made and stopped, and the note of the open step put back as it was before.
    let id = a.add_folder("mem:/a/Docs", "Docs").unwrap();
    a.stop_folder(&id).unwrap();
    drop(a);
    edit_stored(&mut kept, |fields| {
        fields.insert("first_folder_pending".into(), serde_json::Value::Bool(true));
    });
    let mut a = world.start(1, &kept);
    assert_eq!(a.snapshot().setup, SetupState::Folder);
    a.add_account_folder(&id, "mem:/a/Docs here").unwrap();
    assert_eq!(a.snapshot().setup, SetupState::Done);
}

// Pairing has steps of its own (choosing the account's folders); a paired device is set up at
// once and never lands in the new account's folder step, also without a folder.
#[test]
fn a_paired_device_is_set_up_without_the_folder_step() {
    let world = World::new();
    let mut a = world.start(1, &Kept::default());
    new_account(&mut a);
    a.add_folder("mem:/a/Docs", "Docs").unwrap();
    let kept_b = Kept::default();
    let mut b = world.start(2, &kept_b);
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
    assert!(b.snapshot().folders.is_empty());
    assert_eq!(b.snapshot().setup, SetupState::Done);
    drop(b);
    assert_eq!(world.start(2, &kept_b).snapshot().setup, SetupState::Done);
}

// A device of an earlier version that made its account and has no folder kept no note of the
// open step: it stays set up instead of landing in the setup again after the update.
#[test]
fn an_account_of_an_earlier_version_without_a_folder_stays_done() {
    let world = World::new();
    let mut kept = Kept::default();
    let mut a = world.start(1, &kept);
    new_account(&mut a);
    assert_eq!(a.snapshot().setup, SetupState::Folder);
    drop(a);
    // The engine's state as an earlier version wrote it: without the new field.
    edit_stored(&mut kept, |fields| {
        assert!(fields.remove("first_folder_pending").is_some());
    });
    let a = world.start(1, &kept);
    assert!(a.snapshot().folders.is_empty());
    assert_eq!(a.snapshot().setup, SetupState::Done);
}
