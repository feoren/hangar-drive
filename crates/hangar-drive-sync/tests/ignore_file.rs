//! The ignore file of a synced folder (ADR 0001, amendment "ignore file per folder"): made once
//! with the defaults, synced like any file, and what it matches is never uploaded, downloaded,
//! written or deleted, nor counted for a delete question; what the server holds there stays.
//! Generated directories the scan finds are excluded without a question when the setting says
//! so, named in a quiet notice.
//!
//! Two devices share one folder through the in-memory ports; device 0 behaves like Windows
//! (case-insensitive), device 1 like Linux.

use std::cell::RefCell;
use std::rc::Rc;

use hangar_drive_crypto::devicelog::LogDevice;
use hangar_drive_crypto::identity::DeviceIdentity;
use hangar_drive_protocol::ids::{AccountId, DeviceId, FolderId, InviteToken};
use hangar_drive_sync::account::Account;
use hangar_drive_sync::chunker::DynEntropy;
use hangar_drive_sync::folder::{Ctx, FolderSettings, FolderSync};
use hangar_drive_sync::ignore_file::{default_content, IGNORE_FILE};
use hangar_drive_sync::memory::{
    ManualClock, MemFs, MemKeychain, MemServer, MemStore, SeededRandom, ServerState,
};
use hangar_drive_sync::ports::Clock;
use hangar_drive_sync::tree::{Tree, ROOT};

const ACCOUNT: AccountId = AccountId::from_bytes([0xac; 16]);
const FOLDER: FolderId = FolderId::from_bytes([0xf2; 16]);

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

fn file() -> Vec<String> {
    p(&[IGNORE_FILE])
}

