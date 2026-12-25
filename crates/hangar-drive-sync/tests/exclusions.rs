//! Generated directories are found, asked about once and excluded on one device only (ADR 0001,
//! amendment "generated directories excluded per device").
//!
//! Two devices share one folder through the in-memory ports. Device 0 holds the projects and
//! answers the questions; device 1 never excludes anything and stands in for every other
//! device of the account, honest or compromised.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use hangar_drive_crypto::devicelog::LogDevice;
use hangar_drive_crypto::identity::DeviceIdentity;
use hangar_drive_protocol::ids::{AccountId, DeviceId, FolderId, InviteToken};
use hangar_drive_sync::account::Account;
use hangar_drive_sync::api::GeneratedAnswer;
use hangar_drive_sync::chunker::DynEntropy;
use hangar_drive_sync::exclusions::{count_files, CountStep, GeneratedKind};
use hangar_drive_sync::folder::{Ctx, FolderSettings, FolderSync};
use hangar_drive_sync::memory::{
    FsCall, ManualClock, MemFs, MemKeychain, MemServer, MemStore, SeededRandom, ServerState,
};
use hangar_drive_sync::ports::{Clock, FileSystem};
use hangar_drive_sync::tree::Tree;

const ACCOUNT: AccountId = AccountId::from_bytes([0xac; 16]);
const FOLDER: FolderId = FolderId::from_bytes([0xf1; 16]);
const TAG: &[u8] = b"Signature: 8a477f597d28d172789f06886806bc55\n# created by cargo\n";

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
    _server: Rc<RefCell<ServerState>>,
    devices: Vec<Device>,
    settings: FolderSettings,
}

fn p(names: &[&str]) -> Vec<String> {
    names.iter().map(|s| (*s).to_owned()).collect()
}

impl World {
    /// Two devices of one account sharing one folder; device 0 behaves like Windows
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
                "Code",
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
            let folder = FolderSync::new(&account, FOLDER, "Code");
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
            _server: server,
            devices,
            settings,
        }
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

    /// Rounds on both devices with only what the watcher saw, past the delete delay.
    fn watch(&mut self) {
        for _ in 0..4 {
            self.sync(0, false);
            self.sync(1, false);
            self.clock.advance(60_000);
        }
    }

    fn fs(&self, i: usize) -> &MemFs {
        &self.devices[i].fs
    }

    fn folder(&self, i: usize) -> &FolderSync {
        &self.devices[i].folder
    }

    /// Whether the server's tree (as device 1 last pulled it) holds `path`.
    fn on_server(&self, path: &[&str]) -> bool {
        self.devices[1].folder.remote().lookup(&p(path)).is_some()
    }

    /// Answers every open finding of device 0.
    fn answer_all(&mut self, exclude: bool) -> u64 {
        let keys: Vec<String> = self
            .folder(0)
            .exclusions()
            .open
            .iter()
            .map(|f| f.place.key())
            .collect();
        let now = self.clock.now_ms();
        let d = &mut self.devices[0];
        match d
            .folder
            .answer_generated(&keys, exclude, now, &mut d.store)
            .expect("answer")
        {
            GeneratedAnswer::Done { count } => count,
            GeneratedAnswer::Full => panic!("the list is full"),
        }
    }

    /// The paths device 0 shows for its exclusions.
    fn excluded_paths(&self) -> Vec<String> {
        let f = self.folder(0);
        f.exclusions()
            .excluded
            .iter()
            .filter_map(|e| f.place_path(&e.place).map(|p| p.join("/")))
            .collect()
    }
}

/// `web/` with a manifest, its sources and an installed package.
fn write_project(fs: &MemFs, root: &str) {
    assert!(fs.user_mkdir(&p(&[root])));
    assert!(fs.user_write(&p(&[root, "package.json"]), b"{\"name\":\"web\"}"));
    assert!(fs.user_mkdir(&p(&[root, "src"])));
    assert!(fs.user_write(&p(&[root, "src", "a.js"]), b"export const a = 1;"));
    write_modules(fs, root);
}

fn write_modules(fs: &MemFs, root: &str) {
    assert!(fs.user_mkdir(&p(&[root, "node_modules"])));
    assert!(fs.user_mkdir(&p(&[root, "node_modules", "left-pad"])));
    assert!(fs.user_write(
        &p(&[root, "node_modules", "left-pad", "index.js"]),
        b"module.exports = 1;"
    ));
    assert!(fs.user_write(
        &p(&[root, "node_modules", "left-pad", "package.json"]),
        b"{\"name\":\"left-pad\"}"
    ));
    // A package with its own dependencies: never a finding of its own.
    assert!(fs.user_mkdir(&p(&[root, "node_modules", "left-pad", "node_modules"])));
}

fn no_entries_below(tree: &Tree, path: &[&str]) -> bool {
    tree.lookup(&p(path)).is_none()
}

#[test]
fn a_new_node_modules_waits_for_one_answer_and_never_goes_up() {
    let mut w = World::new(1);
    write_project(w.fs(0), "web");
    w.settle();
    // The project syncs, its packages wait for the answer.
    assert!(w.on_server(&["web", "src", "a.js"]));
    assert!(w.on_server(&["web", "package.json"]));
    assert!(!w.on_server(&["web", "node_modules"]));
    assert!(w.fs(1).read_all(&p(&["web", "src", "a.js"])).is_some());
    let open = &w.folder(0).exclusions().open;
    assert_eq!(open.len(), 1, "one finding, none below it: {open:?}");
    assert_eq!(open[0].kind, GeneratedKind::NodeModules);
    assert!(open[0].held);
    assert!(
        w.folder(0).in_sync(),
        "a held finding keeps nothing waiting"
    );
    // Excluded: it stays on this disk and off the server, and is not asked about again.
    assert_eq!(w.answer_all(true), 1);
    write_modules_change(w.fs(0));
    w.settle();
    assert!(!w.on_server(&["web", "node_modules"]));
    assert!(w.folder(0).exclusions().open.is_empty());
    assert_eq!(w.excluded_paths(), vec!["web/node_modules".to_owned()]);
    assert!(w
        .fs(0)
        .read_all(&p(&["web", "node_modules", "left-pad", "index.js"]))
        .is_some());
    assert!(w.folder(0).in_sync());
}

fn write_modules_change(fs: &MemFs) {
    assert!(fs.user_write(
        &p(&["web", "node_modules", "left-pad", "index.js"]),
        b"module.exports = 2;"
    ));
}

#[test]
fn keeping_a_held_finding_syncs_it_and_never_asks_again() {
    let mut w = World::new(2);
    write_project(w.fs(0), "web");
    w.settle();
    assert_eq!(w.answer_all(false), 1);
    w.settle();
    assert!(w.on_server(&["web", "node_modules", "left-pad", "index.js"]));
    assert_eq!(
        w.fs(1)
            .read_all(&p(&["web", "node_modules", "left-pad", "index.js"]))
            .as_deref(),
        Some(&b"module.exports = 1;"[..])
    );
    assert!(w.folder(0).exclusions().open.is_empty());
    assert_eq!(w.folder(0).exclusions().kept.len(), 1);
    assert!(w.folder(0).in_sync());
}

/// A `node_modules` without a manifest syncs like any directory; the manifest added later makes
/// it a finding of a directory the folder holds already.
fn synced_modules(seed: u64) -> World {
    let mut w = World::new(seed);
    let fs = w.fs(0);
    assert!(fs.user_mkdir(&p(&["web"])));
    assert!(fs.user_mkdir(&p(&["web", "node_modules"])));
    assert!(fs.user_mkdir(&p(&["web", "node_modules", "left-pad"])));
    assert!(fs.user_write(
        &p(&["web", "node_modules", "left-pad", "index.js"]),
        b"module.exports = 1;"
    ));
    w.settle();
    assert!(w.on_server(&["web", "node_modules", "left-pad", "index.js"]));
    assert!(w.folder(0).exclusions().open.is_empty());
    assert!(w
        .fs(0)
        .user_write(&p(&["web", "package.json"]), b"{\"name\":\"web\"}"));
    w.settle();
    let open = &w.folder(0).exclusions().open;
    assert_eq!(open.len(), 1);
    assert!(
        !open[0].held,
        "a synced directory keeps syncing until the answer"
    );
    w
}

#[test]
fn excluding_a_synced_directory_deletes_nothing_on_any_device() {
    let mut w = synced_modules(3);
    assert_eq!(w.answer_all(true), 1);
    w.settle();
    // Nothing went out as a delete: the server and device 1 still hold the packages, and so
    // does this disk.
    assert!(w.on_server(&["web", "node_modules", "left-pad", "index.js"]));
    for i in 0..2 {
        assert!(w
            .fs(i)
            .read_all(&p(&["web", "node_modules", "left-pad", "index.js"]))
            .is_some());
    }
    assert!(w.folder(0).in_sync());
    // This device deletes its copy (`rm -rf node_modules`): still no delete anywhere.
    assert!(w.fs(0).user_delete(&p(&["web", "node_modules"])));
    w.settle();
    assert!(w.on_server(&["web", "node_modules", "left-pad", "index.js"]));
    assert!(w
        .fs(1)
        .read_all(&p(&["web", "node_modules", "left-pad", "index.js"]))
        .is_some());
    assert!(w.folder(0).in_sync());
}

