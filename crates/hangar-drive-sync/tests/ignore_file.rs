//! The ignore file of a synced folder (ADR 0001, amendments "ignore file per folder" and "global
//! ignore file"): synced like any file, and what it or the device's global list matches is never
//! uploaded, downloaded, written or deleted, nor counted for a delete question; what the server
//! holds there stays. Generated directories the scan finds are excluded without a question when
//! the setting says so, named in a quiet notice.
//!
//! Two devices share one folder through the in-memory ports; device 0 behaves like Windows
//! (case-insensitive), device 1 like Linux. Each device has a global list of its own.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use hangar_drive_crypto::devicelog::LogDevice;
use hangar_drive_crypto::identity::DeviceIdentity;
use hangar_drive_protocol::ids::{AccountId, DeviceId, FolderId, InviteToken};
use hangar_drive_sync::account::Account;
use hangar_drive_sync::chunker::DynEntropy;
use hangar_drive_sync::folder::{Ctx, FolderSettings, FolderSync};
use hangar_drive_sync::global_ignore::GlobalIgnore;
use hangar_drive_sync::ignore_file::{global_default_content, IGNORE_FILE};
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
    /// The global list of each device; no device shares one with the other.
    globals: [Arc<GlobalIgnore>; 2],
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
            globals: [GlobalIgnore::none(), GlobalIgnore::none()],
        }
    }

    /// Like [`World::new`], the same global lists for the devices of every world that is given
    /// them: one device with several folders.
    fn sharing(seed: u64, globals: [Arc<GlobalIgnore>; 2]) -> World {
        let mut w = World::new(seed, FolderSettings::default());
        w.globals = globals;
        w
    }

    /// The global list of device `i` (nothing when `text` is `None`).
    fn global(&self, i: usize, text: Option<&str>) {
        self.globals[i].set(text);
    }

    /// The default global list on both devices, as the app makes it.
    fn global_defaults(&self) {
        for i in 0..2 {
            self.global(i, Some(&global_default_content()));
        }
    }

    fn with<R>(&mut self, i: usize, f: impl FnOnce(&mut FolderSync, &mut Ctx<'_>) -> R) -> R {
        let settings = FolderSettings {
            global_ignore: Arc::clone(&self.globals[i]),
            ..self.settings.clone()
        };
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

/// The global list holds in every folder of the device and no folder gets an ignore file of its
/// own: the packages never go up, no question comes, and nothing appears at any root. Counter-
/// check: without the list the same directory is the usual question and syncs once it is kept.
#[test]
fn the_global_list_holds_without_an_ignore_file_in_any_folder() {
    let mut w = World::new(1, FolderSettings::default());
    w.global_defaults();
    w.settle();
    for i in 0..2 {
        assert!(w.read(i, &[IGNORE_FILE]).is_none(), "device {i}");
        assert_eq!(ignore_files_at_root(w.folder(i).remote()), 0);
        assert_eq!(ignore_files_at_root(w.folder(i).local()), 0);
        assert!(w.folder(i).in_sync());
    }
    write_modules(w.fs(1), "web");
    w.settle();
    assert!(w.on_server(0, &["web", "package.json"]));
    assert!(!w.on_server(0, &["web", "node_modules"]));
    assert!(w
        .read(0, &["web", "node_modules", "left-pad", "index.js"])
        .is_none());
    // Covered by the list, the directory is no question either.
    assert!(w.folder(1).exclusions().open.is_empty());
    assert!(w.folder(1).exclusions().excluded.is_empty());
    assert!(w.read(1, &[IGNORE_FILE]).is_none());

    let mut without = World::new(2, FolderSettings::default());
    write_modules(without.fs(1), "web");
    without.settle();
    assert_eq!(
        without.folder(1).exclusions().open.len(),
        1,
        "the usual question"
    );
}

/// The list belongs to its device: one that has none uploads what another device's list
/// leaves out, and the device with the list never takes it down.
#[test]
fn the_global_list_is_per_device() {
    let mut w = World::new(3, FolderSettings::default());
    w.global(0, Some(&global_default_content()));
    w.settle();
    write_modules(w.fs(1), "web");
    assert!(w.fs(1).user_write(&p(&["scratch.tmp"]), b"t"));
    w.settle_on(&[1]);
    // Device 1 has no list (its question is answered "keep"); the server has it all.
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
        .expect("answer");
    w.settle();
    assert!(w.on_server(1, &["web", "node_modules", "left-pad", "index.js"]));
    assert!(w.on_server(1, &["scratch.tmp"]));
    // Device 0 leaves it out: nothing is written there, and nothing is asked.
    assert!(w.read(0, &["web", "node_modules"]).is_none());
    assert!(w.read(0, &["scratch.tmp"]).is_none());
    assert!(w.read(0, &["web", "package.json"]).is_some());
    for i in 0..2 {
        assert!(w.folder(i).in_sync(), "device {i}");
    }
}

/// The folder's own file is a layer of its own (security review M1): it adds to the global list,
/// its `!` lines work on its own lines only, and it never takes back what the global list
/// ignores, on any device. The file comes from other devices, so a `!.env` there must not
/// upload a file the person keeps home. Counter-check: the same `!` line works on a line of the
/// file itself.
#[test]
fn a_folders_own_file_adds_to_the_global_list_and_never_takes_it_back() {
    let mut w = World::new(4, FolderSettings::default());
    let global = format!("{}.env\nbuild/\n", global_default_content());
    for i in 0..2 {
        w.global(i, Some(&global));
    }
    let own = b"*.log\n!keep.log\n!build/\n!.env\n!scratch.tmp\n";
    assert!(w.fs(0).user_write(&file(), own));
    w.settle();
    for i in 0..2 {
        assert_eq!(w.read(i, &[IGNORE_FILE]).as_deref(), Some(&own[..]));
        assert_eq!(ignore_files_at_root(w.folder(i).local()), 1);
    }
    for name in ["debug.log", "keep.log", ".env", "scratch.tmp"] {
        assert!(w.fs(1).user_write(&p(&[name]), b"x"), "{name}");
    }
    assert!(w.fs(1).user_mkdir(&p(&["build"])));
    assert!(w.fs(1).user_write(&p(&["build", "out.bin"]), b"o"));
    write_modules(w.fs(1), "web");
    w.settle();
    // Its own line holds, and its own `!` line takes its own `*.log` back for one name.
    assert!(!w.on_server(0, &["debug.log"]));
    assert!(w.on_server(0, &["keep.log"]));
    // What the global list ignores stays at home, whatever the file says.
    assert!(!w.on_server(0, &[".env"]));
    assert!(!w.on_server(0, &["scratch.tmp"]));
    assert!(!w.on_server(0, &["build"]));
    assert!(!w.on_server(0, &["web", "node_modules"]));
    assert!(w.on_server(0, &["web", "package.json"]));
    assert!(w.read(0, &[".env"]).is_none());
    // The other folder of the device, without that file, ignores the same names.
    let mut other = World::sharing(5, [w.globals[0].clone(), w.globals[1].clone()]);
    assert!(other.fs(1).user_write(&p(&[".env"]), b"x"));
    other.settle();
    assert!(!other.on_server(0, &[".env"]));
    for i in 0..2 {
        assert!(w.folder(i).in_sync(), "device {i}");
    }
}

/// A foreign `.hangarignore` with `!.env` against the global entry `.env`: the file does not go
/// up (review M1). Counter-check: without the global entry the same file is uploaded.
#[test]
fn a_foreign_negation_does_not_upload_what_the_global_list_keeps_home() {
    for global in [true, false] {
        let mut w = World::new(30, FolderSettings::default());
        if global {
            w.global(0, Some(".env\n"));
        }
        // Another device writes the negation; this one has the secret.
        assert!(w.fs(1).user_write(&file(), b"!.env\n"));
        assert!(w.fs(0).user_write(&p(&[".env"]), b"SECRET=1"));
        w.settle();
        assert_eq!(w.on_server(1, &[".env"]), !global, "global entry: {global}");
    }
}

/// The global list is read from a file, and a start with something else in its place leaves
/// the rules every folder stored as they were (review M2): nothing that was ignored goes up. Each
/// case restarts the device with a new handle on the file.
#[test]
fn a_start_with_a_directory_a_link_or_an_unreadable_file_keeps_the_stored_rules() {
    use hangar_drive_sync::scratch::ScratchDir;
    let scratch = ScratchDir::new("global-restart");
    let path = scratch.path().join("global-ignore.txt");
    let write_list = |text: &str| {
        std::fs::write(&path, text).unwrap();
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
        std::fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(old)
            .unwrap();
    };
    for case in ["directory", "link", "locked", "missing"] {
        let mut w = World::new(31, FolderSettings::default());
        write_list("logs/\n");
        w.globals[0] = GlobalIgnore::file(path.clone());
        assert!(w.fs(0).user_mkdir(&p(&["logs"])));
        assert!(w.fs(0).user_write(&p(&["logs", "a.txt"]), b"a"));
        w.settle();
        assert!(
            !w.on_server(1, &["logs"]),
            "{case}: ignored before the restart"
        );
        assert_eq!(
            w.folder(0).meta().global_ignore_rules.as_deref(),
            Some("logs/\n")
        );
        // The restart finds something else in the file's place.
        std::fs::remove_file(&path).unwrap();
        // Holds the file open without sharing on Windows; Unix locks it by its mode instead.
        #[cfg_attr(not(windows), allow(unused_mut))]
        let mut _held: Option<std::fs::File> = None;
        let mut linked_target = None;
        match case {
            "directory" => std::fs::create_dir(&path).unwrap(),
            "link" => {
                // A link to a file that holds the same text is read like the file; one to a
                // directory is not. Both keep the rules (the first because it says the same).
                let target = scratch.path().join("elsewhere");
                std::fs::create_dir_all(&target).unwrap();
                #[cfg(unix)]
                let made = std::os::unix::fs::symlink(&target, &path).is_ok();
                #[cfg(windows)]
                let made = std::os::windows::fs::symlink_dir(&target, &path).is_ok();
                if !made {
                    continue;
                }
                linked_target = Some(target);
            }
            "locked" => {
                write_list("everything-else/\n");
                #[cfg(windows)]
                {
                    use std::os::windows::fs::OpenOptionsExt as _;
                    _held = Some(
                        std::fs::OpenOptions::new()
                            .read(true)
                            .share_mode(0)
                            .open(&path)
                            .unwrap(),
                    );
                }
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt as _;
                    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000))
                        .unwrap();
                    if std::fs::File::open(&path).is_ok() {
                        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644))
                            .unwrap();
                        continue;
                    }
                }
            }
            _ => {}
        }
        w.globals[0] = GlobalIgnore::file(path.clone());
        w.restart(0);
        assert!(w.fs(0).user_write(&p(&["logs", "b.txt"]), b"b"));
        w.settle();
        assert!(!w.on_server(1, &["logs"]), "{case}: nothing goes up");
        assert!(
            !w.on_server(1, &["logs", "b.txt"]),
            "{case}: nothing goes up"
        );
        assert_eq!(
            w.folder(0).meta().global_ignore_rules.as_deref(),
            Some("logs/\n"),
            "{case}: the stored text holds"
        );
        assert!(w.folder(0).in_sync(), "{case}");
        drop(_held);
        drop(linked_target);
        #[cfg(unix)]
        if case == "locked" {
            use std::os::unix::fs::PermissionsExt as _;
            let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644));
        }
        let _ = std::fs::remove_dir(&path);
        let _ = std::fs::remove_file(&path);
    }
}

