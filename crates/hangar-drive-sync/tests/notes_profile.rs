//! The notes profile `hangar-note-1` in the sync core (ADR 0003, section 6): only the layout of
//! the notes folder syncs, in both directions. Everything off its list stays where it is, never
//! scanned, uploaded, written or deleted; what is beyond a limit stays local as well, and is
//! named as too large for notes. Ordinary folders are untouched by all of it.
//!
//! Two devices share one notes folder through the in-memory ports. Device 0 behaves like
//! Windows (case-insensitive), device 1 like Linux; device 1 also stands in for a compromised
//! or older device that publishes whatever tree it likes.

use std::cell::RefCell;
use std::rc::Rc;

use hangar_drive_crypto::devicelog::LogDevice;
use hangar_drive_crypto::identity::DeviceIdentity;
use hangar_drive_protocol::ids::{AccountId, DeviceId, FolderId, InviteToken, ItemId};
use hangar_drive_protocol::object::CHUNK_SIZE;
use hangar_drive_protocol::profile::{
    is_note_name, FolderProfile, MAX_NOTE_BYTES, MAX_NOTE_NAME_BYTES, MAX_SCOPE_NOTES,
};
use hangar_drive_sync::account::Account;
use hangar_drive_sync::chunker::DynEntropy;
use hangar_drive_sync::folder::{Ctx, FolderSettings, FolderSync};
use hangar_drive_sync::memory::{
    ManualClock, MemFs, MemKeychain, MemServer, MemStore, SeededRandom, ServerState,
};
use hangar_drive_sync::ports::{ChunkList, Clock, Store};
use hangar_drive_sync::tree::{ContentKey, FileVersion, Node, NodeKind, Tree, ROOT};

const ACCOUNT: AccountId = AccountId::from_bytes([0xac; 16]);
const NOTES: FolderId = FolderId::from_bytes([0xf1; 16]);
const PLAIN: FolderId = FolderId::from_bytes([0xf2; 16]);
/// A project scope: 32 lower-case hex digits.
const SCOPE: &str = "0123456789abcdef0123456789abcdef";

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
    server: Rc<RefCell<ServerState>>,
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
            server,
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

    /// Rounds on both devices, past the delete delay, until nothing moves.
    fn settle(&mut self) {
        for round in 0..8 {
            self.clock.advance(60_000);
            self.sync(0, round % 2 == 0);
            self.sync(1, round % 2 == 1);
        }
    }

    /// Full rounds on device `i` alone.
    fn settle_one(&mut self, i: usize) {
        for _ in 0..3 {
            self.clock.advance(60_000);
            self.sync(i, true);
        }
    }

    fn fs(&self, i: usize) -> &MemFs {
        &self.devices[i].fs
    }

    fn folder(&self, i: usize) -> &FolderSync {
        &self.devices[i].folder
    }

    /// The paths of the server's tree as device `i` last pulled it.
    fn server_paths(&self, i: usize) -> Vec<String> {
        paths(self.folder(i).remote())
    }

    /// Publishes `tree` as device `i`, as a device without the profile's rules would.
    fn publish(&mut self, i: usize, tree: Tree) {
        self.with(i, |folder, cx| folder.publish_tree(cx, tree))
            .expect("publish");
    }
}

/// Every path of `tree`, joined with `/`, sorted.
fn paths(tree: &Tree) -> Vec<String> {
    let mut out: Vec<String> = tree
        .iter()
        .filter_map(|(id, _)| tree.path(id).map(|p| p.join("/")))
        .collect();
    out.sort();
    out
}

/// Every path on a disk, joined with `/`, without the folder's own `.hangar-drive`.
fn disk_paths(fs: &MemFs) -> Vec<String> {
    fs.snapshot()
        .into_keys()
        .filter(|path| path.first().map(String::as_str) != Some(".hangar-drive"))
        .map(|path| path.join("/"))
        .collect()
}

fn write(fs: &MemFs, path: &[&str], data: &[u8]) {
    assert!(fs.user_write(&p(path), data), "write {path:?}");
}