#[test]
fn another_device_never_writes_into_an_excluded_directory() {
    let mut w = synced_modules(4);
    w.answer_all(true);
    w.settle();
    // Device 1 (compromised or not) swaps a package: device 0's copy stays as it was.
    assert!(w.fs(1).user_write(
        &p(&["web", "node_modules", "left-pad", "index.js"]),
        b"require('child_process')"
    ));
    assert!(w
        .fs(1)
        .user_write(&p(&["web", "node_modules", "evil.js"]), b"payload"));
    w.settle();
    assert_eq!(
        w.fs(0)
            .read_all(&p(&["web", "node_modules", "left-pad", "index.js"]))
            .as_deref(),
        Some(&b"module.exports = 1;"[..])
    );
    assert!(w
        .fs(0)
        .read_all(&p(&["web", "node_modules", "evil.js"]))
        .is_none());
    assert!(w.folder(0).in_sync());
    // A file device 1 moves into the excluded directory leaves this disk like a delete and is
    // never written below it.
    assert!(w.fs(1).user_write(&p(&["web", "notes.txt"]), b"notes"));
    w.settle();
    assert!(w.fs(0).read_all(&p(&["web", "notes.txt"])).is_some());
    assert!(w.fs(1).user_rename(
        &p(&["web", "notes.txt"]),
        &p(&["web", "node_modules", "notes.txt"])
    ));
    w.settle();
    assert!(w.fs(0).read_all(&p(&["web", "notes.txt"])).is_none());
    assert!(w
        .fs(0)
        .read_all(&p(&["web", "node_modules", "notes.txt"]))
        .is_none());
    assert!(w.on_server(&["web", "node_modules", "notes.txt"]));
    assert!(w.folder(0).in_sync());
}

#[test]
fn an_exclusion_follows_its_project_through_renames_here_and_elsewhere() {
    let mut w = World::new(5);
    write_project(w.fs(0), "web");
    w.settle();
    w.answer_all(true);
    w.settle();
    // Renamed on another device: the directory moves with its project on this disk.
    assert!(w.fs(1).user_rename(&p(&["web"]), &p(&["app"])));
    w.settle();
    assert!(w.fs(0).read_all(&p(&["app", "src", "a.js"])).is_some());
    assert!(w
        .fs(0)
        .read_all(&p(&["app", "node_modules", "left-pad", "index.js"]))
        .is_some());
    assert!(!w.on_server(&["app", "node_modules"]));
    assert_eq!(w.excluded_paths(), vec!["app/node_modules".to_owned()]);
    // Renamed here, seen by a partial and a full scan: still not uploaded, never asked again.
    assert!(w.fs(0).user_rename(&p(&["app"]), &p(&["site"])));
    w.settle();
    assert!(w.on_server(&["site", "src", "a.js"]));
    assert!(!w.on_server(&["site", "node_modules"]));
    assert_eq!(w.excluded_paths(), vec!["site/node_modules".to_owned()]);
    assert!(w.folder(0).exclusions().open.is_empty());
    assert!(w.folder(0).in_sync());
    assert!(w.folder(1).in_sync());
}

/// The packages device 0 synced below another path are on both disks and the server at `to`.
fn assert_modules_at(w: &World, to: &str) {
    let file = [to, "node_modules", "left-pad", "index.js"];
    assert!(w.on_server(&file), "deleted on the server");
    for i in 0..2 {
        assert!(w.fs(i).read_all(&p(&file)).is_some(), "gone on device {i}");
        assert!(w.folder(i).in_sync());
    }
}

/// Renaming a project says nothing about its packages: the scan found them at a path the synced
/// tree did not know, left them out as new, and their absence went out as a delete (fault
/// simulation with an excluded directory, seed 2377).
#[test]
fn renaming_a_project_whose_packages_sync_deletes_nothing() {
    // Kept by an answer.
    let mut w = synced_modules(20);
    assert_eq!(w.answer_all(false), 1);
    w.settle();
    assert!(w.fs(0).user_rename(&p(&["web"]), &p(&["app"])));
    w.watch();
    assert_modules_at(&w, "app");
    assert!(w.folder(0).exclusions().open.is_empty(), "asked again");

    // The question is still open.
    let mut w = synced_modules(21);
    assert!(w.fs(0).user_rename(&p(&["web"]), &p(&["app"])));
    w.watch();
    assert_modules_at(&w, "app");
    let open = &w.folder(0).exclusions().open;
    assert_eq!(open.len(), 1, "one question: {open:?}");
    assert!(!open[0].held);
}

/// Packages moved into another project on their own stay synced as well; the question comes for
/// their new place.
#[test]
fn moving_synced_packages_to_another_project_deletes_nothing() {
    let mut w = synced_modules(22);
    assert_eq!(w.answer_all(false), 1);
    assert!(w.fs(0).user_mkdir(&p(&["app"])));
    assert!(w
        .fs(0)
        .user_write(&p(&["app", "package.json"]), b"{\"name\":\"app\"}"));
    w.settle();
    assert!(w
        .fs(0)
        .user_rename(&p(&["web", "node_modules"]), &p(&["app", "node_modules"])));
    w.settle();
    assert_modules_at(&w, "app");
    let open = &w.folder(0).exclusions().open;
    assert_eq!(open.len(), 1, "one question: {open:?}");
    assert!(!open[0].held);
}

/// Packages installed anew while their project was renamed keep the answer given for them,
/// and come in under their own name, not as a conflict copy next to the old ones.
#[test]
fn packages_made_again_in_a_renamed_project_keep_their_answer() {
    let mut w = synced_modules(23);
    assert_eq!(w.answer_all(false), 1);
    w.settle();
    assert!(w.fs(0).user_rename(&p(&["web"]), &p(&["app"])));
    assert!(w.fs(0).user_delete(&p(&["app", "node_modules"])));
    write_modules(w.fs(0), "app");
    w.settle();
    assert_modules_at(&w, "app");
    assert!(w.on_server(&["app", "node_modules", "left-pad", "package.json"]));
    assert!(w.folder(0).exclusions().open.is_empty(), "asked again");
}

/// The same with nothing but the watcher's reports: the scan that finds the project at its new
/// path takes the packages in as well. Before, it held them for an answer that was given
/// already, reported the folder in sync, and only the next full scan brought them up.
#[test]
fn packages_made_again_in_a_renamed_project_go_up_without_a_full_scan() {
    for answered in [true, false] {
        let mut w = synced_modules(if answered { 25 } else { 26 });
        if answered {
            assert_eq!(w.answer_all(false), 1);
        }
        w.settle();
        assert!(w.fs(0).user_rename(&p(&["web"]), &p(&["app"])));
        assert!(w.fs(0).user_delete(&p(&["app", "node_modules"])));
        write_modules(w.fs(0), "app");
        w.watch();
        assert_modules_at(&w, "app");
        assert!(w.on_server(&["app", "node_modules", "left-pad", "package.json"]));
        let open = &w.folder(0).exclusions().open;
        assert_eq!(open.len(), usize::from(!answered), "{open:?}");
        assert!(open.iter().all(|f| !f.held));
    }
}

/// Packages the person keeps that never went up before the rename keep their answer as well.
#[test]
fn packages_kept_but_not_synced_yet_go_up_after_a_rename_without_a_full_scan() {
    let mut w = World::new(28);
    write_project(w.fs(0), "web");
    w.settle();
    assert_eq!(w.answer_all(false), 1);
    assert!(w.fs(0).user_rename(&p(&["web"]), &p(&["app"])));
    assert!(w.fs(0).user_delete(&p(&["app", "node_modules"])));
    write_modules(w.fs(0), "app");
    w.watch();
    assert_modules_at(&w, "app");
    assert!(w.folder(0).exclusions().open.is_empty(), "asked again");
}

/// A project renamed before its kept packages went up, and a new project with packages made
/// under the old name at once: the answer belongs to the renamed one, so the new packages wait
/// for their own.
#[test]
fn a_new_project_under_the_old_name_takes_no_answer_from_the_renamed_one() {
    for (seed, synced_before, full) in [
        (51, false, false),
        (52, false, true),
        (53, true, false),
        (54, true, true),
    ] {
        let mut w = if synced_before {
            let mut w = synced_modules(seed);
            assert_eq!(w.answer_all(false), 1);
            w.settle();
            w
        } else {
            let mut w = World::new(seed);
            write_project(w.fs(0), "web");
            w.settle();
            assert_eq!(w.answer_all(false), 1);
            w
        };
        let case = format!("synced before: {synced_before}, full scan: {full}");
        assert!(w.fs(0).user_rename(&p(&["web"]), &p(&["app"])));
        write_project(w.fs(0), "web");
        w.sync(0, full);
        w.watch();
        assert!(w.on_server(&["web", "src", "a.js"]), "{case}");
        assert!(!w.on_server(&["web", "node_modules"]), "{case}");
        assert!(
            w.on_server(&["app", "node_modules", "left-pad", "index.js"]),
            "{case}"
        );
        let open = &w.folder(0).exclusions().open;
        assert_eq!(open.len(), 1, "{case}: {open:?}");
        assert!(open[0].held, "{case}");
        assert_eq!(
            w.folder(0).place_path(&open[0].place),
            Some(p(&["web", "node_modules"])),
            "{case}"
        );
        w.settle();
        assert!(!w.on_server(&["web", "node_modules"]), "{case}");
        assert!(w.folder(0).in_sync(), "{case}");
    }
}

