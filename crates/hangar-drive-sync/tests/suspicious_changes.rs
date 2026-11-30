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
use hangar_drive_sync::folder::{
    Ctx, FolderSettings, FolderState, FolderSync, RoundReport, StopReason, SUSPICIOUS_THRESHOLD,
    SUSPICIOUS_WINDOW_MS,
};
use hangar_drive_sync::memory::{
    ManualClock, MemFs, MemKeychain, MemServer, MemStore, SeededRandom,
};
use hangar_drive_sync::ports::{SaveBatch, Store};
use hangar_drive_sync::tree::{Node, Tree, ROOT};

const ACCOUNT: AccountId = AccountId::from_bytes([0xac; 16]);
const FOLDER: FolderId = FolderId::from_bytes([0xf0; 16]);

struct Dev {
    fs: MemFs,
    store: MemStore,
    keys: MemKeychain,
    server: MemServer,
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