/// A start that finds the file freshly emptied (a crash or an editor half way through saving)
/// keeps the stored rules: the new handle does not know the file yet (review L1). Counter-check:
/// the same empty file, old enough, is what the person left, and the entries come back.
#[test]
fn a_start_with_a_freshly_emptied_file_keeps_the_stored_rules() {
    use hangar_drive_sync::scratch::ScratchDir;
    for old_enough in [false, true] {
        let scratch = ScratchDir::new("global-fresh");
        let path = scratch.path().join("global-ignore.txt");
        let stamp = |age: u64| {
            let at = std::time::SystemTime::now() - std::time::Duration::from_secs(age);
            std::fs::OpenOptions::new()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(at)
                .unwrap();
        };
        let mut w = World::new(36, FolderSettings::default());
        std::fs::write(&path, "logs/\n").unwrap();
        stamp(60);
        w.globals[0] = GlobalIgnore::file(path.clone());
        assert!(w.fs(0).user_mkdir(&p(&["logs"])));
        assert!(w.fs(0).user_write(&p(&["logs", "a.txt"]), b"a"));
        w.settle();
        assert!(!w.on_server(1, &["logs"]));
        // The file is emptied, and the app starts.
        std::fs::write(&path, "").unwrap();
        if old_enough {
            stamp(60);
        }
        w.globals[0] = GlobalIgnore::file(path.clone());
        w.restart(0);
        w.settle();
        assert_eq!(
            w.on_server(1, &["logs", "a.txt"]),
            old_enough,
            "old enough: {old_enough}"
        );
        assert_eq!(
            w.folder(0).meta().global_ignore_rules.as_deref(),
            if old_enough {
                Some("")
            } else {
                Some("logs/\n")
            },
            "old enough: {old_enough}"
        );
    }
}