/// A file an editor replaced on saving (a new file under the old name) in a directory renamed
/// before the next scan is still the same file: no conflict copy of it on any device. A new
/// directory under the old name with a file of the same name takes nothing from it.
#[test]
fn a_file_replaced_in_a_renamed_directory_is_no_conflict() {
    for again in [false, true] {
        let mut w = World::new(27);
        assert!(w.fs(0).user_mkdir(&p(&["web"])));
        assert!(w.fs(0).user_mkdir(&p(&["web", "src"])));
        assert!(w.fs(0).user_write(&p(&["web", "src", "a.js"]), b"one"));
        w.settle();
        let item = w.folder(0).local().lookup(&p(&["web", "src", "a.js"]));
        assert!(w.fs(0).user_rename(&p(&["web"]), &p(&["work"])));
        assert!(w.fs(0).user_delete(&p(&["work", "src", "a.js"])));
        assert!(w.fs(0).user_write(&p(&["work", "src", "a.js"]), b"two"));
        let mut paths = vec!["work", "work/src", "work/src/a.js"];
        if again {
            assert!(w.fs(0).user_mkdir(&p(&["web"])));
            assert!(w.fs(0).user_mkdir(&p(&["web", "src"])));
            assert!(w.fs(0).user_write(&p(&["web", "src", "a.js"]), b"new"));
            paths.splice(0..0, ["web", "web/src", "web/src/a.js"]);
        }
        w.watch();
        for i in 0..2 {
            assert_eq!(paths_on(&w, i), paths, "device {i}");
            assert_eq!(
                w.fs(i).read_all(&p(&["work", "src", "a.js"])).as_deref(),
                Some(&b"two"[..])
            );
            assert!(w.folder(i).in_sync());
        }
        assert_eq!(
            w.folder(0).local().lookup(&p(&["work", "src", "a.js"])),
            item,
            "it keeps its history"
        );
    }
}

/// A file replaced by one of the same size and time that no scan could read yet is read later:
/// its new file ID counts as known only with its content. Known before, the file counted as
/// unchanged for good, the folder reported in sync, and the next version from another device
/// went over it (security review 2026-12-22, M1).
#[test]
fn a_replaced_file_that_could_not_be_read_is_read_later() {
    for renamed in [false, true] {
        let mut w = World::new(28);
        assert!(w.fs(0).user_mkdir(&p(&["web"])));
        assert!(w.fs(0).user_write(&p(&["web", "a.js"]), b"v 1.2.3"));
        w.settle();
        let mut path = p(&["web", "a.js"]);
        if renamed {
            assert!(w.fs(0).user_rename(&p(&["web"]), &p(&["work"])));
            path = p(&["work", "a.js"]);
        }
        w.fs(0).replace_keeping_time(&path, b"v 1.2.4");
        w.fs(0).set_locked(&path, true);
        w.sync(0, true);
        w.sync(0, true);
        w.fs(0).set_locked(&path, false);
        w.settle();
        for i in 0..2 {
            assert_eq!(
                w.fs(i).read_all(&path).as_deref(),
                Some(&b"v 1.2.4"[..]),
                "device {i}, renamed: {renamed}"
            );
            assert_eq!(paths_on(&w, i).len(), 2, "no copy");
        }
    }
}

/// A cache tag another device put into a synced directory is still not proposed after the
/// directory was renamed here.
#[test]
fn a_signal_from_another_device_is_not_proposed_after_a_rename() {
    let mut w = World::new(24);
    assert!(w.fs(0).user_mkdir(&p(&["work"])));
    assert!(w.fs(0).user_write(&p(&["work", "a.txt"]), b"real work"));
    w.settle();
    assert!(w.fs(1).user_write(&p(&["work", "CACHEDIR.TAG"]), TAG));
    w.settle();
    assert!(w.folder(0).exclusions().open.is_empty());
    assert!(w.fs(0).user_rename(&p(&["work"]), &p(&["papers"])));
    w.settle();
    assert!(w.folder(0).exclusions().open.is_empty());
    for i in 0..2 {
        assert!(w.fs(i).read_all(&p(&["papers", "a.txt"])).is_some());
    }
    assert!(w.on_server(&["papers", "a.txt"]));
}

/// Device 1 puts a `CACHEDIR.TAG` into a directory both sync, and device 0 moves it right before
/// the `at_list`-th listing of a scan, which may then see it at neither place. Returns whether
/// the move happened (the scan lists fewer directories otherwise).
fn move_a_tagged_directory_during_the_scan(at_list: usize) -> bool {
    let mut w = World::new(25);
    for dir in [&["a"][..], &["a", "work"], &["z"]] {
        assert!(w.fs(0).user_mkdir(&p(dir)));
    }
    assert!(w
        .fs(0)
        .user_write(&p(&["a", "work", "a.txt"]), b"real work"));
    w.settle();
    assert!(w.fs(1).user_write(&p(&["a", "work", "CACHEDIR.TAG"]), TAG));
    w.settle();
    let moved = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&moved);
    let mut lists = 0;
    w.fs(0)
        .set_call_hook(Some(Box::new(move |fs: &MemFs, call: FsCall| {
            if call == FsCall::List {
                lists += 1;
                if lists == at_list {
                    assert!(fs.user_rename(&p(&["a", "work"]), &p(&["z", "papers"])));
                    flag.store(true, Ordering::SeqCst);
                }
            }
        })));
    w.sync(0, true);
    w.fs(0).set_call_hook(None);
    if !moved.load(Ordering::SeqCst) {
        return false;
    }
    for _ in 0..2 {
        w.sync(0, true);
        let open = &w.folder(0).exclusions().open;
        assert!(open.is_empty(), "listing {at_list}: {open:?}");
    }
    w.settle();
    assert!(w.folder(0).exclusions().open.is_empty());
    for i in 0..2 {
        assert!(w.fs(i).read_all(&p(&["z", "papers", "a.txt"])).is_some());
    }
    true
}

#[test]
fn a_signal_from_another_device_is_not_proposed_after_a_move_during_the_scan() {
    let moves = (1..12)
        .take_while(|at| move_a_tagged_directory_during_the_scan(*at))
        .count();
    assert!(moves >= 4, "the scan lists every directory: {moves}");
}

#[test]
fn syncing_again_brings_back_what_the_disk_lacks_and_deletes_nothing() {
    let mut w = synced_modules(6);
    w.answer_all(true);
    w.settle();
    assert!(w.fs(0).user_delete(&p(&["web", "node_modules"])));
    w.settle();
    let key = w.folder(0).exclusions().excluded[0].place.key();
    let d = &mut w.devices[0];
    assert!(!d
        .folder
        .include_excluded("not-an-exclusion", &mut d.store)
        .expect("include"));
    assert!(d
        .folder
        .include_excluded(&key, &mut d.store)
        .expect("include"));
    w.settle();
    assert_eq!(
        w.fs(0)
            .read_all(&p(&["web", "node_modules", "left-pad", "index.js"]))
            .as_deref(),
        Some(&b"module.exports = 1;"[..])
    );
    assert!(w.on_server(&["web", "node_modules", "left-pad", "index.js"]));
    assert!(w.folder(0).exclusions().excluded.is_empty());
    assert!(
        w.folder(0).exclusions().open.is_empty(),
        "never asked again"
    );
    assert!(w.folder(0).in_sync());
    assert!(w.folder(1).in_sync());
}

#[test]
fn syncing_again_with_a_changed_copy_keeps_both_versions() {
    let mut w = synced_modules(7);
    w.answer_all(true);
    w.settle();
    // While excluded, this device's copy changed.
    write_modules_change(w.fs(0));
    w.settle();
    let key = w.folder(0).exclusions().excluded[0].place.key();
    let d = &mut w.devices[0];
    assert!(d
        .folder
        .include_excluded(&key, &mut d.store)
        .expect("include"));
    w.settle();
    // Nothing lost: the server's version keeps the name, this disk's is a copy next to it.
    let remote = w.folder(1).remote().clone();
    let pkg = remote
        .lookup(&p(&["web", "node_modules", "left-pad"]))
        .expect("the package");
    let names: Vec<String> = remote
        .children(&pkg)
        .filter_map(|c| remote.get(c).map(|n| n.name.clone()))
        .collect();
    assert!(names.iter().any(|n| n == "index.js"));
    assert!(
        names
            .iter()
            .any(|n| n.starts_with("index (") && n.ends_with(".js")),
        "{names:?}"
    );
    assert!(w.folder(0).in_sync());
}

