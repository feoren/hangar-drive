//! The reminder of the recovery sheet (UX 10.3; ADR 0001, amendment "recovery sheet version 4")
//! through the engine: the device that made the code notes that its sheet is of version 4 (at
//! the setup and at a renewal); a code it made before it noted versions is an old sheet; a
//! device that joined later knows nothing of the sheet and only reminds every six months.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use hangar_drive_protocol::ids::{base64url, DeviceId};
use hangar_drive_sync::api::{
    ApiResult, BackendEvent, PairResult, RecoveryReminder, ReminderReason,
};
use hangar_drive_sync::engine::{EngineCore, EnginePorts, EngineSettings};
use hangar_drive_sync::memory::{
    ManualClock, MemFs, MemServer, MemStore, SeededRandom, ServerState, SharedKeychain,
};
use hangar_drive_sync::ports::{Clock, FileSystem, Store};
use hangar_drive_sync::reminder::{PERIODIC_MS, SETUP_GRACE_MS};

const DAY_MS: i64 = 86_400_000;

struct World {
    shared: Rc<RefCell<ServerState>>,
    clock: ManualClock,
}

impl World {
    fn new() -> Self {
        Self {
            shared: MemServer::new_shared(),
            clock: ManualClock::at(1_795_651_200_000),
        }
    }

    fn device(&self, seed: u64, store: &MemStore, keychain: &SharedKeychain) -> EngineCore {
        let server = Rc::clone(&self.shared);
        let ports = EnginePorts {
            store: Box::new(store.clone()),
            keychain: Box::new(keychain.clone()),
            clock: Box::new(self.clock.clone()),
            entropy: Box::new(SeededRandom::new(seed)),
            fs: Box::new(move |_path: &Path| {
                Ok((Box::new(MemFs::new(true)) as Box<dyn FileSystem>, None))
            }),
            server: Box::new(move |config, identity| {
                let device = identity.map_or(DeviceId::from_bytes([0; 16]), |i| i.device);
                Ok(Box::new(MemServer::connect_pinned(&server, device, config.pin)) as Box<_>)
            }),
            roots: Box::new(|path: &Path, _existing: &[PathBuf]| Ok(path.to_path_buf())),
        };
        EngineCore::open(ports, EngineSettings::default()).unwrap()
    }