/// The first time a folder takes the global list in and it takes files that synced before off the
/// sync, one calm notice names the number (review N2). Counter-checks: no notice when it takes
/// nothing, and none for later changes of the list.
#[test]
fn the_first_take_of_the_list_names_the_files_it_takes_off_the_sync() {
    let mut w = World::new(32, FolderSettings::default());
    write_modules(w.fs(0), "web");
    w.settle();
    // Kept before the list came, so the packages sync.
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
    assert!(w.folder(0).ignore_notice().is_none());
    // A list that names nothing here: no notice.
    w.global(0, Some("*.nothing-like-this\n"));
    w.settle();
    assert!(w.folder(0).ignore_notice().is_none(), "nothing taken off");
    // Later changes are the person's own and are not named back.
    w.global(0, Some("node_modules/\n"));
    w.settle();
    assert!(w.folder(0).ignore_notice().is_none(), "not the first take");

    // The first take with files in the way: named once, with the number, no question.
    let mut first = World::new(33, FolderSettings::default());
    write_modules(first.fs(0), "web");
    first.settle();
    let keys: Vec<String> = first
        .folder(0)
        .exclusions()
        .open
        .iter()
        .map(|f| f.place.key())
        .collect();
    let now = first.clock.now_ms();
    let d = &mut first.devices[0];
    d.folder
        .answer_generated(&keys, false, now, &mut d.store)
        .expect("answer");
    first.settle();
    first.global(0, Some("node_modules/\n"));
    first.settle();
    let notice = first.folder(0).ignore_notice().expect("a notice");
    assert_eq!(
        (notice.ignored, notice.freed, notice.foreign),
        (1, 0, false)
    );
    assert!(notice.global, "the window names the list of the settings");
    assert!(first.folder(0).ignore_held().is_none());
    // A change of the folder's own file joins the same notice: it is then no longer only the
    // global list's, so the window does not send the person to the settings for it.
    assert!(first.fs(0).user_write(&file(), b"package.json\n"));
    first.settle();
    let merged = first.folder(0).ignore_notice().expect("a notice");
    assert!(!merged.global);
    assert_eq!(merged.ignored, 2);
    // Counter-check: a change of the folder's own file alone is never the global list's.
    let mut own = World::new(37, FolderSettings::default());
    write_modules(own.fs(0), "web");
    own.settle();
    let keys: Vec<String> = own
        .folder(0)
        .exclusions()
        .open
        .iter()
        .map(|f| f.place.key())
        .collect();
    let now = own.clock.now_ms();
    let d = &mut own.devices[0];
    d.folder
        .answer_generated(&keys, false, now, &mut d.store)
        .expect("answer");
    own.settle();
    assert!(own.fs(0).user_write(&file(), b"node_modules/\n"));
    own.settle();
    let notice = own.folder(0).ignore_notice().expect("a notice");
    assert_eq!(notice.ignored, 1);
    assert!(!notice.global);
    // Seen, and gone.
    let d = &mut first.devices[0];
    d.folder.acknowledge_ignore_change(&mut d.store).unwrap();
    assert!(first.folder(0).ignore_notice().is_none());
}