impl World {
    fn new(seed: u64, settings: FolderSettings) -> World {
        let mut rng = SeededRandom::new(seed);
        let clock = ManualClock::at(1_795_651_200_000);
        let server = MemServer::new_shared();
        let settings = FolderSettings {
            hash_threads: 1,
            ..settings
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

    /// One round with a full scan.
    fn sync(&mut self, i: usize) {
        self.devices[i].fs.take_events();
        self.devices[i].folder.request_full_scan();
        self.with(i, |folder, cx| folder.round(cx)).expect("round");
    }

    /// Rounds on the devices, past the delete delay, until nothing moves.
    fn settle_on(&mut self, devices: &[usize]) {
        for _ in 0..8 {
            self.clock.advance(60_000);
            for i in devices {
                self.sync(*i);
            }
        }
    }

    fn settle(&mut self) {
        self.settle_on(&[0, 1]);
    }

    fn fs(&self, i: usize) -> &MemFs {
        &self.devices[i].fs
    }

    fn folder(&self, i: usize) -> &FolderSync {
        &self.devices[i].folder
    }

    /// Whether the server's tree (as device `i` last pulled it) holds `path`.
    fn on_server(&self, i: usize, path: &[&str]) -> bool {
        self.devices[i].folder.remote().lookup(&p(path)).is_some()
    }

    /// The bytes of `path` on device `i`'s disk.
    fn read(&self, i: usize, path: &[&str]) -> Option<Vec<u8>> {
        self.fs(i).read_all(&p(path))
    }

    /// Ends device `i`'s run and loads the folder from its local index, as a restart does.
    fn restart(&mut self, i: usize) {
        let d = &mut self.devices[i];
        d.folder = FolderSync::load(&d.account, FOLDER, &d.store)
            .expect("load")
            .expect("stored");
    }
}

/// The entries at the root of `tree` named like the ignore file, conflict copies included.
fn ignore_files_at_root(tree: &Tree) -> usize {
    tree.children(&ROOT)
        .filter_map(|c| tree.get(c))
        .filter(|n| n.name.to_ascii_lowercase().starts_with(".hangarignore"))
        .count()
}

fn making() -> FolderSettings {
    FolderSettings {
        make_ignore_file: true,
        ..FolderSettings::default()
    }
}

fn write_modules(fs: &MemFs, root: &str) {
    assert!(fs.user_mkdir(&p(&[root])));
    assert!(fs.user_write(&p(&[root, "package.json"]), b"{\"name\":\"web\"}"));
    assert!(fs.user_mkdir(&p(&[root, "node_modules"])));
    assert!(fs.user_mkdir(&p(&[root, "node_modules", "left-pad"])));
    assert!(fs.user_write(
        &p(&[root, "node_modules", "left-pad", "index.js"]),
        b"module.exports = 1;"
    ));
}

#[test]
fn every_folder_gets_one_ignore_file_that_both_devices_share() {
    let mut w = World::new(1, making());
    w.settle();
    for i in 0..2 {
        assert_eq!(
            w.read(i, &[IGNORE_FILE]).as_deref(),
            Some(default_content().as_bytes()),
            "device {i}"
        );
        assert_eq!(ignore_files_at_root(w.folder(i).remote()), 1);
        assert_eq!(ignore_files_at_root(w.folder(i).local()), 1);
        assert!(w.folder(i).in_sync());
    }
    // A default pattern holds on both devices: the packages never go up.
    write_modules(w.fs(1), "web");
    w.settle();
    assert!(w.on_server(0, &["web", "package.json"]));
    assert!(!w.on_server(0, &["web", "node_modules"]));
    assert!(w
        .read(0, &["web", "node_modules", "left-pad", "index.js"])
        .is_none());
    // Covered by the file, the directory is no question either.
    assert!(w.folder(1).exclusions().open.is_empty());
    assert!(w.folder(1).exclusions().excluded.is_empty());
}

#[test]
fn a_deleted_ignore_file_stays_deleted_also_after_a_restart() {
    let mut w = World::new(2, making());
    w.settle();
    assert!(w.fs(0).user_delete(&file()));
    w.settle();
    for i in 0..2 {
        assert!(w.read(i, &[IGNORE_FILE]).is_none(), "device {i}");
        assert!(!w.on_server(i, &[IGNORE_FILE]));
    }
    w.restart(0);
    w.restart(1);
    w.settle();
    for i in 0..2 {
        assert!(w.read(i, &[IGNORE_FILE]).is_none(), "device {i}");
    }
    // Without the file, nothing is ignored by it any more.
    write_modules(w.fs(0), "web");
    w.settle();
    assert!(w.on_server(1, &["web", "package.json"]));
    assert!(w.folder(0).meta().ignore_rules.is_none());
}

#[test]
fn a_file_that_is_there_is_never_replaced() {
    let mut w = World::new(3, making());
    assert!(w.fs(0).user_write(&file(), b"*.log\n"));
    w.settle();
    for i in 0..2 {
        assert_eq!(w.read(i, &[IGNORE_FILE]).as_deref(), Some(&b"*.log\n"[..]));
        assert_eq!(ignore_files_at_root(w.folder(i).local()), 1);
    }
    // Its own rules hold, not the defaults.
    assert!(w.fs(0).user_write(&p(&["debug.log"]), b"x"));
    write_modules(w.fs(0), "web");
    w.settle();
    assert!(!w.on_server(1, &["debug.log"]));
    assert!(w.on_server(1, &["web", "package.json"]));
    // `node_modules` is not in this file: it is the usual question again.
    assert_eq!(w.folder(0).exclusions().open.len(), 1);
}

/// A folder that synced before this version gets the file once after the update; the rules
/// apply from then on, and what the server held there already stays as it was.
#[test]
fn an_existing_folder_gets_the_file_once_and_the_server_keeps_what_it_has() {
    let mut w = World::new(4, FolderSettings::default());
    write_modules(w.fs(0), "web");
    // Kept, so the packages sync like any directory before the update.
    w.settle();
    let keys: Vec<String> = w
        .folder(0)
        .exclusions()
        .open
        .iter()
        .map(|f| f.place.key())
        .collect();
    let now = w.clock.now_ms();
    let d = &mut w.devices[0];
    d.folder
        .answer_generated(&keys, false, now, &mut d.store)
        .expect("answer");
    w.settle();
    assert!(w.on_server(1, &["web", "node_modules", "left-pad", "index.js"]));
    // The update: the folder makes its file once.
    w.settings.make_ignore_file = true;
    w.settle();
    assert_eq!(
        w.read(1, &[IGNORE_FILE]).as_deref(),
        Some(default_content().as_bytes())
    );
    // A change below `node_modules` goes nowhere, a delete neither; the server keeps its
    // version and the other device its files.
    assert!(w.fs(0).user_write(
        &p(&["web", "node_modules", "left-pad", "index.js"]),
        b"module.exports = 2;"
    ));
    w.settle();
    assert_eq!(
        w.read(1, &["web", "node_modules", "left-pad", "index.js"])
            .as_deref(),
        Some(&b"module.exports = 1;"[..])
    );
    assert!(w.fs(0).user_delete(&p(&["web", "node_modules"])));
    w.settle();
    assert!(w.on_server(1, &["web", "node_modules", "left-pad", "index.js"]));
    assert!(w
        .read(1, &["web", "node_modules", "left-pad", "index.js"])
        .is_some());
    for i in 0..2 {
        assert!(w.folder(i).in_sync(), "device {i}");
        assert_eq!(w.folder(i).meta().held.len(), 0);
        assert_eq!(w.folder(i).incoming_held_files(), 0);
    }
    // Once made, never again: a restart does not make a second one.
    w.restart(0);
    w.settle();
    assert_eq!(ignore_files_at_root(w.folder(0).local()), 1);
}

/// What another device put on the server under a pattern (a device that read the file later,
/// or an older version) is never written here, nor a change to it, nor its delete.
#[test]
fn what_the_file_matches_never_comes_down() {
    let mut w = World::new(5, FolderSettings::default());
    assert!(w.fs(1).user_write(&p(&["old.log"]), b"old"));
    w.settle();
    assert!(w.read(0, &["old.log"]).is_some());
    // Device 0 writes its rules; device 1 adds and changes before it has them.
    assert!(w.fs(0).user_write(&file(), b"*.log\n/cache/\n"));
    assert!(w.fs(1).user_write(&p(&["new.log"]), b"new"));
    assert!(w.fs(1).user_write(&p(&["old.log"]), b"changed"));
    assert!(w.fs(1).user_mkdir(&p(&["cache"])));
    assert!(w.fs(1).user_write(&p(&["cache", "a.bin"]), b"a"));
    w.settle_on(&[1]);
    assert!(w.on_server(1, &["new.log"]));
    w.settle_on(&[0]);
    assert!(w.read(0, &["new.log"]).is_none());
    assert!(w.read(0, &["cache"]).is_none());
    assert_eq!(w.read(0, &["old.log"]).as_deref(), Some(&b"old"[..]));
    assert!(w.folder(0).in_sync());
    // Device 1 deletes the old file now: this disk keeps its copy, unasked.
    assert!(w.fs(1).user_delete(&p(&["old.log"])));
    w.settle_on(&[1]);
    w.settle_on(&[0]);
    assert_eq!(w.read(0, &["old.log"]).as_deref(), Some(&b"old"[..]));
    assert_eq!(w.folder(0).incoming_held_files(), 0);
    // The rules reach device 1, and both agree.
    w.settle();
    assert_eq!(
        w.read(1, &[IGNORE_FILE]).as_deref(),
        Some(&b"*.log\n/cache/\n"[..])
    );
    assert!(w.fs(1).user_write(&p(&["more.log"]), b"more"));
    w.settle();
    assert!(!w.on_server(0, &["more.log"]));
    for i in 0..2 {
        assert!(w.folder(i).in_sync(), "device {i}");
    }
}

/// A rule taken back syncs what it covered from then on, joined with what the server holds:
/// equal files once, nothing deleted.
#[test]
fn a_rule_taken_back_syncs_the_entries_again() {
    let mut w = World::new(6, FolderSettings::default());
    assert!(w.fs(0).user_write(&file(), b"logs/\n"));
    w.settle();
    assert!(w.fs(0).user_mkdir(&p(&["logs"])));
    assert!(w.fs(0).user_write(&p(&["logs", "a.txt"]), b"a"));
    w.settle();
    assert!(!w.on_server(1, &["logs"]));
    // `!` names nothing below an ignored directory: still ignored.
    assert!(w.fs(0).user_write(&file(), b"logs/\n!logs/a.txt\n"));
    w.settle();
    assert!(!w.on_server(1, &["logs", "a.txt"]));
    // The line goes: the directory syncs.
    assert!(w.fs(0).user_write(&file(), b"# nothing\n"));
    w.settle();
    assert_eq!(w.read(1, &["logs", "a.txt"]).as_deref(), Some(&b"a"[..]));
    for i in 0..2 {
        assert!(w.folder(i).in_sync(), "device {i}");
    }
}

/// Neither the file itself nor the reserved directory can be ignored; a broken line is skipped.
#[test]
fn the_file_itself_always_syncs() {
    let mut w = World::new(7, FolderSettings::default());
    assert!(w.fs(0).user_write(&file(), b"*\n!*.md\n\xff\xfe[\n"));
    assert!(w.fs(0).user_write(&p(&["notes.md"]), b"n"));
    assert!(w.fs(0).user_write(&p(&["a.txt"]), b"a"));
    w.settle();
    assert!(w.on_server(1, &[IGNORE_FILE]));
    assert!(w.on_server(1, &["notes.md"]));
    assert!(!w.on_server(1, &["a.txt"]));
    for i in 0..2 {
        assert!(w.folder(i).in_sync(), "device {i}");
    }
}

/// Deleting what the file matches, or a directory this device excludes, never counts for the
/// delete question, however many files it holds.
#[test]
fn deletes_below_ignored_or_excluded_directories_never_ask() {
    let mut w = World::new(8, FolderSettings::default());
    assert!(w.fs(0).user_mkdir(&p(&["build"])));
    assert!(w.fs(0).user_mkdir(&p(&["gen"])));
    for i in 0..150 {
        assert!(w
            .fs(0)
            .user_write(&p(&["build", &format!("f{i:03}.o")]), b"o"));
        assert!(w
            .fs(0)
            .user_write(&p(&["gen", &format!("g{i:03}.o")]), b"g"));
    }
    w.settle();
    assert!(w.on_server(1, &["build", "f149.o"]));
    // `build/` goes into the file; `gen` is a directory this device excludes.
    assert!(w.fs(0).user_write(&file(), b"build/\n"));
    assert!(w.fs(0).user_write(
        &p(&["gen", "CACHEDIR.TAG"]),
        b"Signature: 8a477f597d28d172789f06886806bc55\n"
    ));
    w.settle();
    let keys: Vec<String> = w
        .folder(0)
        .exclusions()
        .open
        .iter()
        .map(|f| f.place.key())
        .collect();
    assert_eq!(keys.len(), 1, "gen is found");
    let now = w.clock.now_ms();
    let d = &mut w.devices[0];
    d.folder
        .answer_generated(&keys, true, now, &mut d.store)
        .expect("answer");
    w.settle();
    // Both deleted here: no question, nothing deleted anywhere else.
    assert!(w.fs(0).user_delete(&p(&["build"])));
    assert!(w.fs(0).user_delete(&p(&["gen"])));
    w.settle();
    assert_eq!(w.folder(0).meta().held.len(), 0);
    assert!(w.on_server(1, &["build", "f149.o"]));
    assert!(w.on_server(1, &["gen", "g149.o"]));
    assert!(w.read(1, &["build", "f149.o"]).is_some());
    assert!(w.folder(0).in_sync());
}

#[test]
fn generated_directories_are_excluded_without_a_question_when_set() {
    let mut w = World::new(
        9,
        FolderSettings {
            auto_exclude_generated: true,
            ..FolderSettings::default()
        },
    );
    write_modules(w.fs(0), "web");
    w.settle();
    let ex = w.folder(0).exclusions();
    assert!(ex.open.is_empty(), "no question");
    assert_eq!(ex.excluded.len(), 1);
    assert!(ex.excluded[0].notice, "named in the quiet notice");
    assert!(!w.on_server(1, &["web", "node_modules"]));
    assert!(w.on_server(1, &["web", "package.json"]));
    // Seen: the notice is gone, the exclusion stays.
    let d = &mut w.devices[0];
    d.folder.acknowledge_excluded(&mut d.store).expect("ack");
    assert!(!w.folder(0).exclusions().excluded[0].notice);
    assert_eq!(w.folder(0).exclusions().excluded.len(), 1);
    // "Sync again" works as for any exclusion.
    let key = w.folder(0).exclusions().excluded[0].place.key();
    let d = &mut w.devices[0];
    assert!(d
        .folder
        .include_excluded(&key, &mut d.store)
        .expect("include"));
    w.settle();
    assert!(w.on_server(1, &["web", "node_modules", "left-pad", "index.js"]));
}

/// Writes `count` files into `dir` on device `i`'s disk.
fn write_files(w: &World, i: usize, dir: &str, count: usize) {
    assert!(w.fs(i).user_mkdir(&p(&[dir])));
    for n in 0..count {
        assert!(w
            .fs(i)
            .user_write(&p(&[dir, &format!("teil-{n:03}.txt")]), b"t"));
    }
}

const SECOND: DeviceId = DeviceId::from_bytes([2; 16]);

/// A rule another device wrote that would take many synced files off the sync waits for the
/// person (security review M1): the old rules hold, the folder keeps uploading, and "keep the
/// old list" writes it back for every device.
#[test]
fn a_foreign_rule_that_takes_much_off_the_sync_waits_for_the_person() {
    let mut w = World::new(15, FolderSettings::default());
    write_files(&w, 0, "Abschlussarbeit", 150);
    w.settle();
    assert!(w.read(1, &["Abschlussarbeit", "teil-149.txt"]).is_some());
    // Device 1 writes the rule: its own change, in effect there at once and named.
    assert!(w.fs(1).user_write(&file(), b"Abschlussarbeit/\n"));
    w.settle_on(&[1]);
    assert_eq!(
        w.folder(1).meta().ignore_rules.as_deref(),
        Some("Abschlussarbeit/\n")
    );
    let notice = w.folder(1).ignore_notice().expect("named").clone();
    assert_eq!((notice.ignored, notice.device), (150, None));
    // Device 0 gets it from the server: it waits, the old rules hold.
    w.settle_on(&[0]);
    assert_eq!(
        w.read(0, &[IGNORE_FILE]).as_deref(),
        Some(&b"Abschlussarbeit/\n"[..])
    );
    let (held, revision) = w.folder(0).ignore_held().expect("held");
    assert_eq!((held.files, held.everything), (150, false));
    assert_eq!(held.device, Some(SECOND));
    assert!(w.folder(0).meta().ignore_rules.is_none());
    assert!(w.folder(0).ignore_notice().is_none());
    assert!(w
        .fs(0)
        .user_write(&p(&["Abschlussarbeit", "kapitel-9.txt"]), b"neu"));
    w.settle_on(&[0]);
    assert!(w.on_server(0, &["Abschlussarbeit", "kapitel-9.txt"]));
    // A restart keeps the question.
    w.restart(0);
    w.settle_on(&[0]);
    assert_eq!(w.folder(0).ignore_held().map(|(_, r)| r), Some(revision));
    // The person keeps the old list: written back, and it holds on both devices again.
    let now = w.clock.now_ms();
    let d = &mut w.devices[0];
    assert!(!d
        .folder
        .resolve_ignore_held(&d.fs, false, revision + 1, now, &mut d.store)
        .expect("stale"));
    assert!(d
        .folder
        .resolve_ignore_held(&d.fs, false, revision, now, &mut d.store)
        .expect("keep"));
    assert!(w.folder(0).ignore_held().is_none());
    w.settle();
    for i in 0..2 {
        assert_eq!(
            w.read(i, &[IGNORE_FILE]).as_deref(),
            Some(&b""[..]),
            "device {i}"
        );
        assert!(w
            .folder(i)
            .meta()
            .ignore_rules
            .as_deref()
            .unwrap_or("")
            .is_empty());
        assert!(w.folder(i).ignore_held().is_none(), "device {i}");
    }
    assert_eq!(
        w.read(1, &["Abschlussarbeit", "kapitel-9.txt"]).as_deref(),
        Some(&b"neu"[..])
    );
}

/// Taken over, the held rule holds and is named like any change.
#[test]
fn a_held_rule_the_person_takes_over_holds() {
    let mut w = World::new(16, FolderSettings::default());
    write_files(&w, 0, "Abschlussarbeit", 120);
    w.settle();
    assert!(w.fs(1).user_write(&file(), b"Abschlussarbeit/\n"));
    w.settle_on(&[1]);
    w.settle_on(&[0]);
    let revision = w.folder(0).ignore_held().expect("held").1;
    let now = w.clock.now_ms();
    let d = &mut w.devices[0];
    assert!(d
        .folder
        .resolve_ignore_held(&d.fs, true, revision, now, &mut d.store)
        .expect("accept"));
    assert_eq!(
        w.folder(0).meta().ignore_rules.as_deref(),
        Some("Abschlussarbeit/\n")
    );
    let notice = w.folder(0).ignore_notice().expect("named").clone();
    assert_eq!((notice.ignored, notice.device), (120, Some(SECOND)));
    // What is ignored now stays on the server and on this disk.
    w.settle();
    assert!(w.on_server(0, &["Abschlussarbeit", "teil-119.txt"]));
    assert!(w.read(0, &["Abschlussarbeit", "teil-119.txt"]).is_some());
    let d = &mut w.devices[0];
    d.folder
        .acknowledge_ignore_change(&mut d.store)
        .expect("seen");
    assert!(w.folder(0).ignore_notice().is_none());
}

/// A small change of another device holds at once and is named with that device; one that
/// matches practically everything waits even in a small folder.
#[test]
fn a_small_foreign_change_is_named_and_a_rule_for_everything_waits() {
    let mut w = World::new(17, FolderSettings::default());
    assert!(w.fs(0).user_write(&p(&["a.log"]), b"a"));
    assert!(w.fs(0).user_write(&p(&["b.log"]), b"b"));
    assert!(w.fs(0).user_write(&p(&["c.txt"]), b"c"));
    w.settle();
    assert!(w.fs(1).user_write(&file(), b"*.log\n"));
    w.settle_on(&[1]);
    w.settle_on(&[0]);
    assert_eq!(w.folder(0).meta().ignore_rules.as_deref(), Some("*.log\n"));
    let notice = w.folder(0).ignore_notice().expect("named").clone();
    assert_eq!((notice.ignored, notice.freed), (2, 0));
    assert_eq!(notice.device, Some(SECOND));
    // `*` would take the rest: it waits.
    assert!(w.fs(1).user_write(&file(), b"*\n"));
    w.settle_on(&[1]);
    w.settle_on(&[0]);
    let (held, _) = w.folder(0).ignore_held().expect("held");
    assert!(held.everything);
    assert_eq!(w.folder(0).meta().ignore_rules.as_deref(), Some("*.log\n"));
    // Taken back by device 1: nothing waits any more, and the rule brings files back.
    assert!(w.fs(1).user_write(&file(), b"*.log\n"));
    w.settle();
    assert!(w.folder(0).ignore_held().is_none());
    assert!(w.fs(1).user_write(&file(), b"# none\n"));
    w.settle();
    let notice = w.folder(0).ignore_notice().expect("named").clone();
    assert_eq!((notice.ignored, notice.freed), (2, 2));
}

/// At most one change of the rules a minute (security review N1): the next one waits for its
/// time, and the folder wants a round then.
#[test]
fn a_second_change_within_a_minute_waits() {
    let mut w = World::new(18, FolderSettings::default());
    w.settle();
    assert!(w.fs(0).user_write(&file(), b"a/\n"));
    w.sync(0);
    let first = w.clock.now_ms();
    assert_eq!(w.folder(0).meta().ignore_rules.as_deref(), Some("a/\n"));
    w.clock.advance(1_000);
    assert!(w.fs(0).user_write(&file(), b"b/\n"));
    w.sync(0);
    assert_eq!(w.folder(0).meta().ignore_rules.as_deref(), Some("a/\n"));
    assert_eq!(w.folder(0).ignore_due(), Some(first + 60_000));
    let fs = &w.devices[0].fs;
    assert!(w.folder(0).wants_round(fs, first + 60_000));
    w.clock.advance(59_000);
    w.sync(0);
    assert_eq!(w.folder(0).meta().ignore_rules.as_deref(), Some("b/\n"));
    assert_eq!(w.folder(0).ignore_due(), None);
}

/// A new version of the file that comes down holds from the end of the round that brought it,
/// not only from the next scan.
#[test]
fn a_file_that_comes_down_holds_in_the_same_round() {
    let mut w = World::new(14, FolderSettings::default());
    w.settle();
    assert!(w.fs(0).user_write(&file(), b"*.log\n"));
    w.settle_on(&[0]);
    assert!(w.on_server(0, &[IGNORE_FILE]));
    w.clock.advance(60_000);
    w.sync(1);
    assert_eq!(w.read(1, &[IGNORE_FILE]).as_deref(), Some(&b"*.log\n"[..]));
    assert_eq!(w.folder(1).meta().ignore_rules.as_deref(), Some("*.log\n"));
}

/// Only what never synced is excluded without a question (security review M2): a cache tag put
/// into a directory both devices sync is a question on the device that wrote it, never an
/// exclusion, and no finding at all on the device it came down to (a signal from the sync never
/// counts there), so one small file takes `Dokumente` off nobody's sync.
#[test]
fn a_synced_directory_with_a_new_cache_tag_stays_a_question() {
    let mut w = World::new(
        13,
        FolderSettings {
            auto_exclude_generated: true,
            ..FolderSettings::default()
        },
    );
    assert!(w.fs(0).user_mkdir(&p(&["Dokumente"])));
    assert!(w.fs(0).user_write(&p(&["Dokumente", "brief.txt"]), b"b"));
    w.settle();
    assert!(w.read(1, &["Dokumente", "brief.txt"]).is_some());
    assert!(w.fs(1).user_write(
        &p(&["Dokumente", "CACHEDIR.TAG"]),
        b"Signature: 8a477f597d28d172789f06886806bc55\n"
    ));
    w.settle();
    let ex = w.folder(1).exclusions();
    assert!(
        ex.excluded.is_empty(),
        "the writing device never excludes it unasked"
    );
    assert_eq!(ex.open.len(), 1, "the usual question there");
    assert!(w.read(0, &["Dokumente", "CACHEDIR.TAG"]).is_some());
    let ex = w.folder(0).exclusions();
    assert!(ex.excluded.is_empty() && ex.open.is_empty(), "nothing here");
    // Both devices keep syncing it while the question is open.
    assert!(w.fs(0).user_write(&p(&["Dokumente", "neu.txt"]), b"n"));
    w.settle();
    assert_eq!(
        w.read(1, &["Dokumente", "neu.txt"]).as_deref(),
        Some(&b"n"[..])
    );
}

/// A question that is open when the file comes (the update of a folder that synced before) and
/// that the file covers is no question any more, and the directory never goes up.
#[test]
fn an_open_question_the_file_covers_goes_away() {
    let mut w = World::new(11, FolderSettings::default());
    write_modules(w.fs(0), "web");
    w.settle();
    assert_eq!(w.folder(0).exclusions().open.len(), 1, "the usual question");
    assert!(!w.on_server(1, &["web", "node_modules"]));
    w.settings.make_ignore_file = true;
    w.settle();
    assert!(w.folder(0).exclusions().open.is_empty(), "no question");
    assert!(w.folder(0).exclusions().excluded.is_empty());
    assert!(!w.on_server(1, &["web", "node_modules"]));
    assert!(w.on_server(1, &["web", "package.json"]));
    assert!(w.folder(0).in_sync());
}

/// A delete question that is open when the file comes and names only what the file covers now
/// is no question any more: nothing of it goes out, and the server and the other device keep it.
#[test]
fn a_held_delete_the_file_now_covers_is_no_question_any_more() {
    let mut w = World::new(12, FolderSettings::default());
    write_modules(w.fs(0), "web");
    for i in 0..150 {
        assert!(w.fs(0).user_write(
            &p(&["web", "node_modules", "left-pad", &format!("f{i:03}.js")]),
            b"x"
        ));
    }
    w.settle();
    let keys: Vec<String> = w
        .folder(0)
        .exclusions()
        .open
        .iter()
        .map(|f| f.place.key())
        .collect();
    let now = w.clock.now_ms();
    let d = &mut w.devices[0];
    d.folder
        .answer_generated(&keys, false, now, &mut d.store)
        .expect("answer");
    w.settle();
    assert!(w.on_server(1, &["web", "node_modules", "left-pad", "f149.js"]));
    assert!(w.fs(0).user_delete(&p(&["web", "node_modules"])));
    w.settle();
    assert!(!w.folder(0).meta().held.is_empty(), "the delete question");
    w.settings.make_ignore_file = true;
    w.settle();
    assert!(w.folder(0).meta().held.is_empty(), "no question any more");
    assert!(w.on_server(1, &["web", "node_modules", "left-pad", "f149.js"]));
    assert!(w
        .read(1, &["web", "node_modules", "left-pad", "f149.js"])
        .is_some());
    for i in 0..2 {
        assert!(w.folder(i).in_sync(), "device {i}");
        assert!(w.folder(i).meta().cannot_sync.is_empty(), "device {i}");
    }
}

/// With the file made in the same first round, a directory it covers is neither a question nor
/// an exclusion of its own.
#[test]
fn a_directory_the_file_covers_is_never_excluded_on_its_own() {
    let mut w = World::new(
        10,
        FolderSettings {
            auto_exclude_generated: true,
            make_ignore_file: true,
            ..FolderSettings::default()
        },
    );
    write_modules(w.fs(0), "web");
    w.settle();
    assert!(w.folder(0).exclusions().open.is_empty());
    assert!(w.folder(0).exclusions().excluded.is_empty());
    assert!(!w.on_server(1, &["web", "node_modules"]));
    assert!(w.folder(0).in_sync());
}

/// Writes `text` into the ignore file on device 1 and lets it reach device 0.
fn foreign_rules(w: &mut World, text: &[u8]) {
    assert!(w.fs(1).user_write(&file(), text));
    w.settle_on(&[1]);
    w.settle_on(&[0]);
}

/// A change of another device that takes no file there now is still never silent (review R1):
/// `/*` with a `!` line for every name at the root would stop every new file there. It matches
/// practically everything, so it waits whatever it counts, and a new file keeps going up; a
/// change that only decides about files to come is named with its device.
#[test]
fn a_foreign_rule_that_takes_no_file_now_is_never_silent() {
    let mut w = World::new(19, FolderSettings::default());
    assert!(w.fs(0).user_mkdir(&p(&["Docs"])));
    assert!(w.fs(0).user_write(&p(&["Docs", "a.txt"]), b"a"));
    w.settle();
    foreign_rules(&mut w, b"/*\n!/Docs\n");
    let (held, revision) = w.folder(0).ignore_held().expect("held");
    assert_eq!((held.files, held.everything), (0, true));
    assert!(w.folder(0).meta().ignore_rules.is_none());
    assert!(w.fs(0).user_write(&p(&["neu.txt"]), b"n"));
    w.settle_on(&[0]);
    assert!(w.on_server(0, &["neu.txt"]), "the old rules hold");
    let now = w.clock.now_ms();
    let d = &mut w.devices[0];
    assert!(d
        .folder
        .resolve_ignore_held(&d.fs, false, revision, now, &mut d.store)
        .expect("keep"));
    w.settle();
    assert_eq!(w.read(1, &["neu.txt"]).as_deref(), Some(&b"n"[..]));
    // A rule for files that do not exist yet holds, and is named with its device.
    foreign_rules(&mut w, b"*.psd\n");
    assert_eq!(w.folder(0).meta().ignore_rules.as_deref(), Some("*.psd\n"));
    let notice = w.folder(0).ignore_notice().expect("named").clone();
    assert_eq!((notice.ignored, notice.freed), (0, 0));
    assert!(notice.foreign);
    assert_eq!(notice.device, Some(SECOND));
}

/// Changes of another device that each stay below the bound wait once their sum does not
/// (review R2): taken one directory a minute, the second one waits.
#[test]
fn foreign_changes_in_pieces_wait_once_they_add_up() {
    let mut w = World::new(20, FolderSettings::default());
    for n in 0..8 {
        write_files(&w, 0, &format!("d{n}"), 50);
    }
    w.settle();
    foreign_rules(&mut w, b"d0/\n");
    assert_eq!(w.folder(0).meta().ignore_rules.as_deref(), Some("d0/\n"));
    assert!(w.folder(0).ignore_held().is_none(), "50 alone do not wait");
    foreign_rules(&mut w, b"d0/\nd1/\n");
    let (held, _) = w.folder(0).ignore_held().expect("the sum waits");
    assert_eq!(held.files, 50);
    assert_eq!(w.folder(0).meta().ignore_rules.as_deref(), Some("d0/\n"));
    // "Got it" does not start the sum again (review R5): the next piece waits too.
    let d = &mut w.devices[0];
    d.folder
        .acknowledge_ignore_change(&mut d.store)
        .expect("seen");
    foreign_rules(&mut w, b"d0/\nd2/\n");
    let (held, revision) = w.folder(0).ignore_held().expect("still summed");
    assert_eq!(held.files, 50);
    // The native yes to it does: the piece after it counts on its own.
    let now = w.clock.now_ms();
    let d = &mut w.devices[0];
    assert!(d
        .folder
        .resolve_ignore_held(&d.fs, true, revision, now, &mut d.store)
        .expect("accept"));
    foreign_rules(&mut w, b"d0/\nd2/\nd3/\n");
    assert!(w.folder(0).ignore_held().is_none());
    assert_eq!(
        w.folder(0).meta().ignore_rules.as_deref(),
        Some("d0/\nd2/\nd3/\n")
    );
    // And a day later, the sum of the window is gone by itself.
    foreign_rules(&mut w, b"d0/\nd2/\nd3/\nd4/\n");
    assert!(w.folder(0).ignore_held().is_some(), "summed with d3");
    w.clock.advance(24 * 60 * 60 * 1000);
    foreign_rules(&mut w, b"d0/\nd2/\nd3/\nd5/\n");
    assert!(w.folder(0).ignore_held().is_none());
    assert_eq!(
        w.folder(0).meta().ignore_rules.as_deref(),
        Some("d0/\nd2/\nd3/\nd5/\n")
    );
}

/// A held change and the versions after it (review R3): a newer small one of another device
/// replaces the held one, so an answer to that one changes nothing; "apply" holds only for the
/// text still on this disk; and a change written here while one waits is the person's own.
#[test]
fn a_held_change_gives_way_to_newer_versions_and_to_the_persons_own() {
    let mut w = World::new(21, FolderSettings::default());
    write_files(&w, 0, "gross", 200);
    assert!(w.fs(0).user_write(&p(&["a.log"]), b"a"));
    assert!(w.fs(0).user_write(&p(&["b.log"]), b"b"));
    w.settle();
    // V1, small: holds and is named.
    foreign_rules(&mut w, b"*.log\n");
    assert_eq!(w.folder(0).meta().ignore_rules.as_deref(), Some("*.log\n"));
    // V2, large: waits.
    foreign_rules(&mut w, b"*.log\ngross/\n");
    let (_, v2) = w.folder(0).ignore_held().expect("V2 waits");
    // V3, small: holds and replaces the held V2.
    foreign_rules(&mut w, b"*.log\n*.tmp\n");
    assert!(w.folder(0).ignore_held().is_none());
    assert_eq!(
        w.folder(0).meta().ignore_rules.as_deref(),
        Some("*.log\n*.tmp\n")
    );
    // V4, everything: waits under a new revision.
    foreign_rules(&mut w, b"*\n");
    let (held, v4) = w.folder(0).ignore_held().expect("V4 waits");
    assert!(held.everything && v4 > v2);
    let now = w.clock.now_ms();
    let d = &mut w.devices[0];
    assert!(!d
        .folder
        .resolve_ignore_held(&d.fs, true, v2, now, &mut d.store)
        .expect("V2 is gone"));
    // The person writes their own list before answering: "apply" no longer takes V4.
    assert!(d.fs.user_write(&file(), b"*.log\ngross/\n# meins\n"));
    assert!(!d
        .folder
        .resolve_ignore_held(&d.fs, true, v4, now, &mut d.store)
        .expect("the disk moved on"));
    assert_eq!(
        w.folder(0).meta().ignore_rules.as_deref(),
        Some("*.log\n*.tmp\n")
    );
    // Their own text holds at once although it takes 200 files: it is no other device's.
    w.sync(0);
    assert!(w.folder(0).ignore_held().is_none());
    assert!(!w.folder(0).meta().ignore_change.from_server);
    assert_eq!(
        w.folder(0).meta().ignore_rules.as_deref(),
        Some("*.log\ngross/\n# meins\n")
    );
}

/// A large change of another device waits for the person at once, also while a change of this
/// device waits for its minute (review R3): the clock never puts it off.
#[test]
fn a_large_foreign_change_waits_at_once_also_within_the_minute() {
    let mut w = World::new(22, FolderSettings::default());
    write_files(&w, 0, "gross", 200);
    w.settle();
    assert!(w.fs(0).user_write(&file(), b"a/\n"));
    w.sync(0);
    assert_eq!(w.folder(0).meta().ignore_rules.as_deref(), Some("a/\n"));
    w.clock.advance(1_000);
    assert!(w.fs(0).user_write(&file(), b"b/\n"));
    w.sync(0);
    assert!(
        w.folder(0).ignore_due().is_some(),
        "b/ waits for the minute"
    );
    w.sync(1);
    assert_eq!(w.read(1, &[IGNORE_FILE]).as_deref(), Some(&b"b/\n"[..]));
    assert!(w.fs(1).user_write(&file(), b"gross/\n"));
    w.sync(1);
    w.clock.advance(1_000);
    w.sync(0);
    assert_eq!(w.read(0, &[IGNORE_FILE]).as_deref(), Some(&b"gross/\n"[..]));
    let (held, _) = w.folder(0).ignore_held().expect("held at once");
    assert_eq!(held.files, 200);
    assert_eq!(w.folder(0).meta().ignore_rules.as_deref(), Some("a/\n"));
}

/// A newer small version of another device that waits for its minute replaces a held one at
/// once (review R3): the banner never offers a version the disk no longer holds.
#[test]
fn a_newer_version_that_waits_for_its_minute_replaces_a_held_one() {
    let mut w = World::new(23, FolderSettings::default());
    write_files(&w, 0, "gross", 200);
    w.settle();
    let send = |w: &mut World, text: &[u8]| {
        assert!(w.fs(1).user_write(&file(), text));
        w.sync(1);
        w.clock.advance(1_000);
        w.sync(0);
    };
    send(&mut w, b"*.log\n");
    assert_eq!(w.folder(0).meta().ignore_rules.as_deref(), Some("*.log\n"));
    send(&mut w, b"gross/\n");
    let (_, v2) = w.folder(0).ignore_held().expect("V2 waits");
    send(&mut w, b"*.tmp\n");
    assert_eq!(w.read(0, &[IGNORE_FILE]).as_deref(), Some(&b"*.tmp\n"[..]));
    assert!(
        w.folder(0).ignore_due().is_some(),
        "V3 waits for the minute"
    );
    assert!(w.folder(0).ignore_held().is_none(), "V2 is gone");
    assert!(w.folder(0).meta().ignore_change.revision > v2);
}

/// A held change stays another device's however the file is written again (review R4): a new
/// time from that device, the person saving it unchanged, or another program writing it anew,
/// also after a restart. Only a text that differs is the person's own.
#[test]
fn a_held_change_stays_held_when_only_the_file_is_written_again() {
    let mut w = World::new(24, FolderSettings::default());
    assert!(w.fs(0).user_write(&p(&["a.txt"]), b"a"));
    w.settle();
    foreign_rules(&mut w, b"*\n");
    let (_, revision) = w.folder(0).ignore_held().expect("held");
    // Device 1 sends the same text with only a new time.
    let version = |w: &World| {
        let tree = w.folder(0).remote();
        tree.lookup(&file())
            .and_then(|id| tree.get(&id))
            .and_then(|n| n.kind.file().copied())
    };
    let before = version(&w).expect("on the server");
    w.clock.advance(5_000);
    assert!(w.fs(1).user_write(&file(), b"*\n"));
    w.settle_on(&[1]);
    w.settle_on(&[0]);
    let after = version(&w).expect("on the server");
    assert!(after.same_content(&before) && after.mtime_ms != before.mtime_ms);
    assert_eq!(w.folder(0).ignore_held().map(|(_, r)| r), Some(revision));
    assert!(w.folder(0).meta().ignore_rules.is_none());
    // The person opens the list and saves it unchanged.
    w.clock.advance(5_000);
    assert!(w.fs(0).user_write(&file(), b"*\n"));
    w.settle_on(&[0]);
    assert_eq!(w.folder(0).ignore_held().map(|(_, r)| r), Some(revision));
    assert!(w.folder(0).meta().ignore_rules.is_none());
    // A text of their own is theirs and holds at once, also when it is written while the app
    // is not running: the text that came down is stored with the folder.
    w.restart(0);
    w.clock.advance(5_000);
    assert!(w.fs(0).user_write(&file(), b"*.tmp\n"));
    w.sync(0);
    assert!(w.folder(0).ignore_held().is_none());
    assert_eq!(w.folder(0).meta().ignore_rules.as_deref(), Some("*.tmp\n"));
    assert!(!w.folder(0).meta().ignore_change.from_server);
    assert!(
        w.folder(0).ignore_notice().is_none(),
        "own, and no file changes"
    );
}

/// A read without an answer settles nothing (review R6): a file locked for a moment, or one an
/// editor deletes and writes again while the synced tree still holds it, keeps a held change
/// held, and the same text on the disk afterwards stays the other device's.
#[test]
fn a_held_change_survives_a_failed_read_and_a_file_missing_for_a_moment() {
    let mut w = World::new(25, FolderSettings::default());
    assert!(w.fs(0).user_write(&p(&["a.txt"]), b"a"));
    w.settle();
    foreign_rules(&mut w, b"*\n");
    let (_, revision) = w.folder(0).ignore_held().expect("held");
    // A scanner writes it anew and holds it locked for a round.
    w.clock.advance(1_000);
    assert!(w.fs(0).user_write(&file(), b"*\n"));
    w.fs(0).set_locked(&file(), true);
    w.sync(0);
    assert_eq!(w.folder(0).ignore_held().map(|(_, r)| r), Some(revision));
    w.fs(0).set_locked(&file(), false);
    w.sync(0);
    assert_eq!(w.folder(0).ignore_held().map(|(_, r)| r), Some(revision));
    assert!(w.folder(0).meta().ignore_rules.is_none());
    // An editor deletes it and writes it again; the delete never went out.
    assert!(w.fs(0).user_delete(&file()));
    w.sync(0);
    assert!(
        w.folder(0).synced().lookup(&file()).is_some(),
        "still synced"
    );
    assert_eq!(w.folder(0).ignore_held().map(|(_, r)| r), Some(revision));
    assert!(w.fs(0).user_write(&file(), b"*\n"));
    w.sync(0);
    assert_eq!(w.folder(0).ignore_held().map(|(_, r)| r), Some(revision));
    assert!(w.folder(0).meta().ignore_rules.is_none());
    assert!(w.fs(0).user_write(&p(&["neu.txt"]), b"n"));
    w.settle_on(&[0]);
    assert!(w.on_server(0, &["neu.txt"]), "the old rules hold");
}