    fn later(&self, ms: i64) {
        self.clock.advance(ms);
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

fn renew(a: &mut EngineCore) {
    let code = a.renew_recovery_code().unwrap();
    let group = code.groups[code.check_group as usize - 1].clone();
    assert!(a.confirm_recovery_group(&group).unwrap());
}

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
    assert!(b.tick().into_iter().any(|e| matches!(
        e,
        BackendEvent::PairResult {
            result: PairResult::Joined { .. }
        }
    )));
}

fn quiet() -> RecoveryReminder {
    RecoveryReminder {
        due: false,
        reason: None,
    }
}

fn due(reason: ReminderReason) -> RecoveryReminder {
    RecoveryReminder {
        due: true,
        reason: Some(reason),
    }
}

#[test]
fn a_new_account_has_a_current_sheet_and_is_reminded_every_six_months() {
    let world = World::new();
    let mut a = world.device(1, &MemStore::new(), &SharedKeychain::default());
    assert_eq!(a.recovery_reminder(None), quiet(), "no account");
    set_up(&mut a);
    assert_eq!(a.recovery_reminder(None), quiet());
    world.later(SETUP_GRACE_MS);
    assert_eq!(a.recovery_reminder(None), quiet(), "a version 4 sheet");
    world.later(PERIODIC_MS - SETUP_GRACE_MS);
    assert_eq!(a.recovery_reminder(None), due(ReminderReason::Periodic));
    let yes = world.clock.now_ms();
    assert_eq!(a.recovery_reminder(Some(yes)), quiet());
    world.later(PERIODIC_MS);
    assert_eq!(
        a.recovery_reminder(Some(yes)),
        due(ReminderReason::Periodic)
    );
    // A new code starts the six months again.
    renew(&mut a);
    assert_eq!(a.recovery_reminder(Some(yes)), quiet());
}

#[test]
fn a_code_made_before_the_note_is_an_old_sheet_until_it_is_renewed() {
    let world = World::new();
    let (store, keychain) = (MemStore::new(), SharedKeychain::default());
    let mut a = world.device(1, &store, &keychain);
    set_up(&mut a);
    drop(a);
    // The state an older version left: everything but the note of the sheet version.
    let mut stored = store.clone();
    let bytes = stored
        .account_value("engine")
        .unwrap()
        .expect("engine state");
    let mut value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let removed = value.as_object_mut().unwrap().remove("sheet_v4");
    assert!(removed.is_some_and(|v| !v.is_null()), "the setup noted it");
    stored
        .put_account_value("engine", &serde_json::to_vec(&value).unwrap())
        .unwrap();

    let mut a = world.device(1, &store, &keychain);
    assert_eq!(a.recovery_reminder(None), quiet(), "the first week");
    world.later(SETUP_GRACE_MS);
    assert_eq!(a.recovery_reminder(None), due(ReminderReason::OldSheet));
    let yes = world.clock.now_ms();
    assert_eq!(a.recovery_reminder(Some(yes)), quiet());
    world.later(30 * DAY_MS);
    assert_eq!(
        a.recovery_reminder(Some(yes)),
        due(ReminderReason::OldSheet)
    );
    renew(&mut a);
    assert_eq!(a.recovery_reminder(Some(yes)), quiet(), "a new sheet");
    // The note survives a restart.
    drop(a);
    let a = world.device(1, &store, &keychain);
    assert_eq!(a.recovery_reminder(Some(yes)), quiet());
}

#[test]
fn a_device_that_joined_knows_nothing_of_the_sheet_and_reminds_only_periodically() {
    let world = World::new();
    let (store, keychain) = (MemStore::new(), SharedKeychain::default());
    let mut a = world.device(1, &store, &keychain);
    let mut b = world.device(2, &MemStore::new(), &SharedKeychain::default());
    set_up(&mut a);
    pair(&world, &mut a, &mut b);
    world.later(SETUP_GRACE_MS);
    assert_eq!(b.recovery_reminder(None), quiet(), "never an old sheet");
    world.later(PERIODIC_MS);
    assert_eq!(b.recovery_reminder(None), due(ReminderReason::Periodic));
    // A renews on its own device: B sees the new code in the log.
    renew(&mut a);
    b.tick();
    assert_eq!(b.recovery_reminder(None), quiet());
}

#[test]
fn the_new_code_of_a_recovery_comes_with_a_current_sheet() {
    let world = World::new();
    let mut a = world.device(1, &MemStore::new(), &SharedKeychain::default());
    let link = format!("http://localhost:8080/join#{}", base64url(&[9; 16]));
    let ApiResult::Ok(code) = a.begin_account(&link, "Laptop").unwrap() else {
        panic!("begin");
    };
    let group = code.groups[code.check_group as usize - 1].clone();
    assert!(a.confirm_recovery_group(&group).unwrap());
    let lost = a.device_list().unwrap().devices[0].id.clone();

    let mut c = world.device(3, &MemStore::new(), &SharedKeychain::default());
    assert_eq!(
        c.recover_account(&code.sheet.link, &code.groups.join("-"), "Rescue")
            .unwrap(),
        ApiResult::Ok(())
    );
    assert_eq!(c.recovery_reminder(None), quiet(), "during the recovery");
    c.finish_recovery_cleanup(std::slice::from_ref(&lost))
        .unwrap();
    world.later(SETUP_GRACE_MS);
    assert_eq!(
        c.recovery_reminder(None),
        quiet(),
        "C issued the new code with a version 4 sheet"
    );
}