/// Items that cannot be stored here are nobody's question when a list covers them, and only
/// they and their ancestors are looked at (review B3): the marks are set directly, since the
/// in-memory disk never refuses a name.
#[test]
fn a_name_a_list_covers_is_no_name_issue() {
    let mut w = World::new(34, FolderSettings::default());
    assert!(w.fs(1).user_mkdir(&p(&["cache"])));
    assert!(w.fs(1).user_write(&p(&["cache", "inner.txt"]), b"i"));
    for name in ["a.tmp", "keep.txt", "plain.txt"] {
        assert!(w.fs(1).user_write(&p(&[name]), b"x"), "{name}");
    }
    w.settle_on(&[1]);
    w.global(0, Some("*.tmp\ncache/\n"));
    w.settle_on(&[0]);
    let id = |w: &World, path: &[&str]| {
        w.folder(0)
            .remote()
            .lookup(&p(path))
            .unwrap_or_else(|| panic!("{}", path.join("/")))
    };
    let ids = [
        id(&w, &["a.tmp"]),
        id(&w, &["keep.txt"]),
        id(&w, &["cache", "inner.txt"]),
        id(&w, &["plain.txt"]),
    ];
    for item in ids {
        w.devices[0].folder.mark_cannot_sync(item, "refused");
    }
    // Covered by a pattern, covered by a directory above: out; the others stay.
    let mut left = w.folder(0).unlisted_cannot_sync();
    left.sort();
    let mut want = vec![ids[1], ids[3]];
    want.sort();
    assert_eq!(left, want);
    // Counter-check: without the list all four are questions.
    w.global(0, None);
    w.settle_on(&[0]);
    assert_eq!(w.folder(0).unlisted_cannot_sync().len(), 4);
}

