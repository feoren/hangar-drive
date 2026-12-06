//! The folder profile in the sync core (ADR 0003, section 6, "Binding"): a folder's profile
//! number lives in its signed key ring and is mirrored in the folder list. It reaches every
//! device, survives the re-seal after a removal and the restore of a deleted folder, and a ring
//! or list in a format this build predates stops only what it must: its own folder, or the join
//! after a recovery, never the other folders and never a folder list replaced by an empty one.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use hangar_drive_crypto::devicelog::LogDevice;
use hangar_drive_crypto::folder_keys::{FolderEntry, FolderList};
use hangar_drive_crypto::identity::DeviceIdentity;
use hangar_drive_crypto::record::RecordCipher;
use hangar_drive_protocol::api::{RecordKey, RecordKind, RecordPut};
use hangar_drive_protocol::ids::{AccountId, Blob, CommitId, DeviceId, FolderId, InviteToken};
use hangar_drive_sync::account::Account;
use hangar_drive_sync::api::{
    ApiResult, BackendEvent, FolderStatus, PairResult, SetupState, StopReasonApi, Warning,
};
use hangar_drive_sync::chunker::DynEntropy;
use hangar_drive_sync::engine::{EngineCore, EnginePorts, EngineSettings};
use hangar_drive_sync::memory::{
    ManualClock, MemFs, MemKeychain, MemServer, MemStore, SeededRandom, ServerState, SharedKeychain,
};
use hangar_drive_sync::ports::{FileSystem, ServerApi};
use hangar_drive_sync::removal::load_job;

const ACCOUNT: AccountId = AccountId::from_bytes([0xac; 16]);
const PLAIN: FolderId = FolderId::from_bytes([0xf0; 16]);
const NOTES: FolderId = FolderId::from_bytes([0xf1; 16]);
/// A profile number as the notes app's folders carry it; the tests only need a non-zero one.
const PROFILE: u16 = 1;

fn ring_key(folder: FolderId) -> RecordKey {
    RecordKey {
        kind: RecordKind::FolderKeys,
        folder: Some(folder),
    }
}

fn folders_key() -> RecordKey {
    RecordKey {
        kind: RecordKind::Folders,
        folder: None,
    }
}

// -- Account level: two devices and an in-memory server ---------------------------------------

struct Dev {
    server: MemServer,
    store: MemStore,
    keys: MemKeychain,
    rng: SeededRandom,
    account: Account,
}

impl Dev {
    fn refresh(&mut self) {
        self.account
            .refresh(&mut self.server, &mut self.keys, &mut self.store)
            .unwrap();
    }
}

/// Device A with a plain folder and a folder of profile `PROFILE`; `before_join` runs on A before
/// B joins (to put a record on the server that B's first read meets). Returns A, B and the log
/// identity of a third device that was added but never joined.
fn world(before_join: impl FnOnce(&mut Dev)) -> (Dev, Dev, DeviceId) {
    let shared = MemServer::new_shared();
    let (ida, idb, idc) = (
        DeviceId::from_bytes([1; 16]),
        DeviceId::from_bytes([2; 16]),
        DeviceId::from_bytes([3; 16]),
    );
    let mut server = MemServer::connect(&shared, ida);
    let (mut store, mut keys, mut rng) = (
        MemStore::new(),
        MemKeychain::default(),
        SeededRandom::new(1),
    );
    let mut account = Account::create(
        &mut server,
        &mut keys,
        &mut store,
        &mut rng,
        0,
        InviteToken::from_bytes([9; 16]),
        ACCOUNT,
        ida,
        "A",
        None,
    )
    .unwrap();
    account
        .create_folder(&mut server, &mut store, PLAIN, "Docs", &mut rng)
        .unwrap();
    account
        .create_folder_with_profile(&mut server, &mut store, NOTES, "Notes", PROFILE, &mut rng)
        .unwrap();
    let mut joiners = Vec::new();
    for (n, id) in [(2u64, idb), (3, idc)] {
        let mut rng = SeededRandom::new(n + 10);
        let identity = DeviceIdentity::generate(&mut DynEntropy(&mut rng)).unwrap();
        account
            .add_device(
                &mut server,
                &mut store,
                LogDevice::of(&identity, &ACCOUNT, id, false),
                &format!("D{n}"),
                0,
                &mut rng,
            )
            .unwrap();
        joiners.push((identity, rng));
    }
    account.refresh(&mut server, &mut keys, &mut store).unwrap();
    let mut a = Dev {
        server,
        store,
        keys,
        rng,
        account,
    };
    before_join(&mut a);

    let (identity, rng) = joiners.remove(0);
    let mut server = MemServer::connect(&shared, idb);
    let (mut store, mut keys) = (MemStore::new(), MemKeychain::default());
    let account = Account::join(
        &mut server,
        &mut keys,
        &mut store,
        identity,
        ACCOUNT,
        idb,
        "D2",
        &[],
    )
    .unwrap();
    let b = Dev {
        server,
        store,
        keys,
        rng,
        account,
    };
    (a, b, idc)
}

