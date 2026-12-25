//! What the index knows and the disk now holds as something that never syncs (a link, a cloud
//! placeholder, a system file) is held, not deleted (ADR 0001, amendment "entries that stop
//! being syncable").

use hangar_drive_crypto::devicelog::LogDevice;
use hangar_drive_crypto::identity::DeviceIdentity;
use hangar_drive_protocol::ids::{AccountId, DeviceId, FolderId, InviteToken};
use hangar_drive_sync::account::Account;
use hangar_drive_sync::chunker::DynEntropy;
use hangar_drive_sync::folder::{Ctx, FolderSettings, FolderSync, RoundReport};
use hangar_drive_sync::memory::{
    ManualClock, MemFs, MemKeychain, MemServer, MemStore, SeededRandom,
};
use hangar_drive_sync::ports::{EntryType, FileSystem};

const ACCOUNT: AccountId = AccountId::from_bytes([0xac; 16]);
const FOLDER: FolderId = FolderId::from_bytes([0xf1; 16]);
const A: DeviceId = DeviceId::from_bytes([1; 16]);
const B: DeviceId = DeviceId::from_bytes([2; 16]);

struct Dev {
    fs: MemFs,
    store: MemStore,
    keys: MemKeychain,
    server: MemServer,
    rng: SeededRandom,
    account: Account,
    folder: FolderSync,
    settings: FolderSettings,
}

struct World {
    a: Dev,
    b: Dev,
    clock: ManualClock,
}

fn p(names: &[&str]) -> Vec<String> {
    names.iter().map(|s| (*s).to_owned()).collect()
}

fn world() -> World {
    let shared = MemServer::new_shared();
    let mut server_a = MemServer::connect(&shared, A);
    let (mut store_a, mut keys_a, mut rng_a) = (
        MemStore::new(),
        MemKeychain::default(),
        SeededRandom::new(1),
    );
    let mut account_a = Account::create(
        &mut server_a,
        &mut keys_a,
        &mut store_a,
        &mut rng_a,
        0,
        InviteToken::from_bytes([9; 16]),
        ACCOUNT,
        A,
        "Laptop",
        None,
    )
    .unwrap();
    account_a
        .create_folder(&mut server_a, &mut store_a, FOLDER, "Docs", &mut rng_a)
        .unwrap();
    let mut rng_b = SeededRandom::new(11);
    let identity = DeviceIdentity::generate(&mut DynEntropy(&mut rng_b)).unwrap();
    account_a
        .add_device(
            &mut server_a,
            &mut store_a,
            LogDevice::of(&identity, &ACCOUNT, B, false),
            "Desktop",
            0,
            &mut rng_a,
        )
        .unwrap();
    account_a
        .refresh(&mut server_a, &mut keys_a, &mut store_a)
        .unwrap();
    let mut server_b = MemServer::connect(&shared, B);
    let (mut store_b, mut keys_b) = (MemStore::new(), MemKeychain::default());
    let account_b = Account::join(
        &mut server_b,
        &mut keys_b,
        &mut store_b,
        identity,
        ACCOUNT,
        B,
        "Desktop",
        &[],
    )
    .unwrap();
    let dev = |fs: MemFs,
               store: MemStore,
               keys: MemKeychain,
               server: MemServer,
               rng: SeededRandom,
               account: Account,
               settings: FolderSettings| {
        let folder = FolderSync::new(&account, FOLDER, "Docs");
        folder.write_marker(&fs).unwrap();
        Dev {
            fs,
            store,
            keys,
            server,
            rng,
            account,
            folder,
            settings,
        }
    };
    World {
        a: dev(
            MemFs::new(true),
            store_a,
            keys_a,
            server_a,
            rng_a,
            account_a,
            FolderSettings::default(),
        ),
        b: dev(
            MemFs::new(true),
            store_b,
            keys_b,
            server_b,
            rng_b,
            account_b,
            FolderSettings::default(),
        ),
        clock: ManualClock::at(1_795_651_200_000),
    }
}

fn round(d: &mut Dev, clock: &ManualClock) -> RoundReport {
    d.folder.request_full_scan();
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
        settings: &d.settings,
    };
    d.folder.round(&mut cx).unwrap()
}

const KINDS: [EntryType; 4] = [
    EntryType::Symlink,
    EntryType::Reparse,
    EntryType::System,
    EntryType::Other,
];

/// One pass of a device, once any delete delay is over, without asking for a full scan.
fn pass(d: &mut Dev, clock: &ManualClock) -> RoundReport {
    clock.advance(60_000);
    let refreshed = d.account.refresh(&mut d.server, &mut d.keys, &mut d.store);
    // Offline, the pass works with what the device knows.
    assert!(refreshed.is_ok() || !d.server.state().online);
    let mut cx = Ctx {
        account: &mut d.account,
        server: &mut d.server,
        keychain: &mut d.keys,
        fs: &d.fs,
        store: &mut d.store,
        clock,
        entropy: &mut d.rng,
        settings: &d.settings,
    };
    d.folder.round(&mut cx).unwrap()
}

/// Two full scans, each past the delete delay: a delete that is going to happen has happened.
fn settle(d: &mut Dev, clock: &ManualClock) {
    for _ in 0..3 {
        d.folder.request_full_scan();
        pass(d, clock);
    }
}

fn exchange(w: &mut World) {
    settle(&mut w.a, &w.clock);
    settle(&mut w.b, &w.clock);
}