/// Deleting a parent folder that holds an ignored subtree of 150 files, with real files beside
/// it, asks the delete question for the real files: what the list ignores never counts, and
/// never hides the rest (review item 10).
#[test]
fn deleting_a_parent_with_an_ignored_subtree_still_asks_for_the_real_files() {
    let mut w = World::new(35, FolderSettings::default());
    assert!(w.fs(0).user_mkdir(&p(&["proj"])));
    assert!(w.fs(0).user_mkdir(&p(&["proj", "src"])));
    assert!(w.fs(0).user_mkdir(&p(&["proj", "cache"])));
    for i in 0..150 {
        assert!(w
            .fs(0)
            .user_write(&p(&["proj", "src", &format!("s{i:03}.txt")]), b"s"));
        assert!(w
            .fs(0)
            .user_write(&p(&["proj", "cache", &format!("c{i:03}.o")]), b"c"));
    }
    w.settle();
    assert!(w.on_server(1, &["proj", "src", "s149.txt"]));
    // `cache/` goes onto the list: its 150 files stay on the server and never count.
    w.global(0, Some("cache/\n"));
    w.settle();
    assert!(w.fs(0).user_delete(&p(&["proj"])));
    w.settle();
    // The question comes, for the real files; nothing has gone out yet.
    assert!(!w.folder(0).meta().held.is_empty(), "the delete question");
    assert!(w.on_server(1, &["proj", "src", "s149.txt"]));
    assert!(w.read(1, &["proj", "src", "s149.txt"]).is_some());
    assert!(w.on_server(1, &["proj", "cache", "c149.o"]));
}

/// The same list holds in every folder of the device (two worlds stand for two folders), and a
/// change of it reaches all of them in their next round. Counter-check: a device with another
/// list is not affected by it.
#[test]
fn one_list_holds_in_every_folder_of_the_device() {
    let shared = [GlobalIgnore::none(), GlobalIgnore::none()];
    let mut first = World::sharing(6, shared.clone());
    let mut second = World::sharing(7, shared.clone());
    let mut unrelated = World::new(8, FolderSettings::default());
    for w in [&mut first, &mut second, &mut unrelated] {
        assert!(w.fs(0).user_write(&p(&["a.log"]), b"a"));
        w.settle();
        assert!(w.on_server(1, &["a.log"]), "nothing is ignored yet");
    }
    shared[0].set(Some("*.log\n"));
    for w in [&mut first, &mut second, &mut unrelated] {
        assert!(w.fs(0).user_write(&p(&["b.log"]), b"b"));
        w.settle();
    }
    for w in [&first, &second] {
        assert!(!w.on_server(1, &["b.log"]), "the list holds in this folder");
        // What went up before stays on the server and on the other device.
        assert!(w.on_server(1, &["a.log"]));
        assert!(w.read(1, &["a.log"]).is_some());
    }
    assert!(
        unrelated.on_server(1, &["b.log"]),
        "another list, no effect"
    );
}