/// Seals `plaintext` as `version` of `key` under the current epoch, written by the device of
/// `account`: a record this build cannot read but that is valid for every device of the account.
fn seal_foreign(
    account: &Account,
    rng: &mut SeededRandom,
    key: &RecordKey,
    version: u64,
    plaintext: &[u8],
) -> Vec<u8> {
    let state = account.state();
    let epoch = state.current_epoch().unwrap().epoch;
    let cipher = RecordCipher::for_epoch(state, account.current_secret().unwrap(), epoch).unwrap();
    cipher
        .seal(
            key,
            version,
            account.identity(),
            account.device(),
            &account.log_head().unwrap(),
            plaintext,
            &mut DynEntropy(rng),
        )
        .unwrap()
}

/// The plaintext of the ring of `NOTES` with its version byte set to `version`.
fn ring_plaintext_with_version(account: &Account, version: u8) -> Vec<u8> {
    let ring = account.ring(&NOTES).unwrap().ring.clone();
    let mut plaintext = ring.encode().to_vec();
    plaintext[0] = version;
    plaintext
}

/// Puts the ring of `NOTES` on the server in a format version this build does not know.
fn put_newer_ring(a: &mut Dev) {
    let plaintext = ring_plaintext_with_version(&a.account, 3);
    let key = ring_key(NOTES);
    let data = seal_foreign(&a.account, &mut a.rng, &key, 2, &plaintext);
    a.server
        .put_record(
            &key,
            &RecordPut {
                version: 2,
                data: Blob(data),
            },
        )
        .unwrap();
}

fn profile_of_entry(d: &Dev, folder: FolderId) -> u16 {
    d.account
        .folders()
        .into_iter()
        .find(|f| f.folder == folder)
        .unwrap_or_else(|| panic!("folder {folder:?} is not listed"))
        .profile
}

#[test]
fn a_folder_of_profile_one_reaches_the_other_device_and_a_plain_one_stays_zero() {
    let (a, b, _) = world(|_| {});
    for d in [&a, &b] {
        assert_eq!(d.account.ring(&NOTES).unwrap().ring.profile(), PROFILE);
        assert_eq!(d.account.ring(&PLAIN).unwrap().ring.profile(), 0);
        assert_eq!(profile_of_entry(d, NOTES), PROFILE);
        assert_eq!(profile_of_entry(d, PLAIN), 0);
    }
    // The entry carries the name next to the profile, nothing else changed for it.
    let names: Vec<String> = b.account.folders().into_iter().map(|f| f.name).collect();
    assert_eq!(names.len(), 2);
    assert!(names.contains(&"Notes".to_owned()) && names.contains(&"Docs".to_owned()));
}

#[test]
fn a_device_that_refreshes_later_reads_the_profile_as_well() {
    let (mut a, mut b, _) = world(|_| {});
    // A second folder of another profile, created after B joined, shows up with its number.
    let late = FolderId::from_bytes([0xf2; 16]);
    a.account
        .create_folder_with_profile(&mut a.server, &mut a.store, late, "Late", 7, &mut a.rng)
        .unwrap();
    b.refresh();
    assert_eq!(b.account.ring(&late).unwrap().ring.profile(), 7);
    assert_eq!(profile_of_entry(&b, late), 7);
    // The older folders are untouched by the new list.
    assert_eq!(profile_of_entry(&b, NOTES), PROFILE);
    assert_eq!(profile_of_entry(&b, PLAIN), 0);
}