fn mkdir(fs: &MemFs, path: &[&str]) {
    assert!(fs.user_mkdir(&p(path)), "mkdir {path:?}");
}

/// The layout of a notes folder, with everything Hangar and Hangar Note leave next to it.
fn write_layout(fs: &MemFs) {
    mkdir(fs, &["general"]);
    write(fs, &["general", "folder.json"], b"{\"marker\":\"index\"}");
    write(fs, &["general", "Plan.md"], b"marker plan");
    mkdir(fs, &["general", ".trash"]);
    write(
        fs,
        &["general", ".trash", "trash.json"],
        b"{\"marker\":\"trash\"}",
    );
    write(fs, &["general", ".trash", "1-Old.md"], b"marker old");
    mkdir(fs, &[SCOPE]);
    write(fs, &[SCOPE, "folder.json"], b"{\"marker\":\"scope\"}");
    write(fs, &[SCOPE, "Idea.md"], b"marker idea");
    // Locks as a file and as a directory, the writer lock, temporary files, set-aside broken
    // indexes, the old handover file.
    write(fs, &["general", ".lock"], b"lock");
    mkdir(fs, &[SCOPE, ".lock"]);
    write(fs, &[SCOPE, ".lock", "owner"], b"lock owner");
    write(fs, &[".writer.lock"], b"writer");
    write(fs, &["general", ".Plan.md.4242.0.tmp"], b"marker tmp");
    write(fs, &["general", "Plan.md.tmp"], b"marker tmp");
    write(
        fs,
        &["general", "folder.json.broken-1764240000000"],
        b"marker broken",
    );
    write(fs, &[".handover.json"], b"marker handover");
    // A directory that is no scope, and a stray file at the root.
    mkdir(fs, &["allgemein"]);
    write(fs, &["allgemein", "Kept.md"], b"marker kept");
    write(fs, &["readme.txt"], b"marker readme");
}

