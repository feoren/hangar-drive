//! The guard for changes on this disk that look encrypted (ADR 0001, amendment "suspicious
//! local changes"): every such file is held back on its own for a day while the rest of the
//! folder syncs on, so even a slow attack puts nothing encrypted on the server; from the
//! threshold the folder stops and asks; honest rewrites of photos never ask; "that was me"
//! lets exactly the stopped changes go, and "get the server's state back" puts only the
//! suspicious files in the recycle bin and restores their synced versions.
//!
//! The "encrypted" content is a fixed pseudo random byte stream, nothing else.

use hangar_drive_protocol::ids::{AccountId, DeviceId, FolderId, InviteToken, ItemId};
use hangar_drive_sync::account::Account;
use hangar_drive_sync::error::SyncError;
use hangar_drive_sync::folder::{
    Ctx, FolderSettings, FolderState, FolderSync, ReanchorOutcome, RoundReport, StopReason,
    SUSPICIOUS_THRESHOLD, SUSPICIOUS_WINDOW_MS,
};
use hangar_drive_sync::memory::{
    FsCall, ManualClock, MemFs, MemKeychain, MemServer, MemStore, SeededRandom, ServerState,
};
use hangar_drive_sync::ports::{Expect, FileSystem, FsError, ListEntry, SaveBatch, Stat, Store};
use hangar_drive_sync::tree::{Node, Tree, ROOT};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

const ACCOUNT: AccountId = AccountId::from_bytes([0xac; 16]);
const FOLDER: FolderId = FolderId::from_bytes([0xf0; 16]);

struct Dev {
    fs: MemFs,
    store: MemStore,
    keys: MemKeychain,
    server: MemServer,
    shared: Rc<RefCell<ServerState>>,
    rng: SeededRandom,
    account: Account,
    folder: FolderSync,
}

fn device() -> (Dev, ManualClock, FolderSettings) {
    let shared = MemServer::new_shared();
    let id = DeviceId::from_bytes([1; 16]);
    let mut server = MemServer::connect(&shared, id);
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
        id,
        "A",
        None,
    )
    .unwrap();
    account
        .create_folder(&mut server, &mut store, FOLDER, "Docs", &mut rng)
        .unwrap();
    let folder = FolderSync::new(&account, FOLDER, "Docs");
    let fs = MemFs::new(true);
    folder.write_marker(&fs).unwrap();
    (
        Dev {
            fs,
            store,
            keys,
            server,
            shared,
            rng,
            account,
            folder,
        },
        ManualClock::at(1_795_651_200_000),
        FolderSettings::default(),
    )
}

fn with_cx<T>(
    d: &mut Dev,
    clock: &ManualClock,
    settings: &FolderSettings,
    f: impl FnOnce(&mut FolderSync, &mut Ctx<'_>) -> T,
) -> T {
    d.account
        .refresh(&mut d.server, &mut d.keys, &mut d.store)
        .unwrap();
    let mut cx = Ctx {
        account: &mut d.account,
        server: &mut d.server,
        keychain: &mut d.keys,
        fs: &d.fs,
        store: &mut d.store,
        clock,
        entropy: &mut d.rng,
        settings,
    };
    f(&mut d.folder, &mut cx)
}

fn round(d: &mut Dev, clock: &ManualClock, settings: &FolderSettings) -> RoundReport {
    d.folder.request_full_scan();
    with_cx(d, clock, settings, |folder, cx| folder.round(cx).unwrap())
}

fn path(name: &str) -> Vec<String> {
    vec![name.to_owned()]
}

fn doc(i: usize) -> String {
    format!("f{i:03}.docx")
}

/// A document's start: a ZIP signature and text.
fn original(i: usize) -> Vec<u8> {
    let mut bytes = b"PK\x03\x04".to_vec();
    bytes.extend(format!("document {i} with some words ").repeat(200).bytes());
    bytes
}

/// Bytes that look random, different per `seed`.
fn noise(seed: usize, len: usize) -> Vec<u8> {
    let mut x = 0x9E37_79B9_7F4A_7C15u64 ^ (seed as u64).wrapping_mul(0x2545_F491_4F6C_DD1D);
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 24) as u8
        })
        .collect()
}

/// A device with `n` synced documents.
fn synced_docs(n: usize) -> (Dev, ManualClock, FolderSettings) {
    let (mut d, clock, settings) = device();
    round(&mut d, &clock, &settings);
    for i in 0..n {
        assert!(d.fs.user_write(&path(&doc(i)), &original(i)));
    }
    assert!(round(&mut d, &clock, &settings).published);
    assert_eq!(d.folder.remote().count_files(), n);
    (d, clock, settings)
}

fn encrypt(d: &Dev, range: std::ops::Range<usize>) {
    for i in range {
        assert!(d.fs.user_write(&path(&doc(i)), &noise(i, 8192)));
    }
}

fn stopped(d: &Dev) -> bool {
    d.folder.state() == FolderState::Stopped(StopReason::Suspicious)
}

/// Rounds until nothing is left to do, a few at most.
fn settle(d: &mut Dev, clock: &ManualClock, settings: &FolderSettings) {
    for _ in 0..3 {
        round(d, clock, settings);
    }
}

fn get_back(d: &mut Dev, clock: &ManualClock, settings: &FolderSettings) -> usize {
    let revision = d.folder.meta().suspicious_revision;
    with_cx(d, clock, settings, |folder, cx| {
        folder.revert_suspicious(revision, cx).unwrap()
    })
}

/// What the server holds of a document, by its name.
fn remote_doc(d: &Dev, name: &str) -> Option<Node> {
    d.folder
        .remote()
        .iter()
        .find(|(_, n)| n.name == name)
        .map(|(_, n)| n.clone())
}

#[test]
fn many_files_that_look_encrypted_stop_the_folder_before_anything_goes_out() {
    let (mut d, clock, settings) = synced_docs(30);
    let before = d.folder.remote().clone();
    encrypt(&d, 0..25);
    let report = round(&mut d, &clock, &settings);
    assert!(!report.published);
    assert!(stopped(&d));
    assert_eq!(d.folder.suspicious_files(), 25);
    assert_eq!(d.folder.remote(), &before, "nothing reached the server");
    // A stopped folder does nothing, also much later.
    clock.advance(10 * 60 * 1000);
    assert!(!round(&mut d, &clock, &settings).published);
    assert_eq!(d.folder.remote(), &before);
}