#[test]
fn the_profile_survives_the_reseal_after_a_device_is_removed() {
    let (mut a, mut b, removed) = world(|_| {});
    let old = a.account.ring(&NOTES).unwrap().ring.clone();
    let old_plain = a.account.ring(&PLAIN).unwrap().ring.clone();
    a.account
        .rotate(&mut a.server, &mut a.keys, &[removed], 0, &mut a.rng)
        .unwrap();
    assert!(a
        .account
        .reseal_after_removal(&mut a.server, &mut a.keys, &mut a.rng)
        .unwrap());

    b.refresh();
    for d in [&a, &b] {
        let ring = &d.account.ring(&NOTES).unwrap().ring;
        assert_eq!(ring.profile(), PROFILE, "the ring keeps its profile");
        assert!(ring.extends(&old), "the new ring extends the old one");
        assert!(ring.newest_generation() > old.newest_generation());
        let plain = &d.account.ring(&PLAIN).unwrap().ring;
        assert_eq!(plain.profile(), 0);
        assert!(plain.extends(&old_plain));
        // The re-sealed list mirrors the same numbers.
        assert_eq!(profile_of_entry(d, NOTES), PROFILE);
        assert_eq!(profile_of_entry(d, PLAIN), 0);
    }
}

// A ring in a format only a newer app reads stops its own folder: the refresh ends without an
// error, the folder is held for a newer app (not "unreadable", which only the join after a
// recovery leaves), and the other folder and the list go on.
#[test]
fn a_ring_of_an_unknown_version_holds_only_its_folder() {
    let (mut a, mut b, _) = world(put_newer_ring);
    for d in [&mut a, &mut b] {
        d.refresh();
        d.refresh();
        assert_eq!(d.account.unreadable_records().count(), 0);
        assert!(d.account.unreadable_folders().is_empty());
        assert!(d.account.needs_newer_app(&NOTES));
        assert!(!d.account.needs_newer_app(&PLAIN));
        let held: Vec<FolderId> = d
            .account
            .folders_needing_update()
            .into_iter()
            .map(|f| f.folder)
            .collect();
        assert_eq!(held, vec![NOTES]);
        // The other folder is readable and writable, and both are still in the list.
        assert_eq!(d.account.ring(&PLAIN).unwrap().ring.profile(), 0);
        assert!(d.account.folder_crypto(&PLAIN, None).is_ok());
        assert_eq!(d.account.folders().len(), 2);
        // Nothing is written to the folder with a generation the newer ring may have replaced.
        assert!(d.account.folder_crypto(&NOTES, None).is_err());
    }
    // A held the ring before the newer app replaced it: it keeps it, but works with it no more.
    assert!(a.account.ring(&NOTES).is_some());
    // B never held a ring of the folder, so it has none to work with.
    assert!(b.account.ring(&NOTES).is_none());
    // The hold survives a restart: the feed already moved past the newer ring, and the old one
    // is stored, so without it the folder would run again with the old generation.
    let again = Account::load(&a.store, &a.keys).unwrap().unwrap();
    assert!(again.needs_newer_app(&NOTES));
    assert!(again.folder_crypto(&NOTES, None).is_err());
}