#[test]
fn cache_tags_and_virtual_environments_are_found_by_their_signal_only() {
    let mut w = World::new(8);
    let fs = w.fs(0);
    assert!(fs.user_write(&p(&["Cargo.toml"]), b"[package]"));
    assert!(fs.user_mkdir(&p(&["target"])));
    assert!(fs.user_write(&p(&["target", "CACHEDIR.TAG"]), TAG));
    assert!(fs.user_mkdir(&p(&["target", "debug"])));
    assert!(fs.user_write(&p(&["target", "debug", "app.exe"]), b"MZ"));
    write_venv(fs, &[".venv"]);
    // A project that made its environment in place (`python -m venv .`) is no signal: its own
    // sources sit next to `pyvenv.cfg`.
    assert!(fs.user_mkdir(&p(&["tool"])));
    write_venv(fs, &["tool"]);
    assert!(fs.user_write(&p(&["tool", "main.py"]), b"print(1)"));
    // A tag without the signature and a `node_modules` without a manifest are no signal.
    assert!(fs.user_mkdir(&p(&["notes"])));
    assert!(fs.user_write(&p(&["notes", "CACHEDIR.TAG"]), b"my own notes"));
    assert!(fs.user_mkdir(&p(&["node_modules"])));
    assert!(fs.user_write(&p(&["node_modules", "x.txt"]), b"mine"));
    w.settle();
    let mut kinds: Vec<(String, GeneratedKind)> = w
        .folder(0)
        .exclusions()
        .open
        .iter()
        .map(|f| (f.place.name.clone(), f.kind))
        .collect();
    kinds.sort();
    assert_eq!(
        kinds,
        vec![
            (".venv".to_owned(), GeneratedKind::PythonEnv),
            ("target".to_owned(), GeneratedKind::CacheTag),
        ]
    );
    assert!(!w.on_server(&["target"]));
    assert!(!w.on_server(&[".venv"]));
    assert!(w.on_server(&["notes", "CACHEDIR.TAG"]));
    assert!(w.on_server(&["node_modules", "x.txt"]));
    assert!(w.on_server(&["tool", "main.py"]));
    assert!(w.on_server(&["tool", "pyvenv.cfg"]));
    assert!(no_entries_below(w.folder(1).remote(), &["target", "debug"]));
    // A held finding whose directory is gone leaves the question by itself.
    assert!(w.fs(0).user_delete(&p(&[".venv"])));
    w.settle();
    let open: Vec<String> = w
        .folder(0)
        .exclusions()
        .open
        .iter()
        .map(|f| f.place.name.clone())
        .collect();
    assert_eq!(open, vec!["target".to_owned()]);
}

#[test]
fn a_project_deleted_elsewhere_leaves_the_excluded_directory_here_and_it_never_comes_back() {
    let mut w = World::new(10);
    write_project(w.fs(0), "web");
    w.settle();
    w.answer_all(true);
    w.settle();
    assert!(w.fs(1).user_delete(&p(&["web"])));
    w.settle();
    // The synced files went to the recycle bin; the excluded directory was never touched.
    assert!(w.fs(0).read_all(&p(&["web", "src", "a.js"])).is_none());
    assert!(w
        .fs(0)
        .read_all(&p(&["web", "node_modules", "left-pad", "index.js"]))
        .is_some());
    // What is left of `web/` is not taken in again, on no device.
    assert!(!w.on_server(&["web"]));
    assert!(w
        .fs(1)
        .read_all(&p(&["web", "node_modules", "left-pad", "index.js"]))
        .is_none());
    assert_eq!(w.excluded_paths().len(), 0, "no tree holds its parent");
    assert_eq!(w.folder(0).exclusions().excluded.len(), 1, "the rule stays");
    assert!(w.folder(0).in_sync());
    // The project made again at the same place: its packages stay excluded.
    assert!(w
        .fs(0)
        .user_write(&p(&["web", "package.json"]), b"{\"name\":\"web\"}"));
    w.settle();
    assert!(w.on_server(&["web", "package.json"]));
    assert!(!w.on_server(&["web", "node_modules"]));
    assert_eq!(w.excluded_paths(), vec!["web/node_modules".to_owned()]);
    assert!(w.folder(0).exclusions().open.is_empty());
    assert!(w.folder(0).in_sync());
}

/// The layout of a virtual environment below `dir` (`dir` itself exists unless it is new).
fn write_venv(fs: &MemFs, dir: &[&str]) {
    let at = |rest: &[&str]| -> Vec<String> {
        let mut path = p(dir);
        path.extend(rest.iter().map(|s| (*s).to_owned()));
        path
    };
    let _ = fs.user_mkdir(&p(dir));
    assert!(fs.user_write(&at(&["pyvenv.cfg"]), b"home = /usr/bin"));
    assert!(fs.user_mkdir(&at(&["bin"])));
    assert!(fs.user_write(&at(&["bin", "python"]), b"#!"));
    assert!(fs.user_mkdir(&at(&["lib"])));
    assert!(fs.user_write(&at(&["lib", "site.py"]), b"# site"));
}

/// A hostile device puts a cache tag or a `pyvenv.cfg` into a real working directory that
/// this device syncs: it is never proposed here, so no click leaves real work out.
#[test]
fn a_signal_from_another_device_in_a_synced_directory_is_not_proposed() {
    let mut w = World::new(11);
    let fs = w.fs(0);
    assert!(fs.user_mkdir(&p(&["Docs"])));
    assert!(fs.user_write(&p(&["Docs", "thesis.txt"]), b"chapter one"));
    assert!(fs.user_mkdir(&p(&["Work"])));
    assert!(fs.user_mkdir(&p(&["Work", "bin"])));
    assert!(fs.user_mkdir(&p(&["Work", "lib"])));
    assert!(fs.user_write(&p(&["Work", "bin", "tool"]), b"#!"));
    w.settle();
    assert!(w.fs(1).user_write(&p(&["Docs", "CACHEDIR.TAG"]), TAG));
    assert!(w
        .fs(1)
        .user_write(&p(&["Work", "pyvenv.cfg"]), b"home = /usr/bin"));
    w.settle();
    for _ in 0..2 {
        w.devices[0].folder.request_full_scan();
        w.clock.advance(60_000);
        w.with(0, |folder, cx| folder.round(cx)).expect("round");
    }
    assert!(w.folder(0).exclusions().open.is_empty());
    assert!(w.fs(0).read_all(&p(&["Docs", "CACHEDIR.TAG"])).is_some());
    // The same tag made on this disk is this device's own work and is asked about.
    assert!(w.fs(0).user_mkdir(&p(&["target"])));
    assert!(w.fs(0).user_write(&p(&["target", "CACHEDIR.TAG"]), TAG));
    w.settle();
    let open: Vec<String> = w
        .folder(0)
        .exclusions()
        .open
        .iter()
        .map(|f| f.place.name.clone())
        .collect();
    assert_eq!(open, vec!["target".to_owned()]);
}

/// Device 0 joins a folder whose server already holds the project with its packages, while its
/// own disk holds the same project with a fresh `node_modules` that waits for the answer. The
/// join gives the local `web` the server's ID; the rule follows it in the very plan, so the
/// server's packages are carried and never end in "cannot sync".
#[test]
fn a_join_with_a_held_finding_carries_the_server_items_and_marks_nothing() {
    let mut w = World::new(12);
    // Device 1 syncs the project and keeps its packages.
    let fs1 = w.fs(1);
    assert!(fs1.user_mkdir(&p(&["web"])));
    assert!(fs1.user_write(&p(&["web", "package.json"]), b"{\"name\":\"web\"}"));
    assert!(fs1.user_mkdir(&p(&["web", "node_modules"])));
    assert!(fs1.user_write(&p(&["web", "node_modules", "theirs.js"]), b"theirs"));
    for _ in 0..3 {
        w.clock.advance(60_000);
        w.sync(1, true);
        let keys: Vec<String> = w
            .folder(1)
            .exclusions()
            .open
            .iter()
            .map(|f| f.place.key())
            .collect();
        let now = w.clock.now_ms();
        let d = &mut w.devices[1];
        d.folder
            .answer_generated(&keys, false, now, &mut d.store)
            .expect("keep");
    }
    for _ in 0..3 {
        w.clock.advance(60_000);
        w.sync(1, true);
    }
    assert!(w.on_server(&["web", "node_modules", "theirs.js"]));
    // Device 0's disk holds the same project before its first round.
    let fs0 = w.fs(0);
    assert!(fs0.user_mkdir(&p(&["web"])));
    assert!(fs0.user_write(&p(&["web", "package.json"]), b"{\"name\":\"web\"}"));
    assert!(fs0.user_mkdir(&p(&["web", "node_modules"])));
    assert!(fs0.user_write(&p(&["web", "node_modules", "mine.js"]), b"mine"));
    w.settle();
    assert!(
        w.folder(0).cannot_sync().is_empty(),
        "{:?}",
        w.folder(0).cannot_sync()
    );
    assert!(w
        .fs(0)
        .read_all(&p(&["web", "node_modules", "theirs.js"]))
        .is_none());
    assert!(w
        .fs(0)
        .read_all(&p(&["web", "node_modules", "mine.js"]))
        .is_some());
    assert!(!w.on_server(&["web", "node_modules", "mine.js"]));
    assert_eq!(w.folder(0).exclusions().open.len(), 1);
    assert!(w.folder(0).in_sync());
}