/// Both devices hold `top.txt`, `d/a.txt` and `d/sub/b.txt`.
fn synced() -> World {
    let mut w = world();
    settle(&mut w.a, &w.clock);
    assert!(w.a.fs.user_mkdir(&p(&["d"])));
    assert!(w.a.fs.user_mkdir(&p(&["d", "sub"])));
    for path in [&["top.txt"][..], &["d", "a.txt"], &["d", "sub", "b.txt"]] {
        assert!(w.a.fs.user_write(&p(path), b"one"));
    }
    exchange(&mut w);
    assert_eq!(w.b.folder.local().count_files(), 3);
    w
}

fn content(d: &Dev, path: &[&str]) -> Option<Vec<u8>> {
    d.fs.read_all(&p(path))
}

fn kind(d: &Dev, path: &[&str]) -> Option<EntryType> {
    d.fs.stat(&p(path)).unwrap().map(|s| s.kind)
}

fn listed(d: &Dev) -> Vec<&str> {
    d.folder
        .meta()
        .not_synced
        .iter()
        .map(|(path, _)| path.as_str())
        .collect()
}

#[test]
fn a_synced_file_that_stops_being_syncable_is_not_deleted() {
    for special in KINDS {
        let mut w = synced();
        assert!(w.a.fs.user_replace_with(&p(&["top.txt"]), special));
        exchange(&mut w);
        assert_eq!(
            content(&w.b, &["top.txt"]).as_deref(),
            Some(&b"one"[..]),
            "{special:?}"
        );
        assert_eq!(kind(&w.a, &["top.txt"]), Some(special));
        assert_eq!(listed(&w.a), ["top.txt"]);
        assert!(w.a.folder.in_sync(), "{special:?}");
    }
}

#[test]
fn a_synced_directory_that_stops_being_syncable_keeps_everything_below_it() {
    for special in KINDS {
        let mut w = synced();
        assert!(w.a.fs.user_replace_with(&p(&["d"]), special));
        exchange(&mut w);
        assert_eq!(
            content(&w.b, &["d", "a.txt"]).as_deref(),
            Some(&b"one"[..]),
            "{special:?}"
        );
        assert_eq!(
            content(&w.b, &["d", "sub", "b.txt"]).as_deref(),
            Some(&b"one"[..])
        );
        assert_eq!(listed(&w.a), ["d"]);
    }
}

/// The change notice alone, as the watcher gives it, and the scans after it that take the
/// rest from the index.
#[test]
fn a_partial_scan_holds_it_as_well() {
    let mut w = synced();
    assert!(w.a.fs.user_replace_with(&p(&["d"]), EntryType::Reparse));
    w.a.folder.note_changes([p(&["d"])]);
    pass(&mut w.a, &w.clock);
    w.a.folder.note_changes([p(&["top.txt"])]);
    pass(&mut w.a, &w.clock);
    pass(&mut w.a, &w.clock);
    settle(&mut w.b, &w.clock);
    assert_eq!(
        content(&w.b, &["d", "sub", "b.txt"]).as_deref(),
        Some(&b"one"[..])
    );
}

/// A delete still waiting for its delay is taken back when the link turns up in its place, as
/// when a program removes a file first and makes the link a moment later.
#[test]
fn a_link_made_a_moment_after_the_removal_holds_the_item() {
    let mut w = synced();
    assert!(w.a.fs.user_delete(&p(&["d"])));
    round(&mut w.a, &w.clock);
    assert!(w.a.fs.user_replace_with(&p(&["d"]), EntryType::Symlink));
    exchange(&mut w);
    assert_eq!(
        content(&w.b, &["d", "sub", "b.txt"]).as_deref(),
        Some(&b"one"[..])
    );
}

/// Another device changes and removes held items: nothing is written or removed here, and
/// once the entries are normal again the changes arrive.
#[test]
fn changes_from_elsewhere_leave_what_holds_the_place_alone() {
    let mut w = synced();
    assert!(w.a.fs.user_replace_with(&p(&["d"]), EntryType::Reparse));
    assert!(w
        .a
        .fs
        .user_replace_with(&p(&["top.txt"]), EntryType::Symlink));
    settle(&mut w.a, &w.clock);
    assert!(w.b.fs.user_write(&p(&["d", "a.txt"]), b"two two"));
    assert!(w.b.fs.user_write(&p(&["d", "new.txt"]), b"new"));
    assert!(w.b.fs.user_delete(&p(&["d", "sub"])));
    assert!(w.b.fs.user_delete(&p(&["top.txt"])));
    settle(&mut w.b, &w.clock);
    exchange(&mut w);
    assert_eq!(kind(&w.a, &["d"]), Some(EntryType::Reparse));
    assert_eq!(kind(&w.a, &["top.txt"]), Some(EntryType::Symlink));
    assert!(w.a.folder.in_sync());
    assert!(w.a.folder.meta().cannot_sync.is_empty());
    assert_eq!(
        content(&w.b, &["d", "a.txt"]).as_deref(),
        Some(&b"two two"[..])
    );
    assert_eq!(content(&w.b, &["top.txt"]), None);

    // Back as they were before: the changes of the other device are the newer ones.
    assert!(w.a.fs.user_delete(&p(&["d"])));
    assert!(w.a.fs.user_delete(&p(&["top.txt"])));
    assert!(w.a.fs.user_mkdir(&p(&["d"])));
    assert!(w.a.fs.user_write(&p(&["d", "a.txt"]), b"mine, longer"));
    exchange(&mut w);
    let a = w.a.fs.snapshot();
    assert_eq!(a, w.b.fs.snapshot());
    let has = |text: &[u8]| a.values().any(|v| v.as_deref() == Some(text));
    assert!(has(b"two two") && has(b"mine, longer") && has(b"new"));
}

