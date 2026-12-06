//! The scope lock of a notes folder in the sync core (ADR 0003, section 7): Drive writes a
//! scope only under its lock `<scope>/.lock`, one lock at a time, at most 64 renames or 250 ms
//! per hold, in the order notes and trash files, then `trash.json`, then `folder.json`, then
//! deletes. A lock another program holds counts as a locked file; after 10 minutes without a
//! break the scope is paused with the reason `locked`, and it resumes by itself.
//!
//! Two devices share one notes folder through the in-memory ports; the [`MemFs`] of device 1
//! records what its scope locks see ([`ScopeEvent`]). The lock itself on a real disk (identity,
//! links, a second name) is tested in `localfs.rs`.

use std::cell::RefCell;
use std::rc::Rc;

use hangar_drive_crypto::devicelog::LogDevice;
use hangar_drive_crypto::identity::DeviceIdentity;
use hangar_drive_protocol::ids::{AccountId, DeviceId, FolderId, InviteToken};
use hangar_drive_sync::account::Account;
use hangar_drive_sync::chunker::DynEntropy;
use hangar_drive_sync::folder::{Ctx, FolderSettings, FolderSync};
use hangar_drive_sync::memory::{
    FsCall, ManualClock, MemFs, MemKeychain, MemServer, MemStore, ScopeEvent, SeededRandom,
    ServerState,
};
use hangar_drive_sync::ports::{Clock, Store};
use hangar_drive_sync::scope_lock::{HOLD_RENAMES, ORDER_HOLD_MAX_MS, PAUSED_AFTER_MS};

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

    /// One full round on device `i`.
    fn sync(&mut self, i: usize) {
        self.devices[i].fs.take_events();
        self.devices[i].folder.request_full_scan();
        self.with(i, |folder, cx| folder.round(cx)).expect("round");
    }

    /// Rounds on both devices, past the delete delay, until nothing moves.
    fn settle(&mut self) {
        for _ in 0..6 {
            self.clock.advance(60_000);
            self.sync(0);
            self.sync(1);
        }
    }

    fn fs(&self, i: usize) -> &MemFs {
        &self.devices[i].fs
    }

    fn folder(&self, i: usize) -> &FolderSync {
        &self.devices[i].folder
    }

    /// Makes the content of `path` (one chunk, as every note) unavailable on the server while
    /// `unavailable` holds, as a server error would.
    fn set_unavailable(&mut self, path: &[&str], unavailable: bool) {
        let node = self
            .folder(0)
            .remote()
            .lookup(&p(path))
            .and_then(|id| self.folder(0).remote().get(&id).cloned())
            .expect("on the server");
        let version = *node.kind.file().expect("a file");
        let list = self.devices[0]
            .store
            .chunk_list(&NOTES, &version.content)
            .expect("store")
            .expect("chunk list");
        let mut server = self.server.borrow_mut();
        for chunk in list.chunks {
            if unavailable {
                server.unavailable_objects.insert(chunk);
            } else {
                server.unavailable_objects.remove(&chunk);
            }
        }
    }

    fn commits(&self) -> usize {
        self.server.borrow().folder_commits(&NOTES).len()
    }
}

fn write(fs: &MemFs, path: &[&str], data: &[u8]) {
    assert!(fs.user_write(&p(path), data), "write {path:?}");
}

fn mkdir(fs: &MemFs, path: &[&str]) {
    assert!(fs.user_mkdir(&p(path)), "mkdir {path:?}");
}

/// Two scopes of a notes folder with an index, notes and a trash.
fn write_layout(fs: &MemFs) {
    mkdir(fs, &["general"]);
    write(fs, &["general", "folder.json"], b"{\"marker\":\"index\"}");
    write(fs, &["general", "Plan.md"], b"marker plan");
    write(fs, &["general", "Old.md"], b"marker old");
    write(fs, &["general", "Gone.md"], b"marker gone");
    mkdir(fs, &["general", ".trash"]);
    write(
        fs,
        &["general", ".trash", "trash.json"],
        b"{\"marker\":\"trash\"}",
    );
    mkdir(fs, &[SCOPE]);
    write(fs, &[SCOPE, "folder.json"], b"{\"marker\":\"scope\"}");
    write(fs, &[SCOPE, "Idea.md"], b"marker idea");
}