/// A list that comes after a folder synced stops what changes there from then on; what the
/// server held stays as it was, a change below it goes nowhere, a delete neither. The text in
/// effect is stored with the folder.
#[test]
fn a_global_list_that_comes_later_leaves_what_the_server_holds_as_it_is() {
    let mut w = World::new(9, FolderSettings::default());
    write_modules(w.fs(0), "web");
    // Kept, so the packages sync like any directory before the list.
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
    // The list comes (the app was updated, or the person wrote it).
    w.global_defaults();
    w.settle();
    assert_eq!(
        w.folder(0).meta().global_ignore_rules.as_deref(),
        Some(global_default_content().as_str())
    );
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
    // The stored text holds after a restart.
    w.restart(0);
    w.settle();
    assert_eq!(
        w.folder(0).meta().global_ignore_rules.as_deref(),
        Some(global_default_content().as_str())
    );
}

/// A change of the list made while the app was off is found at the first round after the
/// restart (the folder stores the text it took in); one that did not change nothing is not
/// applied again.
#[test]
fn a_change_made_while_the_app_was_off_is_found_after_the_restart() {
    let mut w = World::new(10, FolderSettings::default());
    w.global(0, Some("logs/\n"));
    assert!(w.fs(0).user_mkdir(&p(&["logs"])));
    assert!(w.fs(0).user_write(&p(&["logs", "a.txt"]), b"a"));
    w.settle();
    assert!(!w.on_server(1, &["logs"]));
    // No change: the restart goes on as before.
    w.restart(0);
    w.settle();
    assert!(!w.on_server(1, &["logs"]));
    // The line goes while the app is off.
    w.restart(0);
    w.global(0, Some("# nothing\n"));
    w.settle();
    assert_eq!(w.read(1, &["logs", "a.txt"]).as_deref(), Some(&b"a"[..]));
    for i in 0..2 {
        assert!(w.folder(i).in_sync(), "device {i}");
    }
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

/// What the global list matches is deleted without a question, however many files it holds, and
/// nothing of it is deleted anywhere else. Counter-check: the same delete in a folder the list
/// does not name asks.
#[test]
fn deletes_below_what_the_global_list_matches_never_ask() {
    let mut w = World::new(26, FolderSettings::default());
    assert!(w.fs(0).user_mkdir(&p(&["build"])));
    assert!(w.fs(0).user_mkdir(&p(&["notes"])));
    for i in 0..150 {
        assert!(w
            .fs(0)
            .user_write(&p(&["build", &format!("f{i:03}.o")]), b"o"));
        assert!(w
            .fs(0)
            .user_write(&p(&["notes", &format!("n{i:03}.txt")]), b"n"));
    }
    w.settle();
    assert!(w.on_server(1, &["build", "f149.o"]));
    // `build/` goes onto the list; what the server holds stays.
    w.global(0, Some("build/\n"));
    w.settle();
    assert!(w.fs(0).user_delete(&p(&["build"])));
    w.settle();
    assert_eq!(w.folder(0).meta().held.len(), 0, "no question");
    assert!(w.on_server(1, &["build", "f149.o"]));
    assert!(w.read(1, &["build", "f149.o"]).is_some());
    assert!(w.folder(0).in_sync());
    // The same number of deletes outside the list is the question.
    assert!(w.fs(0).user_delete(&p(&["notes"])));
    w.settle();
    assert!(!w.folder(0).meta().held.is_empty(), "the delete question");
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
    w.global_defaults();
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
    w.global_defaults();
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
            ..FolderSettings::default()
        },
    );
    w.global_defaults();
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