#[test]
fn a_held_item_moves_with_the_directory_above_it() {
    let mut w = synced();
    assert!(w
        .a
        .fs
        .user_replace_with(&p(&["d", "sub"]), EntryType::Reparse));
    settle(&mut w.a, &w.clock);
    assert!(w.a.fs.user_rename(&p(&["d"]), &p(&["e"])));
    exchange(&mut w);
    assert_eq!(
        content(&w.b, &["e", "sub", "b.txt"]).as_deref(),
        Some(&b"one"[..])
    );
    assert_eq!(content(&w.b, &["d", "a.txt"]), None);
    assert_eq!(listed(&w.a), ["e/sub"]);
}

/// The person moves a file away and leaves a link to it under its old name: a move.
#[test]
fn a_file_moved_away_with_a_link_left_behind_is_a_move() {
    let mut w = synced();
    assert!(w
        .a
        .fs
        .user_rename(&p(&["top.txt"]), &p(&["d", "moved.txt"])));
    assert!(w
        .a
        .fs
        .user_replace_with(&p(&["top.txt"]), EntryType::Symlink));
    exchange(&mut w);
    assert_eq!(
        content(&w.b, &["d", "moved.txt"]).as_deref(),
        Some(&b"one"[..])
    );
    assert_eq!(content(&w.b, &["top.txt"]), None);
    assert_eq!(w.b.folder.local().count_files(), 3);
}

/// Removing what holds the place is removing the entry, and a file back in its place is the
/// same item again.
#[test]
fn removing_the_link_deletes_and_a_file_in_its_place_continues_the_item() {
    let mut w = synced();
    assert!(w
        .a
        .fs
        .user_replace_with(&p(&["top.txt"]), EntryType::Symlink));
    assert!(w
        .a
        .fs
        .user_replace_with(&p(&["d", "a.txt"]), EntryType::Symlink));
    exchange(&mut w);
    assert!(w.a.fs.user_delete(&p(&["top.txt"])));
    assert!(w.a.fs.user_delete(&p(&["d", "a.txt"])));
    assert!(w.a.fs.user_write(&p(&["d", "a.txt"]), b"three"));
    exchange(&mut w);
    assert_eq!(content(&w.b, &["top.txt"]), None);
    assert_eq!(
        content(&w.b, &["d", "a.txt"]).as_deref(),
        Some(&b"three"[..])
    );
    assert_eq!(w.b.folder.local().count_files(), 2);
    assert!(listed(&w.a).is_empty());
}

/// A directory that cannot be read keeps what the index knows below it, also when the
/// directory above it was renamed in the same scan.
#[test]
fn an_unreadable_directory_under_a_renamed_one_keeps_its_files() {
    let mut w = synced();
    assert!(w.a.fs.user_rename(&p(&["d"]), &p(&["e"])));
    w.a.fs.set_locked(&p(&["e", "sub"]), true);
    exchange(&mut w);
    assert_eq!(
        content(&w.b, &["e", "sub", "b.txt"]).as_deref(),
        Some(&b"one"[..])
    );
}

/// Another device removes the directory above a held one: the directory stays on this disk
/// with what holds the place, and nothing comes back on the server.
#[test]
fn a_removed_directory_above_a_held_one_leaves_it_alone() {
    let mut w = synced();
    assert!(w
        .a
        .fs
        .user_replace_with(&p(&["d", "sub"]), EntryType::Reparse));
    settle(&mut w.a, &w.clock);
    assert!(w.b.fs.user_delete(&p(&["d"])));
    exchange(&mut w);
    exchange(&mut w);
    assert_eq!(kind(&w.a, &["d", "sub"]), Some(EntryType::Reparse));
    assert_eq!(content(&w.a, &["d", "a.txt"]), None);
    assert_eq!(kind(&w.b, &["d"]), None);
    assert!(w.a.folder.in_sync());
}

// -- Moves, deletes and links in a row ---------------------------------------------------------

/// One pass after the change notices of the disk, as the watcher gives them.
fn noticed(d: &mut Dev, clock: &ManualClock) {
    d.folder.note_changes(d.fs.take_events());
    pass(d, clock);
}

/// Passes of both devices with the change notices alone, no full scan.
fn exchange_noticed(w: &mut World) {
    for _ in 0..6 {
        noticed(&mut w.a, &w.clock);
        noticed(&mut w.b, &w.clock);
    }
}

fn set_online(w: &World, online: bool) {
    w.a.server.state().online = online;
}

/// The app of a device starts again: only the index is left.
fn restart(d: &mut Dev) {
    d.folder = FolderSync::load(&d.account, FOLDER, &d.store)
        .unwrap()
        .unwrap();
}

/// How many files of the device hold `text`.
fn copies(d: &Dev, text: &[u8]) -> usize {
    d.fs.snapshot()
        .values()
        .filter(|v| v.as_deref() == Some(text))
        .count()
}

