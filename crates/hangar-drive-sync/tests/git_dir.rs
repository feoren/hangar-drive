//! `.git` is never synced, in either direction, and never touched on a disk (ADR 0001,
//! amendment "Git repositories are never synced").
//!
//! Devices of version 0.1.0 synced `.git` like any directory, so the server's trees and the
//! index of an upgraded device can hold it. These tests replay that state with the in-memory
//! ports: device A publishes a tree with `.git` entries as version 0.1.0 did, and the index of
//! every device that ran that version holds them in its synced and local tree.
//!
//! The reserved directory `.hangar-drive` below the root, which devices before version 0.2.3
//! synced the same way, follows the same rules (the last test).

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use hangar_drive_crypto::devicelog::LogDevice;
use hangar_drive_crypto::identity::DeviceIdentity;
use hangar_drive_protocol::ids::{AccountId, CommitId, DeviceId, FolderId, InviteToken, ItemId};
use hangar_drive_sync::account::Account;
use hangar_drive_sync::chunker::DynEntropy;
use hangar_drive_sync::folder::{Ctx, FolderSettings, FolderSync};
use hangar_drive_sync::memory::{
    ManualClock, MemFs, MemKeychain, MemServer, MemStore, SeededRandom, ServerState,
};
use hangar_drive_sync::ports::Clock;
use hangar_drive_sync::tree::{FileVersion, Node, NodeKind, Tree, ROOT};