#[test]
fn a_few_are_held_on_their_own_and_an_attack_reaches_the_threshold_meanwhile() {
    let (mut d, clock, settings) = synced_docs(30);
    let before = d.folder.remote().clone();
    encrypt(&d, 0..5);
    assert!(!round(&mut d, &clock, &settings).published);
    assert_eq!(d.folder.state(), FolderState::Active);
    assert_eq!(d.folder.suspicious_files(), 5);
    assert!(d.folder.hold_until().is_none(), "the round is not held");
    assert_eq!(d.folder.remote(), &before, "the five are held");
    // The attack goes on later: the folder stops, nothing went out.
    clock.advance(30 * 60 * 1000);
    encrypt(&d, 5..SUSPICIOUS_THRESHOLD);
    round(&mut d, &clock, &settings);
    assert!(stopped(&d));
    assert_eq!(d.folder.remote(), &before);
}

#[test]
fn a_slow_attack_puts_nothing_encrypted_on_the_server() {
    // One file a minute and one second: slower than any wait of the round could cover.
    const STEP_MS: i64 = 61 * 1000;
    let (mut d, clock, settings) = synced_docs(30);
    let before = d.folder.remote().clone();
    for i in 0..SUSPICIOUS_THRESHOLD {
        clock.advance(STEP_MS);
        encrypt(&d, i..i + 1);
        round(&mut d, &clock, &settings);
        assert_eq!(d.folder.remote(), &before, "file {i} went out");
        if i + 1 < SUSPICIOUS_THRESHOLD {
            assert_eq!(d.folder.state(), FolderState::Active, "file {i}");
        }
    }
    assert!(stopped(&d), "the twentieth file stops the folder");
    assert_eq!(d.folder.suspicious_files(), SUSPICIOUS_THRESHOLD);
    assert_eq!(get_back(&mut d, &clock, &settings), SUSPICIOUS_THRESHOLD);
    settle(&mut d, &clock, &settings);
    for i in 0..30 {
        assert_eq!(
            d.fs.read_all(&path(&doc(i))).as_deref(),
            Some(original(i).as_slice()),
            "{}",
            doc(i)
        );
    }
    assert_eq!(d.folder.remote(), &before, "nothing changed on the server");
    assert!(d.folder.meta().restore.is_empty());
}

#[test]
fn ordinary_edits_next_to_a_held_file_sync_on() {
    let (mut d, clock, settings) = synced_docs(30);
    let held = remote_doc(&d, &doc(0));
    encrypt(&d, 0..1);
    let mut edited = original(1);
    edited.extend(b" and one more paragraph");
    assert!(d.fs.user_write(&path(&doc(1)), &edited));
    assert!(d.fs.user_write(&path("notes.txt"), b"a new file"));
    assert!(round(&mut d, &clock, &settings).published);
    assert_eq!(d.folder.state(), FolderState::Active);
    assert_eq!(
        remote_doc(&d, &doc(0)),
        held,
        "the encrypted version is held"
    );
    assert!(remote_doc(&d, "notes.txt").is_some());
    let one = remote_doc(&d, &doc(1)).and_then(|n| n.kind.file().copied());
    assert_eq!(one.map(|v| v.size), Some(edited.len() as u64));
    // The held file stays as it is on the disk.
    assert_eq!(
        d.fs.read_all(&path(&doc(0))).as_deref(),
        Some(noise(0, 8192).as_slice())
    );
    // And later edits go out as well.
    assert!(d.fs.user_write(&path("notes.txt"), b"a new file, edited"));
    assert!(round(&mut d, &clock, &settings).published);
    assert_eq!(remote_doc(&d, &doc(0)), held);
}

#[test]
fn a_few_go_out_once_their_window_is_over() {
    let (mut d, clock, settings) = synced_docs(30);
    let before = d.folder.remote().clone();
    encrypt(&d, 0..3);
    assert!(!round(&mut d, &clock, &settings).published);
    clock.advance(SUSPICIOUS_WINDOW_MS - 1000);
    assert!(!round(&mut d, &clock, &settings).published);
    assert_eq!(d.folder.remote(), &before, "held for the whole window");
    clock.advance(2000);
    assert!(round(&mut d, &clock, &settings).published);
    assert_eq!(d.folder.state(), FolderState::Active);
    assert_eq!(d.folder.suspicious_files(), 0);
    assert_ne!(
        remote_doc(&d, &doc(0)),
        before
            .iter()
            .find(|(_, n)| n.name == doc(0))
            .map(|(_, n)| n.clone())
    );
}

#[test]
fn a_time_ahead_of_the_clock_holds_for_one_window_from_now() {
    const DAY: i64 = 24 * 60 * 60 * 1000;
    let (mut d, clock, settings) = synced_docs(30);
    let before = d.folder.remote().clone();
    // The clock runs ten days ahead while the files are seen, then is set right.
    clock.advance(10 * DAY);
    encrypt(&d, 0..3);
    round(&mut d, &clock, &settings);
    assert_eq!(d.folder.suspicious_files(), 3);
    clock.advance(-10 * DAY);
    round(&mut d, &clock, &settings);
    assert_eq!(
        d.folder.suspicious_files(),
        3,
        "still held after the clock went back"
    );
    assert_eq!(d.folder.remote(), &before);
    // One window from the corrected time, not ten days and one, they go out.
    clock.advance(SUSPICIOUS_WINDOW_MS + 1000);
    assert!(round(&mut d, &clock, &settings).published);
    assert_eq!(d.folder.suspicious_files(), 0);
}

#[test]
fn rewritten_photos_never_ask() {
    let (mut d, clock, settings) = device();
    round(&mut d, &clock, &settings);
    let photo = |i: usize, seed: usize| {
        let mut bytes = noise(seed, 8192);
        bytes[..4].copy_from_slice(b"\xFF\xD8\xFF\xE1");
        (path(&format!("IMG_{i:04}.jpg")), bytes)
    };
    for i in 0..40 {
        let (p, bytes) = photo(i, i);
        assert!(d.fs.user_write(&p, &bytes));
    }
    assert!(round(&mut d, &clock, &settings).published);
    // Every photo edited at once (new metadata): random content, but still a JPEG.
    for i in 0..40 {
        let (p, bytes) = photo(i, 1000 + i);
        assert!(d.fs.user_write(&p, &bytes));
    }
    assert!(round(&mut d, &clock, &settings).published);
    assert_eq!(d.folder.state(), FolderState::Active);
    assert_eq!(d.folder.suspicious_files(), 0);
}

#[test]
fn that_was_me_lets_exactly_the_stopped_changes_go() {
    let (mut d, clock, settings) = synced_docs(30);
    encrypt(&d, 0..25);
    round(&mut d, &clock, &settings);
    assert!(stopped(&d));
    let revision = d.folder.meta().suspicious_revision;
    assert!(d
        .folder
        .approve_suspicious(revision + 1, &mut d.store)
        .is_err());
    assert!(stopped(&d), "a stale decision changes nothing");
    assert_eq!(
        d.folder.approve_suspicious(revision, &mut d.store).unwrap(),
        25
    );
    assert_eq!(d.folder.state(), FolderState::Active);
    assert!(round(&mut d, &clock, &settings).published);
    assert_eq!(d.folder.suspicious_files(), 0);
    // A decision for a stop that is over is refused.
    assert!(d.folder.approve_suspicious(revision, &mut d.store).is_err());
}