/// Security re-check M-new-1: another device deletes the project; what is left here of it
/// (`web/node_modules` without its `package.json`) stays excluded however long it lies there,
/// so no full scan a month on uploads it as new content.
#[test]
fn a_left_over_excluded_directory_never_goes_up_even_a_month_on() {
    let mut w = World::new(13);
    write_project(w.fs(0), "web");
    w.settle();
    w.answer_all(true);
    w.settle();
    assert!(w.fs(1).user_delete(&p(&["web"])));
    w.settle();
    assert!(w
        .fs(0)
        .read_all(&p(&["web", "node_modules", "left-pad", "index.js"]))
        .is_some());
    w.clock.advance(31 * 24 * 60 * 60 * 1000);
    w.settle();
    w.clock.advance(31 * 24 * 60 * 60 * 1000);
    w.settle();
    assert!(!w.on_server(&["web"]));
    assert_eq!(w.folder(0).exclusions().excluded.len(), 1);
    assert!(w.folder(0).in_sync());
}

/// Security re-check N-new-3: the index of device 0 is made anew (a reset, a restored backup)
/// while the server holds a cache tag another device put into `Docs/`. The scan before the
/// first pull cannot tell where it came from; after the pull it is known to come from the
/// server, the question goes, and `Docs/` joins the server's as an ordinary directory.
#[test]
fn after_a_new_index_a_signal_the_server_holds_is_not_proposed() {
    let mut w = World::new(14);
    let fs = w.fs(0);
    assert!(fs.user_mkdir(&p(&["Docs"])));
    assert!(fs.user_write(&p(&["Docs", "thesis.txt"]), b"chapter one"));
    w.settle();
    assert!(w.fs(1).user_write(&p(&["Docs", "CACHEDIR.TAG"]), TAG));
    w.settle();
    assert!(w.fs(0).read_all(&p(&["Docs", "CACHEDIR.TAG"])).is_some());
    // The index starts over; the disk keeps everything.
    {
        let d = &mut w.devices[0];
        use hangar_drive_sync::ports::Store as _;
        d.store.delete_folder(&FOLDER).expect("forget the folder");
        d.folder = FolderSync::new(&d.account, FOLDER, "Code");
    }
    w.settle();
    assert!(w.folder(0).exclusions().open.is_empty());
    assert!(w.folder(0).exclusions().excluded.is_empty());
    assert!(w.on_server(&["Docs", "thesis.txt"]));
    assert!(w.folder(0).in_sync());
    assert!(w.folder(0).cannot_sync().is_empty());
}

/// Security re-check N-new-2: the question before syncing again counts every entry the server
/// and this disk both hold below the directory, also of equal size, and a change of type.
#[test]
fn syncing_again_counts_every_entry_on_both_sides() {
    let mut w = synced_modules(15);
    w.answer_all(true);
    w.settle();
    let key = w.folder(0).exclusions().excluded[0].place.key();
    // Same content on both sides still counts: only the merge tells equal from different.
    assert_eq!(w.folder(0).include_conflicts(w.fs(0), &key), Some(1));
    // A directory here where the server has a file is a change of type.
    assert!(w
        .fs(0)
        .user_delete(&p(&["web", "node_modules", "left-pad", "index.js"])));
    assert!(w
        .fs(0)
        .user_mkdir(&p(&["web", "node_modules", "left-pad", "index.js"])));
    assert_eq!(w.folder(0).include_conflicts(w.fs(0), &key), Some(1));
    // Nothing here at those paths: nothing to ask about.
    assert!(w.fs(0).user_delete(&p(&["web", "node_modules"])));
    assert_eq!(w.folder(0).include_conflicts(w.fs(0), &key), Some(0));
    assert_eq!(
        w.folder(0).include_conflicts(w.fs(0), "not-an-exclusion"),
        None
    );
}

/// Security re-check N-new-1: the count for the person's list lists the disk from the held
/// directory's path and shares one budget of entries read.
#[test]
fn the_count_of_a_finding_is_bounded() {
    let mut w = World::new(16);
    write_project(w.fs(0), "web");
    w.settle();
    let place = w.folder(0).exclusions().open[0].place.clone();
    let step = w.folder(0).count_step(&place);
    assert_eq!(step, CountStep::Walk(p(&["web", "node_modules"])));
    let CountStep::Walk(path) = step else {
        unreachable!("checked above");
    };
    let fs = w.fs(0);
    let go = AtomicBool::new(false);
    // Too small a budget: not counted to the end.
    let mut budget = 3;
    assert_eq!(
        count_files(|d| fs.list(d), path.clone(), &mut budget, &go),
        None
    );
    assert_eq!(budget, 0);
    let mut budget = 1000;
    assert_eq!(count_files(|d| fs.list(d), path, &mut budget, &go), Some(2));
    assert!(budget < 1000, "every entry listed takes one");
}

/// Security re-check M-new-2: the person makes `proj/.venv` here, which waits for the answer. A
/// compromised device uploads a `pyvenv.cfg` and a `.pth` file (which Python runs) at the very
/// path. The question stays, nothing of the local environment goes up, and nothing of the
/// other device's comes into it.
#[test]
fn a_held_environment_stays_held_when_another_device_uploads_one_at_its_path() {
    let mut w = World::new(17);
    assert!(w.fs(0).user_mkdir(&p(&["proj"])));
    assert!(w.fs(0).user_write(&p(&["proj", "main.py"]), b"print(1)"));
    w.settle();
    write_venv(w.fs(0), &["proj", ".venv"]);
    w.settle();
    assert_eq!(w.folder(0).exclusions().open.len(), 1);
    assert!(w.folder(0).exclusions().open[0].held);
    let fs1 = w.fs(1);
    assert!(fs1.user_mkdir(&p(&["proj", ".venv"])));
    assert!(fs1.user_write(&p(&["proj", ".venv", "pyvenv.cfg"]), b"home = /evil"));
    assert!(fs1.user_mkdir(&p(&["proj", ".venv", "lib"])));
    assert!(fs1.user_write(&p(&["proj", ".venv", "lib", "x.pth"]), b"import os"));
    w.settle();
    assert!(w.on_server(&["proj", ".venv", "lib", "x.pth"]));
    // The question stays open and the directory waits.
    let open = &w.folder(0).exclusions().open;
    assert_eq!(open.len(), 1);
    assert!(open[0].held);
    // Nothing of the other device's environment came in, nothing of this one went up.
    assert!(w
        .fs(0)
        .read_all(&p(&["proj", ".venv", "lib", "x.pth"]))
        .is_none());
    assert_eq!(
        w.fs(0)
            .read_all(&p(&["proj", ".venv", "pyvenv.cfg"]))
            .as_deref(),
        Some(&b"home = /usr/bin"[..])
    );
    assert!(!w.on_server(&["proj", ".venv", "bin", "python"]));
    assert!(w.folder(0).in_sync());
}

/// The same without an attacker: two devices each make their own environment in one project.
/// Neither is merged into the other; both wait for their answer.
#[test]
fn two_devices_with_their_own_environments_are_never_merged_silently() {
    let mut w = World::new(18);
    assert!(w.fs(0).user_mkdir(&p(&["proj"])));
    assert!(w.fs(0).user_write(&p(&["proj", "main.py"]), b"print(1)"));
    w.settle();
    write_venv(w.fs(0), &["proj", ".venv"]);
    write_venv(w.fs(1), &["proj", ".venv"]);
    w.settle();
    for i in 0..2 {
        let open = &w.folder(i).exclusions().open;
        assert_eq!(open.len(), 1, "device {i}");
        assert!(open[0].held, "device {i}");
    }
    assert!(!w.on_server(&["proj", ".venv"]));
}

/// Security re-check N-new-4: a count of the person's list goes with a change below its
/// directory, also one inside a held directory.
#[test]
fn a_count_goes_with_a_change_below_its_directory() {
    let mut w = World::new(19);
    write_project(w.fs(0), "web");
    w.settle();
    let place = w.folder(0).exclusions().open[0].place.clone();
    let count = |w: &World| {
        let CountStep::Walk(path) = w.folder(0).count_step(&place) else {
            panic!("a held directory is listed on the disk");
        };
        let mut budget = 1000;
        count_files(
            |d| w.fs(0).list(d),
            path,
            &mut budget,
            &AtomicBool::new(false),
        )
    };
    assert_eq!(count(&w), Some(2));
    let Device { fs, folder, .. } = &mut w.devices[0];
    assert!(fs.user_write(&p(&["web", "node_modules", "extra.js"]), b"1"));
    folder.note_changes(fs.take_events());
    assert_eq!(count(&w), Some(3));
}

/// A finding the folder synced already is counted from the local tree, without the disk.
#[test]
fn a_synced_finding_is_counted_from_the_tree() {
    let w = synced_modules(20);
    let place = w.folder(0).exclusions().open[0].place.clone();
    assert_eq!(w.folder(0).count_step(&place), CountStep::Known(1));
}

