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
use hangar_drive_protocol::ids::{
    AccountId, Blob, CommitId, DeviceId, FolderId, InviteToken, ItemId,
};
use hangar_drive_protocol::profile::FolderProfile;
use hangar_drive_sync::account::{Account, ProfileHold, NEEDS_NEWER_APP, PROFILE_HELD};
use hangar_drive_sync::api::{
    ActivityEntry, ApiResult, BackendEvent, FolderStatus, PairResult, RestoreOutcome, SetupState,
    StopReasonApi, Warning,
};
use hangar_drive_sync::chunker::DynEntropy;
use hangar_drive_sync::engine::{EngineCore, EnginePorts, EngineSettings};
use hangar_drive_sync::error::SyncError;
use hangar_drive_sync::memory::{
    ManualClock, MemFs, MemKeychain, MemServer, MemStore, SeededRandom, ServerState, SharedKeychain,
};
use hangar_drive_sync::ports::{FileSystem, ServerApi, Store};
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

/// The plaintext of the ring of `NOTES` as a plain ring (version 1, no profile), same keys.
fn plain_ring_plaintext(account: &Account) -> Vec<u8> {
    let encoded = account.ring(&NOTES).unwrap().ring.encode();
    assert_eq!(encoded[0], 2, "a ring with a profile is version 2");
    // Version byte, folder ID, then the profile number this drops.
    let mut plaintext = vec![1u8];
    plaintext.extend_from_slice(&encoded[1..17]);
    plaintext.extend_from_slice(&encoded[19..]);
    plaintext
}