/// Both devices up to date with `d/a.txt` holding "a" and `d/sub/b.txt` holding "b".
fn synced_apart() -> World {
    let mut w = synced();
    assert!(w.a.fs.user_write(&p(&["d", "a.txt"]), b"a"));
    assert!(w.a.fs.user_write(&p(&["d", "sub", "b.txt"]), b"b"));
    exchange(&mut w);
    w.a.fs.take_events();
    w.b.fs.take_events();
    w
}

/// Offline, a synced file is moved into a directory no other device knows yet, which then
/// becomes a link: the move never went out, and neither may a delete. The server keeps the file
/// at its old place, and the new directory stays here.
#[test]
fn a_file_moved_into_a_new_directory_that_becomes_a_link_is_not_deleted() {
    for restarted in [false, true] {
        let mut w = synced_apart();
        set_online(&w, false);
        assert!(w.a.fs.user_mkdir(&p(&["new"])));
        assert!(w
            .a
            .fs
            .user_rename(&p(&["d", "a.txt"]), &p(&["new", "a.txt"])));
        noticed(&mut w.a, &w.clock);
        assert!(w.a.fs.user_replace_with(&p(&["new"]), EntryType::Reparse));
        if restarted {
            restart(&mut w.a);
        }
        noticed(&mut w.a, &w.clock);
        set_online(&w, true);
        exchange(&mut w);
        assert_eq!(content(&w.b, &["d", "a.txt"]).as_deref(), Some(&b"a"[..]));
        assert_eq!(kind(&w.b, &["new"]), None);
        assert_eq!(kind(&w.a, &["new"]), Some(EntryType::Reparse));
        assert!(w.a.folder.in_sync() && w.b.folder.in_sync());

        // The directory back as it was: now the move goes out.
        assert!(w.a.fs.user_delete(&p(&["new"])));
        assert!(w.a.fs.user_mkdir(&p(&["new"])));
        assert!(w.a.fs.user_write(&p(&["new", "a.txt"]), b"a"));
        exchange(&mut w);
        exchange(&mut w);
        assert_eq!(w.a.fs.snapshot(), w.b.fs.snapshot());
        assert_eq!(copies(&w.b, b"a"), 1);
    }
}

/// The same with a whole directory moved into the new one.
#[test]
fn a_directory_moved_into_a_new_one_that_becomes_a_link_is_not_deleted() {
    for restarted in [false, true] {
        let mut w = synced_apart();
        set_online(&w, false);
        assert!(w.a.fs.user_mkdir(&p(&["new"])));
        assert!(w.a.fs.user_rename(&p(&["d"]), &p(&["new", "d"])));
        noticed(&mut w.a, &w.clock);
        assert!(w.a.fs.user_replace_with(&p(&["new"]), EntryType::Reparse));
        if restarted {
            restart(&mut w.a);
        }
        noticed(&mut w.a, &w.clock);
        set_online(&w, true);
        exchange(&mut w);
        assert_eq!(content(&w.b, &["d", "a.txt"]).as_deref(), Some(&b"a"[..]));
        assert_eq!(
            content(&w.b, &["d", "sub", "b.txt"]).as_deref(),
            Some(&b"b"[..])
        );
        assert_eq!(kind(&w.b, &["new"]), None);
        assert!(w.a.folder.in_sync() && w.b.folder.in_sync());
    }
}

/// The new directory lies inside a synced one, and the synced one becomes the link.
#[test]
fn a_new_directory_below_the_link_keeps_what_was_moved_into_it() {
    let mut w = synced_apart();
    set_online(&w, false);
    assert!(w.a.fs.user_mkdir(&p(&["d", "new"])));
    assert!(w
        .a
        .fs
        .user_rename(&p(&["top.txt"]), &p(&["d", "new", "top.txt"])));
    noticed(&mut w.a, &w.clock);
    assert!(w.a.fs.user_replace_with(&p(&["d"]), EntryType::Reparse));
    noticed(&mut w.a, &w.clock);
    set_online(&w, true);
    exchange(&mut w);
    assert_eq!(content(&w.b, &["top.txt"]).as_deref(), Some(&b"one"[..]));
    assert_eq!(w.b.folder.local().count_files(), 3);
    assert!(w.a.folder.in_sync() && w.b.folder.in_sync());
}

/// The directory the held file came from is deleted here. The server keeps it for the file; it
/// comes back to this disk only once another device puts something else into it.
#[test]
fn a_directory_deleted_here_that_a_held_file_came_from_still_takes_new_files() {
    let mut w = synced_apart();
    set_online(&w, false);
    assert!(w.a.fs.user_mkdir(&p(&["new"])));
    assert!(w
        .a
        .fs
        .user_rename(&p(&["d", "a.txt"]), &p(&["new", "a.txt"])));
    assert!(w.a.fs.user_delete(&p(&["d"])));
    noticed(&mut w.a, &w.clock);
    assert!(w.a.fs.user_replace_with(&p(&["new"]), EntryType::Reparse));
    noticed(&mut w.a, &w.clock);
    set_online(&w, true);
    exchange(&mut w);
    assert_eq!(content(&w.b, &["d", "a.txt"]).as_deref(), Some(&b"a"[..]));
    assert_eq!(content(&w.b, &["d", "sub", "b.txt"]), None);
    assert_eq!(kind(&w.a, &["d"]), None);
    assert!(w.a.folder.in_sync() && w.b.folder.in_sync());

    assert!(w.b.fs.user_write(&p(&["d", "fresh.txt"]), b"fresh"));
    exchange(&mut w);
    exchange(&mut w);
    assert_eq!(
        content(&w.a, &["d", "fresh.txt"]).as_deref(),
        Some(&b"fresh"[..])
    );
    assert_eq!(content(&w.a, &["d", "a.txt"]), None);
    assert!(w.a.folder.in_sync() && w.b.folder.in_sync());
}