/// The changes of the disk a journal holds, as (call, path, from, held scope).
type Change = (FsCall, Vec<String>, Option<Vec<String>>, Option<String>);

fn changes(events: &[ScopeEvent]) -> Vec<Change> {
    events
        .iter()
        .filter_map(|e| match e {
            ScopeEvent::Changed {
                call,
                path,
                from,
                held,
            } => Some((*call, path.clone(), from.clone(), held.clone())),
            _ => None,
        })
        .collect()
}

/// The scope a path lies in, as the profile names it.
fn scope_of(path: &[String]) -> Option<String> {
    match path {
        [scope, _, ..] if scope == "general" || scope == SCOPE => Some(scope.clone()),
        _ => None,
    }
}

/// Every change inside a scope happened under that scope's lock, and never two locks at once.
fn assert_every_change_held_its_scope(events: &[ScopeEvent]) {
    let mut held: Option<String> = None;
    for event in events {
        match event {
            ScopeEvent::Taken(scope) => {
                assert!(held.is_none(), "two scope locks at once: {events:?}");
                held = Some(scope.clone());
            }
            ScopeEvent::Released(scope) => {
                assert_eq!(held.as_ref(), Some(scope));
                held = None;
            }
            ScopeEvent::Changed {
                path,
                from,
                held: h,
                ..
            } => {
                assert_eq!(h, &held);
                for place in std::iter::once(path).chain(from.iter()) {
                    if let Some(scope) = scope_of(place) {
                        assert_eq!(
                            h.as_ref(),
                            Some(&scope),
                            "{place:?} changed without its scope lock"
                        );
                    }
                }
            }
        }
    }
    assert!(held.is_none(), "a lock outlived the run");
}

// The order within a scope: new and changed notes and the files in `.trash/` first, then
// `trash.json`, then `folder.json`, then deletes; every change under the scope's lock.
#[test]
fn incoming_writes_follow_the_order_of_the_profile_under_the_scope_lock() {
    let mut w = World::notes(1);
    write_layout(w.fs(0));
    w.settle();
    let fs0 = w.fs(0);
    write(fs0, &["general", "New.md"], b"marker new");
    write(fs0, &["general", "Plan.md"], b"marker plan two");
    assert!(fs0.user_rename(
        &p(&["general", "Old.md"]),
        &p(&["general", ".trash", "2-Old.md"])
    ));
    write(
        fs0,
        &["general", ".trash", "trash.json"],
        b"{\"marker\":\"trash two\"}",
    );
    write(
        fs0,
        &["general", "folder.json"],
        b"{\"marker\":\"index two\"}",
    );
    assert!(fs0.user_delete(&p(&["general", "Gone.md"])));
    write(fs0, &[SCOPE, "folder.json"], b"{\"marker\":\"scope two\"}");
    write(fs0, &[SCOPE, "Next.md"], b"marker next");
    // Past the delay of a local delete, so everything goes out together.
    for _ in 0..3 {
        w.clock.advance(60_000);
        w.sync(0);
    }
    w.fs(1).record_scopes();
    w.clock.advance(60_000);
    w.sync(1);
    let events = w.fs(1).take_scope_events();
    assert_every_change_held_its_scope(&events);
    let changed = changes(&events);
    let at = |scope: &str, name: &[&str]| {
        let mut path = vec![scope.to_owned()];
        path.extend(name.iter().map(|n| (*n).to_owned()));
        changed
            .iter()
            .position(|(_, p, _, _)| *p == path)
            .unwrap_or_else(|| panic!("{path:?} not written: {changed:?}"))
    };
    let new = at("general", &["New.md"]);
    let plan = at("general", &["Plan.md"]);
    let trashed = at("general", &[".trash", "2-Old.md"]);
    let trash_index = at("general", &[".trash", "trash.json"]);
    let index = at("general", &["folder.json"]);
    let gone = at("general", &["Gone.md"]);
    assert!(new.max(plan).max(trashed) < trash_index, "{changed:?}");
    assert!(trash_index < index, "{changed:?}");
    assert!(index < gone, "{changed:?}");
    assert_eq!(changed[gone].0, FsCall::RemoveFile);
    assert!(at(SCOPE, &["Next.md"]) < at(SCOPE, &["folder.json"]));
    assert!(w.fs(1).scope_held().is_none());
    w.settle();
    assert!(w.folder(0).in_sync() && w.folder(1).in_sync());
}

