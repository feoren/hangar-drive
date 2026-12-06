//! The content MACs of the notes profile and the item status built on them (ADR 0003, section
//! 8), through the whole folder loop: a MAC is made from the plaintext the upload's read and the
//! download's write have in hand, stored once the version is the synced one and the disk still
//! holds it, filled by the background pass for older entries, pruned with the other content
//! rows; ordinary folders make none.
//!
//! Two devices share one notes folder through the in-memory ports, as in `notes_profile.rs`.

use hangar_drive_crypto::devicelog::LogDevice;
use hangar_drive_crypto::identity::DeviceIdentity;
use hangar_drive_protocol::ids::{AccountId, DeviceId, FolderId, InviteToken};
use hangar_drive_sync::account::Account;
use hangar_drive_sync::chunker::DynEntropy;
use hangar_drive_sync::content_mac::{MacKey, KEY_LOCAL_MAC};
use hangar_drive_sync::folder::{Ctx, FolderSettings, FolderSync};
use hangar_drive_sync::item_status::{
    Conditions, Direction, ItemQuery, ItemState, ItemStatusError, MAX_ITEMS,
};
use hangar_drive_sync::memory::{
    FsCall, ManualClock, MemFs, MemKeychain, MemServer, MemStore, SeededRandom,
};
use hangar_drive_sync::ports::{Clock, Store};
use hangar_drive_sync::tree::ContentKey;
use sha2::{Digest, Sha256};

const ACCOUNT: AccountId = AccountId::from_bytes([0xac; 16]);
const NOTES: FolderId = FolderId::from_bytes([0xf1; 16]);
const PLAIN: FolderId = FolderId::from_bytes([0xf2; 16]);

struct Device {
    fs: MemFs,
    store: MemStore,
    keychain: MemKeychain,
    server: MemServer,
    account: Account,
    folder: FolderSync,
    rng: SeededRandom,
}

struct World {
    clock: ManualClock,
    devices: Vec<Device>,
    settings: FolderSettings,
}

fn p(names: &[&str]) -> Vec<String> {
    names.iter().map(|s| (*s).to_owned()).collect()
}

impl World {
    /// Two devices of one account sharing the folder `folder` of profile `profile`.
    fn new(seed: u64, folder: FolderId, profile: u16) -> World {
        let mut rng = SeededRandom::new(seed);
        let clock = ManualClock::at(1_795_651_200_000);
        let server = MemServer::new_shared();
        let settings = FolderSettings {
            hash_threads: 1,
            ..FolderSettings::default()
        };
        let now = clock.now_ms() as u64;
        let ids = [DeviceId::from_bytes([1; 16]), DeviceId::from_bytes([2; 16])];
        let mut first_server = MemServer::connect(&server, ids[0]);
        let mut first_keychain = MemKeychain::default();
        let mut first_store = MemStore::new();
        let mut first_rng = SeededRandom::new(rng.next_u64());
        let mut account = Account::create(
            &mut first_server,
            &mut first_keychain,
            &mut first_store,
            &mut first_rng,
            now,
            InviteToken::from_bytes([9; 16]),
            ACCOUNT,
            ids[0],
            "Dev0",
            None,
        )
        .expect("create account");
        account
            .create_folder_with_profile(
                &mut first_server,
                &mut first_store,
                folder,
                "Notes",
                profile,
                &mut first_rng,
            )
            .expect("create folder");
        let mut second_rng = SeededRandom::new(rng.next_u64());
        let identity = DeviceIdentity::generate(&mut DynEntropy(&mut second_rng)).expect("id");
        let device = LogDevice::of(&identity, &ACCOUNT, ids[1], false);
        account
            .add_device(
                &mut first_server,
                &mut first_store,
                device,
                "Dev1",
                now,
                &mut first_rng,
            )
            .expect("add device");
        let mut second_server = MemServer::connect(&server, ids[1]);
        let mut second_keychain = MemKeychain::default();
        let mut second_store = MemStore::new();
        let second = Account::join(
            &mut second_server,
            &mut second_keychain,
            &mut second_store,
            identity,
            ACCOUNT,
            ids[1],
            "Dev1",
            &[],
        )
        .expect("join");
        let mut devices = Vec::new();
        for (i, (mut account, mut server, mut keychain, mut store, rng)) in [
            (
                account,
                first_server,
                first_keychain,
                first_store,
                first_rng,
            ),
            (
                second,
                second_server,
                second_keychain,
                second_store,
                second_rng,
            ),
        ]
        .into_iter()
        .enumerate()
        {
            account
                .refresh(&mut server, &mut keychain, &mut store)
                .expect("refresh");
            let fs = MemFs::new(i == 0);
            let folder = FolderSync::new(&account, folder, "Notes");
            folder.write_marker(&fs).expect("marker");
            devices.push(Device {
                fs,
                store,
                keychain,
                server,
                account,
                folder,
                rng,
            });
        }
        World {
            clock,
            devices,
            settings,
        }
    }