#[test]
fn getting_the_server_state_back_takes_back_only_the_suspicious_files() {
    let (mut d, clock, settings) = synced_docs(30);
    let before = d.folder.remote().clone();
    encrypt(&d, 0..25);
    // An honest edit, an honest delete and a new file in the same time stay as they are.
    let mut edited = original(27);
    edited.extend(b" with a last sentence");
    assert!(d.fs.user_write(&path(&doc(27)), &edited));
    assert!(d.fs.user_delete(&path(&doc(29))));
    assert!(d.fs.user_write(&path("notes.txt"), b"kept"));
    round(&mut d, &clock, &settings);
    assert!(stopped(&d));
    assert_eq!(
        get_back(&mut d, &clock, &settings),
        25,
        "the number the dialog shows"
    );
    assert_eq!(d.folder.state(), FolderState::Active);
    settle(&mut d, &clock, &settings);
    // Past the delay of an ordinary delete.
    clock.advance(settings.delete_delay_ms + 1);
    settle(&mut d, &clock, &settings);
    for i in 0..25 {
        assert_eq!(
            d.fs.read_all(&path(&doc(i))).as_deref(),
            Some(original(i).as_slice()),
            "{}",
            doc(i)
        );
    }
    assert_eq!(
        d.fs.read_all(&path(&doc(27))).as_deref(),
        Some(edited.as_slice()),
        "the honest edit stays on the disk"
    );
    assert!(d.fs.read_all(&path(&doc(29))).is_none(), "the delete stays");
    assert_eq!(
        d.fs.read_all(&path("notes.txt")).as_deref(),
        Some(&b"kept"[..])
    );
    // The honest changes went out afterwards; the encrypted versions never did.
    assert!(remote_doc(&d, "notes.txt").is_some());
    assert!(remote_doc(&d, &doc(29)).is_none());
    assert_eq!(
        remote_doc(&d, &doc(27)).and_then(|n| n.kind.file().map(|v| v.size)),
        Some(edited.len() as u64)
    );
    for (id, node) in before.iter().filter(|(_, n)| !n.is_dir()) {
        if node.name != doc(27) && node.name != doc(29) {
            assert_eq!(d.folder.remote().get(id), Some(node), "{}", node.name);
        }
    }
    assert_eq!(d.folder.suspicious_files(), 0);
    assert!(d.folder.meta().restore.is_empty());
}

#[test]
fn getting_the_server_state_back_never_restores_ignored_entries() {
    let (mut d, clock, settings) = synced_docs(30);
    // A `.git` that version 0.1.0 synced: in the synced tree, never on this disk.
    let version = d
        .folder
        .remote()
        .iter()
        .find_map(|(_, n)| n.kind.file().copied())
        .unwrap();
    let git = ItemId::from_bytes([0x61; 16]);
    let config = ItemId::from_bytes([0x62; 16]);
    d.folder
        .insert_as_synced_before_upgrade(git, Node::dir(ROOT, ".git"));
    d.folder
        .insert_as_synced_before_upgrade(config, Node::file(git, "config", version));
    encrypt(&d, 0..SUSPICIOUS_THRESHOLD);
    round(&mut d, &clock, &settings);
    assert!(stopped(&d));
    assert_eq!(get_back(&mut d, &clock, &settings), SUSPICIOUS_THRESHOLD);
    let restore = &d.folder.meta().restore;
    assert!(!restore.contains(&git) && !restore.contains(&config));
    settle(&mut d, &clock, &settings);
    assert!(
        d.folder.meta().restore.is_empty(),
        "nothing stays to restore"
    );
    assert!(d.fs.read_all(&path(".git")).is_none());
}

#[test]
fn encrypted_copies_of_deleted_originals_stop_the_folder_too() {
    let (mut d, clock, settings) = synced_docs(30);
    let before = d.folder.remote().clone();
    for i in 0..25 {
        let copy = format!("{}.locked", doc(i));
        assert!(d.fs.user_write(&path(&copy), &noise(i, 4096)));
        assert!(d.fs.user_delete(&path(&doc(i))));
    }
    round(&mut d, &clock, &settings);
    assert!(stopped(&d));
    assert_eq!(d.folder.suspicious_files(), 25);
    assert_eq!(d.folder.remote(), &before);
    assert_eq!(get_back(&mut d, &clock, &settings), 25);
    settle(&mut d, &clock, &settings);
    for i in 0..25 {
        assert_eq!(
            d.fs.read_all(&path(&doc(i))).as_deref(),
            Some(original(i).as_slice())
        );
        assert!(d
            .fs
            .read_all(&path(&format!("{}.locked", doc(i))))
            .is_none());
    }
    assert_eq!(d.folder.remote(), &before, "nothing changed on the server");
}

#[test]
fn copies_written_first_and_originals_deleted_later_are_held_from_the_start() {
    let (mut d, clock, settings) = synced_docs(30);
    let before = d.folder.remote().clone();
    // Every copy first, while the originals are still there.
    for i in 0..5 {
        let copy = format!("{}.locked", doc(i));
        assert!(d.fs.user_write(&path(&copy), &noise(i, 4096)));
    }
    assert!(!round(&mut d, &clock, &settings).published);
    assert_eq!(d.folder.suspicious_files(), 5);
    assert_eq!(d.folder.remote(), &before, "no copy went out");
    // The originals go a while later: their deletes are held with the copies.
    clock.advance(60 * 60 * 1000);
    for i in 0..5 {
        assert!(d.fs.user_delete(&path(&doc(i))));
    }
    assert!(!round(&mut d, &clock, &settings).published);
    assert_eq!(d.folder.remote(), &before, "no delete went out");
}

#[test]
fn unknown_formats_and_new_random_files_never_ask() {
    let (mut d, clock, settings) = device();
    round(&mut d, &clock, &settings);
    for i in 0..30 {
        assert!(d.fs.user_write(&path(&format!("b{i}.bin")), &original(i)));
        assert!(d
            .fs
            .user_write(&path(&format!("new{i}.dat")), &noise(i, 8192)));
    }
    assert!(round(&mut d, &clock, &settings).published);
    for i in 0..30 {
        assert!(d
            .fs
            .user_write(&path(&format!("b{i}.bin")), &noise(100 + i, 8192)));
    }
    assert!(round(&mut d, &clock, &settings).published);
    assert_eq!(d.folder.suspicious_files(), 0);
}