// One hold covers at most 64 renames; then the lock is released and taken again.
#[test]
fn one_hold_covers_at_most_64_renames() {
    let mut w = World::notes(2);
    mkdir(w.fs(0), &["general"]);
    write(
        w.fs(0),
        &["general", "folder.json"],
        b"{\"marker\":\"index\"}",
    );
    let count = 2 * HOLD_RENAMES as usize + 2;
    for n in 0..count {
        write(
            w.fs(0),
            &["general", &format!("Note {n:03}.md")],
            format!("marker {n}").as_bytes(),
        );
    }
    w.settle();
    for n in 0..count {
        assert!(w.fs(0).user_rename(
            &p(&["general", &format!("Note {n:03}.md")]),
            &p(&["general", &format!("Moved {n:03}.md")])
        ));
    }
    w.clock.advance(60_000);
    w.sync(0);
    w.fs(1).record_scopes();
    w.clock.advance(60_000);
    w.sync(1);
    let events = w.fs(1).take_scope_events();
    assert_every_change_held_its_scope(&events);
    let mut per_hold = Vec::new();
    for event in &events {
        match event {
            ScopeEvent::Taken(_) => per_hold.push(0usize),
            ScopeEvent::Changed { call, .. } if *call == FsCall::Rename => {
                if let Some(last) = per_hold.last_mut() {
                    *last += 1;
                }
            }
            _ => {}
        }
    }
    assert_eq!(per_hold.iter().sum::<usize>(), count, "{per_hold:?}");
    assert!(
        per_hold.iter().all(|n| *n <= HOLD_RENAMES as usize),
        "{per_hold:?}"
    );
    assert!(per_hold.len() >= 3, "{per_hold:?}");
    for n in 0..count {
        assert!(w
            .fs(1)
            .read_all(&p(&["general", &format!("Moved {n:03}.md")]))
            .is_some());
    }
}

// A note moved to another scope leaves its scope under that scope's lock and arrives in the
// other under the other's: through the park directory, never two locks at once.
#[test]
fn a_move_between_two_scopes_takes_one_lock_after_the_other() {
    let mut w = World::notes(3);
    write_layout(w.fs(0));
    w.settle();
    assert!(w
        .fs(0)
        .user_rename(&p(&["general", "Plan.md"]), &p(&[SCOPE, "Plan.md"])));
    w.clock.advance(60_000);
    w.sync(0);
    w.fs(1).record_scopes();
    w.clock.advance(60_000);
    w.sync(1);
    let events = w.fs(1).take_scope_events();
    assert_every_change_held_its_scope(&events);
    let moves: Vec<_> = changes(&events)
        .into_iter()
        .filter(|(call, _, _, _)| *call == FsCall::Rename)
        .collect();
    assert_eq!(moves.len(), 2, "{moves:?}");
    assert_eq!(moves[0].2.as_deref(), Some(&p(&["general", "Plan.md"])[..]));
    assert_eq!(moves[0].3.as_deref(), Some("general"));
    assert_eq!(moves[1].1, p(&[SCOPE, "Plan.md"]));
    assert_eq!(moves[1].3.as_deref(), Some(SCOPE));
    assert_eq!(
        w.fs(1).read_all(&p(&[SCOPE, "Plan.md"])).as_deref(),
        Some(&b"marker plan"[..])
    );
    assert!(w.fs(1).read_all(&p(&["general", "Plan.md"])).is_none());
    w.settle();
    assert!(w.folder(0).in_sync() && w.folder(1).in_sync());
}