// The folder opens once the ring is in a format this build reads: the hold ends and the ring is
// there. It was never "unreadable since the recovery", so no barriers of a recovery are due.
#[test]
fn a_ring_held_back_opens_when_it_becomes_readable() {
    let (mut a, mut b, _) = world(|a| {
        // The ring A holds is the readable one; version 2 on the server is the newer format.
        put_newer_ring(a);
    });
    b.refresh();
    assert!(b.account.ring(&NOTES).is_none());
    assert!(b.account.needs_newer_app(&NOTES));
    assert_eq!(b.account.unreadable_records().count(), 0);
    assert!(b.account.unreadable_folders().is_empty());
    // The readable ring again, as the next version of the record.
    let plaintext = ring_plaintext_with_version(&a.account, 2);
    assert_eq!(plaintext[0], 2, "a ring with a profile is version 2");
    let key = ring_key(NOTES);
    let data = seal_foreign(&a.account, &mut a.rng, &key, 3, &plaintext);
    a.server
        .put_record(
            &key,
            &RecordPut {
                version: 3,
                data: Blob(data),
            },
        )
        .unwrap();
    b.refresh();
    assert!(!b.account.needs_newer_app(&NOTES));
    assert!(b.account.folders_needing_update().is_empty());
    assert_eq!(b.account.ring(&NOTES).unwrap().ring.profile(), PROFILE);
    assert!(
        !b.account.take_recovered_rings(),
        "a ring of a newer app is no ring of a recovery"
    );
    assert_eq!(b.account.take_opened_newer_rings(), vec![NOTES]);
    assert!(b.account.take_opened_newer_rings().is_empty());
}

// The re-seal after a removal leaves a held folder out: its ring on the server stays the newer
// app's, the other folder's ring moves on, and the re-seal is not due again for the held one.
#[test]
fn the_reseal_after_a_removal_leaves_a_ring_of_a_newer_app_alone() {
    let (mut a, _, removed) = world(put_newer_ring);
    a.refresh();
    let held = a.server.state().stored_record(&ring_key(NOTES)).unwrap();
    let plain_before = a.account.ring(&PLAIN).unwrap().version;
    a.account
        .rotate(&mut a.server, &mut a.keys, &[removed], 0, &mut a.rng)
        .unwrap();
    assert!(a.account.reseal_due());
    assert!(a
        .account
        .reseal_after_removal(&mut a.server, &mut a.keys, &mut a.rng)
        .unwrap());
    assert_eq!(
        a.server.state().stored_record(&ring_key(NOTES)).unwrap(),
        held,
        "the newer app's ring stays as it wrote it"
    );
    assert!(a.account.ring(&PLAIN).unwrap().version > plain_before);
    assert!(!a.account.reseal_due(), "nothing left to re-seal");
    a.refresh();
    assert!(a.account.needs_newer_app(&NOTES));
}

// -- Engine level: the restore of a deleted folder and the join after a recovery --------------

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

    /// An installation; the same keychain and store make the same installation after a restart.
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
        EngineCore::open(ports, EngineSettings::default()).unwrap()
    }

    fn fresh(&self, seed: u64) -> (EngineCore, SharedKeychain, MemStore) {
        let keys = SharedKeychain::default();
        let store = MemStore::new();
        (self.device(seed, &keys, &store), keys, store)
    }

    fn rounds(&self, devices: &mut [&mut EngineCore], n: usize) -> Vec<BackendEvent> {
        let mut events = Vec::new();
        for _ in 0..n {
            self.clock.advance(20_000);
            for d in devices.iter_mut() {
                events.extend(d.tick());
            }
        }
        events
    }

    fn stored(&self, key: &RecordKey) -> (u64, Vec<u8>) {
        self.shared.borrow().stored_record(key).unwrap()
    }
}

struct Lost {
    engine: EngineCore,
    keys: SharedKeychain,
    store: MemStore,
    code: hangar_drive_sync::api::RecoveryCodeView,
    device: String,
}

/// An account on a new installation with the folder "Docs".
fn lost_laptop(world: &World) -> Lost {
    let (mut engine, keys, store) = world.fresh(1);
    let link = format!(
        "http://localhost:8080/join#{}",
        hangar_drive_protocol::ids::base64url(&[9; 16])
    );
    let ApiResult::Ok(code) = engine.begin_account(&link, "Laptop").unwrap() else {
        panic!("begin");
    };
    let group = code.groups[code.check_group as usize - 1].clone();
    assert!(engine.confirm_recovery_group(&group).unwrap());
    engine.add_folder("mem:/a/Docs", "Docs").unwrap();
    world.rounds(&mut [&mut engine], 2);
    assert_eq!(engine.snapshot().setup, SetupState::Done);
    let device = engine.list_devices().unwrap().devices[0].id.clone();
    Lost {
        engine,
        keys,
        store,
        code,
        device,
    }
}