#[test]
fn a_stop_reason_of_a_newer_version_reads_as_stopped() {
    let (mut d, clock, settings) = synced_docs(30);
    let before = d.folder.remote().clone();
    let stored = d.store.load_folder(&FOLDER).unwrap().unwrap();
    let mut meta: serde_json::Value = serde_json::from_slice(&stored.meta).unwrap();
    meta["state"] = serde_json::json!({ "Stopped": "SomethingNewer" });
    d.store
        .save_folder(
            &FOLDER,
            &SaveBatch {
                meta: Some(serde_json::to_vec(&meta).unwrap()),
                ..SaveBatch::default()
            },
        )
        .unwrap();
    d.folder = FolderSync::load(&d.account, FOLDER, &d.store)
        .unwrap()
        .expect("the folder is stored");
    assert_eq!(d.folder.state(), FolderState::Stopped(StopReason::Unknown));
    // Stopped: no scan, nothing goes out.
    assert!(d.fs.user_write(&path("notes.txt"), b"new"));
    let report = round(&mut d, &clock, &settings);
    assert!(!report.published && report.pulled == 0);
    assert_eq!(d.folder.remote(), &before);
    assert!(d.folder.local().iter().all(|(_, n)| n.name != "notes.txt"));
    // A command on it stores nothing: its metadata stays the newer version's.
    let before = d.store.load_folder(&FOLDER).unwrap().unwrap().meta;
    d.folder.set_paused(true, &mut d.store).unwrap();
    d.folder.clear_stop(&mut d.store).unwrap();
    assert_eq!(d.store.load_folder(&FOLDER).unwrap().unwrap().meta, before);
}

/// Publishes `tree` as another device would, so the next round pulls it.
fn publish_as_other(d: &mut Dev, clock: &ManualClock, settings: &FolderSettings, tree: Tree) {
    with_cx(d, clock, settings, |folder, cx| {
        folder.publish_tree(cx, tree)
    })
    .unwrap();
}

#[test]
fn a_held_file_in_a_directory_deleted_elsewhere_leaves_the_folder_quiet() {
    let (mut d, clock, settings) = device();
    round(&mut d, &clock, &settings);
    assert!(d.fs.user_mkdir(&path("d")));
    let inside = |i: usize| vec!["d".to_owned(), doc(i)];
    for i in 0..3 {
        assert!(d.fs.user_write(&inside(i), &original(i)));
    }
    assert!(round(&mut d, &clock, &settings).published);
    assert!(d.fs.user_write(&inside(0), &noise(0, 8192)));
    round(&mut d, &clock, &settings);
    assert_eq!(d.folder.suspicious_files(), 1);
    // `d/` goes on the server with everything in it.
    let mut tree = d.folder.remote().clone();
    let dir = tree
        .iter()
        .find(|(_, n)| n.is_dir() && n.name == "d")
        .map(|(id, _)| *id)
        .unwrap();
    for id in tree.subtree(&dir) {
        tree.remove(&id);
    }
    publish_as_other(&mut d, &clock, &settings, tree);
    settle(&mut d, &clock, &settings);
    let report = round(&mut d, &clock, &settings);
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    assert!(d.folder.quiet(), "no delete is tried again every pass");
    assert_eq!(
        d.fs.read_all(&inside(0)).as_deref(),
        Some(noise(0, 8192).as_slice()),
        "the held file stays for the decision"
    );
    assert!(d.fs.read_all(&inside(1)).is_none());
}

#[test]
fn a_server_file_at_the_place_of_a_held_copy_waits_instead_of_failing() {
    let (mut d, clock, settings) = synced_docs(30);
    let copy = format!("{}.locked", doc(0));
    assert!(d.fs.user_write(&path(&copy), &noise(0, 4096)));
    round(&mut d, &clock, &settings);
    assert_eq!(d.folder.suspicious_files(), 1);
    // Another device adds a file of the same name.
    let mut tree = d.folder.remote().clone();
    let version = tree
        .iter()
        .find_map(|(_, n)| n.kind.file().copied())
        .unwrap();
    tree.insert(
        ItemId::from_bytes([0x71; 16]),
        Node::file(ROOT, copy.clone(), version),
    );
    publish_as_other(&mut d, &clock, &settings, tree);
    settle(&mut d, &clock, &settings);
    assert!(
        d.folder.cannot_sync().is_empty(),
        "{:?}",
        d.folder.cannot_sync()
    );
    assert!(d.folder.quiet());
    assert_eq!(
        d.fs.read_all(&path(&copy)).as_deref(),
        Some(noise(0, 4096).as_slice())
    );
}

#[test]
fn download_again_judges_files_encrypted_in_place_against_the_servers_versions() {
    let (mut d, clock, settings) = synced_docs(30);
    let before = d.folder.remote().clone();
    // Encrypted in place, then the marker goes before any scan saw the files.
    encrypt(&d, 0..SUSPICIOUS_THRESHOLD);
    assert!(d.fs.user_delete(&hangar_drive_sync::folder::marker_path()));
    round(&mut d, &clock, &settings);
    assert_eq!(
        d.folder.state(),
        FolderState::Stopped(StopReason::MarkerMissing)
    );
    assert_eq!(d.folder.suspicious_files(), 0, "nothing was scanned");
    // "Download again": the base is forgotten, so every file on the disk meets the server's
    // version at its place as a join.
    d.folder.forget_disk(&mut d.store).unwrap();
    d.folder.write_marker(&d.fs).unwrap();
    round(&mut d, &clock, &settings);
    assert!(stopped(&d), "the join stops for the encrypted files");
    assert_eq!(d.folder.suspicious_files(), SUSPICIOUS_THRESHOLD);
    assert_eq!(d.folder.remote(), &before, "no conflict copy went out");
    // The join left the encrypted files on the disk and wrote no server version over them.
    assert_eq!(
        d.fs.read_all(&path(&doc(0))).as_deref(),
        Some(noise(0, 8192).as_slice())
    );
    // Getting the server's state back puts them in the recycle bin and downloads the server's
    // versions; the number counts them.
    assert_eq!(get_back(&mut d, &clock, &settings), SUSPICIOUS_THRESHOLD);
    settle(&mut d, &clock, &settings);
    for i in 0..30 {
        assert_eq!(
            d.fs.read_all(&path(&doc(i))).as_deref(),
            Some(original(i).as_slice()),
            "{}",
            doc(i)
        );
    }
    assert_eq!(d.folder.remote(), &before, "nothing changed on the server");
}

#[test]
fn download_again_waits_while_files_that_look_encrypted_are_recorded() {
    let (mut d, clock, settings) = synced_docs(30);
    encrypt(&d, 0..2);
    round(&mut d, &clock, &settings);
    assert_eq!(d.folder.suspicious_files(), 2);
    assert!(d.fs.user_delete(&hangar_drive_sync::folder::marker_path()));
    round(&mut d, &clock, &settings);
    assert!(d.folder.forget_disk(&mut d.store).is_err());
    assert_eq!(d.folder.suspicious_files(), 2, "the record stays");
}