// A lock another program holds: the scope waits like a locked file, the other scope goes on.
// After 10 minutes without a break the scope is paused for the reason `locked`; once the lock
// is free it resumes by itself.
#[test]
fn a_held_scope_lock_waits_and_pauses_the_scope_after_10_minutes() {
    let mut w = World::notes(4);
    write_layout(w.fs(0));
    w.settle();
    w.fs(1).set_scope_busy(SCOPE, true);
    write(w.fs(0), &[SCOPE, "Idea.md"], b"marker idea two");
    write(w.fs(0), &["general", "Plan.md"], b"marker plan two");
    w.clock.advance(60_000);
    w.sync(0);
    w.clock.advance(1_000);
    w.sync(1);
    let start = w.clock.now_ms();
    assert_eq!(
        w.fs(1).read_all(&p(&["general", "Plan.md"])).as_deref(),
        Some(&b"marker plan two"[..])
    );
    assert_eq!(
        w.fs(1).read_all(&p(&[SCOPE, "Idea.md"])).as_deref(),
        Some(&b"marker idea"[..])
    );
    assert!(
        !w.folder(1).meta().backoff.is_empty(),
        "retried with backoff"
    );
    assert!(w.folder(1).locked_scopes(start).is_empty());
    // Rounds keep failing; just before the 10 minutes the scope is not paused yet.
    let mut now = start;
    while now < start + PAUSED_AFTER_MS - 60_000 {
        w.clock.advance(30_000);
        w.sync(1);
        now = w.clock.now_ms();
        assert!(w.folder(1).locked_scopes(now).is_empty() || now - start >= PAUSED_AFTER_MS);
    }
    while w.clock.now_ms() < start + PAUSED_AFTER_MS + 120_000 {
        w.clock.advance(30_000);
        w.sync(1);
    }
    assert_eq!(w.folder(1).locked_scopes(w.clock.now_ms()), [SCOPE]);
    assert!(!w.folder(1).in_sync());
    // The lock is free again: the scope resumes by itself.
    w.fs(1).set_scope_busy(SCOPE, false);
    // Free again: the scope goes on within the capped retry of a scope lock, not after the
    // long backoff of a locked file.
    for _ in 0..2 {
        w.clock.advance(35_000);
        w.sync(1);
    }
    assert_eq!(
        w.fs(1).read_all(&p(&[SCOPE, "Idea.md"])).as_deref(),
        Some(&b"marker idea two"[..])
    );
    assert!(w.folder(1).locked_scopes(w.clock.now_ms()).is_empty());
    assert!(w.folder(1).in_sync());
}

// The case of the acceptance of step 3a: the index file of device 1 is readable but cannot be
// replaced (its scope lock is held). Its version lost the merge and went out in a side commit
// once; the rounds after that must not publish a new side commit each.
#[test]
fn an_index_that_cannot_be_replaced_makes_no_side_commit_each_round() {
    let mut w = World::notes(5);
    write_layout(w.fs(0));
    w.settle();
    write(
        w.fs(0),
        &["general", "folder.json"],
        b"{\"marker\":\"zero\"}",
    );
    w.clock.advance(60_000);
    w.sync(0);
    write(
        w.fs(1),
        &["general", "folder.json"],
        b"{\"marker\":\"one\"}",
    );
    w.fs(1).set_scope_busy("general", true);
    w.clock.advance(60_000);
    w.sync(1);
    let after_first = w.commits();
    assert_eq!(
        w.fs(1).read_all(&p(&["general", "folder.json"])).as_deref(),
        Some(&b"{\"marker\":\"one\"}"[..]),
        "not replaced while the lock is held"
    );
    for _ in 0..8 {
        w.clock.advance(60_000);
        w.sync(1);
    }
    assert_eq!(w.commits(), after_first, "a new commit in a later round");
    w.fs(1).set_scope_busy("general", false);
    w.settle();
    for i in 0..2 {
        assert_eq!(
            w.fs(i).read_all(&p(&["general", "folder.json"])).as_deref(),
            Some(&b"{\"marker\":\"zero\"}"[..]),
            "device {i}"
        );
    }
    let settled = w.commits();
    w.settle();
    assert_eq!(w.commits(), settled);
}