/// The account of the installation as another handle on its stored state: what a device of a
/// newer app would do next to the engine (creating a folder with a profile, which the engine
/// has no command for yet, or writing a record in a format this build does not read).
struct Side {
    account: Account,
    server: MemServer,
    rng: SeededRandom,
}

fn side(world: &World, lost: &Lost) -> Side {
    let account = Account::load(&lost.store, &lost.keys).unwrap().unwrap();
    let server = MemServer::connect(&world.shared, *account.device());
    Side {
        account,
        server,
        rng: SeededRandom::new(77),
    }
}

/// Creates the folder `NOTES` of profile `PROFILE` next to the engine.
fn add_profile_folder(world: &World, lost: &Lost) {
    let mut s = side(world, lost);
    s.account
        .create_folder_with_profile(
            &mut s.server,
            &mut lost.store.clone(),
            NOTES,
            "Notes",
            PROFILE,
            &mut s.rng,
        )
        .unwrap();
}

/// The folder list as a fresh read of the server shows it.
fn listed(world: &World, lost: &Lost) -> Vec<FolderEntry> {
    let mut s = side(world, lost);
    s.account
        .refresh(
            &mut s.server,
            &mut lost.keys.clone(),
            &mut lost.store.clone(),
        )
        .unwrap();
    s.account.folders()
}

/// Puts the ring of `NOTES` on the server as the next version, in format version `format`,
/// written next to the engine (a newer app for 3, this build again for 2).
fn put_ring_beside(world: &World, lost: &Lost, format: u8) {
    let mut s = side(world, lost);
    s.account
        .refresh(
            &mut s.server,
            &mut lost.keys.clone(),
            &mut lost.store.clone(),
        )
        .unwrap();
    let plaintext = ring_plaintext_with_version(&s.account, format);
    let (version, _) = world.stored(&ring_key(NOTES));
    let key = ring_key(NOTES);
    let data = seal_foreign(&s.account, &mut s.rng, &key, version + 1, &plaintext);
    s.server
        .put_record(
            &key,
            &RecordPut {
                version: version + 1,
                data: Blob(data),
            },
        )
        .unwrap();
}

/// Pairs a new installation with `a`; returns it after a few rounds of both.
fn pair_with(world: &World, a: &mut Lost, seed: u64) -> EngineCore {
    let (mut b, _, _) = world.fresh(seed);
    world.rounds(&mut [&mut a.engine], 2);
    let offer = a.engine.create_pairing_offer().unwrap();
    assert!(matches!(
        b.start_pairing(&offer.link, "Desktop").unwrap(),
        ApiResult::Ok(_)
    ));
    let request = a
        .engine
        .tick()
        .into_iter()
        .find_map(|e| match e {
            BackendEvent::PairRequest { request } => Some(request),
            _ => None,
        })
        .expect("pair request");
    a.engine
        .answer_pair_request(&request.offer_id, true)
        .unwrap();
    world.clock.advance(1_000);
    assert!(b.tick().into_iter().any(|e| matches!(
        e,
        BackendEvent::PairResult {
            result: PairResult::Joined { .. }
        }
    )));
    world.rounds(&mut [&mut a.engine, &mut b], 3);
    b
}

/// The lost laptop syncing `NOTES` (profile `PROFILE`) next to "Docs"; returns the ID of "Docs".
fn laptop_with_notes(world: &World) -> (Lost, FolderId) {
    let mut lost = lost_laptop(world);
    add_profile_folder(world, &lost);
    world.rounds(&mut [&mut lost.engine], 2);
    lost.engine
        .add_account_folder(&NOTES.to_hex(), "mem:/a/Notes")
        .unwrap();
    world.rounds(&mut [&mut lost.engine], 3);
    let docs = listed(world, &lost)
        .into_iter()
        .find(|f| f.folder != NOTES)
        .unwrap()
        .folder;
    (lost, docs)
}

fn status_of(engine: &EngineCore, folder: FolderId) -> FolderStatus {
    engine
        .snapshot()
        .folders
        .into_iter()
        .find(|f| f.id == folder.to_hex())
        .unwrap_or_else(|| panic!("folder {folder:?} is not synced here"))
        .status
}