    fn notes(seed: u64) -> World {
        World::new(seed, NOTES, 1)
    }

    fn with<R>(&mut self, i: usize, f: impl FnOnce(&mut FolderSync, &mut Ctx<'_>) -> R) -> R {
        let settings = self.settings.clone();
        let clock = self.clock.clone();
        let d = &mut self.devices[i];
        d.account
            .refresh(&mut d.server, &mut d.keychain, &mut d.store)
            .expect("refresh");
        let mut cx = Ctx {
            account: &mut d.account,
            server: &mut d.server,
            keychain: &mut d.keychain,
            fs: &d.fs,
            store: &mut d.store,
            clock: &clock,
            entropy: &mut d.rng,
            settings: &settings,
        };
        f(&mut d.folder, &mut cx)
    }

    /// One round; a full scan, or only what the watcher saw.
    fn sync(&mut self, i: usize, full: bool) {
        let events = self.devices[i].fs.take_events();
        if full {
            self.devices[i].folder.request_full_scan();
        } else {
            self.devices[i].folder.note_changes(events);
        }
        self.with(i, |folder, cx| folder.round(cx)).expect("round");
    }

    /// Rounds on both devices until nothing moves.
    fn settle(&mut self) {
        for round in 0..8 {
            self.clock.advance(60_000);
            self.sync(0, round % 2 == 0);
            self.sync(1, round % 2 == 1);
        }
    }

    fn fs(&self, i: usize) -> &MemFs {
        &self.devices[i].fs
    }

    fn folder(&self, i: usize) -> &FolderSync {
        &self.devices[i].folder
    }

    /// The content of the synced note at `path` on device `i`.
    fn synced_content(&self, i: usize, path: &[&str]) -> ContentKey {
        let synced = self.folder(i).synced();
        let id = synced.lookup_exact(&p(path)).expect("synced note");
        synced
            .get(&id)
            .and_then(|n| n.kind.file())
            .expect("file")
            .content
    }

    fn mac(&self, i: usize, path: &[&str]) -> Option<[u8; 32]> {
        let d = &self.devices[i];
        d.store
            .content_mac(d.folder.id(), &self.synced_content(i, path))
            .expect("store")
    }

    /// The state of `path` on device `i` for a caller holding `data`.
    fn status(&self, i: usize, path: &str, data: &[u8]) -> ItemState {
        let d = &self.devices[i];
        let items = [ItemQuery {
            path: path.into(),
            sha256: hex(&Sha256::digest(data)),
        }];
        let mut out = d
            .folder
            .items_status(
                &d.fs,
                &d.store,
                None,
                Conditions {
                    paused: false,
                    online: true,
                },
                self.clock.now_ms(),
                &items,
            )
            .expect("status");
        out.remove(0).state
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn write(fs: &MemFs, path: &[&str], data: &[u8]) {
    assert!(fs.user_write(&p(path), data), "write {path:?}");
}

fn mkdir(fs: &MemFs, path: &[&str]) {
    assert!(fs.user_mkdir(&p(path)), "mkdir {path:?}");
}

const NOTE: &[u8] = b"marker note";

/// Device 0 writes a note and uploads it in one round, then both devices settle: the bytes
/// each device read from its disk after the upload's round and after settling.
fn upload_then_settle(w: &mut World) -> (u64, u64) {
    mkdir(w.fs(0), &["general"]);
    write(w.fs(0), &["general", "Plan.md"], NOTE);
    w.sync(0, true);
    let uploaded = w.fs(0).bytes_read();
    w.settle();
    (uploaded, w.fs(1).bytes_read())
}

/// The upload's read and the download's write each make the MAC of the version they hold,
/// without reading a byte more than an ordinary folder reads; the status is `synced` on both
/// devices for the note's hash, and `pending` for any other.
#[test]
fn upload_and_download_make_the_mac_and_only_the_matching_hash_is_synced() {
    let mut plain = World::new(1, PLAIN, 0);
    let plain_reads = upload_then_settle(&mut plain);
    let mut w = World::notes(1);
    mkdir(w.fs(0), &["general"]);
    write(w.fs(0), &["general", "Plan.md"], NOTE);
    w.sync(0, true);
    assert!(w.mac(0, &["general", "Plan.md"]).is_some());
    assert_eq!(w.fs(0).bytes_read(), plain_reads.0);
    assert_eq!(w.status(0, "general/Plan.md", NOTE), ItemState::Synced);
    assert_eq!(
        w.status(0, "general/Plan.md", b"marker other"),
        ItemState::Pending { direction: None }
    );
    w.settle();
    assert_eq!(
        w.fs(1).read_all(&p(&["general", "Plan.md"])).as_deref(),
        Some(NOTE)
    );
    assert!(w.mac(1, &["general", "Plan.md"]).is_some());
    assert_eq!(w.fs(1).bytes_read(), plain_reads.1);
    assert_eq!(w.status(1, "general/Plan.md", NOTE), ItemState::Synced);
    // The two devices' keys differ, so do their MACs of the same content.
    assert_ne!(
        w.mac(0, &["general", "Plan.md"]),
        w.mac(1, &["general", "Plan.md"])
    );
    for d in &w.devices {
        assert_eq!(
            d.keychain
                .keys()
                .iter()
                .filter(|k| *k == KEY_LOCAL_MAC)
                .count(),
            1
        );
    }
}

/// A note changed on the disk after the round is `pending` `up` at once, before any scan;
/// after the round that uploads it, `synced` with the new hash only.
#[test]
fn a_changed_note_is_pending_up_until_its_version_is_synced() {
    let mut w = World::notes(2);
    mkdir(w.fs(0), &["general"]);
    write(w.fs(0), &["general", "Plan.md"], NOTE);
    w.sync(0, true);
    write(w.fs(0), &["general", "Plan.md"], b"marker edited");
    assert_eq!(
        w.status(0, "general/Plan.md", b"marker edited"),
        ItemState::Pending {
            direction: Some(Direction::Up)
        }
    );
    w.sync(0, false);
    assert_eq!(
        w.status(0, "general/Plan.md", b"marker edited"),
        ItemState::Synced
    );
    assert_eq!(
        w.status(0, "general/Plan.md", NOTE),
        ItemState::Pending { direction: None }
    );
}

/// A download whose file another program changes right after it landed stores no MAC: the
/// disk no longer holds what was written. The note never reads `synced` for the downloaded hash.
#[test]
fn no_mac_when_the_file_changed_after_the_download_wrote_it() {
    let mut w = World::notes(3);
    mkdir(w.fs(0), &["general"]);
    write(w.fs(0), &["general", "Plan.md"], NOTE);
    w.sync(0, true);
    w.clock.advance(60_000);
    // The first call after the download's write changes the note, as an editor saving it.
    let mut written = false;
    w.fs(1)
        .set_call_hook(Some(Box::new(move |fs: &MemFs, call: FsCall| {
            if written {
                fs.user_write(&p(&["general", "Plan.md"]), b"marker changed by an editor");
                fs.set_call_hook(None);
            } else if call == FsCall::Write {
                written = true;
            }
        })));
    w.sync(1, true);
    w.fs(1).set_call_hook(None);
    assert_eq!(
        w.fs(1).read_all(&p(&["general", "Plan.md"])).as_deref(),
        Some(&b"marker changed by an editor"[..])
    );
    assert_eq!(w.mac(1, &["general", "Plan.md"]), None);
    assert_ne!(w.status(1, "general/Plan.md", NOTE), ItemState::Synced);
}

/// Security review N3: a program that changes the downloaded note in place, keeping its size,
/// modification time and file ID, moves only the change stamp; no MAC is stored then either.
#[test]
fn no_mac_when_only_the_change_stamp_moved_after_the_download() {
    let mut w = World::notes(7);
    mkdir(w.fs(0), &["general"]);
    write(w.fs(0), &["general", "Plan.md"], NOTE);
    w.sync(0, true);
    w.clock.advance(60_000);
    const SAME_LENGTH: &[u8] = b"marker NOTE";
    assert_eq!(SAME_LENGTH.len(), NOTE.len());
    let mut written = false;
    w.fs(1)
        .set_call_hook(Some(Box::new(move |fs: &MemFs, call: FsCall| {
            if written {
                fs.overwrite_in_place(&p(&["general", "Plan.md"]), SAME_LENGTH);
                fs.set_call_hook(None);
            } else if call == FsCall::Write {
                written = true;
            }
        })));
    w.sync(1, true);
    w.fs(1).set_call_hook(None);
    assert_eq!(
        w.fs(1).read_all(&p(&["general", "Plan.md"])).as_deref(),
        Some(SAME_LENGTH)
    );
    assert_eq!(w.mac(1, &["general", "Plan.md"]), None);
    assert_ne!(w.status(1, "general/Plan.md", NOTE), ItemState::Synced);
}

/// An ordinary folder makes no MAC and takes no key: it pays nothing for them.
#[test]
fn an_ordinary_folder_makes_no_mac_and_takes_no_key() {
    let mut w = World::new(4, PLAIN, 0);
    mkdir(w.fs(0), &["general"]);
    write(w.fs(0), &["general", "Plan.md"], NOTE);
    w.settle();
    for i in 0..2 {
        assert_eq!(w.mac(i, &["general", "Plan.md"]), None);
        assert!(w.folder(i).mac_key().is_none());
        assert!(!w.devices[i]
            .keychain
            .keys()
            .contains(&KEY_LOCAL_MAC.to_owned()));
    }
}

/// Rows an older index lacks come from the background pass, a few per call, and only for files
/// the disk holds as their synced version.
#[test]
fn the_background_pass_fills_missing_macs_a_few_at_a_time() {
    let mut w = World::notes(5);
    mkdir(w.fs(0), &["general"]);
    let count = 40;
    for n in 0..count {
        write(
            w.fs(0),
            &["general", &format!("{n}.md")],
            format!("marker {n}").as_bytes(),
        );
    }
    w.sync(0, true);
    w.devices[0].store.clear_content_macs().unwrap();
    let missing = |w: &World| {
        (0..count)
            .filter(|n| w.mac(0, &["general", &format!("{n}.md")]).is_none())
            .count()
    };
    assert_eq!(missing(&w), count);
    assert_eq!(
        w.status(0, "general/0.md", b"marker 0"),
        ItemState::Pending { direction: None }
    );
    // A file changed on the disk is not read for its synced version.
    write(w.fs(0), &["general", "1.md"], b"marker changed");
    let now = w.clock.now_ms();
    assert!(w.folder(0).mac_fill_due(now) || w.folder(0).mac_key().is_some());
    w.with(0, |folder, cx| folder.fill_content_macs(cx));
    let after_one = missing(&w);
    assert!(after_one >= count - 32 && after_one < count, "{after_one}");
    assert!(!w.folder(0).mac_fill_due(now));
    assert!(w.folder(0).mac_fill_due(now + 2_000));
    for _ in 0..4 {
        w.with(0, |folder, cx| folder.fill_content_macs(cx));
    }
    assert_eq!(missing(&w), 1);
    assert_eq!(w.mac(0, &["general", "1.md"]), None);
    assert_eq!(w.status(0, "general/0.md", b"marker 0"), ItemState::Synced);
}

/// The MAC of a version no tree references any more goes with the pruning of the other
/// content rows.
#[test]
fn the_mac_of_a_replaced_version_is_pruned() {
    let mut w = World::notes(6);
    mkdir(w.fs(0), &["general"]);
    write(w.fs(0), &["general", "Plan.md"], NOTE);
    w.sync(0, true);
    let old = w.synced_content(0, &["general", "Plan.md"]);
    write(w.fs(0), &["general", "Plan.md"], b"marker edited");
    w.sync(0, false);
    let new = w.synced_content(0, &["general", "Plan.md"]);
    assert_ne!(old, new);
    let folder = *w.folder(0).id();
    assert!(w.devices[0]
        .store
        .content_mac(&folder, &old)
        .unwrap()
        .is_some());
    w.with(0, |folder, cx| folder.prune_cache(cx)).unwrap();
    assert!(w.devices[0]
        .store
        .content_mac(&folder, &old)
        .unwrap()
        .is_none());
    assert!(w.devices[0]
        .store
        .content_mac(&folder, &new)
        .unwrap()
        .is_some());
}

/// The folder's service answers in request order for up to 256 items and refuses one more;
/// no answer holds a hash.
#[test]
fn the_folder_answers_256_items_without_a_hash() {
    let mut w = World::notes(7);
    mkdir(w.fs(0), &["general"]);
    write(w.fs(0), &["general", "Plan.md"], NOTE);
    w.sync(0, true);
    let d = &w.devices[0];
    let sha = hex(&Sha256::digest(NOTE));
    let mut items: Vec<ItemQuery> = (0..MAX_ITEMS)
        .map(|n| ItemQuery {
            path: if n == 7 {
                "general/Plan.md".into()
            } else {
                format!("general/{n}.md")
            },
            sha256: sha.clone(),
        })
        .collect();
    let conditions = Conditions {
        paused: false,
        online: true,
    };
    let now = w.clock.now_ms();
    let out = d
        .folder
        .items_status(&d.fs, &d.store, None, conditions, now, &items)
        .unwrap();
    assert_eq!(out.len(), MAX_ITEMS);
    assert_eq!(out[7].state, ItemState::Synced);
    let mac = d
        .store
        .content_mac(d.folder.id(), &w.synced_content(0, &["general", "Plan.md"]))
        .unwrap()
        .unwrap();
    let printed = format!("{out:?}");
    assert!(!printed.contains(&sha[..16]));
    assert!(!printed.contains(&hex(&mac)[..16]));
    items.push(items[0].clone());
    assert_eq!(
        d.folder
            .items_status(&d.fs, &d.store, None, conditions, now, &items)
            .unwrap_err(),
        ItemStatusError::TooMany
    );
    // A key of the keychain that the index's MACs do not belong to answers nothing `synced`.
    let other = MacKey::from_bytes(&[1; 32]);
    assert!(!other.is_bound(&d.store).unwrap());
}