#[test]
fn a_server_move_onto_the_place_of_a_held_copy_waits_too() {
    let (mut d, clock, settings) = synced_docs(30);
    let copy = format!("{}.locked", doc(0));
    assert!(d.fs.user_write(&path(&copy), &noise(0, 4096)));
    round(&mut d, &clock, &settings);
    assert_eq!(d.folder.suspicious_files(), 1);
    // Another device renames `f001.docx` to the held copy's name.
    let mut tree = d.folder.remote().clone();
    let (id, mut node) = tree
        .iter()
        .find(|(_, n)| n.name == doc(1))
        .map(|(id, n)| (*id, n.clone()))
        .unwrap();
    node.name = copy.clone();
    tree.insert(id, node);
    publish_as_other(&mut d, &clock, &settings, tree);
    settle(&mut d, &clock, &settings);
    assert!(
        d.folder.cannot_sync().is_empty(),
        "{:?}",
        d.folder.cannot_sync()
    );
    assert!(d.folder.quiet());
    assert_eq!(
        d.fs.read_all(&path(&copy)).as_deref(),
        Some(noise(0, 4096).as_slice())
    );
    assert_eq!(
        d.fs.read_all(&path(&doc(1))).as_deref(),
        Some(original(1).as_slice()),
        "the move waits"
    );
}

/// A device with 30 synced documents whose server went back to an older state: the newer
/// version it lost added `later.txt`. The folder stopped for it and waits for the person's
/// re-anchor. Returns the server's tree of the older state.
fn after_older_state() -> (Dev, ManualClock, FolderSettings, Tree) {
    let (mut d, clock, settings) = synced_docs(30);
    let older_tree = d.folder.remote().clone();
    let older = d.shared.borrow().folder_sequence(&FOLDER);
    assert!(d.fs.user_write(&path("later.txt"), b"lost by the server"));
    assert!(round(&mut d, &clock, &settings).published);
    d.shared.borrow_mut().rewind_folder(&FOLDER, older);
    round(&mut d, &clock, &settings);
    assert_eq!(
        d.folder.state(),
        FolderState::Stopped(StopReason::OlderState)
    );
    (d, clock, settings, older_tree)
}

/// [`after_older_state`] with `newer` done on the disk in the state the server loses, and the
/// rounds run with `settings`.
fn older_state_after(
    settings: FolderSettings,
    newer: impl FnOnce(&Dev),
) -> (Dev, ManualClock, FolderSettings, Tree) {
    let (mut d, clock, _) = synced_docs(30);
    let older_tree = d.folder.remote().clone();
    let older = d.shared.borrow().folder_sequence(&FOLDER);
    newer(&d);
    round(&mut d, &clock, &settings);
    d.shared.borrow_mut().rewind_folder(&FOLDER, older);
    round(&mut d, &clock, &settings);
    assert_eq!(
        d.folder.state(),
        FolderState::Stopped(StopReason::OlderState)
    );
    (d, clock, settings, older_tree)
}

fn try_reanchor(
    d: &mut Dev,
    clock: &ManualClock,
    settings: &FolderSettings,
) -> Result<ReanchorOutcome, SyncError> {
    d.folder.request_full_scan();
    with_cx(d, clock, settings, |folder, cx| folder.reanchor(cx))
}

/// A re-anchor that has to go out.
fn reanchor(d: &mut Dev, clock: &ManualClock, settings: &FolderSettings) {
    assert_eq!(
        try_reanchor(d, clock, settings),
        Ok(ReanchorOutcome::Reanchored)
    );
}

/// Ransomware runs while the folder waits for the re-anchor: the person confirms it, and the
/// re-anchor stops for the files that look encrypted instead of putting them on the server.
#[test]
fn a_reanchor_stops_for_many_files_that_look_encrypted() {
    let (mut d, clock, settings, _) = after_older_state();
    let head = d.shared.borrow().head(&FOLDER);
    encrypt(&d, 0..SUSPICIOUS_THRESHOLD);
    // The outcome tells the app that nothing went out (security review S1).
    assert_eq!(
        try_reanchor(&mut d, &clock, &settings),
        Ok(ReanchorOutcome::StoppedSuspicious)
    );
    assert!(stopped(&d));
    assert_eq!(d.folder.suspicious_files(), SUSPICIOUS_THRESHOLD);
    assert_eq!(
        d.shared.borrow().head(&FOLDER),
        head,
        "no re-anchor commit went out"
    );
    // "That was me": the next round finds the older state again and asks once more.
    let revision = d.folder.meta().suspicious_revision;
    d.folder.approve_suspicious(revision, &mut d.store).unwrap();
    round(&mut d, &clock, &settings);
    assert_eq!(
        d.folder.state(),
        FolderState::Stopped(StopReason::OlderState)
    );
    assert_eq!(d.shared.borrow().head(&FOLDER), head);
}

/// Below the threshold, the re-anchor goes out without the files that look encrypted and
/// without the deletes of the originals their copies were made from, as every round's plan
/// holds them; the disk keeps them for the decision.
#[test]
fn a_reanchor_holds_a_few_files_that_look_encrypted_back() {
    let (mut d, clock, settings, older_tree) = after_older_state();
    let head = d.shared.borrow().head(&FOLDER);
    encrypt(&d, 0..3);
    let copy = format!("{}.locked", doc(10));
    assert!(d.fs.user_write(&path(&copy), &noise(10, 4096)));
    assert!(d.fs.user_delete(&path(&doc(10))));
    reanchor(&mut d, &clock, &settings);
    assert_eq!(d.folder.state(), FolderState::Active);
    assert_ne!(
        d.shared.borrow().head(&FOLDER),
        head,
        "the re-anchor commit went out"
    );
    // The local tree the re-anchor leaves is the disk as it is, the held files included, so the
    // rounds after it judge them from what the disk holds and not from the base.
    let here = |d: &Dev, name: &str| {
        d.folder
            .local()
            .iter()
            .find(|(_, n)| n.name == name)
            .map(|(_, n)| n.clone())
    };
    let was = |name: &str| {
        older_tree
            .iter()
            .find(|(_, n)| n.name == name)
            .map(|(_, n)| n.clone())
    };
    assert!(
        here(&d, &copy).is_some(),
        "the held copy is in the local tree"
    );
    assert!(here(&d, &doc(10)).is_none(), "the deleted original is not");
    for i in 0..3 {
        assert!(here(&d, &doc(i)).is_some());
        assert_ne!(
            here(&d, &doc(i)),
            was(&doc(i)),
            "{} as the disk holds it",
            doc(i)
        );
    }
    let check = |d: &Dev| {
        assert!(
            remote_doc(d, "later.txt").is_some(),
            "the lost file is back"
        );
        assert!(
            remote_doc(d, &copy).is_none(),
            "the encrypted copy stays here"
        );
        for i in [0, 1, 2, 10] {
            assert_eq!(
                remote_doc(d, &doc(i)),
                older_tree
                    .iter()
                    .find(|(_, n)| n.name == doc(i))
                    .map(|(_, n)| n.clone()),
                "{}",
                doc(i)
            );
        }
        for i in 0..3 {
            assert_eq!(
                d.fs.read_all(&path(&doc(i))).as_deref(),
                Some(noise(i, 8192).as_slice()),
                "the disk keeps {} for the decision",
                doc(i)
            );
        }
        assert!(d.fs.read_all(&path(&doc(10))).is_none());
        assert_eq!(
            d.fs.read_all(&path(&copy)).as_deref(),
            Some(noise(10, 4096).as_slice())
        );
    };
    check(&d);
    assert_eq!(d.folder.suspicious_files(), 4);
    // The rounds after the re-anchor hold them as well.
    settle(&mut d, &clock, &settings);
    assert_eq!(d.folder.state(), FolderState::Active);
    check(&d);
    assert!(
        d.folder.cannot_sync().is_empty(),
        "{:?}",
        d.folder.cannot_sync()
    );
    // Past the window they go out as in any round: the re-anchor left a local tree that is
    // the disk as it is, so nothing waits for good.
    clock.advance(SUSPICIOUS_WINDOW_MS + 1000);
    settle(&mut d, &clock, &settings);
    assert_eq!(d.folder.suspicious_files(), 0);
    assert!(remote_doc(&d, &copy).is_some());
    assert!(remote_doc(&d, &doc(10)).is_none());
    assert_ne!(
        remote_doc(&d, &doc(0)),
        older_tree
            .iter()
            .find(|(_, n)| n.name == doc(0))
            .map(|(_, n)| n.clone())
    );
}