/// Puts the ring of `NOTES` on the server as a plain ring (version 1, no profile), with the same
/// keys: a downgrade of the folder's rules by a device of the account.
fn put_plain_ring(a: &mut Dev) {
    let plaintext = plain_ring_plaintext(&a.account);
    let key = ring_key(NOTES);
    let (version, _) = a.server.state().stored_record(&key).unwrap();
    let data = seal_foreign(&a.account, &mut a.rng, &key, version + 1, &plaintext);
    a.server
        .put_record(
            &key,
            &RecordPut {
                version: version + 1,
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

// ADR 0003, section 6: a ring that names another profile than the one this device saw first
// holds the folder; so does a folder list whose mirror contradicts the ring, on a device that
// never saw the folder before as well. Neither is fixed by itself: syncing by either profile
// could spread what the other keeps local.
#[test]
fn a_changed_profile_holds_the_folder_on_every_device() {
    let (mut a, mut b, _) = world(|_| {});
    assert_eq!(a.account.profile_hold(&NOTES), None);
    assert_eq!(a.account.notes_folder(), Some(NOTES));
    put_plain_ring(&mut a);
    a.refresh();
    b.refresh();
    for d in [&a, &b] {
        assert_eq!(d.account.profile_hold(&NOTES), Some(ProfileHold::Changed));
        assert_eq!(d.account.profile_hold(&PLAIN), None);
        // The ring the device holds stays the one it saw first.
        assert_eq!(d.account.ring(&NOTES).unwrap().ring.profile(), PROFILE);
    }
    // The hold survives a restart.
    let again = Account::load(&a.store, &a.keys).unwrap().unwrap();
    assert_eq!(again.profile_hold(&NOTES), Some(ProfileHold::Changed));
}

/// Puts the ring `a` holds for `NOTES` on the server again as the next version: the ring of the
/// profile seen first comes back after a contradicting one.
fn put_own_ring_again(a: &mut Dev) {
    let plaintext = a.account.ring(&NOTES).unwrap().ring.encode().to_vec();
    let key = ring_key(NOTES);
    let (version, _) = a.server.state().stored_record(&key).unwrap();
    let data = seal_foreign(&a.account, &mut a.rng, &key, version + 1, &plaintext);
    a.server
        .put_record(
            &key,
            &RecordPut {
                version: version + 1,
                data: Blob(data),
            },
        )
        .unwrap();
}

#[test]
fn the_hold_ends_once_a_ring_of_the_profile_seen_first_comes_back() {
    let (mut a, mut b, _) = world(|_| {});
    put_plain_ring(&mut a);
    b.refresh();
    assert_eq!(b.account.profile_hold(&NOTES), Some(ProfileHold::Changed));
    put_own_ring_again(&mut a);
    b.refresh();
    assert_eq!(b.account.profile_hold(&NOTES), None);
    assert_eq!(b.account.folder_profile(&NOTES), FolderProfile::HangarNote1);
}

// An account stored before the profile seen first was kept has the ring of each folder, but no
// note of its profile: the stored ring is the one this device saw first, so it counts as such.
// Otherwise a contradicting ring would be taken as the first one, and the folder held for good
// once the right ring comes back.
#[test]
fn an_account_stored_without_the_profiles_seen_takes_its_stored_rings_as_seen_first() {
    let (mut a, mut b, _) = world(|_| {});
    let stored = b.store.account_value("account").unwrap().unwrap();
    let mut value: serde_json::Value = serde_json::from_slice(&stored).unwrap();
    let removed = value
        .as_object_mut()
        .unwrap()
        .remove("profiles_seen")
        .is_some();
    assert!(removed, "the account stores the profiles seen");
    b.store
        .put_account_value("account", &serde_json::to_vec(&value).unwrap())
        .unwrap();
    b.account = Account::load(&b.store, &b.keys).unwrap().unwrap();
    put_plain_ring(&mut a);
    b.refresh();
    assert_eq!(b.account.profile_hold(&NOTES), Some(ProfileHold::Changed));
    put_own_ring_again(&mut a);
    b.refresh();
    assert_eq!(b.account.profile_hold(&NOTES), None);
}

/// `d`'s account as a restart reads it without the folder list: as if the list never came or
/// did not read. Its rings stay.
fn without_folder_list(d: &mut Dev) {
    let stored = d.store.account_value("account").unwrap().unwrap();
    let mut value: serde_json::Value = serde_json::from_slice(&stored).unwrap();
    let records = value
        .get_mut("records")
        .and_then(serde_json::Value::as_array_mut)
        .unwrap();
    let before = records.len();
    records.retain(|r| r["key"]["kind"] != "folders");
    assert_eq!(records.len(), before - 1, "the list was stored");
    d.store
        .put_account_value("account", &serde_json::to_vec(&value).unwrap())
        .unwrap();
    d.account = Account::load(&d.store, &d.keys).unwrap().unwrap();
    assert!(d.account.folder_list().is_none());
}

// ADR 0003, section 6: without a folder list the notes folder is found among the rings this
// device holds, so the only notes folder is not held as a second one.
#[test]
fn without_a_folder_list_the_only_notes_folder_is_not_held() {
    let (_, mut b, _) = world(|_| {});
    without_folder_list(&mut b);
    assert_eq!(b.account.notes_folder(), Some(NOTES));
    assert_eq!(b.account.profile_hold(&NOTES), None);
    assert_eq!(b.account.profile_hold(&PLAIN), None);
}

#[test]
fn without_a_folder_list_the_larger_of_two_notes_folders_is_held() {
    let second = FolderId::from_bytes([0xf9; 16]);
    let (_, mut b, _) = world(|a| {
        a.account
            .create_folder_with_profile(
                &mut a.server,
                &mut a.store,
                second,
                "N2",
                PROFILE,
                &mut a.rng,
            )
            .unwrap();
    });
    without_folder_list(&mut b);
    assert_eq!(b.account.notes_folder(), Some(NOTES));
    assert_eq!(b.account.profile_hold(&NOTES), None);
    assert_eq!(
        b.account.profile_hold(&second),
        Some(ProfileHold::SecondNotesFolder)
    );
}

/// Marks `d`'s stored account as one whose folder list the join after its recovery replaced by
/// an empty one, and loads it again. The list it holds stays the one it read.
fn mark_folder_list_replaced(d: &mut Dev) {
    let stored = d.store.account_value("account").unwrap().unwrap();
    let mut value: serde_json::Value = serde_json::from_slice(&stored).unwrap();
    value
        .as_object_mut()
        .unwrap()
        .insert("folder_list_replaced".into(), serde_json::Value::Bool(true));
    d.store
        .put_account_value("account", &serde_json::to_vec(&value).unwrap())
        .unwrap();
    d.account = Account::load(&d.store, &d.keys).unwrap().unwrap();
    assert!(d.account.folder_list_unreadable());
    assert!(d.account.folder_list().is_some());
}

// Rings are never removed, so a deleted notes folder keeps its ring on every device. Once the
// folder list reads again, only the list names the candidates: the mark of a list replaced long
// ago must not bring the deleted folder's ring back, where its smaller ID would hold the active
// notes folder as a second one (acceptance review of step 3a).
#[test]
fn a_deleted_notes_folder_never_holds_the_active_one_after_the_list_was_replaced() {
    let active = FolderId::from_bytes([0xf9; 16]);
    let (_, mut b, _) = world(|a| {
        a.account
            .create_folder_with_profile(
                &mut a.server,
                &mut a.store,
                active,
                "N2",
                PROFILE,
                &mut a.rng,
            )
            .unwrap();
        let mut list = a.account.folders();
        list.retain(|f| f.folder != NOTES);
        a.account
            .put_folder_list(&mut a.server, FolderList::new(list).unwrap(), &mut a.rng)
            .unwrap();
    });
    assert!(
        b.account.ring(&NOTES).is_some(),
        "the deleted folder's ring stays"
    );
    assert_eq!(b.account.notes_folder(), Some(active));
    mark_folder_list_replaced(&mut b);
    assert_eq!(b.account.notes_folder(), Some(active));
    assert_eq!(b.account.profile_hold(&active), None);
    // Without a list at all, the rings are all there is, deleted ones included.
    without_folder_list(&mut b);
    assert_eq!(b.account.notes_folder(), Some(NOTES));
}

#[test]
fn a_new_device_holds_a_folder_whose_ring_contradicts_the_list() {
    // The plain ring is on the server before B first reads the folder: B sees profile 0 first,
    // the list still mirrors 1.
    let (_, b, _) = world(put_plain_ring);
    assert_eq!(b.account.ring(&NOTES).unwrap().ring.profile(), 0);
    assert_eq!(profile_of_entry(&b, NOTES), PROFILE);
    assert_eq!(
        b.account.profile_hold(&NOTES),
        Some(ProfileHold::MirrorMismatch)
    );
    assert_eq!(b.account.profile_hold(&PLAIN), None);
    assert!(
        b.account.folders_needing_update().is_empty(),
        "no newer app helps"
    );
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
/// written next to the engine (a newer app for 3, this build again for 2, a plain ring with the
/// same keys for 1).
fn put_ring_beside(world: &World, lost: &Lost, format: u8) {
    let mut s = side(world, lost);
    s.account
        .refresh(
            &mut s.server,
            &mut lost.keys.clone(),
            &mut lost.store.clone(),
        )
        .unwrap();
    let plaintext = match format {
        1 => plain_ring_plaintext(&s.account),
        other => ring_plaintext_with_version(&s.account, other),
    };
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

/// Writes the note `general/<name>`: the notes profile syncs nothing outside its layout.
fn write_note(world: &World, root: &str, name: &str) {
    let disks = world.disks.borrow();
    let fs = &disks[Path::new(root)];
    let dir = vec!["general".to_owned()];
    if fs.read_all(&dir).is_none() && !fs.snapshot().contains_key(&dir) {
        assert!(fs.user_mkdir(&dir));
    }
    assert!(fs.user_write(&["general".to_owned(), name.to_owned()], b"marker"));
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
    write_note(&world, "mem:/a/Notes", "Held.md");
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

// ADR 0003, section 6: a ring that names another profile than the one this device saw first
// stops the folder as a problem of its own, not as a matter of a newer app; nothing goes up in
// it, the other folder syncs, and a ring of the profile seen first ends the stop.
#[test]
fn a_changed_profile_stops_its_folder_as_a_problem() {
    let world = World::new();
    let (mut a, docs) = laptop_with_notes(&world);
    put_ring_beside(&world, &a, 1);
    world.rounds(&mut [&mut a.engine], 3);
    let (notes_head, docs_head) = (head(&world, NOTES), head(&world, docs));
    write_note(&world, "mem:/a/Notes", "Held.md");
    write_file(&world, "mem:/a/Docs", "goes.txt");
    world.rounds(&mut [&mut a.engine], 4);
    assert_eq!(
        status_of(&a.engine, NOTES),
        FolderStatus::Stopped {
            reason: StopReasonApi::ProfileMismatch
        }
    );
    assert_eq!(head(&world, NOTES), notes_head, "nothing went up");
    assert_ne!(head(&world, docs), docs_head, "the other folder syncs");
    assert!(!a
        .engine
        .snapshot()
        .warnings
        .iter()
        .any(|w| matches!(w, Warning::FoldersNeedUpdate { .. })));
    put_ring_beside(&world, &a, 2);
    world.rounds(&mut [&mut a.engine], 4);
    assert!(!matches!(
        status_of(&a.engine, NOTES),
        FolderStatus::Stopped { .. }
    ));
    assert_ne!(head(&world, NOTES), notes_head, "the held note goes up");
}

// ADR 0003, section 6: a profile number this build does not know stops the folder as needing a
// newer app, with the same banner as a ring of a newer format; nothing of it syncs.
#[test]
fn a_folder_of_an_unknown_profile_stops_for_a_newer_app() {
    let world = World::new();
    let mut a = lost_laptop(&world);
    let later = FolderId::from_bytes([0xf5; 16]);
    {
        let mut s = side(&world, &a);
        s.account
            .create_folder_with_profile(
                &mut s.server,
                &mut a.store.clone(),
                later,
                "Later",
                7,
                &mut s.rng,
            )
            .unwrap();
    }
    world.rounds(&mut [&mut a.engine], 2);
    a.engine
        .add_account_folder(&later.to_hex(), "mem:/a/Later")
        .unwrap();
    world.rounds(&mut [&mut a.engine], 2);
    write_file(&world, "mem:/a/Later", "held.txt");
    world.rounds(&mut [&mut a.engine], 4);
    assert_eq!(
        status_of(&a.engine, later),
        FolderStatus::Stopped {
            reason: StopReasonApi::Unknown
        }
    );
    assert_eq!(head(&world, later), None, "nothing went up");
    let warnings = a.engine.snapshot().warnings;
    assert!(
        warnings.iter().any(|w| matches!(
            w,
            Warning::FoldersNeedUpdate { folders, .. } if folders == &vec!["Later".to_owned()]
        )),
        "{warnings:?}"
    );
    assert_eq!(a.engine.notes_folder(), None);
}

// ADR 0003, section 6: one notes folder per account, the one with the smallest folder ID. A
// second one stops with its own reason and syncs nothing; the first one goes on.
#[test]
fn a_second_notes_folder_stops_and_the_first_one_syncs() {
    let world = World::new();
    let (mut a, _) = laptop_with_notes(&world);
    assert_eq!(a.engine.notes_folder(), Some(NOTES));
    let first = FolderId::from_bytes([0x01; 16]);
    {
        let mut s = side(&world, &a);
        s.account
            .create_folder_with_profile(
                &mut s.server,
                &mut a.store.clone(),
                first,
                "Notes 2",
                PROFILE,
                &mut s.rng,
            )
            .unwrap();
    }
    world.rounds(&mut [&mut a.engine], 2);
    a.engine
        .add_account_folder(&first.to_hex(), "mem:/a/Notes2")
        .unwrap();
    world.rounds(&mut [&mut a.engine], 2);
    assert_eq!(a.engine.notes_folder(), Some(first));
    assert_eq!(
        status_of(&a.engine, NOTES),
        FolderStatus::Stopped {
            reason: StopReasonApi::SecondNotesFolder
        }
    );
    assert!(!matches!(
        status_of(&a.engine, first),
        FolderStatus::Stopped { .. }
    ));
    let held = head(&world, NOTES);
    write_note(&world, "mem:/a/Notes", "Held.md");
    write_note(&world, "mem:/a/Notes2", "Goes.md");
    world.rounds(&mut [&mut a.engine], 3);
    assert_eq!(
        head(&world, NOTES),
        held,
        "nothing went up in the held folder"
    );
    assert!(head(&world, first).is_some(), "the notes folder syncs");
    // Not a matter of a newer app.
    assert!(!a
        .engine
        .snapshot()
        .warnings
        .iter()
        .any(|w| matches!(w, Warning::FoldersNeedUpdate { .. })));
}

/// The disk of `root` as it is now.
fn disk_of(world: &World, root: &str) -> BTreeMap<Vec<String>, Option<Vec<u8>>> {
    world.disks.borrow()[Path::new(root)].snapshot()
}

/// `NOTES` synced with `general/Plan.md` in two versions: returns the head that holds the first
/// one, a version a restore would bring back.
fn notes_with_history(world: &World, a: &mut Lost) -> CommitId {
    write_note(world, "mem:/a/Notes", "Plan.md");
    world.rounds(&mut [&mut a.engine], 3);
    let first = head(world, NOTES).expect("first head");
    {
        let disks = world.disks.borrow();
        assert!(disks[Path::new("mem:/a/Notes")]
            .user_write(&["general".to_owned(), "Plan.md".to_owned()], b"marker two"));
    }
    world.rounds(&mut [&mut a.engine], 3);
    assert_ne!(head(world, NOTES), Some(first));
    first
}

/// A person's action that writes is refused on a held folder: the restore fails, the server's
/// head and the disk stay as they are; reading the history still works where `entry` is one.
fn writes_are_refused(world: &World, a: &mut Lost, entry: CommitId, on_timeline: bool) {
    let before = (head(world, NOTES), disk_of(world, "mem:/a/Notes"));
    let outcome = a
        .engine
        .restore_file(&NOTES.to_hex(), &entry.to_hex(), "general/Plan.md")
        .unwrap();
    assert_eq!(outcome, RestoreOutcome::Failed);
    assert!(matches!(
        a.engine
            .reset_folder(&NOTES.to_hex(), &entry.to_hex())
            .unwrap(),
        RestoreOutcome::Failed
    ));
    assert!(matches!(
        a.engine.resolve_incoming_delete(&NOTES.to_hex(), true, 0),
        Err(SyncError::NotSetUp(_))
    ));
    world.rounds(&mut [&mut a.engine], 2);
    assert_eq!(
        (head(world, NOTES), disk_of(world, "mem:/a/Notes")),
        before,
        "nothing written"
    );
    if on_timeline {
        assert!(a
            .engine
            .get_tree_at(&NOTES.to_hex(), &entry.to_hex())
            .is_ok());
    }
}

// A folder held by its profile takes no person's action that writes (a restore, an undo, a
// conflict decision, a rename): it would commit without the folder's rules.
#[test]
fn a_folder_held_for_a_changed_profile_takes_no_restore() {
    let world = World::new();
    let (mut a, _) = laptop_with_notes(&world);
    let entry = notes_with_history(&world, &mut a);
    put_ring_beside(&world, &a, 1);
    world.rounds(&mut [&mut a.engine], 3);
    assert_eq!(
        status_of(&a.engine, NOTES),
        FolderStatus::Stopped {
            reason: StopReasonApi::ProfileMismatch
        }
    );
    writes_are_refused(&world, &mut a, entry, true);
}

#[test]
fn a_second_notes_folder_takes_no_restore() {
    let world = World::new();
    let (mut a, _) = laptop_with_notes(&world);
    let entry = notes_with_history(&world, &mut a);
    {
        let mut s = side(&world, &a);
        s.account
            .create_folder_with_profile(
                &mut s.server,
                &mut a.store.clone(),
                FolderId::from_bytes([0x01; 16]),
                "Notes 0",
                PROFILE,
                &mut s.rng,
            )
            .unwrap();
    }
    world.rounds(&mut [&mut a.engine], 3);
    assert_eq!(
        status_of(&a.engine, NOTES),
        FolderStatus::Stopped {
            reason: StopReasonApi::SecondNotesFolder
        }
    );
    writes_are_refused(&world, &mut a, entry, true);
}

#[test]
fn a_folder_of_an_unknown_profile_takes_no_action_that_writes() {
    let world = World::new();
    let mut a = lost_laptop(&world);
    {
        let mut s = side(&world, &a);
        s.account
            .create_folder_with_profile(
                &mut s.server,
                &mut a.store.clone(),
                NOTES,
                "Notes",
                7,
                &mut s.rng,
            )
            .unwrap();
    }
    world.rounds(&mut [&mut a.engine], 2);
    a.engine
        .add_account_folder(&NOTES.to_hex(), "mem:/a/Notes")
        .unwrap();
    write_note(&world, "mem:/a/Notes", "Plan.md");
    world.rounds(&mut [&mut a.engine], 2);
    assert_eq!(
        status_of(&a.engine, NOTES),
        FolderStatus::Stopped {
            reason: StopReasonApi::Unknown
        }
    );
    // The folder never synced, so there is no entry to restore; any commit ID stands in.
    let entry = CommitId::from_bytes([0x42; 32]);
    writes_are_refused(&world, &mut a, entry, false);
}

/// Every person's action that writes, one by one, on the held folder `NOTES`: each is refused
/// with `reason`, and afterwards the server holds no new commit of the folder and the disk is as
/// it was. `entry` is a commit to restore from, `undo` an undo token taken before the hold.
fn every_write_is_refused(
    world: &World,
    a: &mut Lost,
    entry: CommitId,
    undo: Option<&str>,
    reason: &'static str,
) {
    let hex = NOTES.to_hex();
    let item = ItemId::from_bytes([0x33; 16]).to_hex();
    let group = format!("{hex}:{item}");
    let commits = world.shared.borrow().folder_commits(&NOTES).len();
    let before = (head(world, NOTES), disk_of(world, "mem:/a/Notes"));
    let refused = |what: &str, result: Result<(), SyncError>| match result {
        Err(SyncError::NotSetUp(got)) => assert_eq!(got, reason, "{what}"),
        other => panic!("{what}: {other:?}"),
    };
    let e = a
        .engine
        .restore_file(&hex, &entry.to_hex(), "general/Plan.md");
    assert_eq!(e.unwrap(), RestoreOutcome::Failed, "restore_file");
    let e = a.engine.reset_folder(&hex, &entry.to_hex());
    assert_eq!(e.unwrap(), RestoreOutcome::Failed, "reset_folder");
    let e = a
        .engine
        .restore_trash(&hex, &[format!("{}:{item}", entry.to_hex())]);
    assert_eq!(e.unwrap(), RestoreOutcome::Failed, "restore_trash");
    if let Some(token) = undo {
        refused("undo", a.engine.undo(token));
    }
    refused("pause", a.engine.set_folder_paused(&hex, true));
    refused("resume", a.engine.set_folder_paused(&hex, false));
    refused(
        "restore incoming",
        a.engine.resolve_incoming_delete(&hex, true, 0).map(|_| ()),
    );
    refused(
        "revert suspicious",
        a.engine.resolve_suspicious(&hex, true, 0).map(|_| ()),
    );
    refused("keep both", a.engine.keep_both_conflict(&group));
    refused(
        "keep version",
        a.engine
            .keep_conflict_version(&group, &item, None)
            .map(|_| ()),
    );
    refused(
        "rename",
        a.engine.rename_name_issue(&group, "Name.md").map(|_| ()),
    );
    refused("download again", a.engine.redownload_folder(&hex));
    if let Ok(preview) = a.engine.old_git_preview(&hex) {
        refused("remove old git", a.engine.remove_old_git(&hex, &preview));
    }
    world.rounds(&mut [&mut a.engine], 2);
    assert_eq!(
        world.shared.borrow().folder_commits(&NOTES).len(),
        commits,
        "no new commit"
    );
    assert_eq!(
        (head(world, NOTES), disk_of(world, "mem:/a/Notes")),
        before,
        "nothing written"
    );
}

/// An undo token for `NOTES`: a restore of `entry` before the hold.
fn undo_token(a: &mut Lost, entry: CommitId) -> String {
    match a
        .engine
        .restore_file(&NOTES.to_hex(), &entry.to_hex(), "general/Plan.md")
        .unwrap()
    {
        RestoreOutcome::Done {
            undo_token: Some(token),
            ..
        } => token,
        other => panic!("{other:?}"),
    }
}

#[test]
fn every_write_on_a_folder_held_for_a_changed_profile_is_refused() {
    let world = World::new();
    let (mut a, _) = laptop_with_notes(&world);
    let entry = notes_with_history(&world, &mut a);
    let token = undo_token(&mut a, entry);
    world.rounds(&mut [&mut a.engine], 2);
    put_ring_beside(&world, &a, 1);
    world.rounds(&mut [&mut a.engine], 3);
    every_write_is_refused(&world, &mut a, entry, Some(&token), PROFILE_HELD);
}

#[test]
fn every_write_on_a_second_notes_folder_is_refused() {
    let world = World::new();
    let (mut a, _) = laptop_with_notes(&world);
    let entry = notes_with_history(&world, &mut a);
    let token = undo_token(&mut a, entry);
    world.rounds(&mut [&mut a.engine], 2);
    {
        let mut s = side(&world, &a);
        s.account
            .create_folder_with_profile(
                &mut s.server,
                &mut a.store.clone(),
                FolderId::from_bytes([0x01; 16]),
                "Notes 0",
                PROFILE,
                &mut s.rng,
            )
            .unwrap();
    }
    world.rounds(&mut [&mut a.engine], 3);
    every_write_is_refused(&world, &mut a, entry, Some(&token), PROFILE_HELD);
}

// The hold for a newer app had the same gap: its restore failed only at the commit, and an
// undo, a conflict decision or a pause went through.
#[test]
fn every_write_on_a_folder_held_for_a_newer_app_is_refused() {
    let world = World::new();
    let (mut a, _) = laptop_with_notes(&world);
    let entry = notes_with_history(&world, &mut a);
    let token = undo_token(&mut a, entry);
    world.rounds(&mut [&mut a.engine], 2);
    put_ring_beside(&world, &a, 3);
    world.rounds(&mut [&mut a.engine], 3);
    every_write_is_refused(&world, &mut a, entry, Some(&token), NEEDS_NEWER_APP);
}

// A delete another device made comes back from the activity list only where the folder is
// not held.
#[test]
fn a_remote_delete_is_not_restored_in_a_held_folder() {
    let world = World::new();
    let (mut a, _) = laptop_with_notes(&world);
    write_note(&world, "mem:/a/Notes", "Plan.md");
    world.rounds(&mut [&mut a.engine], 3);
    let mut b = pair_with(&world, &mut a, 2);
    b.add_account_folder(&NOTES.to_hex(), "mem:/b/Notes")
        .unwrap();
    world.rounds(&mut [&mut a.engine, &mut b], 4);
    assert!(world.disks.borrow()[Path::new("mem:/b/Notes")]
        .user_delete(&["general".to_owned(), "Plan.md".to_owned()]));
    world.rounds(&mut [&mut b, &mut a.engine], 6);
    let activity = a
        .engine
        .snapshot()
        .activity
        .into_iter()
        .find_map(|e| match e {
            ActivityEntry::RemoteDeleted { id, .. } => Some(id),
            _ => None,
        })
        .expect("a remote delete");
    put_ring_beside(&world, &a, 1);
    world.rounds(&mut [&mut a.engine], 3);
    let commits = world.shared.borrow().folder_commits(&NOTES).len();
    assert!(matches!(
        a.engine.restore_remote_deleted(&activity),
        Err(SyncError::NotSetUp(PROFILE_HELD))
    ));
    world.rounds(&mut [&mut a.engine], 2);
    assert_eq!(world.shared.borrow().folder_commits(&NOTES).len(), commits);
    assert!(world.disks.borrow()[Path::new("mem:/a/Notes")]
        .read_all(&["general".to_owned(), "Plan.md".to_owned()])
        .is_none());
}

// Removing a device while a folder is held for a newer app: the removal goes through, the held
// folder gets no barrier and its ring is not re-sealed, the other folder's ring is.
#[test]
fn removing_a_device_leaves_a_folder_of_a_newer_app_alone() {
    let world = World::new();
    let (mut a, docs) = laptop_with_notes(&world);
    write_note(&world, "mem:/a/Notes", "First.md");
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

// The engine's service of the local contract's `items/status` (ADR 0003, section 8): the notes
// folder answers `synced` only for the note's hash, a waiting change is `paused` while the person
// paused, an unknown folder is refused, and an engine opened again answers before its first
// round with the key of the keychain.
#[test]
fn the_engine_answers_the_item_status_of_the_notes_folder() {
    use hangar_drive_sync::api::PauseDuration;
    use hangar_drive_sync::item_status::{
        Direction, ItemQuery, ItemState, ItemStatusError, PauseReason,
    };
    use sha2::{Digest, Sha256};

    let ask = |engine: &EngineCore, data: &[u8]| {
        let sha256 = Sha256::digest(data)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let items = [ItemQuery {
            path: "general/Plan.md".into(),
            sha256,
        }];
        let mut out = engine.items_status(&NOTES, &items).unwrap();
        assert_eq!(out.len(), 1);
        out.remove(0).state
    };
    let world = World::new();
    let (mut a, docs) = laptop_with_notes(&world);
    write_note(&world, "mem:/a/Notes", "Plan.md");
    world.rounds(&mut [&mut a.engine], 3);
    assert_eq!(ask(&a.engine, b"marker"), ItemState::Synced);
    assert_eq!(
        ask(&a.engine, b"another version"),
        ItemState::Pending { direction: None }
    );
    assert_eq!(
        a.engine
            .items_status(&FolderId::from_bytes([0x99; 16]), &[])
            .unwrap_err(),
        ItemStatusError::UnknownFolder
    );
    assert!(a.engine.items_status(&docs, &[]).unwrap().is_empty());

    // An engine opened again on the same keychain and index, before any round.
    let again = world.device(1, &a.keys, &a.store);
    assert_eq!(ask(&again, b"marker"), ItemState::Synced);
    drop(again);

    a.engine.pause(PauseDuration::Manual, None).unwrap();
    assert_eq!(ask(&a.engine, b"marker"), ItemState::Synced);
    {
        let disks = world.disks.borrow();
        let fs = &disks[Path::new("mem:/a/Notes")];
        assert!(fs.user_write(
            &["general".to_owned(), "Plan.md".to_owned()],
            b"marker edited"
        ));
    }
    assert_eq!(
        ask(&a.engine, b"marker edited"),
        ItemState::Paused {
            reason: PauseReason::Paused,
            direction: Direction::Up
        }
    );
}