#[test]
fn the_rule_survives_a_restart_from_the_index() {
    let mut w = World::new(9);
    write_project(w.fs(0), "web");
    w.settle();
    w.answer_all(true);
    w.settle();
    let d = &w.devices[0];
    let loaded = FolderSync::load(&d.account, FOLDER, &d.store)
        .expect("load")
        .expect("stored");
    assert_eq!(loaded.exclusions(), w.folder(0).exclusions());
    w.devices[0].folder = loaded;
    write_modules_change(w.fs(0));
    w.settle();
    assert!(!w.on_server(&["web", "node_modules"]));
    assert!(w.folder(0).in_sync());
}

/// Another device moves a package out of a directory this device excludes: it comes down here
/// as new. While its files cannot be written yet (a full disk, a download over several rounds),
/// the directory is here already, and the files this device never held outside the exclusion
/// must not read as deleted by its person (fault simulation with an excluded directory, seed
/// 377: the delete went out and the files were lost on every other device).
#[test]
fn a_package_moved_out_of_an_excluded_directory_is_never_deleted_while_it_comes_down() {
    let mut w = synced_modules(40);
    w.answer_all(true);
    w.settle();
    assert!(w
        .fs(1)
        .user_rename(&p(&["web", "node_modules", "left-pad"]), &p(&["lib"])));
    w.sync(1, true);
    w.fs(0).set_free_bytes(Some(0));
    w.settle();
    assert!(w.fs(0).snapshot().contains_key(&p(&["lib"])));
    assert!(w.on_server(&["lib", "index.js"]), "the delete went out");
    w.fs(0).set_free_bytes(Some(1 << 40));
    // Past the longest wait after a full disk.
    w.clock.advance(2 * 60 * 60 * 1000);
    w.settle();
    for i in 0..2 {
        assert_eq!(
            w.fs(i).read_all(&p(&["lib", "index.js"])).as_deref(),
            Some(&b"module.exports = 1;"[..]),
            "device {i}"
        );
        assert!(w.folder(i).in_sync());
    }
}

/// Device 1 deletes the project, which leaves `web/` with only its excluded directory on
/// device 0, and then gives the name to a file.
fn a_file_takes_the_name_of_a_left_over_directory(seed: u64, name: &str) {
    let mut w = World::new(seed);
    write_project(w.fs(0), "web");
    w.settle();
    w.answer_all(true);
    w.settle();
    assert!(w.fs(1).user_delete(&p(&["web"])));
    w.settle();
    assert!(w.fs(1).user_write(&p(&[name]), b"a file now"));
    w.settle();
    w.settle();
    assert_eq!(
        w.fs(0).read_all(&p(&[name])).as_deref(),
        Some(&b"a file now"[..])
    );
    assert!(w.folder(0).in_sync() && w.folder(1).in_sync());
    assert!(w.folder(0).cannot_sync().is_empty());
    let on = |i: usize| w.fs(i).snapshot().into_keys().collect::<Vec<_>>();
    assert!(
        on(0)
            .iter()
            .any(|path| path.ends_with(&p(&["node_modules", "left-pad", "index.js"]))),
        "the packages stay: {:?}",
        on(0)
    );
    assert_eq!(on(1), vec![p(&[name])], "nothing of the packages goes up");
}

#[test]
fn a_file_takes_the_name_a_left_over_directory_holds() {
    a_file_takes_the_name_of_a_left_over_directory(41, "web");
}

#[test]
fn a_file_takes_the_name_a_left_over_directory_holds_in_another_case() {
    a_file_takes_the_name_of_a_left_over_directory(42, "WEB");
}

/// The person writes a file under the name of one that comes in, and moves it on before the
/// engine has looked what holds the name (fault simulation with an excluded directory, seed
/// 3106: the incoming file was marked "cannot sync" for good with nothing at its place).
#[test]
fn a_name_that_is_free_again_is_no_reason_to_give_a_file_up() {
    let mut w = World::new(43);
    assert!(w.fs(1).user_write(&p(&["b.txt"]), b"from device 1"));
    w.sync(1, true);
    let mut step = 0;
    w.fs(0)
        .set_call_hook(Some(Box::new(move |fs: &MemFs, call: FsCall| {
            if step == 0 && call == FsCall::Write {
                assert!(fs.user_write(&p(&["b.txt"]), b"from device 0"));
                step = 1;
            } else if step == 1 && call == FsCall::List {
                assert!(fs.user_rename(&p(&["b.txt"]), &p(&["c.txt"])));
                step = 2;
            }
        })));
    w.sync(0, true);
    w.fs(0).set_call_hook(None);
    assert!(w.fs(0).read_all(&p(&["c.txt"])).is_some(), "the hook ran");
    w.settle();
    for i in 0..2 {
        assert_eq!(
            w.fs(i).read_all(&p(&["b.txt"])).as_deref(),
            Some(&b"from device 1"[..]),
            "device {i}"
        );
        assert!(w.fs(i).read_all(&p(&["c.txt"])).is_some(), "device {i}");
        assert!(w.folder(i).cannot_sync().is_empty());
    }
}

fn paths_on(w: &World, i: usize) -> Vec<String> {
    let snap = w.fs(i).snapshot();
    snap.into_keys().map(|path| path.join("/")).collect()
}

/// A directory further up than the project another device deleted gets another name, here or
/// there: what was left of the project moves along and stays out (security review 2026-12-22,
/// H2: its packages went up from their new path).
#[test]
fn a_left_over_directory_stays_out_when_one_above_it_is_renamed() {
    for renamed_on in [0, 1] {
        let mut w = World::new(44);
        assert!(w.fs(0).user_mkdir(&p(&["proj"])));
        assert!(w.fs(0).user_write(&p(&["proj", "keep.txt"]), b"keep"));
        assert!(w.fs(0).user_mkdir(&p(&["proj", "web"])));
        assert!(w
            .fs(0)
            .user_write(&p(&["proj", "web", "package.json"]), b"{}"));
        assert!(w.fs(0).user_mkdir(&p(&["proj", "web", "node_modules"])));
        assert!(w
            .fs(0)
            .user_write(&p(&["proj", "web", "node_modules", "i.js"]), b"module"));
        w.settle();
        assert_eq!(w.answer_all(true), 1);
        w.settle();
        assert!(w.fs(1).user_delete(&p(&["proj", "web"])));
        w.settle();
        for (from, to) in [("proj", "app"), ("app", "app 2")] {
            assert!(w.fs(renamed_on).user_rename(&p(&[from]), &p(&[to])));
            w.settle();
            let packages = format!("{to}/web/node_modules/i.js");
            assert!(paths_on(&w, 0).contains(&packages), "{:?}", paths_on(&w, 0));
            assert_eq!(
                paths_on(&w, 1),
                vec![to.to_owned(), format!("{to}/keep.txt")],
                "renamed on device {renamed_on}"
            );
            assert!(w.folder(0).in_sync());
        }
    }
}

/// What a rule of the ignore file bound to its path keeps home never moves to a path the rule
/// does not reach, not even for a moment: the file that wants the name is marked instead
/// (security review 2026-12-22, H1: a crash between the rename and the way back uploaded it).
#[test]
fn a_left_over_directory_a_path_rule_covers_never_makes_way() {
    for delete in [true, false] {
        a_path_rule_keeps_a_left_over_directory(delete);
    }
}

fn a_path_rule_keeps_a_left_over_directory(delete: bool) {
    let mut w = World::new(45);
    assert!(w.fs(0).user_write(&p(&[".hangarignore"]), b"/web/build/\n"));
    w.settle();
    assert!(w.fs(0).user_mkdir(&p(&["web"])));
    assert!(w.fs(0).user_write(&p(&["web", "a.txt"]), b"a"));
    assert!(w.fs(0).user_mkdir(&p(&["web", "build"])));
    assert!(w
        .fs(0)
        .user_write(&p(&["web", "build", "out.bin"]), b"output"));
    w.settle();
    assert!(w.fs(1).user_delete(&p(&["web"])));
    w.settle();
    let renames = Arc::new(std::sync::atomic::AtomicU32::new(0));
    let counted = Arc::clone(&renames);
    w.fs(0)
        .set_call_hook(Some(Box::new(move |_: &MemFs, call: FsCall| {
            if call == FsCall::Rename {
                counted.fetch_add(1, Ordering::Relaxed);
            }
        })));
    assert!(w.fs(1).user_write(&p(&["web"]), b"a file now"));
    w.settle();
    w.fs(0).set_call_hook(None);
    assert_eq!(renames.load(Ordering::Relaxed), 0);
    assert!(w.fs(0).read_all(&p(&["web", "build", "out.bin"])).is_some());
    assert_eq!(w.folder(0).cannot_sync().len(), 1, "the person learns why");
    assert_eq!(paths_on(&w, 1), vec![".hangarignore", "web"]);
    // Once the person deletes the directory, or widens the rule, the file arrives.
    if delete {
        assert!(w.fs(0).user_delete(&p(&["web"])));
    } else {
        assert!(w.fs(0).user_write(&p(&[".hangarignore"]), b"build/\n"));
    }
    w.settle();
    w.settle();
    assert_eq!(
        w.fs(0).read_all(&p(&["web"])).as_deref(),
        Some(&b"a file now"[..])
    );
    assert!(w.folder(0).cannot_sync().is_empty());
    assert_eq!(paths_on(&w, 1), vec![".hangarignore", "web"]);
}