/// "Get the server's state back" puts the encrypted files in the recycle bin and waits to bring
/// their versions back; the round after it stops at the older state before it plans. The
/// re-anchor then takes them as present, never as deletes, and the next rounds bring them back
/// (acceptance review N1: they were gone from the server and the disk).
#[test]
fn files_got_back_before_a_reanchor_come_back_instead_of_being_deleted() {
    let (mut d, clock, settings, _) = after_older_state();
    encrypt(&d, 0..SUSPICIOUS_THRESHOLD);
    assert_eq!(
        try_reanchor(&mut d, &clock, &settings),
        Ok(ReanchorOutcome::StoppedSuspicious)
    );
    assert!(stopped(&d));
    assert_eq!(get_back(&mut d, &clock, &settings), SUSPICIOUS_THRESHOLD);
    round(&mut d, &clock, &settings);
    assert_eq!(
        d.folder.state(),
        FolderState::Stopped(StopReason::OlderState)
    );
    reanchor(&mut d, &clock, &settings);
    settle(&mut d, &clock, &settings);
    assert_eq!(d.folder.state(), FolderState::Active);
    assert_eq!(d.folder.remote().count_files(), 31);
    for i in 0..30 {
        assert!(
            remote_doc(&d, &doc(i)).is_some(),
            "{} on the server",
            doc(i)
        );
    }
    for i in 0..SUSPICIOUS_THRESHOLD {
        assert_eq!(
            d.fs.read_all(&path(&doc(i))).as_deref(),
            Some(original(i).as_slice()),
            "{} back on the disk",
            doc(i)
        );
    }
}

/// Deletes this device saw before the server went back and that waited past their delay meet
/// the mass delete guard in the re-anchor, as in every round: held for the person, not sent.
#[test]
fn a_reanchor_holds_a_mass_delete_seen_before_the_older_state() {
    let settings = FolderSettings {
        mass_delete_threshold: 10,
        ..FolderSettings::default()
    };
    let (mut d, clock, settings, _) = older_state_after(settings, |d| {
        // What the server loses; the deletes wait for their delay meanwhile.
        assert!(d.fs.user_write(&path("later.txt"), b"lost by the server"));
        for i in 0..15 {
            assert!(d.fs.user_delete(&path(&doc(i))));
        }
    });
    // The folder waits for the person longer than the delay of a delete.
    clock.advance(settings.delete_delay_ms + 1);
    reanchor(&mut d, &clock, &settings);
    assert_eq!(d.folder.state(), FolderState::Active);
    for i in 0..15 {
        assert!(remote_doc(&d, &doc(i)).is_some(), "{} stays", doc(i));
    }
    assert_eq!(d.folder.meta().held.len(), 15);
    // "Restore": they come back on this disk.
    d.folder.resolve_held(true, &mut d.store).unwrap();
    settle(&mut d, &clock, &settings);
    for i in 0..15 {
        assert_eq!(
            d.fs.read_all(&path(&doc(i))).as_deref(),
            Some(original(i).as_slice()),
            "{}",
            doc(i)
        );
    }
}

/// An encrypted copy of a file renamed after the state the server went back to: the re-anchor
/// makes the base the synced tree, where the original still has its old name, and the rounds
/// after it hold the delete of the original all the same (security review S2).
#[test]
fn the_delete_of_a_renamed_original_stays_held_after_a_reanchor() {
    let (mut d, clock, settings, _) = older_state_after(FolderSettings::default(), |d| {
        assert!(d.fs.user_rename(&path(&doc(5)), &path("new.docx")));
    });
    let id = d
        .folder
        .synced()
        .iter()
        .find(|(_, n)| n.name == "new.docx")
        .map(|(id, _)| *id)
        .expect("the rename was synced before the server went back");
    assert!(d.fs.user_write(&path("new.docx.locked"), &noise(5, 4096)));
    assert!(d.fs.user_delete(&path("new.docx")));
    reanchor(&mut d, &clock, &settings);
    assert_eq!(d.folder.suspicious_files(), 1);
    assert!(d.folder.remote().contains(&id), "the re-anchor keeps it");
    // Past the delay of an ordinary delete, within the window of the copy.
    clock.advance(settings.delete_delay_ms + 1);
    settle(&mut d, &clock, &settings);
    assert_eq!(d.folder.suspicious_files(), 1);
    assert!(
        d.folder.remote().contains(&id),
        "the rounds after it keep it too"
    );
}

/// Only a folder that waits for it re-anchors (security review S3).
#[test]
fn a_reanchor_of_a_folder_that_does_not_wait_for_one_is_refused() {
    let (mut d, clock, settings) = synced_docs(3);
    let head = d.shared.borrow().head(&FOLDER);
    assert_eq!(
        try_reanchor(&mut d, &clock, &settings),
        Err(SyncError::Invalid(
            "the folder does not wait for a re-anchor"
        ))
    );
    assert_eq!(d.folder.state(), FolderState::Active);
    assert_eq!(d.shared.borrow().head(&FOLDER), head);
}