// An ordinary folder takes no scope lock at all, and syncs as before.
#[test]
fn an_ordinary_folder_takes_no_scope_lock() {
    let mut w = World::new(6, PLAIN, 0);
    w.fs(0).record_scopes();
    w.fs(1).record_scopes();
    w.fs(1).set_scope_busy("general", true);
    write_layout(w.fs(0));
    w.settle();
    write(
        w.fs(0),
        &["general", "folder.json"],
        b"{\"marker\":\"two\"}",
    );
    w.settle();
    for i in 0..2 {
        assert_eq!(w.fs(i).scope_locks_taken(), 0, "device {i}");
        assert!(!w
            .fs(i)
            .take_scope_events()
            .iter()
            .any(|e| matches!(e, ScopeEvent::Taken(_))));
    }
    assert_eq!(
        w.fs(1).read_all(&p(&["general", "folder.json"])).as_deref(),
        Some(&b"{\"marker\":\"two\"}"[..])
    );
    assert!(w.folder(1).locked_scopes(w.clock.now_ms()).is_empty());
}

// A project scope another device deleted keeps its directory on a disk where Hangar Note left
// the scope's `.lock` (never synced): the notes in it go, the directory stays with only the
// lock file, and it is never brought back to the server as an empty scope (ADR 0003, section 7;
// acceptance review of step 3c, open point d).
#[test]
fn a_deleted_scope_with_a_lock_file_stays_local_and_does_not_come_back() {
    let mut w = World::notes(7);
    write_layout(w.fs(0));
    w.settle();
    write(w.fs(1), &[SCOPE, ".lock"], b"");
    w.settle();
    assert!(w.fs(0).user_delete(&p(&[SCOPE])));
    w.settle();
    w.settle();
    assert!(w.fs(1).read_all(&p(&[SCOPE, "Idea.md"])).is_none());
    assert!(w.fs(1).read_all(&p(&[SCOPE, "folder.json"])).is_none());
    assert_eq!(
        w.fs(1).read_all(&p(&[SCOPE, ".lock"])).as_deref(),
        Some(&b""[..]),
        "the lock file stays untouched"
    );
    assert!(
        !w.fs(0)
            .snapshot()
            .keys()
            .any(|k| k.first().map(String::as_str) == Some(SCOPE)),
        "the deleted scope came back: {:?}",
        w.fs(0).snapshot().keys().collect::<Vec<_>>()
    );
    assert!(w.folder(0).in_sync() && w.folder(1).in_sync());
}