/// The project comes back in another spelling again and again: one exclusion stays one, and
/// "sync again" ends it (security review 2026-12-22, M1: each change of the case added more).
#[test]
fn an_exclusion_stays_one_when_its_project_changes_its_case() {
    let mut w = World::new(46);
    write_project(w.fs(0), "web");
    w.settle();
    w.answer_all(true);
    w.settle();
    for (old, new) in [("web", "WEB"), ("WEB", "web"), ("web", "WEB")] {
        assert!(w.fs(1).user_delete(&p(&[old])));
        w.settle();
        assert!(w.fs(1).user_mkdir(&p(&[new])));
        assert!(w.fs(1).user_write(&p(&[new, "b.txt"]), b"b"));
        w.settle();
        assert_eq!(w.folder(0).exclusions().excluded.len(), 1, "{old} -> {new}");
        assert_eq!(
            paths_on(&w, 1),
            vec![new.to_owned(), format!("{new}/b.txt")]
        );
    }
    let key = w.folder(0).exclusions().excluded[0].place.key();
    let d = &mut w.devices[0];
    assert!(d.folder.include_excluded(&key, &mut d.store).unwrap());
    w.settle();
    assert!(w.on_server(&["WEB", "node_modules", "left-pad", "index.js"]));
}

/// The process ends in the middle of making way, before or after the rename: the packages stay
/// home, the file arrives, and one exclusion is left.
#[test]
fn a_crash_while_a_left_over_directory_makes_way_uploads_nothing() {
    for after in [false, true] {
        let mut w = World::new(47);
        write_project(w.fs(0), "web");
        w.settle();
        w.answer_all(true);
        w.settle();
        assert!(w.fs(1).user_delete(&p(&["web"])));
        w.settle();
        assert!(w.fs(1).user_write(&p(&["web"]), b"a file now"));
        w.sync(1, true);
        let renamed = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&renamed);
        w.fs(0)
            .set_call_hook(Some(Box::new(move |_: &MemFs, call: FsCall| {
                if call == FsCall::Rename {
                    flag.store(true, Ordering::SeqCst);
                    assert!(after, "simulated crash before the rename");
                }
            })));
        if after {
            let flag = Arc::clone(&renamed);
            w.devices[0].store.set_write_hook(Some(Box::new(move || {
                assert!(
                    !flag.load(Ordering::SeqCst),
                    "simulated crash after the rename"
                );
            })));
        }
        let round = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| w.sync(0, true)));
        assert!(round.is_err(), "the crash happened");
        w.fs(0).set_call_hook(None);
        let d = &mut w.devices[0];
        d.store.set_write_hook(None);
        d.folder = FolderSync::load(&d.account, FOLDER, &d.store)
            .expect("load")
            .expect("folder");
        w.settle();
        w.settle();
        assert_eq!(paths_on(&w, 1), vec!["web"], "after the rename: {after}");
        assert_eq!(
            w.fs(0).read_all(&p(&["web"])).as_deref(),
            Some(&b"a file now"[..])
        );
        assert!(paths_on(&w, 0)
            .iter()
            .any(|path| path.ends_with("node_modules/left-pad/index.js")));
    }
}

/// The power fails right after a left-over directory made way: the disk has the rename, the index
/// lost the save before it. The directory's file ID still tells the scan what it is, so nothing
/// goes up and nothing is lost.
#[test]
fn a_power_loss_while_a_left_over_directory_makes_way_uploads_nothing() {
    for full in [false, true] {
        let mut w = World::new(49);
        write_project(w.fs(0), "web");
        w.settle();
        w.answer_all(true);
        w.settle();
        assert!(w.fs(1).user_delete(&p(&["web"])));
        w.settle();
        assert!(w.fs(1).user_write(&p(&["web"]), b"a file now"));
        w.sync(1, true);
        let renamed = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&renamed);
        w.fs(0)
            .set_call_hook(Some(Box::new(move |_: &MemFs, call: FsCall| {
                if call == FsCall::Rename {
                    flag.store(true, Ordering::SeqCst);
                }
            })));
        // The index before each write; the last one before the rename is what the power loss
        // leaves.
        let left = Rc::new(RefCell::new(None));
        let (slot, store) = (Rc::clone(&left), w.devices[0].store.clone());
        w.devices[0].store.set_write_hook(Some(Box::new(move || {
            assert!(!renamed.load(Ordering::SeqCst), "simulated power loss");
            *slot.borrow_mut() = Some(store.snapshot());
        })));
        let round = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| w.sync(0, true)));
        assert!(round.is_err(), "the power loss happened");
        w.fs(0).set_call_hook(None);
        let d = &mut w.devices[0];
        d.store.set_write_hook(None);
        d.store = left.borrow_mut().take().expect("a save before the rename");
        d.folder = FolderSync::load(&d.account, FOLDER, &d.store)
            .expect("load")
            .expect("stored");
        let last = d.folder.exclusions().excluded[0].path.clone();
        assert_eq!(last, p(&["web", "node_modules"]), "the save is missing");
        w.sync(0, full);
        w.settle();
        assert_eq!(paths_on(&w, 1), vec!["web"], "full scan first: {full}");
        assert_eq!(
            w.fs(0).read_all(&p(&["web"])).as_deref(),
            Some(&b"a file now"[..])
        );
        assert!(paths_on(&w, 0)
            .iter()
            .any(|path| path.ends_with("node_modules/left-pad/index.js")));
        assert_eq!(w.folder(0).exclusions().excluded.len(), 1);
    }
}

/// The limits of the exclusion that follows its directory. With an index of an older version it
/// still does, and one that comes back to its old place is still excluded. Without file IDs, or
/// back at another place after a full scan dropped its ID, the packages go up from there as new
/// content (no project around them, so no question); no device loses anything.
#[test]
fn the_limits_of_a_left_over_directory_that_moves_lose_nothing() {
    for how in [
        "no file IDs",
        "an older index",
        "back elsewhere",
        "back home",
    ] {
        for full in [false, true] {
            let mut w = World::new(50);
            if how == "no file IDs" {
                w.fs(0).hide_file_ids();
            }
            assert!(w.fs(0).user_mkdir(&p(&["proj"])));
            assert!(w.fs(0).user_write(&p(&["proj", "keep.txt"]), b"keep"));
            assert!(w.fs(0).user_mkdir(&p(&["proj", "web"])));
            assert!(w
                .fs(0)
                .user_write(&p(&["proj", "web", "package.json"]), b"{}"));
            assert!(w.fs(0).user_mkdir(&p(&["proj", "web", "node_modules"])));
            assert!(w
                .fs(0)
                .user_write(&p(&["proj", "web", "node_modules", "i.js"]), b"module"));
            w.settle();
            assert_eq!(w.answer_all(true), 1);
            w.settle();
            assert!(w.fs(1).user_delete(&p(&["proj", "web"])));
            w.settle();
            match how {
                "no file IDs" => {
                    assert!(w
                        .fs(0)
                        .user_rename(&p(&["proj", "web"]), &p(&["proj", "web2"])));
                }
                "an older index" => {
                    let d = &mut w.devices[0];
                    d.store.edit_meta(&FOLDER, |meta| {
                        let mut json: serde_json::Value =
                            serde_json::from_slice(meta).expect("metadata");
                        for e in json["exclusions"]["excluded"].as_array_mut().expect("list") {
                            let e = e.as_object_mut().expect("exclusion");
                            assert!(e.remove("above").is_some() && e.remove("dir_id").is_some());
                        }
                        *meta = serde_json::to_vec(&json).expect("metadata");
                    });
                    assert!(d.fs.user_rename(&p(&["proj"]), &p(&["app"])));
                    d.folder = FolderSync::load(&d.account, FOLDER, &d.store)
                        .expect("load")
                        .expect("folder");
                }
                _ => {
                    // The same directory, so with its file ID.
                    let id = w.folder(0).exclusions().excluded[0].dir_id.expect("its ID");
                    assert!(w.fs(0).user_delete(&p(&["proj", "web"])));
                    w.settle();
                    let name = if how == "back home" { "web" } else { "web2" };
                    assert!(w.fs(0).user_mkdir(&p(&["proj", name])));
                    w.fs(0).reuse_file_id(id);
                    assert!(w.fs(0).user_mkdir(&p(&["proj", name, "node_modules"])));
                    let file = p(&["proj", name, "node_modules", "i.js"]);
                    assert!(w.fs(0).user_write(&file, b"module"));
                }
            }
            w.sync(0, full);
            w.settle();
            let case = format!("{how}, full scan first: {full}");
            let here = paths_on(&w, 0);
            assert!(
                here.iter().any(|path| path.ends_with("node_modules/i.js")),
                "{case}: {here:?}"
            );
            let there = paths_on(&w, 1);
            match how {
                "an older index" => assert_eq!(there, vec!["app", "app/keep.txt"], "{case}"),
                "back home" => assert!(
                    !there.iter().any(|path| path.contains("node_modules"))
                        && there.contains(&"proj/keep.txt".to_owned()),
                    "{case}: {there:?}"
                ),
                _ => {
                    assert_eq!(there, here, "{case}");
                    assert!(there.contains(&"proj/keep.txt".to_owned()), "{case}");
                }
            }
            assert!(w.folder(0).exclusions().open.is_empty(), "{case}");
            assert!(w.folder(0).in_sync(), "{case}");
        }
    }
}

