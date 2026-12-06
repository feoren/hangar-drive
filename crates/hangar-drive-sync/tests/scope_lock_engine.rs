//! The scope lock of a notes folder as the window sees it (ADR 0003, section 7): a scope whose
//! lock another program holds for 10 minutes without a break is named by the warning
//! `scopeLocked` ([`Warning::ScopeLocked`]); the warning goes by itself once the lock is free.
//!
//! One installation syncs the notes folder; a restore of an older version of a note makes the
//! engine write the note on the disk, under the scope lock that a simulated Hangar Note holds.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use hangar_drive_protocol::ids::{CommitId, DeviceId, FolderId};
use hangar_drive_sync::account::Account;
use hangar_drive_sync::api::{ApiResult, RestoreOutcome, SetupState, Warning};
use hangar_drive_sync::engine::{EngineCore, EnginePorts, EngineSettings};
use hangar_drive_sync::memory::{
    ManualClock, MemFs, MemServer, MemStore, SeededRandom, ServerState, SharedKeychain,
};
use hangar_drive_sync::ports::{Clock, FileSystem};
use hangar_drive_sync::scope_lock::PAUSED_AFTER_MS;

const NOTES: FolderId = FolderId::from_bytes([0xf1; 16]);
const ROOT: &str = "mem:/a/Notes";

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
            clock: ManualClock::at(1_795_651_200_000),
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
                Ok(Box::new(MemServer::connect_pinned(&server, device, config.pin)) as Box<_>)
            }),
            roots: Box::new(|path: &Path, _existing: &[PathBuf]| Ok(path.to_path_buf())),
        };
        EngineCore::open(ports, EngineSettings::default()).expect("open")
    }

    fn rounds(&self, engine: &mut EngineCore, n: usize, step_ms: i64) {
        for _ in 0..n {
            self.clock.advance(step_ms);
            engine.tick();
        }
    }

    fn disk(&self) -> Arc<MemFs> {
        Arc::clone(&self.disks.borrow()[Path::new(ROOT)])
    }

    fn head(&self) -> Option<CommitId> {
        self.shared.borrow().head(&NOTES)
    }
}

fn p(names: &[&str]) -> Vec<String> {
    names.iter().map(|s| (*s).to_owned()).collect()
}

/// An installation syncing the notes folder `NOTES`, with two versions of `general/Plan.md`;
/// returns the engine and the commit of the first version.
fn notes_with_history(world: &World) -> (EngineCore, CommitId) {
    let keys = SharedKeychain::default();
    let store = MemStore::new();
    let mut engine = world.device(1, &keys, &store);
    let link = format!(
        "http://localhost:8080/join#{}",
        hangar_drive_protocol::ids::base64url(&[9; 16])
    );
    let ApiResult::Ok(code) = engine.begin_account(&link, "Laptop").expect("begin") else {
        panic!("begin");
    };
    let group = code.groups[code.check_group as usize - 1].clone();
    assert!(engine.confirm_recovery_group(&group).expect("confirm"));
    // The setup ends with a first folder, an ordinary one.
    engine.add_folder("mem:/a/Docs", "Docs").expect("docs");
    world.rounds(&mut engine, 2, 20_000);
    assert_eq!(engine.snapshot().setup, SetupState::Done);
    // The folder of the notes profile, created next to the engine as the notes app would.
    let mut account = Account::load(&store, &keys)
        .expect("load")
        .expect("account");
    let mut server = MemServer::connect(&world.shared, *account.device());
    account
        .create_folder_with_profile(
            &mut server,
            &mut store.clone(),
            NOTES,
            "Notes",
            1,
            &mut SeededRandom::new(77),
        )
        .expect("create");
    world.rounds(&mut engine, 2, 20_000);
    engine
        .add_account_folder(&NOTES.to_hex(), ROOT)
        .expect("add");
    world.rounds(&mut engine, 3, 20_000);
    let fs = world.disk();
    assert!(fs.user_mkdir(&p(&["general"])));
    assert!(fs.user_write(&p(&["general", "Plan.md"]), b"marker one"));
    world.rounds(&mut engine, 3, 20_000);
    let first = world.head().expect("first head");
    assert!(fs.user_write(&p(&["general", "Plan.md"]), b"marker two"));
    world.rounds(&mut engine, 3, 20_000);
    assert_ne!(world.head(), Some(first));
    (engine, first)
}

fn scope_locked(engine: &EngineCore) -> Option<Warning> {
    engine
        .snapshot()
        .warnings
        .into_iter()
        .find(|w| matches!(w, Warning::ScopeLocked { .. }))
}

#[test]
fn a_scope_locked_for_10_minutes_is_named_until_its_lock_is_free() {
    let world = World::new();
    let (mut engine, first) = notes_with_history(&world);
    let fs = world.disk();
    fs.set_scope_busy("general", true);
    let outcome = engine
        .restore_file(&NOTES.to_hex(), &first.to_hex(), "general/Plan.md")
        .expect("restore");
    assert!(
        matches!(outcome, RestoreOutcome::Done { .. }),
        "{outcome:?}"
    );
    let start = world.clock.now_ms();
    world.rounds(&mut engine, 2, 20_000);
    assert_eq!(
        fs.read_all(&p(&["general", "Plan.md"])).as_deref(),
        Some(&b"marker two"[..]),
        "not written while the lock is held"
    );
    assert!(scope_locked(&engine).is_none(), "not before 10 minutes");
    while world.clock.now_ms() < start + PAUSED_AFTER_MS + 120_000 {
        world.rounds(&mut engine, 1, 30_000);
    }
    let Some(Warning::ScopeLocked {
        id,
        folder_id,
        folder_name,
        scopes,
    }) = scope_locked(&engine)
    else {
        panic!("no warning: {:?}", engine.snapshot().warnings);
    };
    assert_eq!(id, format!("scopeLocked-{NOTES}"));
    assert_eq!(folder_id, NOTES.to_hex());
    assert_eq!(folder_name, "Notes");
    assert_eq!(scopes, ["general"]);
    let json = serde_json::to_value(scope_locked(&engine).expect("warning")).expect("json");
    assert_eq!(json["kind"], "scopeLocked");
    assert_eq!(json["scopes"][0], "general");
    // Free again: written, and the warning goes.
    fs.set_scope_busy("general", false);
    // Within the capped retry of a scope lock: at most 2 rounds in at most 70 s.
    world.rounds(&mut engine, 2, 35_000);
    assert_eq!(
        fs.read_all(&p(&["general", "Plan.md"])).as_deref(),
        Some(&b"marker one"[..])
    );
    assert!(scope_locked(&engine).is_none());
}