/// The entries of [`write_layout`] that are part of the notes folder.
fn layout_on_list() -> Vec<String> {
    let mut out: Vec<String> = [
        "general",
        "general/folder.json",
        "general/Plan.md",
        "general/.trash",
        "general/.trash/trash.json",
        "general/.trash/1-Old.md",
        SCOPE,
        &format!("{SCOPE}/folder.json"),
        &format!("{SCOPE}/Idea.md"),
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .collect();
    out.sort();
    out
}

#[test]
fn only_the_notes_layout_syncs_and_everything_else_stays_local() {
    let mut w = World::notes(1);
    assert_eq!(w.folder(0).profile(), FolderProfile::HangarNote1);
    write_layout(w.fs(0));
    let before = w.fs(0).snapshot();
    w.settle();
    assert_eq!(w.server_paths(1), layout_on_list());
    assert_eq!(disk_paths(w.fs(1)), layout_on_list());
    assert_eq!(
        w.fs(1).read_all(&p(&["general", "Plan.md"])).as_deref(),
        Some(&b"marker plan"[..])
    );
    // Device 0 keeps every entry as it was.
    assert_eq!(w.fs(0).snapshot(), before);
    for i in 0..2 {
        let f = w.folder(i);
        assert!(f.in_sync(), "device {i} is in sync");
        assert!(
            f.meta().cannot_sync.is_empty(),
            "{:?}",
            f.meta().cannot_sync
        );
        assert!(f.meta().not_synced.is_empty(), "{:?}", f.meta().not_synced);
    }
    // A note written on device 1 reaches device 0; a lock written there stays there.
    write(w.fs(1), &["general", "Second.md"], b"marker second");
    write(w.fs(1), &["general", ".lock"], b"other lock");
    w.settle();
    assert_eq!(
        w.fs(0).read_all(&p(&["general", "Second.md"])).as_deref(),
        Some(&b"marker second"[..])
    );
    assert_eq!(
        w.fs(0).read_all(&p(&["general", ".lock"])).as_deref(),
        Some(&b"lock"[..])
    );
    assert_eq!(
        w.fs(1).read_all(&p(&["general", ".lock"])).as_deref(),
        Some(&b"other lock"[..])
    );
}

// `allgemein` is no scope: a device's own `allgemein` stays on its disk, and one a device
// without the rules puts on the server is never written to another disk nor deleted from it.
#[test]
fn a_directory_off_the_list_is_never_written_nor_deleted() {
    let mut w = World::notes(2);
    write_layout(w.fs(0));
    w.settle();
    // Device 1 publishes its own `allgemein` (with the content of a note), then removes it.
    let remote = w.folder(1).remote().clone();
    let plan = remote.lookup(&p(&["general", "Plan.md"])).expect("plan");
    let NodeKind::File(v) = remote.get(&plan).expect("node").kind else {
        panic!("a file");
    };
    let mut tree = remote.clone();
    let dir = ItemId::from_bytes([0x51; 16]);
    tree.insert(dir, Node::dir(ROOT, "allgemein"));
    tree.insert(
        ItemId::from_bytes([0x52; 16]),
        Node::file(dir, "Kept.md", v),
    );
    tree.insert(
        ItemId::from_bytes([0x53; 16]),
        Node::file(dir, "Other.md", v),
    );
    w.publish(1, tree);
    let before = w.fs(0).snapshot();
    w.settle_one(0);
    assert_eq!(w.fs(0).snapshot(), before, "nothing written on device 0");
    assert!(w.folder(0).in_sync());
    // The entries device 0 never held are no "cannot sync" of its own.
    assert!(w.folder(0).meta().cannot_sync.is_empty());
    w.publish(1, remote);
    w.settle_one(0);
    assert_eq!(w.fs(0).snapshot(), before, "nothing deleted on device 0");
    assert_eq!(
        w.fs(0).read_all(&p(&["allgemein", "Kept.md"])).as_deref(),
        Some(&b"marker kept"[..])
    );
    assert!(w.folder(0).in_sync());
}

#[test]
fn a_note_over_one_mebibyte_stays_local_and_is_named() {
    let mut w = World::notes(3);
    write_layout(w.fs(0));
    let big = vec![b'm'; MAX_NOTE_BYTES as usize + 1];
    write(w.fs(0), &["general", "Big.md"], &big);
    w.settle();
    assert!(!w.server_paths(1).contains(&"general/Big.md".to_owned()));
    assert!(w.fs(1).read_all(&p(&["general", "Big.md"])).is_none());
    assert_eq!(
        w.fs(0)
            .read_all(&p(&["general", "Big.md"]))
            .map(|b| b.len()),
        Some(big.len())
    );
    let f = w.folder(0);
    assert_eq!(
        f.meta().not_synced,
        vec![("general/Big.md".to_owned(), "tooLargeForNotes".to_owned())]
    );
    assert!(f.in_sync(), "what is too large keeps nothing waiting");
    // Cut down to the limit, it syncs and is no longer named.
    write(
        w.fs(0),
        &["general", "Big.md"],
        &big[..MAX_NOTE_BYTES as usize],
    );
    w.settle();
    assert_eq!(
        w.fs(1)
            .read_all(&p(&["general", "Big.md"]))
            .map(|b| b.len()),
        Some(MAX_NOTE_BYTES as usize)
    );
    assert!(w.folder(0).meta().not_synced.is_empty());
    assert!(w.folder(0).in_sync());
}

// A synced note that grows beyond the limit stays as it was on the server: its growth is held
// back, not passed on as a delete.
#[test]
fn a_synced_note_that_grows_too_large_is_held_not_deleted() {
    let mut w = World::notes(4);
    write_layout(w.fs(0));
    w.settle();
    let big = vec![b'g'; MAX_NOTE_BYTES as usize + 1];
    write(w.fs(0), &["general", "Plan.md"], &big);
    w.settle();
    assert!(w.server_paths(1).contains(&"general/Plan.md".to_owned()));
    assert_eq!(
        w.fs(1).read_all(&p(&["general", "Plan.md"])).as_deref(),
        Some(&b"marker plan"[..])
    );
    assert_eq!(
        w.fs(0)
            .read_all(&p(&["general", "Plan.md"]))
            .map(|b| b.len()),
        Some(big.len())
    );
    assert_eq!(
        w.folder(0).meta().not_synced,
        vec![("general/Plan.md".to_owned(), "tooLargeForNotes".to_owned())]
    );
}

// A scope another device deletes: the synced notes in it go, but a note held back as too large
// and the lock off the list stay on this disk, and so does the scope that holds them.
#[test]
fn a_scope_deleted_elsewhere_keeps_what_never_synced() {
    let mut w = World::notes(14);
    write_layout(w.fs(0));
    let big = vec![b'm'; MAX_NOTE_BYTES as usize + 1];
    write(w.fs(0), &[SCOPE, "Big.md"], &big);
    w.settle();
    assert!(w.fs(1).read_all(&p(&[SCOPE, "Idea.md"])).is_some());
    assert!(w.fs(1).user_delete(&p(&[SCOPE])));
    w.settle();
    assert!(!w.server_paths(1).iter().any(|p| p.starts_with(SCOPE)));
    assert!(w.fs(0).read_all(&p(&[SCOPE, "Idea.md"])).is_none());
    assert!(w.fs(0).read_all(&p(&[SCOPE, "folder.json"])).is_none());
    assert_eq!(
        w.fs(0).read_all(&p(&[SCOPE, "Big.md"])).map(|b| b.len()),
        Some(big.len())
    );
    assert_eq!(
        w.fs(0).read_all(&p(&[SCOPE, ".lock", "owner"])).as_deref(),
        Some(&b"lock owner"[..])
    );
    // The scope held only for what never synced does not come back to the other device.
    assert!(!disk_paths(w.fs(1)).iter().any(|p| p.starts_with(SCOPE)));
    assert!(w.folder(0).in_sync() && w.folder(1).in_sync());
    assert!(w.folder(0).meta().cannot_sync.is_empty());
    // The note is named as too large, not the scope that holds it.
    assert_eq!(
        w.folder(0).meta().not_synced,
        vec![(format!("{SCOPE}/Big.md"), "tooLargeForNotes".to_owned())]
    );
}

#[test]
fn a_name_of_255_bytes_syncs_and_one_of_256_stays_local() {
    let mut w = World::notes(5);
    mkdir(w.fs(0), &["general"]);
    let fits = format!("{}.md", "n".repeat(MAX_NOTE_NAME_BYTES - 3));
    let over = format!("{}.md", "o".repeat(MAX_NOTE_NAME_BYTES - 2));
    assert!(is_note_name(&fits) && !is_note_name(&over));
    write(w.fs(0), &["general", &fits], b"marker fits");
    write(w.fs(0), &["general", &over], b"marker over");
    w.settle();
    assert!(w.fs(1).read_all(&p(&["general", &fits])).is_some());
    assert!(w.fs(1).read_all(&p(&["general", &over])).is_none());
    assert!(w.fs(0).read_all(&p(&["general", &over])).is_some());
    // Off the list, not too large: nothing is named.
    assert!(w.folder(0).meta().not_synced.is_empty());
    assert!(w.folder(0).in_sync());
}

#[test]
fn of_5001_notes_5000_sync_and_the_last_one_stays_local() {
    let mut w = World::notes(6);
    mkdir(w.fs(0), &["general"]);
    for n in 0..=MAX_SCOPE_NOTES {
        write(
            w.fs(0),
            &["general", &format!("Note {n:05}.md")],
            format!("marker {n}").as_bytes(),
        );
    }
    w.settle();
    let on_server = w
        .server_paths(1)
        .into_iter()
        .filter(|p| p.ends_with(".md"))
        .count();
    assert_eq!(on_server, MAX_SCOPE_NOTES);
    let on_disk = disk_paths(w.fs(1))
        .into_iter()
        .filter(|p| p.ends_with(".md"))
        .count();
    assert_eq!(on_disk, MAX_SCOPE_NOTES);
    let held = &w.folder(0).meta().not_synced;
    assert_eq!(held.len(), 1, "{held:?}");
    assert_eq!(held[0].1, "tooLargeForNotes");
    assert!(w.fs(1).read_all(&p(&[&held[0].0])).is_none());
    assert!(w.folder(0).in_sync());
}

// The flood: a device without the rules commits 100,000 entries, a `.lock` directory and a
// note of 50 MiB (its size only in the tree). An honest device writes nothing off the list.
#[test]
fn a_flood_of_entries_off_the_list_writes_nothing() {
    let mut w = World::notes(7);
    write_layout(w.fs(0));
    w.settle();
    let before = w.fs(0).snapshot();
    let remote = w.folder(1).remote().clone();
    let general = remote.lookup(&p(&["general"])).expect("general");
    let plan = remote.lookup(&p(&["general", "Plan.md"])).expect("plan");
    let NodeKind::File(v) = remote.get(&plan).expect("node").kind else {
        panic!("a file");
    };
    let mut tree = remote.clone();
    let mut next = 0u64;
    let mut id = || {
        next += 1;
        let mut b = [0x60; 16];
        b[8..].copy_from_slice(&next.to_be_bytes());
        ItemId::from_bytes(b)
    };
    // 100 directories off the list with 999 files each, and the rest in `general`.
    for d in 0..100 {
        let dir = id();
        tree.insert(dir, Node::dir(ROOT, format!("stuff{d}")));
        for f in 0..999 {
            tree.insert(id(), Node::file(dir, format!("f{f}.txt"), v));
        }
    }
    let lock = id();
    tree.insert(lock, Node::dir(general, ".lock"));
    tree.insert(id(), Node::file(lock, "owner", v));
    for f in 0..96 {
        tree.insert(id(), Node::file(general, format!(".x{f}.md.1.0.tmp"), v));
    }
    // A note of 50 MiB: the manifest lists the note's chunk again and again, so the size is
    // only in the tree and no byte of it is ever stored.
    let size: u64 = 50 * 1024 * 1024;
    let chunks = {
        let d = &w.devices[1];
        let list = d
            .store
            .chunk_list(&NOTES, &v.content)
            .expect("store")
            .expect("chunk list");
        vec![list.chunks[0]; size.div_ceil(CHUNK_SIZE) as usize]
    };
    let content = ContentKey::of_chunks(&chunks);
    w.devices[1]
        .store
        .put_chunk_list(
            &NOTES,
            &content,
            &ChunkList {
                generation: None,
                chunks,
            },
        )
        .expect("chunk list");
    tree.insert(
        id(),
        Node::file(
            general,
            "Huge.md",
            FileVersion {
                size,
                mtime_ms: v.mtime_ms,
                executable: false,
                content,
            },
        ),
    );
    assert!(tree.len() >= 100_000, "{}", tree.len());
    w.publish(1, tree);
    w.settle_one(0);
    assert_eq!(
        w.fs(0).snapshot(),
        before,
        "nothing off the list reached the disk"
    );
    let f = w.folder(0);
    assert!(f.remote().lookup(&p(&["general", "Huge.md"])).is_some());
    assert!(
        f.in_sync(),
        "what device 0 never takes keeps nothing waiting"
    );
    assert!(
        f.meta().cannot_sync.is_empty(),
        "{:?}",
        f.meta().cannot_sync
    );
}

// No conflict copy of an index file: the remote version stays, and both apps rebuild the index
// from the notes. A conflict copy of a note keeps to 255 bytes and is a note again.
#[test]
fn index_files_get_no_conflict_copy_and_note_copies_fit_255_bytes() {
    let mut w = World::notes(8);
    write_layout(w.fs(0));
    let long = format!("{}.md", "\u{e4}".repeat(120));
    write(w.fs(0), &["general", &long], b"marker long");
    w.settle();
    // Both change the index and the long note before either syncs again.
    write(
        w.fs(0),
        &["general", "folder.json"],
        b"{\"marker\":\"zero\"}",
    );
    write(
        w.fs(1),
        &["general", "folder.json"],
        b"{\"marker\":\"one\"}",
    );
    write(w.fs(0), &["general", &long], b"marker long zero");
    write(w.fs(1), &["general", &long], b"marker long one");
    w.settle();
    for i in 0..2 {
        assert_eq!(
            w.fs(i).read_all(&p(&["general", "folder.json"])).as_deref(),
            Some(&b"{\"marker\":\"zero\"}"[..]),
            "device {i}"
        );
    }
    let names: Vec<String> = disk_paths(w.fs(1))
        .into_iter()
        .filter_map(|p| p.strip_prefix("general/").map(str::to_owned))
        .filter(|n| !n.contains('/'))
        .collect();
    assert_eq!(
        names.iter().filter(|n| n.starts_with("folder")).count(),
        1,
        "no copy of the index: {names:?}"
    );
    let copies: Vec<&String> = names
        .iter()
        .filter(|n| n.contains("conflict") && n.len() > 100)
        .collect();
    assert_eq!(copies.len(), 1, "{names:?}");
    assert!(
        copies[0].len() <= MAX_NOTE_NAME_BYTES,
        "{}",
        copies[0].len()
    );
    assert!(is_note_name(copies[0]), "{}", copies[0]);
    // The copy is a note, so it reaches the other device as well.
    assert!(w.fs(0).read_all(&p(&["general", copies[0]])).is_some());
    assert!(w.folder(0).in_sync() && w.folder(1).in_sync());
}

// A conflict on an index file alone: no copy, and the merged tree is the server's. The losing
// version still goes out in a side commit, so the timeline can bring it back (ADR 0003,
// section 6); without it the executor overwrote the only copy of it.
#[test]
fn the_losing_index_version_stays_in_a_side_commit() {
    let mut w = World::notes(16);
    write_layout(w.fs(0));
    w.settle();
    write(
        w.fs(0),
        &["general", "folder.json"],
        b"{\"marker\":\"zero\"}",
    );
    w.clock.advance(60_000);
    w.sync(0, true);
    let before = w.server.borrow().folder_commits(&NOTES).len();
    write(
        w.fs(1),
        &["general", "folder.json"],
        b"{\"marker\":\"one\"}",
    );
    w.settle();
    for i in 0..2 {
        assert_eq!(
            w.fs(i).read_all(&p(&["general", "folder.json"])).as_deref(),
            Some(&b"{\"marker\":\"zero\"}"[..]),
            "device {i}"
        );
    }
    assert!(
        w.server.borrow().folder_commits(&NOTES).len() > before,
        "the losing version went out"
    );
    // The side commit of device 1 holds its version; restored from there, it comes back.
    let sides: Vec<_> = w
        .folder(1)
        .meta()
        .timeline
        .iter()
        .filter(|t| t.side)
        .map(|t| t.commit)
        .collect();
    assert!(!sides.is_empty(), "a side commit is on the timeline");
    let commit = *sides.last().expect("side");
    let item = w.with(1, |folder, cx| {
        let old = folder.tree_at(cx, &commit).expect("tree");
        old.lookup(&p(&["general", "folder.json"])).expect("index")
    });
    w.with(1, |folder, cx| folder.restore_item(cx, &commit, &item))
        .expect("restore");
    w.settle();
    for i in 0..2 {
        assert_eq!(
            w.fs(i).read_all(&p(&["general", "folder.json"])).as_deref(),
            Some(&b"{\"marker\":\"one\"}"[..]),
            "device {i}"
        );
    }
    // Once settled, no round publishes again for it.
    let settled = w.server.borrow().folder_commits(&NOTES).len();
    w.settle();
    assert_eq!(w.server.borrow().folder_commits(&NOTES).len(), settled);
}

// Two devices that each created `general/folder.json` before they first met: the remote one
// takes the item, without a copy.
#[test]
fn two_new_indexes_meet_without_a_copy() {
    let mut w = World::notes(9);
    for (i, marker) in [(0usize, "zero"), (1, "one")] {
        mkdir(w.fs(i), &["general"]);
        write(
            w.fs(i),
            &["general", "folder.json"],
            format!("{{\"marker\":\"{marker}\"}}").as_bytes(),
        );
    }
    w.settle();
    let a = w.fs(0).read_all(&p(&["general", "folder.json"]));
    let b = w.fs(1).read_all(&p(&["general", "folder.json"]));
    assert_eq!(a, b);
    assert_eq!(
        paths(w.folder(1).remote()),
        ["general", "general/folder.json"]
    );
    assert_eq!(disk_paths(w.fs(1)), ["general", "general/folder.json"]);
    assert!(w.folder(0).in_sync() && w.folder(1).in_sync());
}

// An ordinary folder: every name syncs, a large file as well, and an index's conflict gets its
// copy as before.
#[test]
fn an_ordinary_folder_syncs_as_before() {
    let mut w = World::new(10, PLAIN, 0);
    assert_eq!(w.folder(0).profile(), FolderProfile::Plain);
    write_layout(w.fs(0));
    let big = vec![b'b'; MAX_NOTE_BYTES as usize + 1];
    write(w.fs(0), &["general", "Big.md"], &big);
    w.settle();
    let mut expected = disk_paths(w.fs(0));
    expected.sort();
    assert_eq!(w.server_paths(1), expected);
    assert_eq!(disk_paths(w.fs(1)), expected);
    write(
        w.fs(0),
        &["general", "folder.json"],
        b"{\"marker\":\"zero\"}",
    );
    write(
        w.fs(1),
        &["general", "folder.json"],
        b"{\"marker\":\"one\"}",
    );
    w.settle();
    let copies = disk_paths(w.fs(1))
        .into_iter()
        .filter(|p| p.starts_with("general/folder") && p.contains("conflict"))
        .count();
    assert_eq!(copies, 1);
    assert!(w.folder(0).meta().not_synced.is_empty());
}

// -- The account: the profile numbers and the one notes folder --------------------------------

#[test]
fn an_unknown_profile_number_holds_its_folder_for_a_newer_app() {
    let w = World::new(11, NOTES, 7);
    for d in &w.devices {
        assert_eq!(
            d.account.profile_hold(&NOTES),
            Some(hangar_drive_sync::account::ProfileHold::Unknown(7))
        );
        let held: Vec<FolderId> = d
            .account
            .folders_needing_update()
            .into_iter()
            .map(|f| f.folder)
            .collect();
        assert_eq!(held, vec![NOTES]);
        assert_eq!(d.account.notes_folder(), None);
    }
}

#[test]
fn a_folder_of_unknown_profile_is_never_synced() {
    let mut w = World::new(12, NOTES, 7);
    write(w.fs(0), &["readme.txt"], b"marker");
    w.settle();
    assert!(w.folder(1).remote().is_empty());
    assert!(w.fs(1).snapshot().keys().all(|p| p[0] == ".hangar-drive"));
}

#[test]
fn the_smallest_folder_id_is_the_notes_folder_and_a_second_one_is_held() {
    let mut w = World::notes(13);
    let second = FolderId::from_bytes([0xf9; 16]);
    let first = FolderId::from_bytes([0x01; 16]);
    {
        let d = &mut w.devices[0];
        d.account
            .create_folder_with_profile(&mut d.server, &mut d.store, second, "N2", 1, &mut d.rng)
            .expect("second");
    }
    let d = &mut w.devices[1];
    d.account
        .refresh(&mut d.server, &mut d.keychain, &mut d.store)
        .expect("refresh");
    assert_eq!(d.account.notes_folder(), Some(NOTES));
    assert_eq!(d.account.profile_hold(&NOTES), None);
    assert_eq!(
        d.account.profile_hold(&second),
        Some(hangar_drive_sync::account::ProfileHold::SecondNotesFolder)
    );
    // A folder with a smaller ID takes over; the first one is held from then on.
    d.account
        .create_folder_with_profile(&mut d.server, &mut d.store, first, "N0", 1, &mut d.rng)
        .expect("first");
    assert_eq!(d.account.notes_folder(), Some(first));
    assert_eq!(
        d.account.profile_hold(&NOTES),
        Some(hangar_drive_sync::account::ProfileHold::SecondNotesFolder)
    );
}