// A note that cannot arrive yet (its content is unavailable for now) holds back the index of
// its scope, so Hangar Note never sees an index naming a note that is not there; the other
// scope goes on. Once the note arrives, both land, the note first.
#[test]
fn a_note_that_has_not_arrived_holds_back_the_index_of_its_scope() {
    let mut w = World::notes(7);
    write_layout(w.fs(0));
    w.settle();
    write(w.fs(0), &["general", "New.md"], b"marker new");
    write(
        w.fs(0),
        &["general", "folder.json"],
        b"{\"marker\":\"index two\"}",
    );
    assert!(w.fs(0).user_delete(&p(&["general", "Gone.md"])));
    write(w.fs(0), &[SCOPE, "Next.md"], b"marker next");
    write(
        w.fs(0),
        &[SCOPE, "folder.json"],
        b"{\"marker\":\"scope two\"}",
    );
    for _ in 0..3 {
        w.clock.advance(60_000);
        w.sync(0);
    }
    w.set_unavailable(&["general", "New.md"], true);
    w.clock.advance(60_000);
    w.sync(1);
    let fs1 = w.fs(1);
    assert_eq!(fs1.read_all(&p(&["general", "New.md"])), None);
    assert_eq!(
        fs1.read_all(&p(&["general", "folder.json"])).as_deref(),
        Some(&b"{\"marker\":\"index\"}"[..]),
        "the index waits for its note"
    );
    assert!(
        fs1.read_all(&p(&["general", "Gone.md"])).is_some(),
        "the delete waits as well"
    );
    assert_eq!(
        fs1.read_all(&p(&[SCOPE, "folder.json"])).as_deref(),
        Some(&b"{\"marker\":\"scope two\"}"[..]),
        "the other scope goes on"
    );
    assert!(fs1.read_all(&p(&[SCOPE, "Next.md"])).is_some());
    // Available again: the next round brings both, the note first.
    w.set_unavailable(&["general", "New.md"], false);
    w.fs(1).record_scopes();
    w.clock.advance(60_000);
    w.sync(1);
    let changed = changes(&w.fs(1).take_scope_events());
    let at = |name: &str| {
        changed
            .iter()
            .position(|(_, path, _, _)| *path == p(&["general", name]))
            .unwrap_or_else(|| panic!("{name} not written: {changed:?}"))
    };
    assert!(at("New.md") < at("folder.json"), "{changed:?}");
    assert!(at("folder.json") < at("Gone.md"), "{changed:?}");
    assert_eq!(
        w.fs(1).read_all(&p(&["general", "folder.json"])).as_deref(),
        Some(&b"{\"marker\":\"index two\"}"[..])
    );
    w.settle();
    assert!(w.folder(0).in_sync() && w.folder(1).in_sync());
}

// A note waiting in its backoff (a program keeps it locked) holds back the index of its scope
// in the rounds in between as well, not only in the round it failed.
#[test]
fn a_note_waiting_in_its_backoff_holds_back_the_index_of_its_scope() {
    let mut w = World::notes(9);
    write_layout(w.fs(0));
    w.settle();
    write(w.fs(0), &["general", "Plan.md"], b"marker plan two");
    write(
        w.fs(0),
        &["general", "folder.json"],
        b"{\"marker\":\"index two\"}",
    );
    w.clock.advance(60_000);
    w.sync(0);
    w.fs(1).set_locked(&p(&["general", "Plan.md"]), true);
    let old_index = Some(&b"{\"marker\":\"index\"}"[..]);
    w.clock.advance(1_000);
    w.sync(1);
    assert_eq!(
        w.fs(1).read_all(&p(&["general", "folder.json"])).as_deref(),
        old_index
    );
    // Still in its backoff: skipped, and the index still waits.
    w.clock.advance(500);
    w.sync(1);
    assert_eq!(
        w.fs(1).read_all(&p(&["general", "folder.json"])).as_deref(),
        old_index,
        "the index landed while its note waited"
    );
    w.fs(1).set_locked(&p(&["general", "Plan.md"]), false);
    for _ in 0..2 {
        w.clock.advance(5_000);
        w.sync(1);
    }
    assert_eq!(
        w.fs(1).read_all(&p(&["general", "Plan.md"])).as_deref(),
        Some(&b"marker plan two"[..])
    );
    assert_eq!(
        w.fs(1).read_all(&p(&["general", "folder.json"])).as_deref(),
        Some(&b"{\"marker\":\"index two\"}"[..])
    );
}

/// The changes of [`ten_minutes_of_a_note_that_never_lands`]: a new note in `general`, its new
/// index and a delete, synced on device 0.
fn a_new_note_with_its_index_and_a_delete(w: &mut World) {
    write_layout(w.fs(0));
    w.settle();
    write(w.fs(0), &["general", "New.md"], b"marker new");
    write(
        w.fs(0),
        &["general", "folder.json"],
        b"{\"marker\":\"index two\"}",
    );
    assert!(w.fs(0).user_delete(&p(&["general", "Gone.md"])));
    for _ in 0..3 {
        w.clock.advance(60_000);
        w.sync(0);
    }
}