/// A scan that stops the folder (it grew past its limit) ends the re-anchor before anything
/// goes out (security review S4).
#[test]
fn a_reanchor_of_a_folder_grown_too_large_publishes_nothing() {
    let (mut d, clock, mut settings, _) = after_older_state();
    let head = d.shared.borrow().head(&FOLDER);
    for i in 0..10 {
        assert!(d.fs.user_write(&path(&format!("more-{i}.txt")), b"more"));
    }
    settings.max_tree_items = 35;
    assert!(try_reanchor(&mut d, &clock, &settings).is_err());
    assert_eq!(
        d.folder.state(),
        FolderState::Stopped(StopReason::LocalTooLarge)
    );
    assert_eq!(d.shared.borrow().head(&FOLDER), head);
}

/// A re-anchor that fails after its scan (here the server goes away while it runs) published
/// nothing: the folder waits for the person again, no delete of the mass delete guard is held
/// for it, and the next round sends nothing (security re-review N1).
#[test]
fn a_reanchor_that_fails_after_its_scan_waits_for_the_person_again() {
    let settings = FolderSettings {
        mass_delete_threshold: 10,
        ..FolderSettings::default()
    };
    let (mut d, clock, settings, _) = older_state_after(settings, |d| {
        assert!(d.fs.user_write(&path("later.txt"), b"lost by the server"));
        for i in 0..15 {
            assert!(d.fs.user_delete(&path(&doc(i))));
        }
    });
    clock.advance(settings.delete_delay_ms + 1);
    let head = d.shared.borrow().head(&FOLDER);
    // The first listing of the disk shows the scan has begun; from the next write to the index
    // on, the server is unreachable.
    let scanning = Arc::new(AtomicBool::new(false));
    let seen = Arc::clone(&scanning);
    d.fs.set_call_hook(Some(Box::new(move |_, call| {
        if call == FsCall::List {
            seen.store(true, Ordering::SeqCst);
        }
    })));
    let shared = Rc::clone(&d.shared);
    d.store.set_write_hook(Some(Box::new(move || {
        if scanning.load(Ordering::SeqCst) {
            shared.borrow_mut().online = false;
        }
    })));
    let failed = try_reanchor(&mut d, &clock, &settings);
    d.store.set_write_hook(None);
    d.fs.set_call_hook(None);
    d.shared.borrow_mut().online = true;
    assert!(failed.is_err(), "{failed:?}");
    assert_eq!(
        d.folder.state(),
        FolderState::Stopped(StopReason::OlderState)
    );
    assert!(d.folder.meta().held.is_empty(), "nothing held for it");
    assert_eq!(d.shared.borrow().head(&FOLDER), head);
    assert!(!round(&mut d, &clock, &settings).published);
    assert_eq!(
        d.folder.state(),
        FolderState::Stopped(StopReason::OlderState)
    );
    assert_eq!(d.shared.borrow().head(&FOLDER), head);
    // The person confirms once more, and the re-anchor goes out with the deletes held.
    reanchor(&mut d, &clock, &settings);
    assert_eq!(d.folder.meta().held.len(), 15);
}

/// A disk whose root cannot be listed: the scan ends with an error.
struct RootUnreadable<'a>(&'a MemFs);

impl FileSystem for RootUnreadable<'_> {
    fn stat(&self, path: &[String]) -> Result<Option<Stat>, FsError> {
        self.0.stat(path)
    }
    fn list(&self, path: &[String]) -> Result<Vec<ListEntry>, FsError> {
        if path.is_empty() {
            return Err(FsError::Io("the device is not ready".into()));
        }
        self.0.list(path)
    }
    fn read_at(&self, path: &[String], offset: u64, buf: &mut [u8]) -> Result<usize, FsError> {
        self.0.read_at(path, offset, buf)
    }
    fn create_dir(&self, path: &[String]) -> Result<(), FsError> {
        self.0.create_dir(path)
    }
    fn write_atomic(
        &self,
        path: &[String],
        fill: &mut dyn FnMut(&mut dyn std::io::Write) -> Result<(), FsError>,
        mtime_ms: i64,
        executable: bool,
        replace: Option<Expect>,
    ) -> Result<Stat, FsError> {
        self.0
            .write_atomic(path, fill, mtime_ms, executable, replace)
    }
    fn rename(&self, from: &[String], to: &[String]) -> Result<(), FsError> {
        self.0.rename(from, to)
    }
    fn remove_file(&self, path: &[String], expect: Expect) -> Result<(), FsError> {
        self.0.remove_file(path, expect)
    }
    fn remove_dir(&self, path: &[String]) -> Result<(), FsError> {
        self.0.remove_dir(path)
    }
    fn set_meta(
        &self,
        path: &[String],
        mtime_ms: i64,
        executable: bool,
        expect: Expect,
    ) -> Result<(), FsError> {
        self.0.set_meta(path, mtime_ms, executable, expect)
    }
}

/// A scan that ends with an error ends the re-anchor, and the folder waits for the person
/// again instead of staying active against the older state (security re-review N1).
#[test]
fn a_reanchor_whose_scan_fails_waits_for_the_person_again() {
    let (mut d, clock, settings, _) = after_older_state();
    let head = d.shared.borrow().head(&FOLDER);
    d.folder.request_full_scan();
    d.account
        .refresh(&mut d.server, &mut d.keys, &mut d.store)
        .unwrap();
    let fs = RootUnreadable(&d.fs);
    let mut cx = Ctx {
        account: &mut d.account,
        server: &mut d.server,
        keychain: &mut d.keys,
        fs: &fs,
        store: &mut d.store,
        clock: &clock,
        entropy: &mut d.rng,
        settings: &settings,
    };
    let failed = d.folder.reanchor(&mut cx);
    assert!(failed.is_err(), "{failed:?}");
    assert_eq!(
        d.folder.state(),
        FolderState::Stopped(StopReason::OlderState)
    );
    assert_eq!(d.shared.borrow().head(&FOLDER), head);
}

/// Two encrypted copies of one renamed original: each keeps the original's delete held, so
/// when one of them is gone the other still holds it after a re-anchor (security re-review N2).
#[test]
fn two_copies_of_one_original_each_keep_its_delete_held() {
    for gone in ["new.docx.locked", "new.docx.crypt"] {
        let (mut d, clock, settings, _) = older_state_after(FolderSettings::default(), |d| {
            assert!(d.fs.user_rename(&path(&doc(5)), &path("new.docx")));
        });
        let id = d
            .folder
            .synced()
            .iter()
            .find(|(_, n)| n.name == "new.docx")
            .map(|(id, _)| *id)
            .expect("the rename was synced before the server went back");
        assert!(d.fs.user_write(&path("new.docx.locked"), &noise(5, 4096)));
        assert!(d.fs.user_write(&path("new.docx.crypt"), &noise(6, 4096)));
        assert!(d.fs.user_delete(&path("new.docx")));
        reanchor(&mut d, &clock, &settings);
        assert_eq!(d.folder.suspicious_files(), 2, "{gone}");
        assert!(d.fs.user_delete(&path(gone)));
        clock.advance(settings.delete_delay_ms + 1);
        settle(&mut d, &clock, &settings);
        assert_eq!(d.folder.suspicious_files(), 1, "{gone}");
        assert!(
            d.folder.remote().contains(&id),
            "the other copy keeps the original's delete held ({gone} gone)"
        );
    }
}