/// Another device deletes the directory a held file came from, with the file: nothing comes
/// back, and the folder stays in sync, also after a new start.
#[test]
fn the_old_directory_of_a_held_file_deleted_elsewhere_stays_deleted() {
    let mut w = synced_apart();
    set_online(&w, false);
    assert!(w.a.fs.user_mkdir(&p(&["new"])));
    assert!(w
        .a
        .fs
        .user_rename(&p(&["d", "a.txt"]), &p(&["new", "a.txt"])));
    noticed(&mut w.a, &w.clock);
    assert!(w.a.fs.user_replace_with(&p(&["new"]), EntryType::Reparse));
    noticed(&mut w.a, &w.clock);
    set_online(&w, true);
    exchange(&mut w);
    assert!(w.b.fs.user_delete(&p(&["d"])));
    settle(&mut w.b, &w.clock);
    exchange(&mut w);
    restart(&mut w.a);
    exchange(&mut w);
    assert_eq!(kind(&w.a, &["d"]), None);
    assert_eq!(kind(&w.b, &["d"]), None);
    assert_eq!(kind(&w.a, &["new"]), Some(EntryType::Reparse));
    assert!(w.a.folder.in_sync() && w.b.folder.in_sync());
}

/// A directory renamed with a link left at its old name is only moved: what is deleted below it
/// afterwards is deleted, without waiting for a full scan.
#[test]
fn a_delete_below_a_directory_moved_away_from_a_link_goes_out() {
    for scanned_between in [false, true] {
        let mut w = synced_apart();
        set_online(&w, false);
        assert!(w.a.fs.user_rename(&p(&["d"]), &p(&["e"])));
        assert!(w.a.fs.user_replace_with(&p(&["d"]), EntryType::Symlink));
        if scanned_between {
            noticed(&mut w.a, &w.clock);
        }
        assert!(w.a.fs.user_delete(&p(&["e", "a.txt"])));
        noticed(&mut w.a, &w.clock);
        set_online(&w, true);
        exchange_noticed(&mut w);
        assert_eq!(copies(&w.b, b"a"), 0, "between {scanned_between}");
        assert_eq!(
            content(&w.b, &["e", "sub", "b.txt"]).as_deref(),
            Some(&b"b"[..])
        );
        assert!(w.a.folder.in_sync() && w.b.folder.in_sync());
    }
}

/// The same online, with the rename, the link and the delete found by one scan.
#[test]
fn a_rename_a_link_and_a_delete_in_one_scan_all_go_out() {
    let mut w = synced_apart();
    assert!(w.a.fs.user_rename(&p(&["d"]), &p(&["e"])));
    assert!(w.a.fs.user_replace_with(&p(&["d"]), EntryType::Symlink));
    assert!(w.a.fs.user_delete(&p(&["e", "a.txt"])));
    exchange_noticed(&mut w);
    assert_eq!(copies(&w.b, b"a"), 0);
    assert_eq!(kind(&w.b, &["d"]), None);
    assert_eq!(
        content(&w.b, &["e", "sub", "b.txt"]).as_deref(),
        Some(&b"b"[..])
    );
}

/// A directory takes the name of a file deleted below the moved one: no conflict copy.
#[test]
fn a_directory_in_place_of_a_file_below_a_moved_one_gets_its_name() {
    let mut w = synced_apart();
    set_online(&w, false);
    assert!(w.a.fs.user_rename(&p(&["d"]), &p(&["e"])));
    assert!(w.a.fs.user_replace_with(&p(&["d"]), EntryType::Symlink));
    noticed(&mut w.a, &w.clock);
    assert!(w.a.fs.user_delete(&p(&["e", "a.txt"])));
    assert!(w.a.fs.user_mkdir(&p(&["e", "a.txt"])));
    assert!(w.a.fs.user_write(&p(&["e", "a.txt", "in"]), b"inner"));
    noticed(&mut w.a, &w.clock);
    set_online(&w, true);
    exchange_noticed(&mut w);
    exchange(&mut w);
    for d in [&w.a, &w.b] {
        assert_eq!(
            content(d, &["e", "a.txt", "in"]).as_deref(),
            Some(&b"inner"[..])
        );
        assert_eq!(copies(d, b"a"), 0);
        assert_eq!(d.folder.local().count_files(), 3);
    }
}

/// On a disk that does not tell case apart, a link `D` stands at the place of `d`.
#[test]
fn a_link_in_another_case_holds_the_place_where_case_makes_no_difference() {
    let mut w = synced_apart();
    assert!(w.a.fs.user_delete(&p(&["d"])));
    assert!(w.a.fs.user_replace_with(&p(&["D"]), EntryType::Reparse));
    exchange(&mut w);
    restart(&mut w.a);
    exchange(&mut w);
    assert_eq!(content(&w.b, &["d", "a.txt"]).as_deref(), Some(&b"a"[..]));
    assert_eq!(
        content(&w.b, &["d", "sub", "b.txt"]).as_deref(),
        Some(&b"b"[..])
    );
    assert_eq!(listed(&w.a), ["D"]);
    assert!(w.a.folder.in_sync() && w.b.folder.in_sync());

    // Another device's changes there wait as well.
    assert!(w.b.fs.user_write(&p(&["d", "a.txt"]), b"changed"));
    exchange(&mut w);
    assert_eq!(kind(&w.a, &["D"]), Some(EntryType::Reparse));
    assert!(w.a.folder.in_sync());
}