fn write_file(world: &World, root: &str, name: &str) {
    let disks = world.disks.borrow();
    assert!(disks[Path::new(root)].user_write(&[name.to_owned()], b"marker"));
}

fn head(world: &World, folder: FolderId) -> Option<CommitId> {
    world.shared.borrow().head(&folder)
}

// A device that held the ring before a newer app replaced it stops that folder with "until the
// app is updated", says so in its own banner (not the recovery's), and syncs the other folder.
// Once the ring is readable again, the folder runs again.
#[test]
fn a_ring_of_a_newer_app_stops_its_folder_on_a_device_that_held_it() {
    let world = World::new();
    let (mut a, docs) = laptop_with_notes(&world);
    assert!(!matches!(
        status_of(&a.engine, NOTES),
        FolderStatus::Stopped { .. }
    ));
    put_ring_beside(&world, &a, 3);
    world.rounds(&mut [&mut a.engine], 3);

    let (notes_head, docs_head) = (head(&world, NOTES), head(&world, docs));
    write_file(&world, "mem:/a/Notes", "held.txt");
    write_file(&world, "mem:/a/Docs", "goes.txt");
    world.rounds(&mut [&mut a.engine], 4);
    assert_eq!(
        status_of(&a.engine, NOTES),
        FolderStatus::Stopped {
            reason: StopReasonApi::Unknown
        }
    );
    assert!(!matches!(
        status_of(&a.engine, docs),
        FolderStatus::Stopped { .. }
    ));
    assert_eq!(
        head(&world, NOTES),
        notes_head,
        "nothing went up in the held folder"
    );
    assert_ne!(head(&world, docs), docs_head, "the other folder syncs");

    let warnings = a.engine.snapshot().warnings;
    assert!(
        warnings.iter().any(|w| matches!(
            w,
            Warning::FoldersNeedUpdate { id, folders }
                if id == "foldersNeedUpdate" && folders == &vec!["Notes".to_owned()]
        )),
        "{warnings:?}"
    );
    assert!(
        !warnings
            .iter()
            .any(|w| matches!(w, Warning::FoldersUnreadable { .. })),
        "no recovery banner on a device that was never recovered: {warnings:?}"
    );

    // The app reads the ring again: the folder runs, and the waiting file goes up.
    put_ring_beside(&world, &a, 2);
    world.rounds(&mut [&mut a.engine], 4);
    assert!(!matches!(
        status_of(&a.engine, NOTES),
        FolderStatus::Stopped { .. }
    ));
    assert_ne!(head(&world, NOTES), notes_head);
    assert!(!a
        .engine
        .snapshot()
        .warnings
        .iter()
        .any(|w| matches!(w, Warning::FoldersNeedUpdate { .. })));
}

// Removing a device while a folder is held for a newer app: the removal goes through, the held
// folder gets no barrier and its ring is not re-sealed, the other folder's ring is.
#[test]
fn removing_a_device_leaves_a_folder_of_a_newer_app_alone() {
    let world = World::new();
    let (mut a, docs) = laptop_with_notes(&world);
    write_file(&world, "mem:/a/Notes", "first.txt");
    world.rounds(&mut [&mut a.engine], 3);
    assert!(head(&world, NOTES).is_some());
    let mut b = pair_with(&world, &mut a, 2);
    put_ring_beside(&world, &a, 3);
    world.rounds(&mut [&mut a.engine, &mut b], 3);
    let held = world.stored(&ring_key(NOTES));
    let docs_ring = world.stored(&ring_key(docs));
    let notes_head = head(&world, NOTES);
    let other = a
        .engine
        .list_devices()
        .unwrap()
        .devices
        .into_iter()
        .find(|d| !d.is_this && d.name == "Desktop")
        .expect("the paired device")
        .id;

    assert!(a.engine.remove_device(&other).is_ok());
    world.rounds(&mut [&mut a.engine], 3);
    let later = || {
        load_job(&a.store)
            .unwrap()
            .map(|job| job.later.contains(&NOTES))
    };
    assert_eq!(later(), Some(true), "the barrier waits for the ring");
    assert_eq!(
        world.stored(&ring_key(NOTES)),
        held,
        "the newer app's ring is never overwritten"
    );
    assert_eq!(
        head(&world, NOTES),
        notes_head,
        "no barrier in the held folder"
    );
    assert!(
        world.stored(&ring_key(docs)).0 > docs_ring.0,
        "the other folder's ring is re-sealed"
    );
    assert_eq!(
        status_of(&a.engine, NOTES),
        FolderStatus::Stopped {
            reason: StopReasonApi::Unknown
        }
    );
    assert!(!matches!(
        status_of(&a.engine, docs),
        FolderStatus::Stopped { .. }
    ));

    // Once the ring reads again, the barrier left for the folder is written and it runs.
    put_ring_beside(&world, &a, 2);
    world.rounds(&mut [&mut a.engine], 3);
    assert!(!matches!(
        status_of(&a.engine, NOTES),
        FolderStatus::Stopped { .. }
    ));
    assert_ne!(head(&world, NOTES), notes_head, "the barrier follows");
    assert_eq!(later(), Some(false));
}