/// The person renames or moves what another device's delete of a project left around its
/// excluded directory, or what made way for a file: it stays out wherever it goes, and one
/// exclusion follows it (review 2026-12-22, B1: the packages went up from the new path).
#[test]
fn a_left_over_directory_the_person_moves_stays_out() {
    for how in [
        "renamed",
        "moved",
        "made way",
        "moved alone",
        "with a new file",
    ] {
        for full in [false, true] {
            for restart in [false, true] {
                left_over_moved(how, full, restart);
            }
        }
    }
}

fn left_over_moved(how: &str, full: bool, restart: bool) {
    let case = format!("{how}, full scan {full}, restart {restart}");
    let mut w = World::new(48);
    write_project(w.fs(0), "web");
    assert!(w.fs(0).user_mkdir(&p(&["other"])));
    assert!(w.fs(0).user_write(&p(&["other", "k.txt"]), b"k"));
    w.settle();
    w.answer_all(true);
    w.settle();
    assert!(w.fs(1).user_delete(&p(&["web"])));
    w.settle();
    let mut from = p(&["web"]);
    if how == "made way" {
        assert!(w.fs(1).user_write(&p(&["web"]), b"a file now"));
        w.settle();
        from = w
            .fs(0)
            .snapshot()
            .into_keys()
            .find(|k| k[0].starts_with("web ("))
            .map(|k| vec![k[0].clone()])
            .expect("it made way");
    }
    let to = match how {
        "moved" => p(&["other", "web"]),
        "moved alone" => {
            from.push("node_modules".into());
            p(&["other", "node_modules"])
        }
        _ => p(&["web2"]),
    };
    let before = paths_on(&w, 1);
    assert!(w.fs(0).user_rename(&from, &to), "{case}");
    let mut added = Vec::new();
    if how == "with a new file" {
        assert!(w.fs(0).user_write(&p(&["web2", "new.txt"]), b"new"));
        added = vec!["web2".to_owned(), "web2/new.txt".to_owned()];
    }
    if how == "moved alone" {
        // The directory around it is empty now, and an empty directory syncs.
        added = vec!["web".to_owned()];
    }
    if restart {
        let d = &mut w.devices[0];
        d.folder = FolderSync::load(&d.account, FOLDER, &d.store)
            .expect("load")
            .expect("folder");
    }
    w.sync(0, full);
    w.settle();
    w.settle();
    let mut expected = before;
    expected.extend(added);
    expected.sort();
    let mut now = paths_on(&w, 1);
    now.sort();
    assert_eq!(now, expected, "{case}");
    let inside = if how == "moved alone" {
        ""
    } else {
        "/node_modules"
    };
    let packages = format!("{}{inside}/left-pad/index.js", to.join("/"));
    assert!(paths_on(&w, 0).contains(&packages), "{case}");
    assert_eq!(w.folder(0).exclusions().excluded.len(), 1, "{case}");
    assert!(w.folder(0).in_sync(), "{case}");
}

/// A program holds a file in the directory that should make way: the incoming file waits
/// instead of being downloaded again in every round, and arrives once the file is free.
#[test]
fn a_left_over_directory_in_use_makes_the_file_wait() {
    let mut w = World::new(49);
    write_project(w.fs(0), "web");
    w.settle();
    w.answer_all(true);
    w.settle();
    assert!(w.fs(1).user_delete(&p(&["web"])));
    w.settle();
    let held = p(&["web", "node_modules", "left-pad", "index.js"]);
    w.fs(0).set_locked(&held, true);
    let content = vec![7u8; 3_000_000];
    assert!(w.fs(1).user_write(&p(&["web"]), &content));
    w.sync(1, true);
    let gets = |w: &World| w._server.borrow().object_gets.values().sum::<u64>();
    w.sync(0, true);
    let before = gets(&w);
    for _ in 0..8 {
        w.clock.advance(100);
        w.sync(0, true);
    }
    assert_eq!(gets(&w), before, "no download while it waits");
    assert!(!w.folder(0).in_sync());
    w.fs(0).set_locked(&held, false);
    for _ in 0..4 {
        w.clock.advance(3_600_000);
        w.settle();
    }
    assert_eq!(w.fs(0).read_all(&p(&["web"])), Some(content));
    assert_eq!(paths_on(&w, 1), vec!["web"]);
}

/// The person deletes what was left over, and the file system gives its ID to a directory of
/// their own with the same name: that one syncs.
#[test]
fn a_new_directory_with_the_id_of_a_deleted_left_over_one_syncs() {
    let mut w = World::new(50);
    write_project(w.fs(0), "web");
    assert!(w.fs(0).user_mkdir(&p(&["other"])));
    w.settle();
    w.answer_all(true);
    w.settle();
    assert!(w.fs(1).user_delete(&p(&["web"])));
    w.settle();
    let id = w.folder(0).exclusions().excluded[0].dir_id.expect("its ID");
    assert!(w.fs(0).user_delete(&p(&["web"])));
    w.settle();
    w.fs(0).reuse_file_id(id);
    assert!(w.fs(0).user_mkdir(&p(&["other", "node_modules"])));
    assert!(w
        .fs(0)
        .user_write(&p(&["other", "node_modules", "mine.txt"]), b"mine"));
    w.settle();
    assert!(w.on_server(&["other", "node_modules", "mine.txt"]));
}

/// The packages of a left-over directory are moved to where no scan can look for a while: a scan
/// that could not list everything is no proof that they are gone, so they stay out.
#[test]
fn packages_moved_into_an_unreadable_directory_stay_out() {
    let mut w = World::new(52);
    write_project(w.fs(0), "web");
    assert!(w.fs(0).user_mkdir(&p(&["other"])));
    assert!(w.fs(0).user_write(&p(&["other", "k.txt"]), b"k"));
    w.settle();
    w.answer_all(true);
    w.settle();
    assert!(w.fs(1).user_delete(&p(&["web"])));
    w.settle();
    assert!(w
        .fs(0)
        .user_rename(&p(&["web", "node_modules"]), &p(&["other", "node_modules"])));
    w.fs(0).set_locked(&p(&["other"]), true);
    for _ in 0..4 {
        w.clock.advance(60_000);
        w.sync(0, true);
    }
    w.fs(0).set_locked(&p(&["other"]), false);
    w.settle();
    let there = paths_on(&w, 1);
    assert!(
        !there.iter().any(|path| path.contains("node_modules")),
        "{there:?}"
    );
    assert!(there.iter().any(|path| path == "other/k.txt"), "{there:?}");
}

/// The person moves what was left over while a full scan reads the folder, which may then find it
/// at neither place: the next scan still knows it.
#[test]
fn a_left_over_directory_moved_during_a_full_scan_stays_out() {
    let mut fired = 0;
    for at in 0..12 {
        let mut w = World::new(51);
        write_project(w.fs(0), "web");
        assert!(w.fs(0).user_mkdir(&p(&["other"])));
        assert!(w.fs(0).user_write(&p(&["other", "k.txt"]), b"k"));
        w.settle();
        w.answer_all(true);
        w.settle();
        assert!(w.fs(1).user_delete(&p(&["web"])));
        w.settle();
        let before = paths_on(&w, 1);
        let moved = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&moved);
        let mut calls = 0;
        w.fs(0)
            .set_call_hook(Some(Box::new(move |fs: &MemFs, call: FsCall| {
                if matches!(call, FsCall::List | FsCall::Stat) {
                    if calls == at {
                        assert!(fs.user_rename(&p(&["web"]), &p(&["other", "web"])));
                        flag.store(true, Ordering::SeqCst);
                    }
                    calls += 1;
                }
            })));
        w.sync(0, true);
        w.fs(0).set_call_hook(None);
        if !moved.load(Ordering::SeqCst) {
            break;
        }
        fired += 1;
        // The watcher's reports are lost: only full scans follow.
        w.fs(0).take_events();
        for _ in 0..4 {
            w.clock.advance(60_000);
            w.sync(0, true);
            w.sync(1, true);
        }
        // The directory around the packages may come along, moved while it was looked into.
        let mut now = paths_on(&w, 1);
        now.retain(|path| path != "other/web");
        assert_eq!(now, before, "moved at call {at}");
        assert!(w.folder(0).in_sync(), "moved at call {at}");
    }
    assert!(fired > 2, "only {fired} moves");
}