/// Where case makes a difference, a link `D` says nothing about `d`.
#[test]
fn a_link_in_another_case_holds_nothing_where_case_makes_a_difference() {
    let mut w = world();
    w.a.fs = MemFs::new(false);
    w.a.folder.write_marker(&w.a.fs).unwrap();
    assert!(w.a.fs.user_mkdir(&p(&["d"])));
    assert!(w.a.fs.user_write(&p(&["d", "a.txt"]), b"a"));
    exchange(&mut w);
    assert!(w.a.fs.user_replace_with(&p(&["D"]), EntryType::Symlink));
    exchange(&mut w);
    assert!(w.b.fs.user_write(&p(&["d", "a.txt"]), b"changed"));
    exchange(&mut w);
    exchange(&mut w);
    assert_eq!(
        content(&w.a, &["d", "a.txt"]).as_deref(),
        Some(&b"changed"[..])
    );
    assert!(w.a.fs.user_delete(&p(&["d"])));
    exchange(&mut w);
    assert_eq!(kind(&w.b, &["d"]), None);
}

/// Another device renames the held directory and gives its name to a new one. There is no room
/// for that one here: it is named, the rest goes on, and it arrives once the link is gone.
#[test]
fn a_new_directory_under_the_name_of_a_held_one_is_named_and_waits() {
    let mut w = synced_apart();
    assert!(w.a.fs.user_replace_with(&p(&["d"]), EntryType::Reparse));
    settle(&mut w.a, &w.clock);
    assert!(w.b.fs.user_rename(&p(&["d"]), &p(&["f"])));
    assert!(w.b.fs.user_mkdir(&p(&["d"])));
    assert!(w.b.fs.user_write(&p(&["d", "n.txt"]), b"n"));
    settle(&mut w.b, &w.clock);
    exchange(&mut w);
    let report = pass(&mut w.a, &w.clock);
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    let remote = w.a.folder.remote();
    let named: Vec<_> =
        w.a.folder
            .cannot_sync()
            .keys()
            .map(|id| remote.path_string(id).unwrap())
            .collect();
    assert_eq!(named, ["d"]);
    assert!(w.a.folder.in_sync());

    assert!(w.b.fs.user_write(&p(&["other.txt"]), b"other"));
    assert!(w.a.fs.user_write(&p(&["mine.txt"]), b"mine"));
    exchange(&mut w);
    exchange(&mut w);
    assert!(content(&w.a, &["other.txt"]).is_some());
    assert!(content(&w.b, &["mine.txt"]).is_some());

    assert!(w.a.fs.user_rename(&p(&["d"]), &p(&["elsewhere"])));
    exchange(&mut w);
    exchange(&mut w);
    assert_eq!(content(&w.a, &["d", "n.txt"]).as_deref(), Some(&b"n"[..]));
    assert!(w.a.folder.cannot_sync().is_empty());
}

/// A held entry stays held while the directory above it cannot be read, also after a new start:
/// a move that never went out does not go out meanwhile, and what another device deletes or
/// changes is not tried here.
#[test]
fn a_held_entry_stays_held_below_an_unreadable_directory() {
    let mut w = synced_apart();
    assert!(w
        .a
        .fs
        .user_replace_with(&p(&["d", "sub"]), EntryType::Reparse));
    exchange(&mut w);
    w.a.fs.set_locked(&p(&["d"]), true);
    settle(&mut w.a, &w.clock);
    restart(&mut w.a);
    assert!(w.b.fs.user_write(&p(&["d", "sub", "b.txt"]), b"changed"));
    settle(&mut w.b, &w.clock);
    settle(&mut w.a, &w.clock);
    let report = pass(&mut w.a, &w.clock);
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    assert!(w.a.folder.in_sync());
    assert_eq!(listed(&w.a), ["d/sub"]);
    w.a.fs.set_locked(&p(&["d"]), false);
    exchange(&mut w);
    assert_eq!(
        content(&w.b, &["d", "sub", "b.txt"]).as_deref(),
        Some(&b"changed"[..])
    );
    assert_eq!(kind(&w.a, &["d", "sub"]), Some(EntryType::Reparse));
}

/// A link that went with its directory holds nothing: another device's file at that place
/// arrives, and so do its later versions.
#[test]
fn a_link_gone_with_its_directory_holds_nothing_later() {
    let mut w = synced_apart();
    let place = p(&["d", "sub", "l"]);
    assert!(w.a.fs.user_write(&place, b"0"));
    assert!(w.a.fs.user_replace_with(&place, EntryType::Symlink));
    exchange(&mut w);
    w.a.fs.take_events();
    w.b.fs.take_events();
    assert!(w.a.fs.user_delete(&p(&["d"])));
    exchange_noticed(&mut w);
    assert!(w.b.fs.user_mkdir(&p(&["d"])));
    assert!(w.b.fs.user_mkdir(&p(&["d", "sub"])));
    for version in [&b"one"[..], b"later"] {
        assert!(w.b.fs.user_write(&place, version));
        // The notices of this device's own writes are lost.
        for _ in 0..3 {
            noticed(&mut w.b, &w.clock);
            w.a.fs.take_events();
            pass(&mut w.a, &w.clock);
        }
        assert_eq!(content(&w.a, &["d", "sub", "l"]).as_deref(), Some(version));
    }
}