#[test]
fn restoring_a_deleted_folder_mirrors_the_profile_of_its_ring() {
    let world = World::new();
    let mut lost = lost_laptop(&world);
    add_profile_folder(&world, &lost);
    world.rounds(&mut [&mut lost.engine], 3);
    let id = NOTES.to_hex();
    let before = listed(&world, &lost);
    assert_eq!(before.len(), 2);
    assert_eq!(
        before.iter().find(|f| f.folder == NOTES).unwrap().profile,
        PROFILE
    );

    lost.engine.delete_folder_everywhere(&id).unwrap();
    world.rounds(&mut [&mut lost.engine], 2);
    assert_eq!(lost.engine.snapshot().deleted_folders.len(), 1);
    assert!(listed(&world, &lost).iter().all(|f| f.folder != NOTES));

    lost.engine.restore_deleted_folder(&id).unwrap();
    let after = listed(&world, &lost);
    let notes = after
        .iter()
        .find(|f| f.folder == NOTES)
        .expect("listed again");
    assert_eq!(
        notes.profile, PROFILE,
        "restored as a plain folder: {after:?}"
    );
    assert_eq!(notes.name, "Notes");
    let docs = after.iter().find(|f| f.folder != NOTES).unwrap();
    assert_eq!(docs.profile, 0);
    // The ring on the server was not touched by the restore.
    let ring = Account::load(&lost.store, &lost.keys).unwrap().unwrap();
    assert_eq!(ring.ring(&NOTES).unwrap().ring.profile(), PROFILE);
}

#[test]
fn restoring_a_plain_folder_still_lists_it_with_profile_zero() {
    let world = World::new();
    let mut lost = lost_laptop(&world);
    let docs = listed(&world, &lost)[0].folder.to_hex();
    lost.engine.delete_folder_everywhere(&docs).unwrap();
    world.rounds(&mut [&mut lost.engine], 2);
    lost.engine.restore_deleted_folder(&docs).unwrap();
    let after = listed(&world, &lost);
    assert_eq!(after.len(), 1);
    assert_eq!(after[0].profile, 0);
}

// Without a readable ring there is nothing to mirror: the restore fails and writes no list, so a
// notes folder never reappears as a plain one.
#[test]
fn restoring_without_a_readable_ring_fails_and_writes_no_list() {
    let world = World::new();
    let mut a = lost_laptop(&world);
    add_profile_folder(&world, &a);
    // A newer app replaced the ring by one of a format this build does not read.
    put_ring_beside(&world, &a, 3);
    // B joins now: it lists the folder but cannot open its ring.
    let mut b = pair_with(&world, &mut a, 2);

    let id = NOTES.to_hex();
    a.engine.delete_folder_everywhere(&id).unwrap();
    world.rounds(&mut [&mut a.engine, &mut b], 3);
    assert_eq!(
        b.snapshot().deleted_folders.len(),
        1,
        "B notes the deletion"
    );
    let list_before = world.stored(&folders_key());
    assert!(world.shared.borrow().retired(&NOTES));

    assert!(b.restore_deleted_folder(&id).is_err());
    assert_eq!(world.stored(&folders_key()), list_before, "no list written");
    assert!(
        world.shared.borrow().retired(&NOTES),
        "the folder is still deleted on the server"
    );
    // The folder stays in the deleted ones, so the person can try again once the ring opens.
    assert_eq!(b.snapshot().deleted_folders.len(), 1);
}