/// Rounds of device 1 over 10 minutes while `New.md` never lands: before the end the index is
/// old and `Gone.md` is there; one round after it the index is new and `Gone.md` gone, and the
/// note is still tried.
fn ten_minutes_of_a_note_that_never_lands(w: &mut World) {
    let old_index = Some(&b"{\"marker\":\"index\"}"[..]);
    let start = w.clock.now_ms();
    w.sync(1);
    while w.clock.now_ms() < start + ORDER_HOLD_MAX_MS - 60_000 {
        w.clock.advance(60_000);
        w.sync(1);
        let fs1 = w.fs(1);
        assert_eq!(
            fs1.read_all(&p(&["general", "folder.json"])).as_deref(),
            old_index,
            "the index landed before 10 minutes"
        );
        assert!(fs1.read_all(&p(&["general", "Gone.md"])).is_some());
    }
    w.clock.advance(120_000);
    w.sync(1);
    let fs1 = w.fs(1);
    assert_eq!(
        fs1.read_all(&p(&["general", "folder.json"])).as_deref(),
        Some(&b"{\"marker\":\"index two\"}"[..]),
        "the index is held back for 10 minutes at most"
    );
    assert!(fs1.read_all(&p(&["general", "Gone.md"])).is_none());
    assert_ne!(
        fs1.read_all(&p(&["general", "New.md"])).as_deref(),
        Some(&b"marker new"[..])
    );
    assert!(!w.folder(1).in_sync());
}

// A note whose content the server never delivers (or delivers broken): it holds back the index
// of its scope for 10 minutes at most, so neither a broken object nor a server that withholds
// one freezes the scope.
#[test]
fn a_note_that_never_arrives_holds_back_its_index_for_10_minutes_at_most() {
    let mut w = World::notes(10);
    a_new_note_with_its_index_and_a_delete(&mut w);
    w.set_unavailable(&["general", "New.md"], true);
    w.clock.advance(60_000);
    ten_minutes_of_a_note_that_never_lands(&mut w);
    assert_eq!(w.fs(1).read_all(&p(&["general", "New.md"])), None);
}

// The same with a note another program keeps locked on this device.
#[test]
fn a_note_locked_for_good_holds_back_its_index_for_10_minutes_at_most() {
    let mut w = World::notes(11);
    write_layout(w.fs(0));
    w.settle();
    write(w.fs(0), &["general", "Plan.md"], b"marker plan two");
    write(
        w.fs(0),
        &["general", "folder.json"],
        b"{\"marker\":\"index two\"}",
    );
    assert!(w.fs(0).user_delete(&p(&["general", "Gone.md"])));
    for _ in 0..3 {
        w.clock.advance(60_000);
        w.sync(0);
    }
    w.fs(1).set_locked(&p(&["general", "Plan.md"]), true);
    w.clock.advance(60_000);
    ten_minutes_of_a_note_that_never_lands(&mut w);
    assert_eq!(
        w.fs(1).read_all(&p(&["general", "Plan.md"])).as_deref(),
        Some(&b"marker plan"[..])
    );
}

// A clock that goes back while a note keeps failing must not stretch the hold by the jump: the
// 10 minutes count from the time the clock shows again (acceptance review of step 3c).
#[test]
fn a_clock_that_goes_back_does_not_stretch_the_hold_of_the_index() {
    let mut w = World::notes(12);
    a_new_note_with_its_index_and_a_delete(&mut w);
    w.set_unavailable(&["general", "New.md"], true);
    w.clock.advance(60_000);
    w.sync(1);
    w.clock.advance(60_000);
    w.sync(1);
    // Two hours back, then the 10 minutes run from there.
    w.clock.advance(-2 * 60 * 60 * 1000);
    ten_minutes_of_a_note_that_never_lands(&mut w);
}