/// Another device moves a file below the held directory and gives its old name to something
/// new. The file cannot follow on this disk and keeps its name, so the new entry is named and
/// waits as well.
#[test]
fn a_new_entry_under_the_name_of_a_file_that_moved_below_a_held_one_is_named() {
    let mut w = synced_apart();
    assert!(w.a.fs.user_replace_with(&p(&["d"]), EntryType::Reparse));
    settle(&mut w.a, &w.clock);
    assert!(w.b.fs.user_rename(&p(&["top.txt"]), &p(&["d", "top.txt"])));
    assert!(w.b.fs.user_mkdir(&p(&["top.txt"])));
    assert!(w.b.fs.user_write(&p(&["top.txt", "n.txt"]), b"n"));
    settle(&mut w.b, &w.clock);
    exchange(&mut w);
    let report = pass(&mut w.a, &w.clock);
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    assert_eq!(w.a.folder.cannot_sync().len(), 1);
    assert!(w.a.folder.in_sync());
    assert_eq!(content(&w.a, &["top.txt"]).as_deref(), Some(&b"one"[..]));

    // The directory back: everything arrives where the other device has it.
    assert!(w.a.fs.user_delete(&p(&["d"])));
    assert!(w.a.fs.user_mkdir(&p(&["d"])));
    assert!(w.a.fs.user_mkdir(&p(&["d", "sub"])));
    assert!(w.a.fs.user_write(&p(&["d", "a.txt"]), b"a"));
    assert!(w.a.fs.user_write(&p(&["d", "sub", "b.txt"]), b"b"));
    exchange(&mut w);
    exchange(&mut w);
    assert!(w.a.folder.cannot_sync().is_empty());
    assert_eq!(w.a.fs.snapshot(), w.b.fs.snapshot());
    assert_eq!(copies(&w.b, b"one"), 1);
}

/// Another device moves a directory out from below the held one and adds a file to it. The
/// directory is held here, so the new file waits with it and does not count as outstanding.
#[test]
fn a_new_file_in_a_directory_moved_out_from_below_a_held_one_waits_with_it() {
    let mut w = synced_apart();
    assert!(w.a.fs.user_replace_with(&p(&["d"]), EntryType::Reparse));
    settle(&mut w.a, &w.clock);
    assert!(w.b.fs.user_mkdir(&p(&["e"])));
    assert!(w.b.fs.user_rename(&p(&["d", "sub"]), &p(&["e", "sub"])));
    assert!(w.b.fs.user_write(&p(&["e", "sub", "new.txt"]), b"new"));
    settle(&mut w.b, &w.clock);
    exchange(&mut w);
    assert_eq!(kind(&w.a, &["d"]), Some(EntryType::Reparse));
    assert!(w.a.folder.in_sync());

    // The link gone and the directory back: the move and the new file arrive.
    assert!(w.a.fs.user_delete(&p(&["d"])));
    assert!(w.a.fs.user_mkdir(&p(&["d"])));
    assert!(w.a.fs.user_mkdir(&p(&["d", "sub"])));
    assert!(w.a.fs.user_write(&p(&["d", "a.txt"]), b"a"));
    assert!(w.a.fs.user_write(&p(&["d", "sub", "b.txt"]), b"b"));
    exchange(&mut w);
    exchange(&mut w);
    assert_eq!(w.a.fs.snapshot(), w.b.fs.snapshot());
    assert_eq!(
        content(&w.a, &["e", "sub", "new.txt"]).as_deref(),
        Some(&b"new"[..])
    );
}

/// The held directory comes back as a normal one under the link's spelling: the same items,
/// renamed, without a conflict copy. What becomes a link again after that is held as well.
#[test]
fn a_held_directory_back_under_another_spelling_is_the_same_item() {
    for to in ["D", "d"] {
        for (edited, linked_again) in [(false, false), (true, false), (false, true)] {
            for restarted in [false, true] {
                let case = format!("{to}, edited {edited}, again {linked_again}, {restarted}");
                let mut w = synced_apart();
                let ids = |d: &Dev| -> Vec<_> {
                    let tree = d.folder.remote();
                    let mut ids: Vec<_> = tree.iter().map(|(id, _)| *id).collect();
                    ids.sort();
                    ids
                };
                let before = ids(&w.b);
                assert!(w.a.fs.user_delete(&p(&["d"])));
                assert!(w.a.fs.user_replace_with(&p(&[to]), EntryType::Reparse));
                exchange(&mut w);
                if edited {
                    assert!(w.b.fs.user_write(&p(&["d", "a.txt"]), b"edited"));
                    exchange(&mut w);
                }
                set_online(&w, !linked_again);
                if restarted {
                    restart(&mut w.a);
                }
                assert!(w.a.fs.user_delete(&p(&[to])));
                assert!(w.a.fs.user_mkdir(&p(&[to])));
                assert!(w.a.fs.user_mkdir(&p(&[to, "sub"])));
                assert!(w.a.fs.user_write(&p(&[to, "a.txt"]), b"a"));
                assert!(w.a.fs.user_write(&p(&[to, "sub", "b.txt"]), b"b"));
                noticed(&mut w.a, &w.clock);
                if linked_again {
                    assert!(w
                        .a
                        .fs
                        .user_replace_with(&p(&[to, "a.txt"]), EntryType::Reparse));
                    noticed(&mut w.a, &w.clock);
                }
                set_online(&w, true);
                exchange(&mut w);
                exchange(&mut w);
                let kept: &[u8] = if edited { b"edited" } else { b"a" };
                assert_eq!(copies(&w.b, kept), 1, "{case}");
                assert_eq!(copies(&w.b, b"b"), 1, "{case}");
                assert_eq!(w.b.folder.local().count_files(), 3, "{case}");
                assert_eq!(ids(&w.b), before, "{case}");
                assert!(w.b.fs.stat(&p(&[to])).unwrap().is_some(), "{case}");
                assert!(w.a.folder.in_sync() && w.b.folder.in_sync(), "{case}");
            }
        }
    }
}