/// A lost laptop whose folder list was last written by a device of a newer app: version byte 3,
/// valid and signed, but a format this build cannot read. `Side` is that device (here the laptop
/// itself); returns the list as the server holds it.
fn lost_laptop_with_newer_list(world: &World) -> (Lost, (u64, Vec<u8>)) {
    let lost = lost_laptop(world);
    let mut s = side(world, &lost);
    let mut entries = s.account.folders();
    entries[0].profile = PROFILE;
    let mut plaintext = FolderList::new(entries).unwrap().encode().unwrap();
    assert_eq!(plaintext[0], 2, "a list with a profile is version 2");
    plaintext[0] = 3;
    let (version, _) = world.stored(&folders_key());
    let key = folders_key();
    let data = seal_foreign(&s.account, &mut s.rng, &key, version + 1, &plaintext);
    s.server
        .put_record(
            &key,
            &RecordPut {
                version: version + 1,
                data: Blob(data.clone()),
            },
        )
        .unwrap();
    let held = world.stored(&folders_key());
    assert_eq!(held, (version + 1, data));
    (lost, held)
}

// A folder list of a newer format is not "unreadable" for the join after a recovery: the join
// stops with an error, and the list stays as the newer app wrote it. Here the person removes no
// device, so the writer of the list stays valid and the list fails on its format alone.
#[test]
fn a_recovery_stops_at_a_folder_list_of_a_newer_format() {
    let world = World::new();
    let (lost, held) = lost_laptop_with_newer_list(&world);
    let (mut c, _, _) = world.fresh(12);
    let recovered = c
        .recover_account(&lost.code.sheet.link, &lost.code.groups.join("-"), "Neu")
        .unwrap();
    assert_eq!(recovered, ApiResult::Ok(()));
    let cleaned = c.finish_recovery_cleanup(&[]);
    assert!(
        cleaned.is_err(),
        "the join must stop at a list it cannot read"
    );
    world.rounds(&mut [&mut c], 3);
    assert_eq!(
        world.stored(&folders_key()),
        held,
        "the list stays as it was"
    );
}

// The same list, but the recovery removes the device that wrote it (the usual case: the lost
// laptop).
#[test]
fn a_recovery_removing_the_writer_replaces_its_list_whatever_the_format() {
    // A record whose writer the recovery removed fails on its sender before its format is
    // read, so a lone device replaces a newer list as it replaces any list of a removed writer
    // (`replace_unreadable`) and says so. Old builds are kept away from a newer format by the
    // operator's minimum app version.
    let world = World::new();
    let (lost, held) = lost_laptop_with_newer_list(&world);
    let (mut c, _, _) = world.fresh(12);
    assert_eq!(
        c.recover_account(&lost.code.sheet.link, &lost.code.groups.join("-"), "Neu")
            .unwrap(),
        ApiResult::Ok(())
    );
    let cleaned = c.finish_recovery_cleanup(std::slice::from_ref(&lost.device));
    assert!(cleaned.is_ok(), "{cleaned:?}");
    world.rounds(&mut [&mut c], 3);
    let now = world.stored(&folders_key());
    assert!(now.0 > held.0, "the lone device writes the list anew");
    assert_ne!(now.1, held.1);
    let warnings = c.snapshot().warnings;
    assert!(
        warnings.iter().any(|w| matches!(
            w,
            Warning::FoldersUnreadable {
                folder_list: true,
                ..
            }
        )),
        "the window says the list was started empty: {warnings:?}"
    );
    // The new list is empty: no folder of the lost list is guessed back (the account's folders
    // are the ones synced here and the ones offered to sync).
    let snapshot = c.snapshot();
    assert!(snapshot.account.is_some());
    assert!(snapshot.folders.is_empty() && snapshot.remote_folders.is_empty());
}