/// [`files_got_back_before_a_reanchor_come_back_instead_of_being_deleted`] with the person
/// taking longer than the delay of a delete before confirming again: what keeps the files is
/// that they wait to come back, not that their deletes were seen a moment ago.
#[test]
fn files_got_back_long_before_a_reanchor_come_back_too() {
    let (mut d, clock, settings, _) = after_older_state();
    encrypt(&d, 0..SUSPICIOUS_THRESHOLD);
    assert_eq!(
        try_reanchor(&mut d, &clock, &settings),
        Ok(ReanchorOutcome::StoppedSuspicious)
    );
    assert_eq!(get_back(&mut d, &clock, &settings), SUSPICIOUS_THRESHOLD);
    round(&mut d, &clock, &settings);
    assert_eq!(
        d.folder.state(),
        FolderState::Stopped(StopReason::OlderState)
    );
    clock.advance(settings.delete_delay_ms + 1);
    reanchor(&mut d, &clock, &settings);
    settle(&mut d, &clock, &settings);
    assert_eq!(d.folder.state(), FolderState::Active);
    assert!(
        d.folder.meta().held.is_empty(),
        "{:?}",
        d.folder.meta().held
    );
    for i in 0..SUSPICIOUS_THRESHOLD {
        assert!(
            remote_doc(&d, &doc(i)).is_some(),
            "{} on the server",
            doc(i)
        );
        assert_eq!(
            d.fs.read_all(&path(&doc(i))).as_deref(),
            Some(original(i).as_slice()),
            "{} back on the disk",
            doc(i)
        );
    }
}

/// An encrypted copy written and its original deleted before the server went back, longer ago
/// than the delay of a delete and within the copy's window: the re-anchor keeps the original on
/// the server all the same.
#[test]
fn the_original_of_an_older_encrypted_copy_stays_in_a_reanchor() {
    let copy = format!("{}.locked", doc(10));
    let (mut d, clock, settings, _) = older_state_after(FolderSettings::default(), |d| {
        assert!(d.fs.user_write(&path("later.txt"), b"lost by the server"));
        assert!(d.fs.user_write(&path(&copy), &noise(10, 4096)));
        assert!(d.fs.user_delete(&path(&doc(10))));
    });
    assert_eq!(d.folder.suspicious_files(), 1);
    clock.advance(settings.delete_delay_ms + 1);
    reanchor(&mut d, &clock, &settings);
    assert!(remote_doc(&d, &doc(10)).is_some(), "the original stays");
    assert!(remote_doc(&d, &copy).is_none(), "the copy stays here");
}

/// The server took the re-anchor commit, but its answer was lost: the folder waits for the
/// person again, and the re-anchor they confirm once more goes out on top of it. No dead end,
/// nothing encrypted on the server.
#[test]
fn a_reanchor_whose_answer_was_lost_goes_out_when_confirmed_again() {
    let (mut d, clock, settings, _) = after_older_state();
    encrypt(&d, 0..3);
    d.shared.borrow_mut().lose_next_commit_reply = true;
    let head = d.shared.borrow().head(&FOLDER);
    assert!(try_reanchor(&mut d, &clock, &settings).is_err());
    assert_ne!(d.shared.borrow().head(&FOLDER), head, "the server took it");
    assert_eq!(
        d.folder.state(),
        FolderState::Stopped(StopReason::OlderState)
    );
    round(&mut d, &clock, &settings);
    assert_eq!(
        d.folder.state(),
        FolderState::Stopped(StopReason::OlderState)
    );
    reanchor(&mut d, &clock, &settings);
    settle(&mut d, &clock, &settings);
    assert_eq!(d.folder.state(), FolderState::Active);
    assert_eq!(d.folder.remote().count_files(), 31);
    assert!(remote_doc(&d, "later.txt").is_some());
    assert_eq!(d.folder.suspicious_files(), 3);
    for i in 0..3 {
        assert_eq!(
            d.fs.read_all(&path(&doc(i))).as_deref(),
            Some(noise(i, 8192).as_slice()),
            "{} stays here for the decision",
            doc(i)
        );
    }
}

/// A delete seen right before the re-anchor waits for its delay there as in every round (a move
/// within the delay stays a move): the re-anchor keeps the file on the server.
#[test]
fn a_delete_seen_just_before_a_reanchor_waits_for_its_delay() {
    let (mut d, clock, settings, _) = after_older_state();
    assert!(d.fs.user_delete(&path(&doc(3))));
    reanchor(&mut d, &clock, &settings);
    assert!(remote_doc(&d, &doc(3)).is_some(), "the delete waits");
    clock.advance(settings.delete_delay_ms + 1);
    settle(&mut d, &clock, &settings);
    assert!(remote_doc(&d, &doc(3)).is_none(), "then it goes out");
}

/// The deletes a re-anchor published count in the mass delete guard's window, as those of a
/// round do: a few more right after it reach the threshold together with them and are held.
#[test]
fn the_deletes_of_a_reanchor_count_for_the_mass_delete_guard() {
    let settings = FolderSettings {
        mass_delete_threshold: 10,
        ..FolderSettings::default()
    };
    let (mut d, clock, settings, _) = older_state_after(settings, |d| {
        assert!(d.fs.user_write(&path("later.txt"), b"lost by the server"));
        for i in 0..6 {
            assert!(d.fs.user_delete(&path(&doc(i))));
        }
    });
    clock.advance(settings.delete_delay_ms + 1);
    reanchor(&mut d, &clock, &settings);
    assert!(
        d.folder.meta().held.is_empty(),
        "six stay below the threshold"
    );
    for i in 0..6 {
        assert!(remote_doc(&d, &doc(i)).is_none(), "{} went out", doc(i));
    }
    for i in 6..11 {
        assert!(d.fs.user_delete(&path(&doc(i))));
    }
    round(&mut d, &clock, &settings);
    clock.advance(settings.delete_delay_ms + 1);
    settle(&mut d, &clock, &settings);
    assert_eq!(d.folder.meta().held.len(), 5, "held with the six before");
    for i in 6..11 {
        assert!(remote_doc(&d, &doc(i)).is_some(), "{} stays", doc(i));
    }
}