/// The same with the directory above it renamed in the same scan, and a file inside spelled
/// otherwise as well.
#[test]
fn a_held_directory_back_under_another_spelling_in_a_renamed_one_is_the_same_item() {
    let mut w = synced_apart();
    let place = p(&["d", "sub"]);
    assert!(w.a.fs.user_replace_with(&place, EntryType::Reparse));
    exchange(&mut w);
    let items = w.b.folder.remote().len();
    assert!(w.a.fs.user_rename(&p(&["d"]), &p(&["e"])));
    assert!(w.a.fs.user_delete(&p(&["e", "sub"])));
    assert!(w.a.fs.user_mkdir(&p(&["e", "SUB"])));
    assert!(w.a.fs.user_write(&p(&["e", "SUB", "B.txt"]), b"b"));
    let id = |w: &World| {
        let tree = w.a.folder.synced();
        let mut files = tree
            .iter()
            .filter(|(_, n)| n.name.eq_ignore_ascii_case("b.txt"));
        files.next().map(|(id, _)| *id)
    };
    let before = id(&w);
    exchange(&mut w);
    exchange(&mut w);
    assert_eq!(id(&w), before);
    assert_eq!(w.b.folder.remote().len(), items);
    assert_eq!(
        content(&w.b, &["e", "SUB", "B.txt"]).as_deref(),
        Some(&b"b"[..])
    );
    assert_eq!(w.a.fs.snapshot(), w.b.fs.snapshot());
}

/// On a disk that tells case apart, a directory `D` made while the link at `d` is taken away is
/// a new one, and `d` is deleted.
#[test]
fn another_spelling_is_a_new_item_where_case_makes_a_difference() {
    let mut w = world();
    w.a.fs = MemFs::new(false);
    w.a.folder.write_marker(&w.a.fs).unwrap();
    assert!(w.a.fs.user_mkdir(&p(&["d"])));
    exchange(&mut w);
    let of = |w: &World| -> Vec<_> {
        let tree = w.a.folder.remote();
        let dirs = tree.iter().filter(|(_, n)| n.is_dir());
        dirs.map(|(id, _)| *id).collect()
    };
    let before = of(&w);
    assert_eq!(before.len(), 1);
    assert!(w.a.fs.user_replace_with(&p(&["d"]), EntryType::Symlink));
    exchange(&mut w);
    assert!(w.a.fs.user_delete(&p(&["d"])));
    assert!(w.a.fs.user_mkdir(&p(&["D"])));
    exchange(&mut w);
    exchange(&mut w);
    let after = of(&w);
    assert_eq!(after.len(), 1);
    assert_ne!(after, before);
}

/// Another device deletes the directory above a held entry and makes a new one of that name.
/// The old one stays here for the held entry, so the new one is named and waits.
#[test]
fn a_new_directory_in_place_of_the_one_above_a_held_entry_is_named_and_waits() {
    for to in ["d", "D"] {
        for at in [&["d", "a.txt"][..], &["d", "sub", "b.txt"], &["d", "sub"]] {
            for seen_between in [false, true] {
                let case = format!("{to}, {at:?}, {seen_between}");
                let mut w = synced_apart();
                assert!(w.a.fs.user_replace_with(&p(at), EntryType::Reparse));
                exchange(&mut w);
                assert!(w.b.fs.user_delete(&p(&["d"])));
                if seen_between {
                    settle(&mut w.b, &w.clock);
                    settle(&mut w.a, &w.clock);
                }
                assert!(w.b.fs.user_mkdir(&p(&[to])));
                assert!(w.b.fs.user_write(&p(&[to, "new.txt"]), b"new"));
                exchange(&mut w);
                exchange(&mut w);
                let report = pass(&mut w.a, &w.clock);
                assert!(report.failed.is_empty(), "{case}: {:?}", report.failed);
                assert!(w.a.folder.in_sync(), "{case}");
                assert_eq!(kind(&w.a, at), Some(EntryType::Reparse), "{case}");
                let waits = copies(&w.a, b"new") == 0;
                assert_eq!(!w.a.folder.cannot_sync().is_empty(), waits, "{case}");

                assert!(w.a.fs.user_delete(&p(at)));
                exchange(&mut w);
                exchange(&mut w);
                assert!(w.a.folder.cannot_sync().is_empty(), "{case}");
                assert_eq!(copies(&w.a, b"new"), 1, "{case}");
                assert_eq!(w.a.fs.snapshot(), w.b.fs.snapshot(), "{case}");
            }
        }
    }
}