const ACCOUNT: AccountId = AccountId::from_bytes([0xac; 16]);
const FOLDER: FolderId = FolderId::from_bytes([0xf0; 16]);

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
    /// Two devices of one account sharing one folder; device 0 behaves like Windows and macOS
    /// (case-insensitive), device 1 like Linux.
    fn new(seed: u64) -> World {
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
            .create_folder(
                &mut first_server,
                &mut first_store,
                FOLDER,
                "Docs",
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
            let folder = FolderSync::new(&account, FOLDER, "Docs");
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

    fn sequence(&self) -> u64 {
        self.server.borrow().folder_sequence(&FOLDER)
    }

    /// Runs `f` with the device's context.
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

    /// One round; every other one reads the whole folder, the others what the watcher saw.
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

    /// Every entry on or below `.git` on a device's disk, with its content.
    fn git_on_disk(&self, i: usize) -> BTreeMap<Vec<String>, Option<Vec<u8>>> {
        self.devices[i]
            .fs
            .snapshot()
            .into_iter()
            .filter(|(path, _)| {
                path.iter()
                    .any(|n| hangar_drive_protocol::name::is_git_dir(n))
            })
            .collect()
    }

    fn remote(&self, i: usize) -> &Tree {
        self.devices[i].folder.remote()
    }

    /// Publishes `tree` as device `i` (standing in for a device of version 0.1.0, which
    /// published `.git` like any directory).
    fn publish_as_old_device(&mut self, i: usize, tree: Tree) {
        self.with(i, |folder, cx| folder.publish_tree(cx, tree))
            .expect("publish");
    }

    fn last_head(&self, i: usize) -> CommitId {
        self.devices[i]
            .folder
            .meta()
            .timeline
            .iter()
            .rev()
            .find(|t| !t.side)
            .map(|t| t.commit)
            .expect("a head")
    }
}

fn item(n: u8) -> ItemId {
    ItemId::from_bytes([0x60 + n; 16])
}

fn version_of(tree: &Tree, name: &str) -> FileVersion {
    tree.iter()
        .find_map(|(_, n)| match &n.kind {
            NodeKind::File(v) if n.name == name => Some(*v),
            _ => None,
        })
        .expect("a file of that name")
}

fn dir_id(tree: &Tree, name: &str) -> ItemId {
    tree.iter()
        .find(|(_, n)| n.is_dir() && n.name == name)
        .map(|(id, _)| *id)
        .expect("a directory of that name")
}

fn git_nodes(tree: &Tree) -> Vec<(ItemId, Node)> {
    let ignored = hangar_drive_sync::ignored::ignored_items(
        tree,
        &hangar_drive_sync::exclusions::Excluded::none(),
    );
    tree.iter()
        .filter(|(id, _)| ignored.contains(id))
        .map(|(id, n)| (*id, n.clone()))
        .collect()
}

/// `repo/a.txt`, `repo/b.txt` and `repo/c.txt` synced on both devices; their versions stand in
/// for the content of the `.git` files, which is then on the server already.
fn synced_repo(seed: u64) -> World {
    let mut w = World::new(seed);
    let fs = &w.devices[0].fs;
    assert!(fs.user_mkdir(&p(&["repo"])));
    assert!(fs.user_write(&p(&["repo", "a.txt"]), b"[core]\n\tbare = false\n"));
    assert!(fs.user_write(&p(&["repo", "b.txt"]), b"ref: refs/heads/main\n"));
    assert!(fs.user_write(&p(&["repo", "c.txt"]), b"#!/bin/sh\necho hook\n"));
    w.settle();
    assert_eq!(
        w.devices[1].fs.read_all(&p(&["repo", "b.txt"])).as_deref(),
        Some(&b"ref: refs/heads/main\n"[..])
    );
    w
}

/// The `.git` of `repo/` as version 0.1.0 synced it: on the server, on both disks and in the
/// index of both devices.
fn with_old_git(w: &mut World) -> Vec<(ItemId, Node)> {
    let remote = w.remote(0).clone();
    let repo = dir_id(&remote, "repo");
    let nodes = vec![
        (item(1), Node::dir(repo, ".git")),
        (
            item(2),
            Node::file(item(1), "config", version_of(&remote, "a.txt")),
        ),
        (
            item(3),
            Node::file(item(1), "HEAD", version_of(&remote, "b.txt")),
        ),
        (item(4), Node::dir(item(1), "hooks")),
        (
            item(5),
            Node::file(item(4), "pre-commit", version_of(&remote, "c.txt")),
        ),
    ];
    let mut tree = remote;
    for (id, node) in &nodes {
        tree.insert(*id, node.clone());
    }
    w.publish_as_old_device(0, tree);
    for device in &mut w.devices {
        let fs = &device.fs;
        assert!(fs.user_mkdir(&p(&["repo", ".git"])));
        assert!(fs.user_mkdir(&p(&["repo", ".git", "hooks"])));
        assert!(fs.user_write(&p(&["repo", ".git", "config"]), b"[core]\n\tbare = false\n"));
        assert!(fs.user_write(&p(&["repo", ".git", "HEAD"]), b"ref: refs/heads/main\n"));
        assert!(fs.user_write(
            &p(&["repo", ".git", "hooks", "pre-commit"]),
            b"#!/bin/sh\necho hook\n"
        ));
        fs.take_events();
        for (id, node) in &nodes {
            device
                .folder
                .insert_as_synced_before_upgrade(*id, node.clone());
        }
    }
    // Device B pulls the head with `.git` that it held already.
    w.sync(1, false);
    nodes
}

#[test]
fn an_upgraded_device_carries_old_git_entries_over_and_never_deletes_them() {
    let mut w = synced_repo(2001);
    let nodes = with_old_git(&mut w);
    let git_b = w.git_on_disk(1);
    let git_a = w.git_on_disk(0);
    assert_eq!(git_b.len(), 5);
    let before = w.sequence();

    // Both devices now run this version: full and partial scans, past every delete delay.
    w.settle();
    assert_eq!(
        w.sequence(),
        before,
        "nothing is published: the scan's missing .git is no delete"
    );
    for i in 0..2 {
        assert_eq!(
            git_nodes(w.remote(i)),
            nodes,
            "device {i} keeps them on the server"
        );
        let f = &w.devices[i].folder;
        assert!(f.in_sync(), "device {i} is in sync");
        assert!(f.meta().cannot_sync.is_empty(), "silent on device {i}");
        assert!(
            f.meta().not_synced.is_empty(),
            "no not-synced entry on device {i}"
        );
        assert!(
            f.meta().held.is_empty(),
            "no mass delete question on device {i}"
        );
        assert!(
            git_nodes(f.local()).is_empty(),
            "the scan never holds them on device {i}"
        );
        assert_eq!(f.local_stats().map(|(files, _)| files), Some(3));
    }
    assert_eq!(w.git_on_disk(0), git_a);
    assert_eq!(w.git_on_disk(1), git_b, "device B's .git is byte-identical");

    // Git works in the repository on device A; a real change goes out, and the commit carries
    // the old .git entries over unchanged, so no device of version 0.1.0 deletes its own.
    let fs = &w.devices[0].fs;
    assert!(fs.user_write(
        &p(&["repo", ".git", "config"]),
        b"[core]\n\tfsmonitor = x\n"
    ));
    assert!(fs.user_write(&p(&["repo", ".git", "index"]), b"DIRC"));
    assert!(fs.user_delete(&p(&["repo", ".git", "HEAD"])));
    assert!(fs.user_write(&p(&["repo", "d.txt"]), b"new work"));
    w.settle();
    assert!(w.sequence() > before, "the new file went out");
    assert_eq!(
        w.devices[1].fs.read_all(&p(&["repo", "d.txt"])).as_deref(),
        Some(&b"new work"[..])
    );
    for i in 0..2 {
        assert_eq!(git_nodes(w.remote(i)), nodes, "carried over on device {i}");
        assert!(w.devices[i].folder.in_sync());
    }
    assert_eq!(w.git_on_disk(1), git_b, "device B's .git is byte-identical");
    assert_eq!(
        w.devices[0]
            .fs
            .read_all(&p(&["repo", ".git", "config"]))
            .as_deref(),
        Some(&b"[core]\n\tfsmonitor = x\n"[..]),
        "device A's own .git is never overwritten"
    );
    assert!(w.devices[0]
        .fs
        .read_all(&p(&["repo", ".git", "HEAD"]))
        .is_none());
}

#[test]
fn a_remote_head_with_new_changed_and_deleted_git_entries_changes_nothing_on_disk() {
    let mut w = synced_repo(2002);
    // Device B has its own repository, which it never synced.
    let fs = &w.devices[1].fs;
    assert!(fs.user_mkdir(&p(&["repo", ".git"])));
    assert!(fs.user_write(&p(&["repo", ".git", "config"]), b"local config"));
    assert!(fs.user_write(&p(&["repo", ".git", "HEAD"]), b"local head"));
    assert!(fs.user_write(&p(&[".git"]), b"gitdir: ../elsewhere\n"));
    w.settle();
    let git_b = w.git_on_disk(1);
    assert_eq!(git_b.len(), 4);
    assert!(
        git_nodes(w.remote(0)).is_empty(),
        "device B uploaded no .git"
    );

    // An older device publishes a `.git`: new entries, at the root and in `repo/`.
    let remote = w.remote(0).clone();
    let repo = dir_id(&remote, "repo");
    let mut tree = remote.clone();
    tree.insert(item(1), Node::dir(repo, ".git"));
    tree.insert(
        item(2),
        Node::file(item(1), "config", version_of(&remote, "a.txt")),
    );
    tree.insert(
        item(3),
        Node::file(item(1), "HEAD", version_of(&remote, "b.txt")),
    );
    tree.insert(item(6), Node::dir(ROOT, ".GIT"));
    tree.insert(
        item(7),
        Node::file(item(6), "config", version_of(&remote, "c.txt")),
    );
    w.publish_as_old_device(0, tree.clone());
    let first = w.last_head(0);
    let after_new = w.sequence();
    w.sync(1, true);
    w.sync(1, false);
    assert_eq!(
        w.git_on_disk(1),
        git_b,
        "new .git entries are never written"
    );
    assert_eq!(w.sequence(), after_new, "device B publishes nothing");
    let b = &w.devices[1].folder;
    assert!(b.in_sync());
    assert!(b.meta().cannot_sync.is_empty() && b.meta().not_synced.is_empty());
    assert_eq!(git_nodes(b.remote()), git_nodes(&tree));

    // Then it changes one and deletes another.
    tree.insert(
        item(2),
        Node::file(item(1), "config", version_of(&remote, "c.txt")),
    );
    tree.remove(&item(3));
    w.publish_as_old_device(0, tree.clone());
    let after_change = w.sequence();
    w.clock.advance(60_000);
    w.sync(1, true);
    w.clock.advance(60_000);
    w.sync(1, false);
    assert_eq!(
        w.git_on_disk(1),
        git_b,
        "changed and deleted .git entries are never applied"
    );
    assert_eq!(w.sequence(), after_change, "device B publishes nothing");
    assert!(w.devices[1].folder.in_sync());
    assert!(w.devices[1].folder.meta().incoming_held.is_empty());

    // The history never shows them, and a restore of the folder to the first state keeps the
    // server's current `.git` entries instead of bringing the old ones back.
    let old = w.with(0, |folder, cx| folder.tree_at(cx, &first)).unwrap();
    assert!(git_nodes(&old).is_empty(), "the history leaves .git out");
    assert!(old.iter().any(|(_, n)| n.name == "a.txt"));
    let current = git_nodes(&tree);
    w.with(0, |folder, cx| folder.restore_folder(cx, &first))
        .unwrap();
    w.sync(1, true);
    assert_eq!(
        git_nodes(w.remote(1)),
        current,
        "the restore carries them over"
    );
    assert_eq!(w.git_on_disk(1), git_b);
    assert!(w.devices[1].folder.in_sync());

    // A restore of `repo/` itself keeps them too.
    let repo_item = dir_id(&old, "repo");
    w.with(0, |folder, cx| folder.restore_item(cx, &first, &repo_item))
        .unwrap();
    w.sync(1, true);
    assert_eq!(git_nodes(w.remote(1)), current);
    assert_eq!(w.git_on_disk(1), git_b);
}

#[test]
fn deleting_the_repository_deletes_its_files_but_never_a_local_git() {
    let mut w = synced_repo(2003);
    with_old_git(&mut w);
    w.settle();
    let git_b = w.git_on_disk(1);
    // The person deletes the whole repository on device A: its files go on every device, and
    // with them the `.git` entries of the tree, since nothing is left to hold them.
    assert!(w.devices[0].fs.user_delete(&p(&["repo"])));
    w.settle();
    for i in 0..2 {
        assert!(
            git_nodes(w.remote(i)).is_empty(),
            "gone from the tree on device {i}"
        );
    }
    let b = &w.devices[1].fs;
    assert!(
        b.read_all(&p(&["repo", "a.txt"])).is_none(),
        "the file went"
    );
    assert_eq!(w.git_on_disk(1), git_b, "device B's .git is never deleted");
    // And the folder settles on both devices: no `repo/` left in the tree, none brought back.
    let seq = w.sequence();
    w.settle();
    assert_eq!(seq, w.sequence());
    assert!(w.devices[0].folder.in_sync() && w.devices[1].folder.in_sync());
    assert!(w.devices[0].fs.snapshot().is_empty());
}

/// Device B has its own repository in `repo/` (or a leftover like `Thumbs.db`), device A deletes
/// `repo/`: B removes the synced files, keeps what it never syncs, and settles.
fn delete_settles(seed: u64, leftover: &[&str], content: &[u8]) {
    let mut w = synced_repo(seed);
    let fs = &w.devices[1].fs;
    for len in 2..leftover.len() {
        assert!(fs.user_mkdir(&p(&leftover[..len])));
    }
    assert!(fs.user_write(&p(leftover), content));
    w.settle();
    let kept = w.devices[1].fs.read_all(&p(leftover));
    assert!(w.devices[1].folder.in_sync(), "in sync before");
    assert!(w.devices[0].fs.user_delete(&p(&["repo"])));
    w.settle();
    let seq = w.sequence();
    w.settle();
    assert_eq!(seq, w.sequence(), "nothing moves any more");
    for i in 0..2 {
        assert!(w.devices[i].folder.in_sync(), "device {i} settles");
        assert!(
            !w.remote(i).iter().any(|(_, n)| n.name == "repo"),
            "repo/ is gone from the tree on device {i}"
        );
    }
    assert!(w.devices[1].fs.read_all(&p(&["repo", "a.txt"])).is_none());
    assert_eq!(
        w.devices[1].fs.read_all(&p(leftover)),
        kept,
        "the leftover stays"
    );
    assert!(
        w.devices[0].fs.snapshot().is_empty(),
        "repo/ does not come back on device A"
    );
}

#[test]
fn a_remote_repository_delete_with_a_local_git_settles() {
    delete_settles(3001, &["repo", ".git", "HEAD"], b"local head");
}

#[test]
fn a_remote_directory_delete_with_a_thumbs_db_settles() {
    delete_settles(3002, &["repo", "Thumbs.db"], b"thumbs");
}

#[test]
fn a_remote_delete_of_a_parent_with_a_nested_git_settles() {
    let mut w = World::new(3003);
    let fs = &w.devices[0].fs;
    assert!(fs.user_mkdir(&p(&["a"])));
    assert!(fs.user_mkdir(&p(&["a", "repo"])));
    assert!(fs.user_write(&p(&["a", "repo", "main.rs"]), b"fn main() {}"));
    assert!(fs.user_write(&p(&["a", "notes.txt"]), b"notes"));
    w.settle();
    let fs = &w.devices[1].fs;
    assert!(fs.user_mkdir(&p(&["a", "repo", ".git"])));
    assert!(fs.user_write(&p(&["a", "repo", ".git", "HEAD"]), b"local head"));
    w.settle();
    let git_b = w.git_on_disk(1);
    assert!(w.devices[0].fs.user_delete(&p(&["a"])));
    w.settle();
    let seq = w.sequence();
    w.settle();
    assert_eq!(seq, w.sequence());
    assert!(w.devices[0].folder.in_sync() && w.devices[1].folder.in_sync());
    assert_eq!(w.git_on_disk(1), git_b);
    assert!(w.devices[1].fs.read_all(&p(&["a", "notes.txt"])).is_none());
    assert!(w.devices[0].fs.snapshot().is_empty());
}

#[test]
fn a_directory_with_git_and_an_unscanned_real_file_is_never_taken_as_deleted() {
    let mut w = synced_repo(3004);
    let fs = &w.devices[1].fs;
    assert!(fs.user_mkdir(&p(&["repo", ".git"])));
    assert!(fs.user_write(&p(&["repo", ".git", "HEAD"]), b"local head"));
    w.settle();
    assert!(w.devices[0].fs.user_delete(&p(&["repo"])));
    w.clock.advance(60_000);
    w.sync(0, true);
    // A new file on device B that no scan has seen yet when the delete arrives.
    assert!(w.devices[1]
        .fs
        .user_write(&p(&["repo", "new.txt"]), b"unsaved work"));
    w.devices[1].fs.take_events();
    w.clock.advance(60_000);
    w.with(1, |folder, cx| folder.round(cx)).expect("round");
    assert_eq!(
        w.devices[1]
            .fs
            .read_all(&p(&["repo", "new.txt"]))
            .as_deref(),
        Some(&b"unsaved work"[..])
    );
    // The next scans find it, and it syncs with its directory.
    w.settle();
    assert_eq!(
        w.devices[0]
            .fs
            .read_all(&p(&["repo", "new.txt"]))
            .as_deref(),
        Some(&b"unsaved work"[..])
    );
    assert!(w.devices[0].folder.in_sync() && w.devices[1].folder.in_sync());
    assert!(w.git_on_disk(0).is_empty(), "the .git of B never reaches A");
}

#[test]
fn a_new_directory_with_only_git_syncs_with_its_first_real_file() {
    let mut w = World::new(3005);
    let fs = &w.devices[0].fs;
    assert!(fs.user_mkdir(&p(&["fresh"])));
    assert!(fs.user_mkdir(&p(&["fresh", ".git"])));
    assert!(fs.user_write(&p(&["fresh", ".git", "HEAD"]), b"ref"));
    assert!(fs.user_mkdir(&p(&["empty"])));
    w.settle();
    let b = w.devices[1].fs.snapshot();
    assert!(
        b.contains_key(&p(&["empty"])),
        "a real empty directory syncs"
    );
    assert!(!b.contains_key(&p(&["fresh"])), "one with only .git waits");
    assert!(w.devices[0].folder.in_sync());
    assert!(w.devices[0].fs.user_write(&p(&["fresh", "README"]), b"hi"));
    w.settle();
    assert_eq!(
        w.devices[1]
            .fs
            .read_all(&p(&["fresh", "README"]))
            .as_deref(),
        Some(&b"hi"[..])
    );
    assert!(w.git_on_disk(1).is_empty());
}

/// Publishes `n` old `.git` files below `docs/` as version 0.1.0 did and puts them into both
/// indexes, then lets a day pass, so the file counts of the guard's window are all after it.
fn old_git_files(w: &mut World, n: u16) {
    let remote = w.remote(0).clone();
    let docs = dir_id(&remote, "docs");
    let v = version_of(&remote, "f0.txt");
    let git = ItemId::from_bytes([0x70; 16]);
    let mut nodes = vec![(git, Node::dir(docs, ".git"))];
    for i in 0..n {
        let mut b = [0x71; 16];
        b[0] = (i >> 8) as u8;
        b[1] = i as u8;
        nodes.push((ItemId::from_bytes(b), Node::file(git, format!("o{i}"), v)));
    }
    let mut tree = remote;
    for (id, node) in &nodes {
        tree.insert(*id, node.clone());
    }
    w.publish_as_old_device(0, tree);
    for device in &mut w.devices {
        for (id, node) in &nodes {
            device
                .folder
                .insert_as_synced_before_upgrade(*id, node.clone());
        }
    }
    w.clock.advance(25 * 60 * 60 * 1000);
    w.settle();
}

/// `real` files in `docs/` and `old` old `.git` files beside them; an old device deletes the
/// first `deleted` real files. Returns how many device B holds back.
fn incoming_held_with_old_git(seed: u64, real: u32, old: u16, deleted: u32) -> usize {
    let mut w = World::new(seed);
    let fs = &w.devices[0].fs;
    assert!(fs.user_mkdir(&p(&["docs"])));
    for i in 0..real {
        let name = format!("f{i}.txt");
        assert!(fs.user_write(&p(&["docs", &name]), format!("file {i}").as_bytes()));
    }
    w.settle();
    old_git_files(&mut w, old);
    let mut gone = w.remote(0).clone();
    let ids: Vec<ItemId> = gone
        .iter()
        .filter(|(_, n)| {
            n.name
                .strip_prefix('f')
                .and_then(|s| s.strip_suffix(".txt"))
                .and_then(|s| s.parse::<u32>().ok())
                .is_some_and(|i| i < deleted)
        })
        .map(|(id, _)| *id)
        .collect();
    assert_eq!(ids.len(), deleted as usize);
    for id in &ids {
        gone.remove(id);
    }
    w.publish_as_old_device(0, gone);
    w.sync(1, false);
    assert!(w.devices[1].fs.read_all(&p(&["docs", "f0.txt"])).is_some());
    w.devices[1].folder.meta().incoming_held.len()
}

#[test]
fn old_git_files_do_not_dilute_the_incoming_delete_guard() {
    // 100 of 130 real files is a mass delete, whatever 400 old .git files beside them say.
    assert_eq!(incoming_held_with_old_git(4001, 130, 400, 100), 100);
}

#[test]
fn ten_thousand_old_git_files_do_not_dilute_the_incoming_delete_guard() {
    // 150 of 400 real files is more than a quarter, so it is held; counted with 10,000 hidden
    // .git files it would pass unasked (security review of the `.git` exclusion, M1).
    assert_eq!(incoming_held_with_old_git(4002, 400, 10_000, 150), 150);
}

#[test]
fn an_old_index_loads_without_its_git_entries_in_the_local_tree() {
    let mut w = synced_repo(5001);
    let nodes = with_old_git(&mut w);
    // The index as version 0.1.0 left it: `.git` in the synced and in the local tree.
    let d = &mut w.devices[1];
    for (id, node) in &nodes {
        d.folder.insert_as_synced_before_upgrade(*id, node.clone());
    }
    d.folder.set_paused(false, &mut d.store).expect("save");
    let loaded = FolderSync::load(&d.account, FOLDER, &d.store)
        .expect("load")
        .expect("stored");
    assert!(
        git_nodes(loaded.local()).is_empty(),
        "no command on the local tree reaches .git before the first scan"
    );
    assert_eq!(
        git_nodes(loaded.synced()),
        nodes,
        "the base still carries them"
    );
    assert!(loaded.local().iter().any(|(_, n)| n.name == "a.txt"));
}

#[test]
fn a_directory_an_old_device_renames_to_git_leaves_the_disk_and_the_folder_settles() {
    let mut w = synced_repo(6001);
    let fs = &w.devices[0].fs;
    assert!(fs.user_mkdir(&p(&["work"])));
    assert!(fs.user_write(&p(&["work", "w.txt"]), b"work in progress"));
    w.settle();
    assert!(w.devices[1].fs.read_all(&p(&["work", "w.txt"])).is_some());

    // A device of version 0.1.0 renames `work/` to `repo/.git` and then moves `repo/c.txt`
    // into it: both leave the synced tree for an entry this version never syncs.
    let mut tree = w.remote(0).clone();
    let work = dir_id(&tree, "work");
    let repo = dir_id(&tree, "repo");
    tree.insert(work, Node::dir(repo, ".git"));
    let c = tree
        .iter()
        .find(|(_, n)| n.name == "c.txt")
        .map(|(id, n)| (*id, n.clone()))
        .expect("c.txt");
    tree.insert(
        c.0,
        Node::file(work, "hooks-pre-commit", version_of(&tree, "c.txt")),
    );
    w.publish_as_old_device(0, tree.clone());
    let published = w.sequence();

    w.settle();
    let seq = w.sequence();
    w.settle();
    assert_eq!(seq, w.sequence(), "nothing moves any more");
    assert_eq!(seq, published, "no device publishes anything");
    for i in 0..2 {
        let fs = &w.devices[i].fs;
        assert!(
            fs.read_all(&p(&["work", "w.txt"])).is_none(),
            "work/ left the disk of device {i}"
        );
        assert!(
            !fs.snapshot().contains_key(&p(&["work"])),
            "no empty work/ stays on device {i}"
        );
        assert!(fs.read_all(&p(&["repo", "c.txt"])).is_none());
        assert!(
            w.git_on_disk(i).is_empty(),
            "no .git is written on device {i}"
        );
        assert!(fs.read_all(&p(&["repo", "a.txt"])).is_some());
        let f = &w.devices[i].folder;
        assert!(f.in_sync(), "device {i} is in sync");
        assert!(f.meta().cannot_sync.is_empty(), "silent on device {i}");
        assert_eq!(
            git_nodes(f.remote()),
            git_nodes(&tree),
            "the server keeps the renamed entries on device {i}"
        );
    }
}

#[test]
fn a_large_directory_renamed_to_git_waits_for_the_incoming_delete_guard() {
    let mut w = World::new(6002);
    let fs = &w.devices[0].fs;
    assert!(fs.user_mkdir(&p(&["docs"])));
    for i in 0..150 {
        let name = format!("f{i}.txt");
        assert!(fs.user_write(&p(&["docs", &name]), format!("file {i}").as_bytes()));
    }
    w.settle();
    // Past the long window, so the files count as old ones.
    w.clock.advance(25 * 60 * 60 * 1000);
    w.settle();
    let mut tree = w.remote(0).clone();
    let docs = dir_id(&tree, "docs");
    tree.insert(docs, Node::dir(ROOT, ".git"));
    w.publish_as_old_device(0, tree);
    w.sync(1, false);
    assert!(
        w.devices[1].fs.read_all(&p(&["docs", "f0.txt"])).is_some(),
        "150 files leaving the disk at once wait for the person"
    );
    assert_eq!(
        w.devices[1].folder.meta().incoming_held.len(),
        151,
        "the 150 files and docs/ itself"
    );
    assert!(!w.devices[1].folder.in_sync());
    // "Delete here too": docs/ leaves the disk, and nothing is published.
    let before = w.sequence();
    let d = &mut w.devices[1];
    let revision = d.folder.meta().incoming_revision;
    assert_eq!(
        d.folder
            .approve_incoming(revision, &mut d.store)
            .expect("approve"),
        150
    );
    w.settle();
    assert_eq!(w.sequence(), before);
    let b = &w.devices[1];
    assert!(
        !b.fs.snapshot().contains_key(&p(&["docs"])),
        "docs/ is gone"
    );
    assert!(w.git_on_disk(1).is_empty());
    assert!(b.folder.meta().incoming_held.is_empty());
    assert!(b.folder.meta().incoming_approved.is_empty());
    assert!(b.folder.in_sync());
}

#[test]
fn new_and_changed_files_in_a_directory_renamed_to_git_stay_as_copies() {
    let mut w = synced_repo(6003);
    let fs = &w.devices[0].fs;
    assert!(fs.user_mkdir(&p(&["work"])));
    assert!(fs.user_write(&p(&["work", "w.txt"]), b"first"));
    assert!(fs.user_write(&p(&["work", "old.txt"]), b"untouched"));
    w.settle();
    // Device B changes w.txt and adds new.txt; the old device's rename of work/ to repo/.git
    // arrives before B's next round, which scans both and merges them with the rename.
    let b = &w.devices[1].fs;
    assert!(b.user_write(&p(&["work", "w.txt"]), b"changed on B"));
    assert!(b.user_write(&p(&["work", "new.txt"]), b"new on B"));
    let mut tree = w.remote(0).clone();
    let work = dir_id(&tree, "work");
    let repo = dir_id(&tree, "repo");
    tree.insert(work, Node::dir(repo, ".git"));
    w.publish_as_old_device(0, tree);
    w.settle();
    let seq = w.sequence();
    w.settle();
    assert_eq!(seq, w.sequence(), "nothing moves any more");
    for (i, d) in w.devices.iter().enumerate() {
        let fs = &d.fs;
        assert_eq!(
            fs.read_all(&p(&["work", "w.txt"])).as_deref(),
            Some(&b"changed on B"[..]),
            "B's change stays at its place on device {i}"
        );
        assert_eq!(
            fs.read_all(&p(&["work", "new.txt"])).as_deref(),
            Some(&b"new on B"[..]),
            "B's new file stays at its place on device {i}"
        );
        assert!(
            fs.read_all(&p(&["work", "old.txt"])).is_none(),
            "the untouched file left with the rename on device {i}"
        );
        assert!(fs.read_all(&p(&["repo", ".git", "w.txt"])).is_none());
        assert!(d.folder.in_sync(), "device {i} is in sync");
        assert!(d.folder.meta().incoming_held.is_empty());
    }
    assert!(w.git_on_disk(0).is_empty() && w.git_on_disk(1).is_empty());
}

#[test]
fn restore_on_all_devices_moves_entries_back_out_of_git() {
    let mut w = World::new(6004);
    let fs = &w.devices[0].fs;
    assert!(fs.user_mkdir(&p(&["docs"])));
    for i in 0..150 {
        let name = format!("f{i}.txt");
        assert!(fs.user_write(&p(&["docs", &name]), format!("file {i}").as_bytes()));
    }
    w.settle();
    w.clock.advance(25 * 60 * 60 * 1000);
    w.settle();
    let mut tree = w.remote(0).clone();
    let docs = dir_id(&tree, "docs");
    tree.insert(docs, Node::dir(ROOT, ".git"));
    w.publish_as_old_device(0, tree);
    w.sync(1, false);
    assert_eq!(w.devices[1].folder.meta().incoming_held.len(), 151);
    let back = w
        .with(1, |folder, cx| folder.restore_incoming(cx))
        .expect("restore");
    assert_eq!(back, 150);
    w.settle();
    for (i, d) in w.devices.iter().enumerate() {
        assert_eq!(
            d.fs.read_all(&p(&["docs", "f0.txt"])).as_deref(),
            Some(&b"file 0"[..]),
            "docs/ is back on device {i}"
        );
        assert!(
            d.folder.meta().incoming_held.is_empty(),
            "no question on device {i}"
        );
        assert!(d.folder.in_sync(), "device {i} is in sync");
        assert!(
            git_nodes(d.folder.remote()).is_empty(),
            "no .git left on the server"
        );
    }
}

#[test]
fn a_kept_copy_whose_name_was_taken_gets_a_conflict_name() {
    let mut w = synced_repo(6005);
    let fs = &w.devices[0].fs;
    assert!(fs.user_mkdir(&p(&["work"])));
    assert!(fs.user_write(&p(&["work", "w.txt"]), b"first"));
    w.settle();
    // B changes w.txt; the old device renames work/ to repo/.git and makes a new work/.
    assert!(w.devices[1]
        .fs
        .user_write(&p(&["work", "w.txt"]), b"changed on B"));
    let mut tree = w.remote(0).clone();
    let work = dir_id(&tree, "work");
    let repo = dir_id(&tree, "repo");
    tree.insert(work, Node::dir(repo, ".git"));
    tree.insert(item(9), Node::dir(ROOT, "work"));
    w.publish_as_old_device(0, tree);
    w.settle();
    let seq = w.sequence();
    w.settle();
    assert_eq!(seq, w.sequence(), "nothing moves any more");
    for (i, d) in w.devices.iter().enumerate() {
        assert!(d.folder.in_sync(), "device {i} is in sync");
        assert!(
            d.folder.meta().cannot_sync.is_empty(),
            "silent on device {i}"
        );
        let snapshot = d.fs.snapshot();
        assert!(
            snapshot.contains_key(&p(&["work"])),
            "the new work/ on device {i}"
        );
        let copy = snapshot
            .iter()
            .find(|(path, data)| {
                path.len() == 2 && path[1] == "w.txt" && data.as_deref() == Some(b"changed on B")
            })
            .map(|(path, _)| path[0].clone());
        let copy = copy.expect("B's change in a copy directory");
        assert_ne!(copy, "work", "the copy took a conflict name on device {i}");
    }
}

#[test]
fn a_changed_file_moved_into_an_existing_git_stays_at_its_place() {
    let mut w = synced_repo(6006);
    with_old_git(&mut w);
    w.settle();
    assert!(w.devices[1]
        .fs
        .user_write(&p(&["repo", "a.txt"]), b"changed on B"));
    let mut tree = w.remote(0).clone();
    let a = tree
        .iter()
        .find(|(_, n)| n.name == "a.txt")
        .map(|(id, n)| (*id, n.clone()))
        .expect("a.txt");
    tree.insert(
        a.0,
        Node::file(item(1), "a.txt", version_of(&tree, "a.txt")),
    );
    w.publish_as_old_device(0, tree);
    w.settle();
    let seq = w.sequence();
    w.settle();
    assert_eq!(seq, w.sequence(), "nothing moves any more");
    for (i, d) in w.devices.iter().enumerate() {
        assert_eq!(
            d.fs.read_all(&p(&["repo", "a.txt"])).as_deref(),
            Some(&b"changed on B"[..]),
            "B's change stays at its place on device {i}"
        );
        assert!(d.folder.in_sync(), "device {i} is in sync");
        let under_git = d.folder.remote().get(&a.0).expect("the old ID");
        assert_eq!(under_git.parent, item(1), "the old ID stays below .git");
    }
}

/// The reserved directory of an earlier sync root below this one, `repo/.hangar-drive/` with its
/// marker and a file in its quarantine, as devices before version 0.2.3 synced it: on the
/// server, on both disks and in the index of both devices (security review 2026-12-03).
fn with_old_reserved(w: &mut World) -> Vec<(ItemId, Node)> {
    let remote = w.remote(0).clone();
    let repo = dir_id(&remote, "repo");
    let nodes = vec![
        (item(11), Node::dir(repo, ".hangar-drive")),
        (
            item(12),
            Node::file(item(11), "marker", version_of(&remote, "a.txt")),
        ),
        (item(13), Node::dir(item(11), "trash")),
        (
            item(14),
            Node::file(item(13), "deleted.txt", version_of(&remote, "b.txt")),
        ),
    ];
    let mut tree = remote;
    for (id, node) in &nodes {
        tree.insert(*id, node.clone());
    }
    w.publish_as_old_device(0, tree);
    for device in &mut w.devices {
        let fs = &device.fs;
        assert!(fs.user_mkdir(&p(&["repo", ".hangar-drive"])));
        assert!(fs.user_mkdir(&p(&["repo", ".hangar-drive", "trash"])));
        assert!(fs.user_write(
            &p(&["repo", ".hangar-drive", "marker"]),
            b"[core]\n\tbare = false\n"
        ));
        assert!(fs.user_write(
            &p(&["repo", ".hangar-drive", "trash", "deleted.txt"]),
            b"ref: refs/heads/main\n"
        ));
        fs.take_events();
        for (id, node) in &nodes {
            device
                .folder
                .insert_as_synced_before_upgrade(*id, node.clone());
        }
    }
    w.sync(1, false);
    nodes
}

// What an older device uploaded of an earlier root's `.hangar-drive` stays on the server: this
// version ignores it below the root as well, and its absence from the scan is no delete. A new
// file in it is never uploaded, and a real change carries the old entries over unchanged.
#[test]
fn an_old_reserved_directory_below_the_root_is_carried_over_and_never_deleted() {
    let mut w = synced_repo(2101);
    let nodes = with_old_reserved(&mut w);
    let before = w.sequence();
    w.settle();
    assert_eq!(w.sequence(), before, "nothing is published");
    for i in 0..2 {
        assert_eq!(
            git_nodes(w.remote(i)),
            nodes,
            "kept on the server, device {i}"
        );
        let f = &w.devices[i].folder;
        assert!(f.in_sync(), "device {i} is in sync");
        assert!(f.meta().cannot_sync.is_empty(), "silent on device {i}");
        assert!(f.meta().held.is_empty(), "no delete question on device {i}");
        assert!(
            git_nodes(f.local()).is_empty(),
            "never scanned on device {i}"
        );
        assert_eq!(f.local_stats().map(|(files, _)| files), Some(3));
    }

    let fs = &w.devices[0].fs;
    assert!(fs.user_write(
        &p(&["repo", ".hangar-drive", "trash", "new.txt"]),
        b"left behind"
    ));
    assert!(fs.user_write(&p(&["repo", "d.txt"]), b"new work"));
    w.settle();
    assert!(w.sequence() > before, "the real file went out");
    for i in 0..2 {
        assert_eq!(git_nodes(w.remote(i)), nodes, "carried over on device {i}");
        assert!(w.devices[i].folder.in_sync());
    }
    let b = &w.devices[1].fs;
    assert_eq!(
        b.read_all(&p(&["repo", "d.txt"])).as_deref(),
        Some(&b"new work"[..])
    );
    assert!(b
        .read_all(&p(&["repo", ".hangar-drive", "trash", "new.txt"]))
        .is_none());
    assert_eq!(
        b.read_all(&p(&["repo", ".hangar-drive", "trash", "deleted.txt"]))
            .as_deref(),
        Some(&b"ref: refs/heads/main\n"[..]),
        "device B's copy is never touched"
    );
}

// -- Removing the old entries from the server (ADR 0001, amendment "removing old Git data") ---

/// Device `i` removes the old `.git` entries of the server's tree, as the folder menu does.
fn remove_old_git(w: &mut World, i: usize) {
    w.with(i, |folder, cx| folder.remove_old_git(cx))
        .expect("remove");
}

// "Undo" after the removal: the removal leaves no change behind for an undo token, so none
// can come from it later; and even an undo of exactly that change brings no `.git` back to the
// server, because every undo carries over the server's ignored entries.
#[test]
fn removing_old_git_entries_leaves_nothing_to_undo_and_an_undo_brings_none_back() {
    let mut w = synced_repo(7003);
    with_old_git(&mut w);
    w.settle();
    let with_git = w.remote(1).clone();
    assert!(!git_nodes(&with_git).is_empty());

    remove_old_git(&mut w, 1);
    assert!(
        w.with(1, |folder, _| folder.take_last_action()).is_none(),
        "no change left for an undo token"
    );
    let change = hangar_drive_sync::folder::UndoState::between(&with_git, w.remote(1));
    let before = w.sequence();
    w.with(1, |folder, cx| folder.revert(cx, &change))
        .expect("revert");
    w.settle();
    assert_eq!(w.sequence(), before, "the undo has nothing to put back");
    for (i, d) in w.devices.iter().enumerate() {
        assert!(
            git_nodes(d.folder.remote()).is_empty(),
            "no .git on the server, device {i}"
        );
    }
}

#[test]
fn removing_old_git_entries_clears_the_server_and_leaves_every_disk_alone() {
    let mut w = synced_repo(7001);
    with_old_git(&mut w);
    w.settle();
    let (git_a, git_b) = (w.git_on_disk(0), w.git_on_disk(1));
    assert_eq!(git_b.len(), 5);
    let stats = hangar_drive_sync::old_git::old_git_stats(w.remote(1));
    let expected = [
        b"[core]\n\tbare = false\n".len(),
        b"ref: refs/heads/main\n".len(),
        b"#!/bin/sh\necho hook\n".len(),
    ]
    .iter()
    .sum::<usize>() as u64;
    assert_eq!(stats.files, 3);
    assert_eq!(stats.bytes, expected);
    let before = w.sequence();

    remove_old_git(&mut w, 1);
    assert_eq!(w.sequence(), before + 1, "one ordinary commit");
    w.settle();
    assert_eq!(w.sequence(), before + 1, "and nothing after it");
    for (i, d) in w.devices.iter().enumerate() {
        let f = &d.folder;
        assert!(
            git_nodes(f.remote()).is_empty(),
            "gone on the server, device {i}"
        );
        assert!(
            hangar_drive_sync::old_git::old_git_stats(f.remote()).is_empty(),
            "nothing left to offer on device {i}"
        );
        assert!(f.in_sync(), "device {i} is in sync");
        assert!(
            f.meta().held.is_empty(),
            "no mass delete question on device {i}"
        );
        assert!(
            f.meta().incoming_held.is_empty(),
            "no incoming delete question on device {i}"
        );
        assert_eq!(f.local_stats().map(|(files, _)| files), Some(3));
    }
    assert_eq!(w.git_on_disk(0), git_a, "device A's .git is untouched");
    assert_eq!(w.git_on_disk(1), git_b, "device B's .git is untouched");
    for name in ["a.txt", "b.txt", "c.txt"] {
        for d in &w.devices {
            assert!(d.fs.read_all(&p(&["repo", name])).is_some());
        }
    }
}

#[test]
fn removing_thousands_of_old_git_files_asks_no_incoming_delete_question() {
    let mut w = World::new(7002);
    let fs = &w.devices[0].fs;
    assert!(fs.user_mkdir(&p(&["docs"])));
    for i in 0..10 {
        let name = format!("f{i}.txt");
        assert!(fs.user_write(&p(&["docs", &name]), format!("file {i}").as_bytes()));
    }
    w.settle();
    old_git_files(&mut w, 2_000);
    assert_eq!(
        hangar_drive_sync::old_git::old_git_stats(w.remote(1)).files,
        2_000
    );

    remove_old_git(&mut w, 0);
    w.sync(1, false);
    assert!(
        w.devices[1].folder.meta().incoming_held.is_empty(),
        "2,000 hidden entries leaving are no mass delete of the person's files"
    );
    w.settle();
    for (i, d) in w.devices.iter().enumerate() {
        let f = &d.folder;
        assert!(git_nodes(f.remote()).is_empty(), "gone on device {i}");
        assert!(f.in_sync(), "device {i} is in sync");
        assert_eq!(f.local_stats().map(|(files, _)| files), Some(10));
    }
}
