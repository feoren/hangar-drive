//! Seeded simulation of the sync engine, after Dropbox Nucleus' CanopyCheck and Trinity
//! (ADR 0001, section 3).
//!
//! Several devices share one in-memory server. A seed drives random file operations of the
//! people on every device, sync rounds, server outages, lost commit replies, device restarts
//! (state reloaded from the local index and the keychain) and the clock. After the random
//! phase the world quiesces: the server comes back and every device syncs until nothing
//! changes. Invariants:
//!
//! - **no panics** (the test would fail);
//! - **termination:** the quiet phase converges within a bounded number of rounds;
//! - **convergence:** every device's disk, remote, synced and local tree agree, and agree with
//!   the server's head;
//! - **no data loss:** every content a person wrote and did not overwrite or delete on that
//!   same device is on every disk at the end; nothing appears that nobody wrote.
//!
//! `cargo test` runs a fixed set of seeds. More seeds: `HANGAR_DRIVE_SIM_SEEDS=5000 cargo test
//! --release --test simulation`; one seed: `HANGAR_DRIVE_SIM_SEED=1234`.
//! `HANGAR_DRIVE_SIM_STAGES=1` publishes an intermediate commit after every object in every run;
//! `seeded_simulation_with_an_intermediate_commit_after_every_object` does so for fixed seeds.
//!
//! The fault run (`seeded_simulation_with_crashes_and_edits_during_rounds`) adds what the plain
//! run never does: a person changes the disk in the middle of a round (between the scan, the
//! hashing, the publish and the apply), and the process dies at an engine write to the disk or
//! before a save to the local index (a panic caught here, then a restart from the index). The
//! same invariants hold, and no content ever sits on two paths: every write is unique, so a
//! second copy of one content is a duplicate the engine made.
//!
//! The runs with an excluded directory (`seeded_simulation_with_an_excluded_directory` and its
//! fault run) give one project a `node_modules` that the last device excludes and every other
//! device keeps syncing (ADR 0001, amendment "generated directories excluded per device"). The
//! people of the other devices write, move and delete in it; the excluding device's person
//! never touches it. The disks then agree outside every `node_modules`, the other devices agree
//! in full, nothing another device wrote ever reaches the excluded directory, and the
//! exclusion never costs another device a file.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::panic::AssertUnwindSafe;
use std::rc::Rc;
use std::sync::{Arc, Mutex, Once};

use hangar_drive_crypto::devicelog::LogDevice;
use hangar_drive_crypto::identity::DeviceIdentity;
use hangar_drive_protocol::ids::{AccountId, DeviceId, FolderId, InviteToken};
use hangar_drive_sync::account::Account;
use hangar_drive_sync::chunker::DynEntropy;
use hangar_drive_sync::exclusions::ExcludedPaths;
use hangar_drive_sync::folder::{Ctx, FolderSettings, FolderState, FolderSync};
use hangar_drive_sync::memory::{
    FsCall, ManualClock, MemFs, MemKeychain, MemServer, MemStore, SeededRandom, ServerState,
};
use hangar_drive_sync::ports::{Clock, ServerApi};

const ACCOUNT: AccountId = AccountId::from_bytes([0xac; 16]);
const FOLDER: FolderId = FolderId::from_bytes([0xf0; 16]);

struct Device {
    name: String,
    id: DeviceId,
    fs: MemFs,
    store: MemStore,
    keychain: MemKeychain,
    server: MemServer,
    account: Option<Account>,
    folder: Option<FolderSync>,
    rng: SeededRandom,
}

struct World {
    seed: u64,
    rng: SeededRandom,
    clock: ManualClock,
    server: Rc<RefCell<ServerState>>,
    devices: Vec<Device>,
    settings: FolderSettings,
    required: BTreeSet<Vec<u8>>,
    written: BTreeSet<Vec<u8>>,
    counter: u64,
    log: Vec<String>,
    /// Crashes and edits in the middle of rounds (module docs).
    faults: bool,
    /// Rounds catch a simulated crash and restart the device, for tests that arm their own
    /// crash point.
    catch: bool,
    /// The device that excludes the generated directories (module docs); every other device
    /// keeps syncing them.
    excluder: Option<usize>,
    /// What the excluded directory on the excluder may hold: what was there when it was
    /// excluded, and what its own person wrote there.
    own_generated: BTreeSet<Vec<u8>>,
    /// Contents a device held twice with one of them in a generated directory: kept twice by
    /// design ([`World::check_no_duplicates_on`]), wherever the person moves either one later.
    kept_twice: RefCell<BTreeSet<Vec<u8>>>,
}

/// Whether a path lies on or below a `node_modules`: the mid-round changes of the excluder's
/// person stay away from every one of them.
fn generated(path: &[String]) -> bool {
    path.iter().any(|n| n.eq_ignore_ascii_case("node_modules"))
}

/// A disk's snapshot without the excluder's excluded directories. On the excluder a directory
/// that holds nothing but them is left out as well where `reference` (another device's view)
/// lacks it: what is left of a project another device deleted, kept here for its excluded
/// directory.
fn outside_excluded(
    snap: std::collections::BTreeMap<Vec<String>, Option<Vec<u8>>>,
    excluded: &ExcludedPaths,
    reference: Option<&std::collections::BTreeMap<Vec<String>, Option<Vec<u8>>>>,
) -> std::collections::BTreeMap<Vec<String>, Option<Vec<u8>>> {
    // Directories in between count as nothing: what is left of a deleted project can be a few
    // levels deep around the excluded directory.
    let shell_only = |dir: &Vec<String>| {
        let below = |k: &&Vec<String>| k.len() > dir.len() && k.starts_with(dir);
        snap.keys().filter(below).any(|k| excluded.covers(k))
            && snap
                .iter()
                .filter(|(k, _)| below(k))
                .all(|(k, v)| v.is_none() || excluded.covers(k))
    };
    snap.iter()
        .filter(|(k, _)| !excluded.covers(k))
        .filter(|(k, v)| {
            reference.is_none_or(|r| r.contains_key(*k) || v.is_some() || !shell_only(k))
        })
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

/// The payload of a simulated crash, with where it hit; any other panic is a real failure.
struct SimCrash(&'static str);

/// What the person did during a round, from the call hook, for the invariants.
#[derive(Default)]
struct MidRound {
    written: Vec<Vec<u8>>,
    /// Changes of the required contents in the order they happened: `true` adds, `false`
    /// removes.
    required: Vec<(bool, Vec<u8>)>,
    notes: Vec<String>,
}

/// Keeps the panic message of simulated crashes out of the test output; every other panic is
/// reported as before.
fn quiet_crashes() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let default = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if info.payload().downcast_ref::<SimCrash>().is_none() {
                default(info);
            }
        }));
    });
}

/// One change of the person on `fs` in the middle of a round: write a new file, edit, move or
/// delete an existing entry. Contents are unique per seed through `tag`.
fn mid_round_op(
    fs: &MemFs,
    rng: &mut SeededRandom,
    tag: &str,
    avoid_generated: bool,
    out: &mut MidRound,
) {
    let mut snap = fs.snapshot();
    if avoid_generated {
        snap.retain(|k, _| !generated(k));
    }
    let pick = |rng: &mut SeededRandom| -> Option<Vec<String>> {
        if snap.is_empty() {
            return None;
        }
        let i = rng.below(snap.len() as u64) as usize;
        snap.keys().nth(i).cloned()
    };
    let dir = |rng: &mut SeededRandom| -> Vec<String> {
        let dirs: Vec<&Vec<String>> = snap
            .iter()
            .filter(|(k, v)| v.is_none() && k.len() < 3)
            .map(|(k, _)| k)
            .collect();
        if dirs.is_empty() || rng.chance(40) {
            return Vec::new();
        }
        dirs[rng.below(dirs.len() as u64) as usize].clone()
    };
    let name = |rng: &mut SeededRandom| NAMES[rng.below(NAMES.len() as u64) as usize].to_owned();
    match rng.below(100) {
        0..=49 => {
            // Write a new file or overwrite one, or edit an existing file.
            let path = match pick(rng) {
                Some(path) if rng.chance(50) && snap.get(&path).is_some_and(Option::is_some) => {
                    path
                }
                _ => {
                    let mut path = dir(rng);
                    path.push(name(rng));
                    path
                }
            };
            let old = fs.read_all(&path);
            let data = format!("mid {tag}").into_bytes();
            out.written.push(data.clone());
            if fs.user_write(&path, &data) {
                if let Some(old) = old {
                    out.required.push((false, old));
                }
                out.required.push((true, data));
                out.notes.push(format!("mid write {path:?} {tag}"));
            }
        }
        50..=74 => {
            if let Some(from) = pick(rng) {
                let mut to = dir(rng);
                to.push(name(rng));
                if fs.user_rename(&from, &to) {
                    out.notes.push(format!("mid move {from:?} -> {to:?}"));
                }
            }
        }
        _ => {
            if let Some(path) = pick(rng) {
                let gone: Vec<Vec<u8>> = World::contents_below(fs, &path);
                if fs.user_delete(&path) {
                    out.required.extend(gone.into_iter().map(|c| (false, c)));
                    out.notes.push(format!("mid delete {path:?}"));
                }
            }
        }
    }
}

fn p(names: &[&str]) -> Vec<String> {
    names.iter().map(|s| (*s).to_owned()).collect()
}

const NAMES: [&str; 9] = [
    "a.txt",
    "b.txt",
    "A.TXT",
    "notes.md",
    "\u{e9}.txt",
    "e\u{301}.txt",
    "dir1",
    "Dir1",
    "sub",
];

impl World {
    fn new(seed: u64, devices: usize) -> World {
        let mut rng = SeededRandom::new(seed);
        let clock = ManualClock::at(1_795_651_200_000);
        let server = MemServer::new_shared();
        let settings = FolderSettings {
            hash_threads: 1,
            ..FolderSettings::default()
        };
        let mut list = Vec::new();
        for i in 0..devices {
            let id = DeviceId::from_bytes([i as u8 + 1; 16]);
            list.push(Device {
                name: format!("Dev{i}"),
                id,
                // Even devices behave like Windows and macOS, odd ones like Linux.
                fs: MemFs::new(i % 2 == 0),
                store: MemStore::new(),
                keychain: MemKeychain::default(),
                server: MemServer::connect(&server, id),
                account: None,
                folder: None,
                rng: SeededRandom::new(rng.next_u64()),
            });
        }
        let mut world = World {
            seed,
            rng,
            clock,
            server,
            devices: list,
            settings,
            required: BTreeSet::new(),
            written: BTreeSet::new(),
            counter: 0,
            log: Vec::new(),
            faults: false,
            catch: false,
            excluder: None,
            own_generated: BTreeSet::new(),
            kept_twice: RefCell::default(),
        };
        world.setup();
        world
    }

    fn setup(&mut self) {
        let now = self.clock.now_ms() as u64;
        let first = &mut self.devices[0];
        let mut account = Account::create(
            &mut first.server,
            &mut first.keychain,
            &mut first.store,
            &mut first.rng,
            now,
            InviteToken::from_bytes([9; 16]),
            ACCOUNT,
            first.id,
            &first.name,
            None,
        )
        .expect("create account");
        account
            .create_folder(
                &mut first.server,
                &mut first.store,
                FOLDER,
                "Docs",
                &mut first.rng,
            )
            .expect("create folder");
        let mut identities = Vec::new();
        for i in 1..self.devices.len() {
            let identity =
                DeviceIdentity::generate(&mut DynEntropy(&mut self.devices[i].rng)).expect("id");
            let device = LogDevice::of(&identity, &ACCOUNT, self.devices[i].id, false);
            let name = self.devices[i].name.clone();
            let first = &mut self.devices[0];
            account
                .add_device(
                    &mut first.server,
                    &mut first.store,
                    device,
                    &name,
                    now,
                    &mut first.rng,
                )
                .expect("add device");
            identities.push(identity);
        }
        self.devices[0].account = Some(account);
        for (i, identity) in identities.into_iter().enumerate() {
            let d = &mut self.devices[i + 1];
            let account = Account::join(
                &mut d.server,
                &mut d.keychain,
                &mut d.store,
                identity,
                ACCOUNT,
                d.id,
                &d.name.clone(),
                &[],
            )
            .expect("join");
            d.account = Some(account);
        }
        for d in &mut self.devices {
            let account = d.account.as_mut().expect("account");
            account
                .refresh(&mut d.server, &mut d.keychain, &mut d.store)
                .expect("refresh");
            let folder = FolderSync::new(account, FOLDER, "Docs");
            folder.write_marker(&d.fs).expect("marker");
            d.folder = Some(folder);
        }
    }

    fn note(&mut self, line: String) {
        self.log.push(line);
    }

    fn dump(&self) -> String {
        let mut out = format!(
            "server head {:?} seq {}
",
            self.server.borrow().head(&FOLDER),
            self.server.borrow().folder_sequence(&FOLDER)
        );
        for (i, d) in self.devices.iter().enumerate() {
            let f = d.folder.as_ref().expect("folder");
            let paths = |t: &hangar_drive_sync::tree::Tree| {
                let mut v: Vec<String> = t
                    .iter()
                    .map(|(id, n)| {
                        format!(
                            "{}{} {:?}",
                            t.path_string(id).unwrap_or_default(),
                            if n.is_dir() { "/" } else { "" },
                            &id.to_hex()[..4]
                        )
                    })
                    .collect();
                v.sort();
                v
            };
            out.push_str(&format!(
                "dev{i}: frontier {:?} in_sync {} state {:?}
 disk {:?}
 remote {:?}
 synced {:?}
 local {:?}
 cannot {:?} held {:?}
",
                f.view().frontier(),
                f.in_sync(),
                f.state(),
                d.fs.snapshot()
                    .into_iter()
                    .map(|(k, v)| match v {
                        Some(c) => format!("{k:?}={}", String::from_utf8_lossy(&c)),
                        None => format!("{k:?}/"),
                    })
                    .collect::<Vec<_>>(),
                paths(f.remote()),
                paths(f.synced()),
                paths(f.local()),
                f.meta().cannot_sync,
                f.meta().held,
            ));
        }
        out
    }

    fn fail(&self, what: &str) -> ! {
        eprintln!("{}", self.dump());
        let keep = if std::env::var("HANGAR_DRIVE_SIM_FULL_LOG").is_ok() {
            usize::MAX
        } else {
            40
        };
        let tail: Vec<&String> = self.log.iter().rev().take(keep).collect();
        panic!(
            "seed {}: {what}\nlast steps (newest first):\n{}",
            self.seed,
            tail.iter()
                .map(|s| s.as_str())
                .collect::<Vec<_>>()
                .join("\n")
        );
    }

    fn content(&mut self, device: usize) -> Vec<u8> {
        self.counter += 1;
        let c = format!("content {} from {device} seed {}", self.counter, self.seed).into_bytes();
        self.written.insert(c.clone());
        c
    }

    /// Contents below `path` on a device's disk.
    fn contents_below(fs: &MemFs, path: &[String]) -> Vec<Vec<u8>> {
        let key = |p: &[String]| -> Vec<String> {
            p.iter()
                .map(|n| hangar_drive_protocol::name::case_key(n))
                .collect()
        };
        let target = key(path);
        fs.snapshot()
            .into_iter()
            .filter(|(k, _)| key(k).starts_with(&target))
            .filter_map(|(_, v)| v)
            .collect()
    }

    fn random_path(&mut self, device: usize) -> Option<Vec<String>> {
        let mut snap = self.devices[device].fs.snapshot();
        // The excluder's person never touches its excluded directory, wherever the last scan
        // saw it or the person just moved it.
        if self.excluder == Some(device) {
            let excluded = self.excluded_paths();
            snap.retain(|k, _| !excluded.covers(k) && !generated(k));
        }
        if snap.is_empty() {
            return None;
        }
        let i = self.rng.below(snap.len() as u64) as usize;
        snap.keys().nth(i).cloned()
    }

    fn random_dir(&mut self, device: usize) -> Vec<String> {
        let excluded = self.excluded_paths();
        let dirs: Vec<Vec<String>> = self.devices[device]
            .fs
            .snapshot()
            .into_iter()
            .filter(|(_, v)| v.is_none())
            .map(|(k, _)| k)
            .filter(|k| k.len() < 3)
            .filter(|k| self.excluder != Some(device) || !(excluded.covers(k) || generated(k)))
            .collect();
        if dirs.is_empty() || self.rng.chance(40) {
            return Vec::new();
        }
        let i = self.rng.below(dirs.len() as u64) as usize;
        dirs[i].clone()
    }

    fn random_name(&mut self) -> String {
        NAMES[self.rng.below(NAMES.len() as u64) as usize].to_owned()
    }

    fn user_op(&mut self, device: usize) {
        let choice = self.rng.below(100);
        match choice {
            0..=34 => {
                // Write a new or existing file.
                let mut path = self.random_dir(device);
                path.push(self.random_name());
                let fs = &self.devices[device].fs;
                let old = fs.read_all(&path);
                let data = self.content(device);
                if self.devices[device].fs.user_write(&path, &data) {
                    if let Some(old) = old {
                        self.required.remove(&old);
                    }
                    self.required.insert(data);
                    let n = self.counter;
                    self.note(format!("dev{device} write {path:?} c{n}"));
                }
            }
            35..=54 => {
                // Edit an existing file.
                if let Some(path) = self.random_path(device) {
                    if let Some(old) = self.devices[device].fs.read_all(&path) {
                        let data = self.content(device);
                        if self.devices[device].fs.user_write(&path, &data) {
                            self.required.remove(&old);
                            self.required.insert(data);
                            let n = self.counter;
                            self.note(format!("dev{device} edit {path:?} c{n}"));
                        }
                    }
                }
            }
            55..=69 => {
                if let Some(from) = self.random_path(device) {
                    let mut to = self.random_dir(device);
                    to.push(self.random_name());
                    if self.devices[device].fs.user_rename(&from, &to) {
                        self.note(format!("dev{device} move {from:?} -> {to:?}"));
                    }
                }
            }
            70..=84 => {
                if let Some(path) = self.random_path(device) {
                    let gone = Self::contents_below(&self.devices[device].fs, &path);
                    if self.devices[device].fs.user_delete(&path) {
                        for c in gone {
                            self.required.remove(&c);
                        }
                        self.note(format!("dev{device} delete {path:?}"));
                    }
                }
            }
            _ => {
                let mut path = self.random_dir(device);
                path.push(self.random_name());
                if self.devices[device].fs.user_mkdir(&path) {
                    self.note(format!("dev{device} mkdir {path:?}"));
                }
            }
        }
    }

    fn sync(&mut self, device: usize) {
        let settings = self.settings.clone();
        let clock = self.clock.clone();
        let d = &mut self.devices[device];
        let (Some(account), Some(folder)) = (d.account.as_mut(), d.folder.as_mut()) else {
            return;
        };
        // The watcher: usually every change, sometimes an overflow that forces a full scan,
        // and now and then the hourly full scan.
        let events = d.fs.take_events();
        match d.rng.below(100) {
            0..=4 => folder.request_full_scan(),
            _ => folder.note_changes(events),
        }
        let refreshed = if self.faults || self.catch {
            std::panic::catch_unwind(AssertUnwindSafe(|| {
                account.refresh(&mut d.server, &mut d.keychain, &mut d.store)
            }))
        } else {
            Ok(account.refresh(&mut d.server, &mut d.keychain, &mut d.store))
        };
        let refreshed = match refreshed {
            Ok(refreshed) => refreshed,
            Err(payload) if payload.downcast_ref::<SimCrash>().is_none() => {
                std::panic::resume_unwind(payload)
            }
            Err(_) => {
                d.fs.set_call_hook(None);
                d.store.set_write_hook(None);
                self.note(format!("dev{device} crashed in the refresh"));
                self.restart(device);
                return;
            }
        };
        match refreshed {
            Ok(_) => {}
            Err(e) if e.is_offline() => return,
            Err(e) => {
                let msg = format!("dev{device} refresh failed: {e}");
                self.fail(&msg);
            }
        }
        let mid = if self.faults {
            let avoid = self.excluder == Some(device);
            Self::arm_faults(&mut self.rng, &d.fs, &d.store, device, self.seed, avoid)
        } else {
            None
        };
        let catch = self.faults || self.catch;
        let result = {
            let mut cx = Ctx {
                account,
                server: &mut d.server,
                keychain: &mut d.keychain,
                fs: &d.fs,
                store: &mut d.store,
                clock: &clock,
                entropy: &mut d.rng,
                settings: &settings,
            };
            if catch {
                std::panic::catch_unwind(AssertUnwindSafe(|| folder.round(&mut cx)))
            } else {
                Ok(folder.round(&mut cx))
            }
        };
        d.fs.set_call_hook(None);
        d.store.set_write_hook(None);
        if let Some(mid) = mid {
            let mid = std::mem::take(&mut *mid.lock().unwrap_or_else(|e| e.into_inner()));
            self.counter += mid.written.len() as u64;
            self.written.extend(mid.written);
            for (add, c) in mid.required {
                if add {
                    self.required.insert(c);
                } else {
                    self.required.remove(&c);
                }
            }
            for n in mid.notes {
                self.note(format!("dev{device} {n}"));
            }
        }
        let result = match result {
            Ok(result) => result,
            Err(payload) => {
                let Some(SimCrash(at)) = payload.downcast_ref::<SimCrash>() else {
                    std::panic::resume_unwind(payload);
                };
                self.note(format!("dev{device} crashed in the round at a {at} write"));
                self.restart(device);
                if std::env::var("HANGAR_DRIVE_SIM_TRACE").is_ok() {
                    let dump = self.dump();
                    self.note(dump);
                }
                return;
            }
        };
        match result {
            Ok(r) => {
                let line = format!(
                    "dev{device} round: pulled {} published {} applied {} failed {:?} offline {} copies {}",
                    r.pulled,
                    r.published,
                    r.applied,
                    r.failed,
                    r.offline,
                    r.copies.len()
                );
                self.note(line);
                if std::env::var("HANGAR_DRIVE_SIM_TRACE").is_ok() {
                    let dump = self.dump();
                    self.note(dump);
                }
            }
            Err(e) => {
                let msg = format!("dev{device} round failed: {e:?}");
                self.fail(&msg);
            }
        }
        if self.faults {
            self.check_no_duplicates_on(device);
        }
        self.answer_generated(device);
        if let Some(f) = self.devices[device].folder.as_ref() {
            if f.state() != FolderState::Active {
                let msg = format!("dev{device} folder stopped: {:?}", f.state());
                self.fail(&msg);
            }
        }
    }

    /// Arms this round's faults on a device: now and then a person's change at a random engine
    /// call, and now and then a crash at a random engine write to the disk or save to the
    /// index. Returns what the person did, filled in by the hook.
    fn arm_faults(
        rng: &mut SeededRandom,
        fs: &MemFs,
        store: &MemStore,
        device: usize,
        seed: u64,
        avoid_generated: bool,
    ) -> Option<Arc<Mutex<MidRound>>> {
        quiet_crashes();
        if rng.chance(35) {
            let log = Arc::new(Mutex::new(MidRound::default()));
            let at = 1 + rng.below(80);
            let mut hook_rng = SeededRandom::new(rng.next_u64());
            let crash_at = rng.chance(20).then(|| 1 + rng.below(8));
            let shared = Arc::clone(&log);
            let mut calls = 0u64;
            let mut writes = 0u64;
            let mut done = 0u64;
            fs.set_call_hook(Some(Box::new(move |fs: &MemFs, call: FsCall| {
                calls += 1;
                if call.mutates() {
                    writes += 1;
                    if crash_at == Some(writes) {
                        std::panic::panic_any(SimCrash("disk"));
                    }
                }
                if calls == at || (calls > at && done < 3 && hook_rng.chance(5)) {
                    done += 1;
                    let tag = format!("{:016x} dev{device} seed {seed}", hook_rng.next_u64());
                    let mut out = shared.lock().unwrap_or_else(|e| e.into_inner());
                    mid_round_op(fs, &mut hook_rng, &tag, avoid_generated, &mut out);
                }
            })));
            return Some(log);
        }
        if rng.chance(25) {
            let crash_at = 1 + rng.below(12);
            let mut writes = 0u64;
            fs.set_call_hook(Some(Box::new(move |_: &MemFs, call: FsCall| {
                if call.mutates() {
                    writes += 1;
                    if writes == crash_at {
                        std::panic::panic_any(SimCrash("disk"));
                    }
                }
            })));
        } else if rng.chance(20) {
            let crash_at = 1 + rng.below(6);
            let mut saves = 0u64;
            store.set_write_hook(Some(Box::new(move || {
                saves += 1;
                if saves == crash_at {
                    std::panic::panic_any(SimCrash("index"));
                }
            })));
        }
        None
    }

    fn restart(&mut self, device: usize) {
        let d = &mut self.devices[device];
        d.account = None;
        d.folder = None;
        let account = Account::load(&d.store, &d.keychain)
            .expect("load account")
            .expect("account stored");
        let folder = FolderSync::load(&account, FOLDER, &d.store)
            .expect("load folder")
            .unwrap_or_else(|| FolderSync::new(&account, FOLDER, "Docs"));
        // What the index holds mirrors the disk and the server, however the last run ended:
        // no disk holds one name twice, and the remote tree is a head's tree. A disk that tells
        // case apart (the odd devices) may hold names that share a comparison key. The synced
        // tree is a base per item, not a folder tree: an operation that failed leaves its item
        // there as it was (`apply`), so it is not checked.
        // An entry a crash left in the park keeps its row at its old place, where the next scan
        // puts it back (or next to it, when another item took the name meanwhile); the check
        // leaves parked entries out.
        let case_insensitive = device.is_multiple_of(2);
        let parked: Vec<hangar_drive_protocol::ids::ItemId> = {
            use hangar_drive_sync::ports::FileSystem;
            d.fs.list(&p(&[".hangar-drive", "park"]))
                .map(|entries| {
                    entries
                        .into_iter()
                        .filter_map(|e| e.name)
                        .filter_map(|n| hangar_drive_protocol::ids::ItemId::from_hex(&n).ok())
                        .collect()
                })
                .unwrap_or_default()
        };
        let mut local = folder.local().clone();
        for id in &parked {
            for member in local.subtree(id) {
                local.remove(&member);
            }
        }
        let twice = local.iter().find_map(|(id, n)| {
            local
                .children(&n.parent)
                .filter(|other| *other != id)
                .any(|other| local.get(other).is_some_and(|o| o.name == n.name))
                .then(|| format!("local: {:?} twice", n.name))
        });
        let invalid = twice.or_else(|| {
            [
                ("local", &local, case_insensitive),
                ("remote", folder.remote(), true),
            ]
            .into_iter()
            .filter(|(_, _, keyed)| *keyed)
            .find_map(|(which, tree, _)| tree.check().err().map(|e| format!("{which}: {e}")))
        });
        d.account = Some(account);
        d.folder = Some(folder);
        if let Some(invalid) = invalid {
            self.fail(&format!(
                "dev{device} restart: a stored tree is invalid, {invalid}"
            ));
        }
        self.note(format!("dev{device} restart"));
    }

    fn random_phase(&mut self, steps: usize) {
        for _ in 0..steps {
            let device = self.rng.below(self.devices.len() as u64) as usize;
            match self.rng.below(100) {
                0..=44 => self.user_op(device),
                45..=84 => self.sync(device),
                85..=89 => {
                    let mut s = self.server.borrow_mut();
                    s.online = !s.online;
                    let online = s.online;
                    drop(s);
                    self.note(format!("server online {online}"));
                }
                90..=92 => {
                    self.server.borrow_mut().lose_next_commit_reply = true;
                    self.note("server loses next commit reply".into());
                }
                93..=95 => self.restart(device),
                96 => {
                    let size = 1 + self.rng.below(3) as usize;
                    self.server.borrow_mut().page_size = size;
                }
                _ => {
                    let ms = self.rng.below(30_000) as i64;
                    self.clock.advance(ms);
                }
            }
        }
    }

    fn quiesce(&mut self) -> usize {
        {
            let mut s = self.server.borrow_mut();
            s.online = true;
            s.lose_next_commit_reply = false;
        }
        let n = self.devices.len();
        for round in 0..40 {
            self.clock.advance(20_000);
            for device in 0..n {
                self.sync(device);
            }
            if self.converged() {
                return round;
            }
        }
        self.fail("no convergence after 40 quiet rounds")
    }

    /// The quiet phase of a fault run: the faults stop, then the world quiesces as usual.
    fn quiesce_with_faults(&mut self) -> usize {
        self.faults = false;
        let rounds = self.quiesce();
        self.faults = true;
        rounds
    }

    /// The person's answer to the generated directories a round found: the excluder excludes
    /// them, every other device keeps syncing them.
    fn answer_generated(&mut self, device: usize) {
        let Some(excluder) = self.excluder else {
            return;
        };
        let now = self.clock.now_ms();
        let d = &mut self.devices[device];
        let Some(folder) = d.folder.as_mut() else {
            return;
        };
        let keys: Vec<String> = folder
            .exclusions()
            .open
            .iter()
            .map(|f| f.place.key())
            .collect();
        if keys.is_empty() {
            return;
        }
        let exclude = device == excluder;
        if let Err(e) = folder.answer_generated(&keys, exclude, now, &mut d.store) {
            self.fail(&format!("dev{device} answer failed: {e}"));
        }
        // What a directory the excluder excludes now holds is its own from here on: another
        // device's version of it never comes down again.
        if exclude {
            let paths = self.excluded_paths();
            let held: Vec<Vec<u8>> = self.devices[device]
                .fs
                .snapshot()
                .into_iter()
                .filter(|(k, _)| paths.covers(k))
                .filter_map(|(_, v)| v)
                .collect();
            self.own_generated.extend(held);
        }
        self.note(format!(
            "dev{device} answers {} generated, exclude {exclude}",
            keys.len()
        ));
    }

    fn converged(&self) -> bool {
        if let Some(excluder) = self.excluder {
            return self.converged_with_excluded(excluder);
        }
        let first = self.devices[0].fs.snapshot();
        let head_root = self.devices[0]
            .folder
            .as_ref()
            .and_then(|f| f.meta().remote_root);
        self.devices.iter().all(|d| {
            let f = d.folder.as_ref().expect("folder");
            f.in_sync() && d.fs.snapshot() == first && f.meta().remote_root == head_root
        })
    }

    /// The disks agree outside the generated directories, and the devices that exclude nothing
    /// agree in full.
    fn converged_with_excluded(&self, excluder: usize) -> bool {
        let excluded = self.excluded_paths();
        let first = self.devices[0].fs.snapshot();
        let outside = outside_excluded(first.clone(), &excluded, None);
        let head_root = self.devices[0]
            .folder
            .as_ref()
            .and_then(|f| f.meta().remote_root);
        self.devices.iter().enumerate().all(|(i, d)| {
            let f = d.folder.as_ref().expect("folder");
            let disk = d.fs.snapshot();
            let same = if i == excluder {
                outside_excluded(disk, &excluded, Some(&outside)) == outside
            } else {
                disk == first
            };
            f.in_sync() && same && f.meta().remote_root == head_root
        })
    }

    /// The excluder's excluded directories as paths, as its own trees place them; nothing
    /// without an excluder.
    fn excluded_paths(&self) -> ExcludedPaths {
        self.excluder
            .and_then(|i| self.devices[i].folder.as_ref())
            .map(|f| f.excluded().paths_in(f.local()))
            .unwrap_or_default()
    }

    /// Nothing another device wrote ever reaches the excluded directory on the excluder.
    fn check_excluded(&self) {
        let Some(excluder) = self.excluder else {
            return;
        };
        let excluded = self.excluded_paths();
        for (path, content) in self.devices[excluder].fs.snapshot() {
            let Some(content) = content else {
                continue;
            };
            if excluded.covers(&path) && !self.own_generated.contains(&content) {
                let rule = self.devices[excluder]
                    .folder
                    .as_ref()
                    .map(|f| format!("{:?}", f.exclusions()))
                    .unwrap_or_default();
                self.fail(&format!(
                    "dev{excluder} holds {:?} at {path:?} in its excluded directory ({rule})",
                    String::from_utf8_lossy(&content)
                ));
            }
        }
    }

    /// One project with a `node_modules` on every device; the last device excludes it.
    fn with_excluded_directory(&mut self) {
        let excluder = self.devices.len() - 1;
        let fs = &self.devices[0].fs;
        assert!(fs.user_mkdir(&p(&["web"])));
        let manifest = format!("manifest seed {}", self.seed);
        self.write(0, &["web", "package.json"], &manifest);
        assert!(self.devices[0].fs.user_mkdir(&p(&["web", "node_modules"])));
        assert!(self.devices[0]
            .fs
            .user_mkdir(&p(&["web", "node_modules", "pkg"])));
        let package = format!("package seed {}", self.seed);
        self.write(0, &["web", "node_modules", "pkg", "index.js"], &package);
        self.excluder = Some(excluder);
        // The disks agree outside the packages long before the excluder has them; it has to
        // get them and answer.
        let excluded = |w: &World| {
            w.devices[excluder]
                .folder
                .as_ref()
                .map_or(0, |f| f.exclusions().excluded.len())
        };
        for _ in 0..40 {
            if excluded(self) == 1 && self.converged() {
                break;
            }
            self.clock.advance(20_000);
            for device in 0..self.devices.len() {
                self.sync(device);
            }
        }
        if excluded(self) != 1 || !self.converged() {
            self.fail("the excluder did not exclude the project's packages");
        }
        // What the excluded directory holds now, and a file its own person adds.
        let paths = self.excluded_paths();
        self.own_generated = self.devices[excluder]
            .fs
            .snapshot()
            .into_iter()
            .filter(|(k, _)| paths.covers(k))
            .filter_map(|(_, v)| v)
            .collect();
        let own = self.content(excluder);
        assert!(self.devices[excluder]
            .fs
            .user_write(&p(&["web", "node_modules", "own.js"]), &own));
        self.own_generated.insert(own);
    }

    /// No content sits on two paths: every write is unique, so a second copy is one the engine
    /// made (a conflict copy of identical content, or a file restored next to itself).
    fn check_no_duplicates(&self) {
        for device in 0..self.devices.len() {
            self.check_no_duplicates_on(device);
        }
    }

    fn check_no_duplicates_on(&self, device: usize) {
        let mut snap = self.devices[device].fs.snapshot();
        // The excluder's excluded directory keeps its own copy of what another device moved
        // out of it, which then comes down at its new place: two copies by design.
        if self.excluder == Some(device) {
            let excluded = self.excluded_paths();
            snap.retain(|k, v| {
                !excluded.covers(k) && !v.as_ref().is_some_and(|c| self.own_generated.contains(c))
            });
        } else if self.excluder.is_some() {
            // A file the excluder's person changed while another device moved it into the
            // excluded directory stays at its place there as a copy, and the moved one may
            // carry the change as well: kept twice rather than lost, as for `.git` (ADR 0001).
            // The directory is named as this device places it: its person may have moved the
            // project since the excluder last heard of it (seed 458).
            let excluded = self.excluded_paths();
            let (inside, outside): (Vec<_>, Vec<_>) = snap
                .iter()
                .filter_map(|(k, v)| v.as_ref().map(|v| (k, v)))
                .partition(|(k, _)| excluded.covers(k) || generated(k));
            let outside: BTreeSet<&Vec<u8>> = outside.into_iter().map(|(_, v)| v).collect();
            // Once kept twice, the content stays so when the person moves the generated
            // directory to another name (seed 4424).
            self.kept_twice.borrow_mut().extend(
                inside
                    .into_iter()
                    .map(|(_, v)| v)
                    .filter(|v| outside.contains(v))
                    .cloned(),
            );
            snap.retain(|k, _| !excluded.covers(k) && !generated(k));
        }
        let kept_twice = self.kept_twice.borrow();
        // Twice, never a third time.
        let mut spare = kept_twice.clone();
        snap.retain(|_, v| !v.as_ref().is_some_and(|c| spare.remove(c)));
        let mut seen = std::collections::BTreeMap::new();
        for (path, c) in snap.iter().filter_map(|(k, v)| v.as_ref().map(|v| (k, v))) {
            if let Some(first) = seen.insert(c, path) {
                self.fail(&format!(
                    "duplicate on dev{device}: {first:?} and {path:?} both hold content {:?}",
                    String::from_utf8_lossy(c)
                ));
            }
        }
    }

    /// Writes a file as the person on `device` and records it for the invariants.
    fn write(&mut self, device: usize, path: &[&str], data: &str) {
        let path = p(path);
        let old = self.devices[device].fs.read_all(&path);
        assert!(
            self.devices[device].fs.user_write(&path, data.as_bytes()),
            "write {path:?}"
        );
        if let Some(old) = old {
            self.required.remove(&old);
        }
        self.written.insert(data.as_bytes().to_vec());
        self.required.insert(data.as_bytes().to_vec());
    }

    fn check(&self) {
        let snap = self.devices[0].fs.snapshot();
        let contents: BTreeSet<Vec<u8>> = snap.values().flatten().cloned().collect();
        for c in &self.required {
            if !contents.contains(c) {
                self.fail(&format!(
                    "data loss: {:?} is on no disk",
                    String::from_utf8_lossy(c)
                ));
            }
        }
        for c in &contents {
            if !self.written.contains(c) {
                self.fail(&format!("unknown content {:?}", String::from_utf8_lossy(c)));
            }
        }
        if self.faults {
            self.check_no_duplicates();
        }
        self.check_excluded();
        // The server holds the same tree.
        let head = self.server.borrow().head(&FOLDER);
        let frontier = self.devices[0]
            .folder
            .as_ref()
            .and_then(|f| f.view().frontier().map(|e| e.commit));
        if head != frontier {
            self.fail("the server head is not the devices' frontier");
        }
    }
}

/// Whether the environment asks for an intermediate commit after every object.
fn stages() -> bool {
    std::env::var("HANGAR_DRIVE_SIM_STAGES").is_ok()
}

/// The world of a seeded run, with an intermediate commit after every object on request.
fn seeded_world(seed: u64, devices: usize, stages: bool) -> World {
    let mut world = World::new(seed, devices);
    if stages {
        world.settings.stage_objects = 1;
        world.settings.stage_bytes = 1;
        world.settings.stage_interval_ms = 0;
    }
    world
}

fn run(seed: u64, stages: bool) {
    let mut rng = SeededRandom::new(seed ^ 0x5eed);
    let devices = 2 + rng.below(2) as usize;
    let steps = 40 + rng.below(80) as usize;
    let mut world = seeded_world(seed, devices, stages);
    world.random_phase(steps);
    world.quiesce();
    world.check();
    // A second burst after convergence, with restarts, must converge again.
    world.random_phase(steps / 2);
    world.quiesce();
    world.check();
}

fn run_with_faults(seed: u64, stages: bool) {
    let mut rng = SeededRandom::new(seed ^ 0xfa17);
    let devices = 2 + rng.below(2) as usize;
    let steps = 40 + rng.below(80) as usize;
    let mut world = seeded_world(seed, devices, stages);
    world.faults = true;
    world.random_phase(steps);
    world.quiesce_with_faults();
    world.check();
    world.random_phase(steps / 2);
    world.quiesce_with_faults();
    world.check();
}

fn run_with_excluded(seed: u64, faults: bool, stages: bool) {
    let mut rng = SeededRandom::new(seed ^ 0xe8c1);
    let devices = 2 + rng.below(2) as usize;
    let steps = 40 + rng.below(80) as usize;
    let mut world = seeded_world(seed, devices, stages);
    world.with_excluded_directory();
    world.faults = faults;
    for burst in [steps, steps / 2] {
        world.random_phase(burst);
        if faults {
            world.quiesce_with_faults();
        } else {
            world.quiesce();
        }
        world.check();
    }
}

fn seeds() -> Vec<u64> {
    if let Ok(one) = std::env::var("HANGAR_DRIVE_SIM_SEED") {
        if let Ok(seed) = one.parse() {
            return vec![seed];
        }
    }
    let count = std::env::var("HANGAR_DRIVE_SIM_SEEDS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(24u64);
    (1..=count).collect()
}

#[test]
fn seeded_simulation_converges_without_data_loss() {
    for seed in seeds() {
        run(seed, stages());
    }
}

#[test]
fn seeded_simulation_with_crashes_and_edits_during_rounds() {
    for seed in seeds() {
        run_with_faults(seed, stages());
    }
}

#[test]
fn seeded_simulation_with_an_excluded_directory() {
    for seed in seeds() {
        run_with_excluded(seed, false, stages());
    }
}

#[test]
fn seeded_simulation_with_an_excluded_directory_and_faults() {
    for seed in seeds() {
        run_with_excluded(seed, true, stages());
    }
}

/// The default settings never publish an intermediate commit in these small worlds. The seeds
/// found a change below a renamed directory that was missed (462), conflict copies made twice
/// (3771, 3892), files lost with a renamed project (2377) and after a crash (3522), a file that
/// never got the name a left-over directory held (2135) or the person held for a moment (3106),
/// and a file moved into a directory that left for an excluded one, kept twice (1538).
#[test]
fn seeded_simulation_with_an_intermediate_commit_after_every_object() {
    for seed in [462, 1538, 2135, 2377, 3106, 3522, 3771, 3892] {
        run(seed, true);
        run_with_faults(seed, true);
        run_with_excluded(seed, false, true);
        run_with_excluded(seed, true, true);
    }
}

/// Seeds beyond the range every run covers. They found files brought back next to themselves
/// after a commit with a lost reply (2156, 3693), an excluded place that lost its project
/// (3680), and a copy kept twice by design that the person moved on (4424).
#[test]
fn seeded_simulation_with_an_excluded_directory_and_faults_on_found_seeds() {
    for seed in [2156, 3680, 3693, 4424] {
        run_with_excluded(seed, true, false);
    }
}

#[test]
fn two_devices_edit_the_same_file_and_both_versions_survive() {
    let mut w = World::new(1000, 2);
    assert!(w.devices[0].fs.user_write(&p(&["plan.txt"]), b"base"));
    w.written.insert(b"base".to_vec());
    w.sync(0);
    w.sync(1);
    assert_eq!(
        w.devices[1].fs.read_all(&p(&["plan.txt"])).unwrap(),
        b"base"
    );
    w.devices[0].fs.user_write(&p(&["plan.txt"]), b"from zero");
    w.devices[1].fs.user_write(&p(&["plan.txt"]), b"from one");
    w.written.insert(b"from zero".to_vec());
    w.written.insert(b"from one".to_vec());
    w.required.insert(b"from zero".to_vec());
    w.required.insert(b"from one".to_vec());
    w.sync(0);
    w.sync(1);
    w.quiesce();
    w.check();
    let snap = w.devices[0].fs.snapshot();
    // The version that reached the server first keeps the name.
    assert_eq!(
        snap.get(&p(&["plan.txt"])).unwrap().as_deref(),
        Some(&b"from zero"[..])
    );
    assert!(snap
        .keys()
        .any(|k| k[0] == "plan (conflict Dev1 2026-11-26).txt"));
}

#[test]
fn a_deleted_root_marker_stops_the_folder_instead_of_deleting() {
    let mut w = World::new(1001, 2);
    w.devices[0].fs.user_write(&p(&["keep.txt"]), b"k");
    w.sync(0);
    w.sync(1);
    // The person deletes the reserved directory (and so the marker) on device 1, then all files.
    w.devices[1].fs.user_delete(&p(&[".hangar-drive"]));
    w.devices[1].fs.user_delete(&p(&["keep.txt"]));
    let d = &mut w.devices[1];
    let settings = w.settings.clone();
    let clock = w.clock.clone();
    let mut cx = Ctx {
        account: d.account.as_mut().unwrap(),
        server: &mut d.server,
        keychain: &mut d.keychain,
        fs: &d.fs,
        store: &mut d.store,
        clock: &clock,
        entropy: &mut d.rng,
        settings: &settings,
    };
    d.folder.as_mut().unwrap().round(&mut cx).unwrap();
    assert!(matches!(
        d.folder.as_ref().unwrap().state(),
        FolderState::Stopped(_)
    ));
    // Nothing was deleted on the server.
    w.sync(0);
    assert_eq!(w.devices[0].fs.read_all(&p(&["keep.txt"])).unwrap(), b"k");
}

#[test]
fn many_deletes_are_held_until_the_person_decides() {
    let mut w = World::new(1002, 2);
    for i in 0..120 {
        w.devices[0]
            .fs
            .user_write(&p(&[&format!("f{i}.txt")]), format!("{i}").as_bytes());
    }
    w.sync(0);
    w.sync(1);
    for i in 0..120 {
        w.devices[1].fs.user_delete(&p(&[&format!("f{i}.txt")]));
    }
    w.sync(1);
    w.clock.advance(60_000);
    w.sync(1);
    w.sync(0);
    assert!(
        w.devices[0].fs.read_all(&p(&["f5.txt"])).is_some(),
        "held, not propagated"
    );
    let d = &mut w.devices[1];
    let held = d.folder.as_ref().unwrap().meta().held.len();
    assert_eq!(held, 120);
    // "Restore": the files come back on device 1.
    d.folder
        .as_mut()
        .unwrap()
        .resolve_held(true, &mut d.store)
        .unwrap();
    w.sync(1);
    assert!(w.devices[1].fs.read_all(&p(&["f5.txt"])).is_some());
}

#[test]
fn the_server_rewound_to_an_older_state_is_detected_and_reanchored() {
    let mut w = World::new(1003, 2);
    w.devices[0].fs.user_write(&p(&["x.txt"]), b"one");
    w.sync(0);
    let old = w.server.borrow().folder_sequence(&FOLDER);
    w.devices[0].fs.user_write(&p(&["y.txt"]), b"two");
    w.sync(0);
    w.sync(1);
    // The operator restores an old backup of the server.
    w.server.borrow_mut().rewind_folder(&FOLDER, old);
    let d = &mut w.devices[1];
    let settings = w.settings.clone();
    let clock = w.clock.clone();
    {
        let mut cx = Ctx {
            account: d.account.as_mut().unwrap(),
            server: &mut d.server,
            keychain: &mut d.keychain,
            fs: &d.fs,
            store: &mut d.store,
            clock: &clock,
            entropy: &mut d.rng,
            settings: &settings,
        };
        d.folder.as_mut().unwrap().round(&mut cx).unwrap();
        assert!(matches!(
            d.folder.as_ref().unwrap().state(),
            FolderState::Stopped(hangar_drive_sync::folder::StopReason::OlderState)
        ));
        // The person confirms the re-anchor.
        d.folder.as_mut().unwrap().reanchor(&mut cx).unwrap();
    }
    w.sync(1);
    assert_eq!(w.devices[1].fs.read_all(&p(&["y.txt"])).unwrap(), b"two");
    // The re-anchor commit carries y.txt again; device 0 sees an older state too and
    // re-anchors after its own confirmation.
    let d0 = &mut w.devices[0];
    let mut cx = Ctx {
        account: d0.account.as_mut().unwrap(),
        server: &mut d0.server,
        keychain: &mut d0.keychain,
        fs: &d0.fs,
        store: &mut d0.store,
        clock: &clock,
        entropy: &mut d0.rng,
        settings: &settings,
    };
    d0.folder.as_mut().unwrap().round(&mut cx).unwrap();
    if matches!(d0.folder.as_ref().unwrap().state(), FolderState::Stopped(_)) {
        d0.folder.as_mut().unwrap().reanchor(&mut cx).unwrap();
    }
    w.quiesce();
    assert_eq!(w.devices[0].fs.read_all(&p(&["y.txt"])).unwrap(), b"two");
    assert_eq!(w.devices[1].fs.read_all(&p(&["x.txt"])).unwrap(), b"one");
}

#[test]
fn restore_of_an_old_version_is_a_commit() {
    let mut w = World::new(1004, 2);
    w.devices[0].fs.user_write(&p(&["r.txt"]), b"v1");
    w.sync(0);
    let first = w.devices[0]
        .folder
        .as_ref()
        .unwrap()
        .view()
        .frontier()
        .unwrap()
        .commit;
    w.devices[0].fs.user_write(&p(&["r.txt"]), b"v2");
    w.sync(0);
    w.sync(1);
    assert_eq!(w.devices[1].fs.read_all(&p(&["r.txt"])).unwrap(), b"v2");
    let d = &mut w.devices[0];
    let settings = w.settings.clone();
    let clock = w.clock.clone();
    {
        let mut cx = Ctx {
            account: d.account.as_mut().unwrap(),
            server: &mut d.server,
            keychain: &mut d.keychain,
            fs: &d.fs,
            store: &mut d.store,
            clock: &clock,
            entropy: &mut d.rng,
            settings: &settings,
        };
        d.folder
            .as_mut()
            .unwrap()
            .restore_folder(&mut cx, &first)
            .unwrap();
    }
    w.quiesce();
    assert_eq!(w.devices[1].fs.read_all(&p(&["r.txt"])).unwrap(), b"v1");
    assert_eq!(w.devices[0].fs.read_all(&p(&["r.txt"])).unwrap(), b"v1");
}

#[test]
fn a_join_of_a_non_empty_folder_deletes_nothing() {
    let mut w = World::new(1005, 2);
    w.devices[0].fs.user_write(&p(&["same.txt"]), b"same");
    w.devices[0].fs.user_write(&p(&["differs.txt"]), b"server");
    w.sync(0);
    // Device 1 already holds files at its place before its first round.
    w.devices[1].fs.user_write(&p(&["same.txt"]), b"same");
    w.devices[1].fs.user_write(&p(&["differs.txt"]), b"local");
    w.devices[1].fs.user_write(&p(&["only-local.txt"]), b"mine");
    for c in [&b"same"[..], b"server", b"local", b"mine"] {
        w.written.insert(c.to_vec());
        w.required.insert(c.to_vec());
    }
    w.quiesce();
    w.check();
    let snap = w.devices[0].fs.snapshot();
    assert_eq!(snap.len(), 4, "{snap:?}");
}

#[test]
fn locked_files_are_retried_and_do_not_block_others() {
    let mut w = World::new(1006, 2);
    w.devices[0].fs.user_write(&p(&["locked.txt"]), b"one");
    w.devices[0].fs.user_write(&p(&["free.txt"]), b"two");
    w.sync(0);
    w.sync(1);
    w.devices[0].fs.user_write(&p(&["locked.txt"]), b"three");
    w.devices[0].fs.user_write(&p(&["free.txt"]), b"four");
    w.sync(0);
    w.devices[1].fs.set_locked(&p(&["locked.txt"]), true);
    w.sync(1);
    assert_eq!(
        w.devices[1].fs.read_all(&p(&["free.txt"])).unwrap(),
        b"four"
    );
    w.devices[1].fs.set_locked(&p(&["locked.txt"]), false);
    w.clock.advance(120_000);
    w.sync(1);
    w.sync(1);
    assert_eq!(
        w.devices[1].fs.read_all(&p(&["locked.txt"])).unwrap(),
        b"three"
    );
}

#[test]
fn a_lost_commit_reply_does_not_duplicate_or_lose_the_change() {
    let mut w = World::new(1007, 2);
    w.server.borrow_mut().lose_next_commit_reply = true;
    w.devices[0].fs.user_write(&p(&["once.txt"]), b"x");
    w.written.insert(b"x".to_vec());
    w.required.insert(b"x".to_vec());
    w.sync(0);
    w.sync(0);
    w.quiesce();
    w.check();
    assert_eq!(w.devices[1].fs.snapshot().len(), 1);
}

#[test]
fn the_server_rejects_nothing_a_device_sends() {
    // Every commit of the engine passes the server's checks from the crypto crate.
    let mut w = World::new(1008, 3);
    w.random_phase(60);
    w.quiesce();
    w.check();
    assert!(w.server.borrow().account_state().is_some());
    let feed = w.devices[0].server.clone().feed(0).unwrap();
    assert!(!feed.entries.is_empty());
}

#[test]
fn incoming_entries_with_ignored_names_are_never_written() {
    use hangar_drive_protocol::ids::ItemId;
    use hangar_drive_sync::tree::{Node, NodeKind, ROOT};
    let mut w = World::new(1010, 2);
    w.devices[0].fs.user_write(&p(&["r.txt"]), b"content");
    w.sync(0);
    w.sync(1);
    let marker_before = w.devices[1]
        .fs
        .read_all(&hangar_drive_sync::folder::marker_path())
        .unwrap();
    // Another device (or a server replaying a crafted commit) presents a tree with the
    // reserved directory at the root and an ignored file name (security review L5).
    let d = &mut w.devices[0];
    let mut tree = d.folder.as_ref().unwrap().remote().clone();
    let file = tree
        .iter()
        .find(|(_, n)| n.name == "r.txt")
        .map(|(_, n)| n.clone())
        .unwrap();
    let NodeKind::File(version) = file.kind else {
        panic!("a file");
    };
    let reserved = ItemId::from_bytes([0x71; 16]);
    tree.insert(
        reserved,
        Node {
            parent: ROOT,
            name: ".hangar-drive".into(),
            kind: NodeKind::Directory,
            conflict_of: None,
        },
    );
    tree.insert(
        ItemId::from_bytes([0x72; 16]),
        Node {
            parent: reserved,
            name: "marker".into(),
            kind: NodeKind::File(version),
            conflict_of: None,
        },
    );
    tree.insert(
        ItemId::from_bytes([0x73; 16]),
        Node {
            parent: ROOT,
            name: "desktop.ini".into(),
            kind: NodeKind::File(version),
            conflict_of: None,
        },
    );
    let settings = w.settings.clone();
    let clock = w.clock.clone();
    {
        let mut cx = Ctx {
            account: d.account.as_mut().unwrap(),
            server: &mut d.server,
            keychain: &mut d.keychain,
            fs: &d.fs,
            store: &mut d.store,
            clock: &clock,
            entropy: &mut d.rng,
            settings: &settings,
        };
        d.folder
            .as_mut()
            .unwrap()
            .publish_tree(&mut cx, tree)
            .unwrap();
    }
    w.sync(1);
    w.sync(1);
    let b = &w.devices[1];
    assert_eq!(
        b.fs.read_all(&hangar_drive_sync::folder::marker_path())
            .unwrap(),
        marker_before,
        "the root marker is untouched"
    );
    assert!(b.fs.read_all(&p(&["desktop.ini"])).is_none());
    let cannot = &b.folder.as_ref().unwrap().meta().cannot_sync;
    assert!(cannot.contains_key(&reserved));
    assert!(cannot.contains_key(&ItemId::from_bytes([0x73; 16])));
    assert_eq!(b.fs.read_all(&p(&["r.txt"])).unwrap(), b"content");
}

#[test]
fn a_publish_too_large_for_one_commit_goes_out_as_whole_intermediate_trees() {
    let mut w = World::new(1011, 2);
    // A small limit per commit stands in for MAX_REFERENCE_DELTA_IDS (open point B).
    w.settings.max_delta_ids = 12;
    w.devices[0].fs.user_write(&p(&["base.txt"]), b"base");
    w.written.insert(b"base".to_vec());
    w.sync(0);
    w.sync(1);
    let before = w.server.borrow().folder_sequence(&FOLDER);
    for i in 0..20 {
        let name = format!("f{i:02}.txt");
        let data = format!("content {i}").into_bytes();
        assert!(w.devices[0].fs.user_mkdir(&p(&["new"])) || i > 0);
        assert!(w.devices[0].fs.user_write(&p(&["new", &name]), &data));
        w.written.insert(data.clone());
        w.required.insert(data);
    }
    w.sync(0);
    let after = w.server.borrow().folder_sequence(&FOLDER);
    assert!(after - before > 1, "several commits: {before} to {after}");
    // Every head on the way is a whole tree: it decodes, holds no item without its parents
    // and only files whose content is on the server, and the files only grow.
    let d = &mut w.devices[1];
    let settings = w.settings.clone();
    let clock = w.clock.clone();
    let mut cx = Ctx {
        account: d.account.as_mut().unwrap(),
        server: &mut d.server,
        keychain: &mut d.keychain,
        fs: &d.fs,
        store: &mut d.store,
        clock: &clock,
        entropy: &mut d.rng,
        settings: &settings,
    };
    let folder = d.folder.as_mut().unwrap();
    folder.round(&mut cx).unwrap();
    let heads: Vec<_> = folder
        .meta()
        .timeline
        .iter()
        .filter(|t| !t.side && t.sequence > before)
        .map(|t| t.commit)
        .collect();
    assert!(heads.len() > 1);
    let mut files = 0;
    for head in heads {
        let tree = folder.tree_at(&mut cx, &head).unwrap();
        tree.check().unwrap();
        let count = tree.count_files();
        assert!(count >= files, "a stage never drops a file");
        files = count;
    }
    assert_eq!(files, 21);
    w.quiesce();
    w.check();
}

#[test]
fn intermediate_trees_count_the_directories_they_change_above_new_files() {
    // New files in many directories the server already has: every directory node above each
    // of them changes as well, so a stage must count those nodes against the commit limit, not
    // only the new directories.
    let mut w = World::new(1012, 2);
    w.settings.max_delta_ids = 12;
    for i in 0..8 {
        let top = format!("a{i}");
        assert!(w.devices[0].fs.user_mkdir(&p(&[&top])));
        assert!(w.devices[0].fs.user_mkdir(&p(&[&top, "x"])));
        assert!(w.devices[0].fs.user_mkdir(&p(&[&top, "x", "y"])));
        let data = format!("base {i}").into_bytes();
        assert!(w.devices[0]
            .fs
            .user_write(&p(&[&top, "x", "y", "base.txt"]), &data));
        w.written.insert(data.clone());
        w.required.insert(data);
        // Each directory chain in its own commit, so the setup itself fits the limit.
        w.sync(0);
    }
    w.sync(1);
    for i in 0..8 {
        let top = format!("a{i}");
        let data = format!("new {i}").into_bytes();
        assert!(w.devices[0]
            .fs
            .user_write(&p(&[&top, "x", "y", "new.txt"]), &data));
        w.written.insert(data.clone());
        w.required.insert(data);
    }
    w.sync(0);
    w.quiesce();
    w.check();
    // Changed files count as well: new content in every existing file at once.
    w.required.clear();
    for i in 0..8 {
        let top = format!("a{i}");
        for name in ["base.txt", "new.txt"] {
            let data = format!("changed {i} {name}").into_bytes();
            assert!(w.devices[0]
                .fs
                .user_write(&p(&[&top, "x", "y", name]), &data));
            w.written.insert(data.clone());
            w.required.insert(data);
        }
    }
    w.sync(0);
    w.quiesce();
    w.check();
}

/// Where a crash hits in [`a_crash_at_any_point_of_a_round_loses_and_duplicates_nothing`].
#[derive(Debug, Clone, Copy)]
enum CrashPoint {
    /// Before the n-th write of the engine to the disk.
    Disk(u64),
    /// Before the n-th save to the local index.
    Index(u64),
}

/// One run of the crash scenario: both devices share a folder, device 1 publishes edits, a
/// rename, a delete and a new file, device 0 has its own edits (one on the renamed file and a
/// new file under the same name), and device 0's round dies at `point`. Returns whether the
/// crash happened.
fn crash_scenario(seed: u64, point: CrashPoint) -> bool {
    quiet_crashes();
    let mut w = World::new(seed, 2);
    w.devices[0].fs.user_mkdir(&p(&["dir"]));
    w.write(0, &["a.txt"], "a base");
    w.write(0, &["b.txt"], "b base");
    w.write(0, &["dir", "c.txt"], "c base");
    w.write(0, &["keep.txt"], "keep base");
    w.sync(0);
    w.sync(1);
    // Device 1: edit, rename, delete, add.
    w.write(1, &["a.txt"], "a from 1");
    assert!(w.devices[1].fs.user_rename(&p(&["b.txt"]), &p(&["b2.txt"])));
    let gone = w.devices[1].fs.read_all(&p(&["dir", "c.txt"]));
    assert!(w.devices[1].fs.user_delete(&p(&["dir", "c.txt"])));
    if let Some(gone) = gone {
        w.required.remove(&gone);
    }
    w.write(1, &["new.txt"], "new from 1");
    w.sync(1);
    // Device 0: its own changes, unpublished.
    w.write(0, &["b.txt"], "b from 0");
    w.write(0, &["new.txt"], "new from 0");
    w.write(0, &["mine.txt"], "mine from 0");
    // Device 0's round dies at the point.
    {
        let d = &w.devices[0];
        match point {
            CrashPoint::Disk(n) => {
                let mut writes = 0u64;
                d.fs.set_call_hook(Some(Box::new(move |_: &MemFs, call: FsCall| {
                    if call.mutates() {
                        writes += 1;
                        if writes == n {
                            std::panic::panic_any(SimCrash("disk"));
                        }
                    }
                })));
            }
            CrashPoint::Index(n) => {
                let mut saves = 0u64;
                d.store.set_write_hook(Some(Box::new(move || {
                    saves += 1;
                    if saves == n {
                        std::panic::panic_any(SimCrash("index"));
                    }
                })));
            }
        }
    }
    w.catch = true;
    let before = w.log.len();
    w.sync(0);
    w.catch = false;
    let did_crash = w.log[before..].iter().any(|l| l.contains("crashed"));
    w.quiesce();
    w.check();
    w.check_no_duplicates();
    // Both sides' changes are there: device 1's rename carries device 0's edit.
    let snap = w.devices[0].fs.snapshot();
    assert_eq!(
        snap.get(&p(&["b2.txt"])).cloned().flatten().as_deref(),
        Some(&b"b from 0"[..]),
        "seed {seed} {point:?}: {snap:?}"
    );
    assert_eq!(
        snap.get(&p(&["a.txt"])).cloned().flatten().as_deref(),
        Some(&b"a from 1"[..]),
        "seed {seed} {point:?}: {snap:?}"
    );
    assert!(
        !snap.contains_key(&p(&["dir", "c.txt"])),
        "{point:?}: {snap:?}"
    );
    did_crash
}

#[test]
fn a_crash_at_any_point_of_a_round_loses_and_duplicates_nothing() {
    for make in [CrashPoint::Disk as fn(u64) -> CrashPoint, CrashPoint::Index] {
        let mut n = 1;
        while crash_scenario(2000, make(n)) {
            n += 1;
            assert!(n < 200, "the round never ends without a crash");
        }
        // The scenario reaches several points of each kind, or it tests nothing.
        assert!(n > 4, "{:?}: only {} crash points", make(n), n - 1);
    }
}

/// A lost reply to a commit that made a conflict copy: the commit is the head, so the next
/// round must take its own merge as done, not merge the local version once more into a second
/// copy of the same content (found by the fault run, seed 4).
fn lost_reply_after_a_conflict(restart: bool) {
    let mut w = World::new(1013, 2);
    w.write(0, &["x.txt"], "base");
    w.sync(0);
    w.sync(1);
    w.write(0, &["x.txt"], "from 0");
    w.sync(0);
    w.write(1, &["x.txt"], "from 1");
    w.server.borrow_mut().lose_next_commit_reply = true;
    w.sync(1);
    assert_eq!(
        w.server.borrow().folder_sequence(&FOLDER),
        3,
        "the merge reached the server"
    );
    if restart {
        w.restart(1);
    }
    w.quiesce();
    w.check();
    w.check_no_duplicates();
    let snap = w.devices[1].fs.snapshot();
    assert_eq!(snap.len(), 2, "{snap:?}");
}

#[test]
fn a_lost_reply_to_a_merge_with_a_conflict_copy_makes_no_second_copy() {
    lost_reply_after_a_conflict(false);
}

#[test]
fn a_lost_reply_to_a_merge_with_a_conflict_copy_makes_no_second_copy_after_a_restart() {
    lost_reply_after_a_conflict(true);
}

/// What the person does on device 0 right after the crash in [`crash_in_apply_then`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AfterCrash {
    /// Moves the three files into a new directory.
    Move,
    /// Writes new content into each of them.
    Edit,
}

/// Device 1 changes three files (or adds them, with `new_files`); device 0's apply dies at its
/// `n`-th write to the disk, and after the restart the person on device 0 acts on what the disk
/// holds before the next round. Returns whether the crash happened.
fn crash_in_apply_then(n: u64, new_files: bool, after: AfterCrash) -> bool {
    quiet_crashes();
    let mut w = World::new(1014, 2);
    let names = ["a.txt", "b.txt", "c.txt"];
    if !new_files {
        for name in names {
            w.write(0, &[name], &format!("{name} base"));
        }
    }
    w.write(0, &["other.txt"], "other");
    w.sync(0);
    w.sync(1);
    for name in names {
        w.write(1, &[name], &format!("{name} from 1"));
    }
    w.sync(1);
    let mut writes = 0u64;
    w.devices[0]
        .fs
        .set_call_hook(Some(Box::new(move |_: &MemFs, call: FsCall| {
            if call.mutates() {
                writes += 1;
                if writes == n {
                    std::panic::panic_any(SimCrash("disk"));
                }
            }
        })));
    w.catch = true;
    let before = w.log.len();
    w.sync(0);
    w.catch = false;
    let crashed = w.log[before..].iter().any(|l| l.contains("crashed"));
    // The person acts on what is on the disk now: only the files that came in.
    let present: Vec<&str> = names
        .into_iter()
        .filter(|name| {
            w.devices[0].fs.read_all(&p(&[name])) == Some(format!("{name} from 1").into_bytes())
        })
        .collect();
    match after {
        AfterCrash::Move => {
            assert!(w.devices[0].fs.user_mkdir(&p(&["moved"])));
            for name in &present {
                assert!(w.devices[0]
                    .fs
                    .user_rename(&p(&[name]), &p(&["moved", name])));
            }
        }
        AfterCrash::Edit => {
            for name in &present {
                w.write(0, &[name], &format!("{name} edited on 0"));
            }
        }
    }
    w.quiesce();
    w.check();
    w.check_no_duplicates();
    let snap = w.devices[1].fs.snapshot();
    let ctx = format!("n {n} new {new_files} {after:?} present {present:?}: {snap:?}");
    for name in names {
        let moved = after == AfterCrash::Move && present.contains(&name);
        let edited = after == AfterCrash::Edit && present.contains(&name);
        let (at, content) = match (moved, edited) {
            (true, _) => (p(&["moved", name]), format!("{name} from 1")),
            (_, true) => (p(&[name]), format!("{name} edited on 0")),
            _ => (p(&[name]), format!("{name} from 1")),
        };
        assert_eq!(
            snap.get(&at).cloned().flatten(),
            Some(content.into_bytes()),
            "{ctx}"
        );
        if moved {
            assert!(!snap.contains_key(&p(&[name])), "{ctx}");
        }
    }
    // A move or an edit of a file that came in is no conflict.
    assert_eq!(
        snap.len(),
        4 + usize::from(after == AfterCrash::Move),
        "{ctx}"
    );
    crashed
}

#[test]
fn a_crash_after_a_download_landed_keeps_the_file_known() {
    for new_files in [false, true] {
        for after in [AfterCrash::Move, AfterCrash::Edit] {
            let mut n = 1;
            while crash_in_apply_then(n, new_files, after) {
                n += 1;
                assert!(n < 50, "the apply never ends without a crash");
            }
            assert!(n > 3, "only {} crash points", n - 1);
        }
    }
}

/// The person creates a file under the name of a file that is coming in, while the engine
/// downloads it: the write meets the new file (`Exists`). That is a change on the disk, not a
/// name this device cannot hold: both versions reach every device, and nothing stays in the
/// "cannot sync" list (found by the fault run, seed 38).
#[test]
fn a_file_the_person_creates_under_an_incoming_name_during_the_download_is_kept() {
    let mut w = World::new(1015, 2);
    w.write(0, &["other.txt"], "other");
    w.sync(0);
    w.sync(1);
    w.write(1, &["x.txt"], "x from 1");
    w.sync(1);
    let mine = b"x made on 0".to_vec();
    w.written.insert(mine.clone());
    w.required.insert(mine.clone());
    let mut armed = true;
    w.devices[0]
        .fs
        .set_call_hook(Some(Box::new(move |fs: &MemFs, call: FsCall| {
            if armed && call == FsCall::Write {
                armed = false;
                assert!(fs.user_write(&p(&["x.txt"]), &mine));
            }
        })));
    w.sync(0);
    w.devices[0].fs.set_call_hook(None);
    w.quiesce();
    w.check();
    w.check_no_duplicates();
    for d in &w.devices {
        let f = d.folder.as_ref().expect("folder");
        assert!(f.cannot_sync().is_empty(), "{:?}", f.cannot_sync());
        let contents: BTreeSet<Vec<u8>> = d.fs.snapshot().into_values().flatten().collect();
        assert!(contents.contains(&b"x from 1"[..]), "{:?}", d.fs.snapshot());
        assert!(
            contents.contains(&b"x made on 0"[..]),
            "{:?}",
            d.fs.snapshot()
        );
    }
}

/// The person moves a file while the scan reads the folder, so this scan sees it at neither
/// place and takes it as deleted (the delete waits for its delay). The next scan finds it at
/// its new place under its file ID: that is the same item moved, not a delete plus a new file
/// that every other device would download again and hold twice until the delete went out
/// (found by the fault run, seed 58).
///
/// Moves `d/f.txt` to `g.txt` (`outward`) or `g.txt` to `d/f.txt` right before the
/// `at_list`-th listing of a round. The scan may then see the file at neither place or at both;
/// either way the next scans find it as the item moved. Returns whether the move happened (the
/// round lists fewer directories than `at_list` otherwise).
fn move_during_the_scan(at_list: u64, outward: bool) -> bool {
    let mut w = World::new(1016, 2);
    let (from, to): (&[&str], &[&str]) = if outward {
        (&["d", "f.txt"], &["g.txt"])
    } else {
        (&["g.txt"], &["d", "f.txt"])
    };
    assert!(w.devices[0].fs.user_mkdir(&p(&["d"])));
    w.write(0, from, "f content");
    w.write(0, &["keep.txt"], "keep");
    w.sync(0);
    w.sync(1);
    let id_of = |w: &World, device: usize, path: &[&str]| {
        let f = w.devices[device].folder.as_ref().expect("folder");
        f.remote().lookup(&p(path))
    };
    let original = id_of(&w, 1, from).expect("synced");
    let (from, to) = (p(from), p(to));
    let target = to.clone();
    // The move lands right before the `at_list`-th listing of the round.
    let mut lists = 0u64;
    let moved = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = Arc::clone(&moved);
    w.devices[0]
        .fs
        .set_call_hook(Some(Box::new(move |fs: &MemFs, call: FsCall| {
            if call == FsCall::List {
                lists += 1;
                if lists == at_list {
                    assert!(fs.user_rename(&from, &to));
                    flag.store(true, std::sync::atomic::Ordering::SeqCst);
                }
            }
        })));
    w.devices[0]
        .folder
        .as_mut()
        .expect("folder")
        .request_full_scan();
    w.sync(0);
    w.devices[0].fs.set_call_hook(None);
    if !moved.load(std::sync::atomic::Ordering::SeqCst) {
        return false;
    }
    for _ in 0..6 {
        w.clock.advance(20_000);
        w.sync(0);
        w.sync(1);
        w.check_no_duplicates_on(1);
    }
    w.quiesce();
    w.check();
    w.check_no_duplicates();
    let target: Vec<&str> = target.iter().map(String::as_str).collect();
    assert_eq!(
        id_of(&w, 1, &target),
        Some(original),
        "listing {at_list}: the move kept the item: {:?}",
        w.devices[1].fs.snapshot()
    );
    true
}

#[test]
fn a_move_during_the_scan_stays_a_move() {
    for outward in [true, false] {
        let mut at_list = 1;
        while move_during_the_scan(at_list, outward) {
            at_list += 1;
            assert!(at_list < 50, "the round never ends its listings");
        }
        // The root and `d` are listed, so the move lands before, between and after them.
        assert!(at_list > 3, "only {} listings", at_list - 1);
    }
}

/// The clock goes back a day right after the scan saw a delete (a wrong time corrected, a
/// dead clock battery): the delete still goes out after its delay from then, not only once the
/// clock has caught up a day later.
#[test]
fn a_clock_set_back_does_not_hold_a_local_delete_until_it_catches_up() {
    let mut w = World::new(1017, 2);
    w.write(0, &["gone.txt"], "gone");
    w.write(0, &["keep.txt"], "keep");
    w.sync(0);
    w.sync(1);
    assert!(w.devices[0].fs.user_delete(&p(&["gone.txt"])));
    w.required.remove(&b"gone"[..]);
    // The scan sees the delete; it waits for its delay.
    w.sync(0);
    assert!(w.devices[1].fs.read_all(&p(&["gone.txt"])).is_some());
    w.clock.advance(-86_400_000);
    for _ in 0..3 {
        w.clock.advance(20_000);
        w.sync(0);
        w.sync(1);
    }
    assert!(
        w.devices[1].fs.read_all(&p(&["gone.txt"])).is_none(),
        "the delete went out within its delay"
    );
    w.quiesce();
    w.check();
}

/// A file that was locked waits a few seconds before the next try; the clock going back a day
/// in between does not make it wait a day.
#[test]
fn a_clock_set_back_does_not_stretch_the_wait_of_a_locked_file() {
    let mut w = World::new(1018, 2);
    w.write(0, &["locked.txt"], "one");
    w.sync(0);
    w.sync(1);
    w.write(0, &["locked.txt"], "two");
    w.sync(0);
    w.devices[1].fs.set_locked(&p(&["locked.txt"]), true);
    w.sync(1);
    assert_eq!(
        w.devices[1].fs.read_all(&p(&["locked.txt"])).unwrap(),
        b"one"
    );
    w.devices[1].fs.set_locked(&p(&["locked.txt"]), false);
    w.clock.advance(-86_400_000);
    w.clock.advance(20_000);
    w.sync(1);
    assert_eq!(
        w.devices[1].fs.read_all(&p(&["locked.txt"])).unwrap(),
        b"two",
        "tried again after its wait"
    );
}

/// A device that was away longer than the server keeps old trees: its side commit is refused
/// with "base expired", and the merge commit goes out alone (ADR 0001, "One head per folder",
/// step 5). Both versions of the file and the device's new file reach every device.
#[test]
fn a_merge_on_an_expired_base_goes_out_without_its_side_commit() {
    let mut w = World::new(1019, 2);
    w.write(0, &["x.txt"], "base");
    w.sync(0);
    w.sync(1);
    w.write(0, &["x.txt"], "x from 0");
    w.sync(0);
    w.write(1, &["x.txt"], "x from 1");
    w.write(1, &["y.txt"], "y from 1");
    w.server.borrow_mut().expire_bases = true;
    let before = w.server.borrow().folder_sequence(&FOLDER);
    w.sync(1);
    assert_eq!(
        w.server.borrow().folder_sequence(&FOLDER),
        before + 1,
        "the merge went out in its round"
    );
    w.quiesce();
    w.check();
    w.check_no_duplicates();
    let snap = w.devices[0].fs.snapshot();
    assert_eq!(snap.len(), 3, "{snap:?}");
    assert_eq!(
        snap.get(&p(&["x.txt"])).cloned().flatten().as_deref(),
        Some(&b"x from 0"[..])
    );
}

/// The person renames a file and writes a new one under the old name before the next scan (how
/// many editors keep a backup). The renamed file keeps its file ID, so it is the item moved and
/// the file under the old name is new (ADR 0001, section 3: "a known file ID at a new path is a
/// move"), whichever of the two names the scan reads first (found by the fault run, seed 79).
#[test]
fn a_rename_with_a_new_file_under_the_old_name_is_a_move_and_an_add() {
    for (old, new) in [("a.txt", "z.txt"), ("z.txt", "a.txt")] {
        let mut w = World::new(1020, 2);
        w.write(0, &[old], "first");
        w.sync(0);
        w.sync(1);
        let original = w.devices[1]
            .folder
            .as_ref()
            .expect("folder")
            .remote()
            .lookup(&p(&[old]))
            .expect("synced");
        assert!(w.devices[0].fs.user_rename(&p(&[old]), &p(&[new])));
        w.write(0, &[old], "second");
        w.sync(0);
        w.sync(1);
        w.quiesce();
        w.check();
        w.check_no_duplicates();
        let remote = w.devices[1].folder.as_ref().expect("folder").remote();
        assert_eq!(remote.lookup(&p(&[new])), Some(original), "{old} -> {new}");
        assert_ne!(remote.lookup(&p(&[old])), Some(original), "{old} -> {new}");
    }
}

/// A device that never synced meets another device's version of its file, so its synced tree is
/// still empty when its merge makes a conflict copy. The apply of that merge dies at its `n`-th
/// write to the disk (after the rename of the local version to the copy's name, before its
/// metadata, say), and the person then edits and deletes the copy. The index the device restarts
/// from is valid, nothing comes back twice and the server's version lands under its name (found
/// by the fault run, seed 575). Returns whether the crash happened.
fn crash_in_an_unsynced_merge(n: u64) -> bool {
    quiet_crashes();
    let mut w = World::new(1021, 2);
    w.write(0, &["other.txt"], "other");
    w.write(0, &["a.txt"], "a first");
    w.sync(0);
    w.write(1, &["a.txt"], "a second");
    let mut writes = 0u64;
    w.devices[1]
        .fs
        .set_call_hook(Some(Box::new(move |_: &MemFs, call: FsCall| {
            if call.mutates() {
                writes += 1;
                if writes == n {
                    std::panic::panic_any(SimCrash("disk"));
                }
            }
        })));
    w.catch = true;
    let before = w.log.len();
    w.sync(1);
    w.catch = false;
    w.devices[1].fs.set_call_hook(None);
    let crashed = w.log[before..].iter().any(|l| l.contains("crashed"));
    let copy = w.devices[1]
        .fs
        .snapshot()
        .into_keys()
        .find(|k| k[0].contains("conflict"));
    if let Some(copy) = copy {
        w.write(1, &[copy[0].as_str()], "copy edited");
        let gone = w.devices[1].fs.read_all(&copy);
        assert!(w.devices[1].fs.user_delete(&copy));
        if let Some(gone) = gone {
            w.required.remove(&gone);
        }
    }
    w.quiesce();
    w.check();
    w.check_no_duplicates();
    crashed
}

#[test]
fn a_crash_in_the_apply_of_an_unsynced_merge_leaves_a_valid_index() {
    let mut n = 1;
    while crash_in_an_unsynced_merge(n) {
        n += 1;
        assert!(n < 50, "the apply never ends without a crash");
    }
    assert!(n > 2, "only {} crash points", n - 1);
}

/// The process dies right after a download landed, at the index write that would record it,
/// and another device moves the file before this one comes back. The index knew the file's
/// place before it landed, so it is the item moved, not a new file next to the moved one
/// (found by the fault run, seed 619).
#[test]
fn a_crash_between_a_landed_download_and_its_index_row_keeps_the_file_known() {
    quiet_crashes();
    let mut w = World::new(1022, 2);
    w.write(0, &["keep.txt"], "keep");
    w.sync(0);
    w.sync(1);
    w.write(1, &["x.txt"], "x from 1");
    w.sync(1);
    let landed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = Arc::clone(&landed);
    w.devices[0]
        .fs
        .set_call_hook(Some(Box::new(move |_: &MemFs, call: FsCall| {
            if call == FsCall::Write {
                flag.store(true, std::sync::atomic::Ordering::SeqCst);
            }
        })));
    let seen = Arc::clone(&landed);
    w.devices[0].store.set_write_hook(Some(Box::new(move || {
        if seen.load(std::sync::atomic::Ordering::SeqCst) {
            std::panic::panic_any(SimCrash("index"));
        }
    })));
    w.catch = true;
    let before = w.log.len();
    w.sync(0);
    w.catch = false;
    assert!(
        w.log[before..].iter().any(|l| l.contains("crashed")),
        "the crash happened"
    );
    assert_eq!(
        w.devices[0].fs.read_all(&p(&["x.txt"])).as_deref(),
        Some(&b"x from 1"[..]),
        "the file landed before the crash"
    );
    assert!(w.devices[1]
        .fs
        .user_rename(&p(&["x.txt"]), &p(&["moved.txt"])));
    w.sync(1);
    w.quiesce();
    w.check();
    w.check_no_duplicates();
    let snap = w.devices[0].fs.snapshot();
    assert!(!snap.contains_key(&p(&["x.txt"])), "{snap:?}");
    assert_eq!(snap.len(), 2, "{snap:?}");
}

/// One device restructures `sub/sub/x` into `sub/x/dir1`: the outer directory goes below the
/// inner one's child, and the inner one takes its name. The other device gets there too,
/// instead of leaving both directories blocked for good (found by the fault run, seed 765).
#[test]
fn a_directory_moved_below_its_grandchild_that_takes_its_name_syncs() {
    let mut w = World::new(1023, 2);
    for dir in [&["sub"][..], &["sub", "sub"], &["sub", "sub", "x"]] {
        assert!(w.devices[0].fs.user_mkdir(&p(dir)));
    }
    w.write(0, &["sub", "sub", "x", "f.txt"], "deep");
    w.write(0, &["sub", "top.txt"], "top");
    w.sync(0);
    w.sync(1);
    // Device 1: the outer `sub` out of the way, the inner one up, the outer one into `x`.
    let fs = &w.devices[1].fs;
    assert!(fs.user_rename(&p(&["sub"]), &p(&["tmp"])));
    assert!(fs.user_rename(&p(&["tmp", "sub"]), &p(&["sub"])));
    assert!(fs.user_rename(&p(&["tmp"]), &p(&["sub", "x", "dir1"])));
    w.sync(1);
    w.quiesce();
    w.check();
    w.check_no_duplicates();
    let snap = w.devices[0].fs.snapshot();
    assert_eq!(
        snap.get(&p(&["sub", "x", "f.txt"]))
            .cloned()
            .flatten()
            .as_deref(),
        Some(&b"deep"[..]),
        "{snap:?}"
    );
    assert_eq!(
        snap.get(&p(&["sub", "x", "dir1", "top.txt"]))
            .cloned()
            .flatten()
            .as_deref(),
        Some(&b"top"[..]),
        "{snap:?}"
    );
}

/// On a disk that tells normalization apart (Linux), the person writes `é.txt` in NFD next to
/// the synced `é.txt` in NFC. The synced file keeps its item, its name and its content; the new
/// one becomes the conflict copy. Before, the new name took the item by its comparison key,
/// and the synced file became a new item: its content went out as a copy, and with a lost
/// reply on another device, twice (found by the fault run, seed 1098).
#[test]
fn a_name_differing_only_in_normalization_does_not_take_the_synced_item() {
    let mut w = World::new(1024, 2);
    w.write(0, &["\u{e9}.txt"], "nfc");
    w.sync(0);
    w.sync(1);
    let item = |w: &World| {
        w.devices[1]
            .folder
            .as_ref()
            .expect("folder")
            .remote()
            .lookup_exact(&p(&["\u{e9}.txt"]))
    };
    let original = item(&w).expect("synced");
    // Device 1 is case and normalization sensitive (odd devices).
    w.write(1, &["e\u{301}.txt"], "nfd");
    w.sync(1);
    w.quiesce();
    w.check();
    w.check_no_duplicates();
    let remote = w.devices[1].folder.as_ref().expect("folder").remote();
    let node = remote.get(&original).expect("the original item stays");
    assert_eq!(node.name, "\u{e9}.txt");
    assert_eq!(
        w.devices[0].fs.read_all(&p(&["\u{e9}.txt"])).as_deref(),
        Some(&b"nfc"[..])
    );
}

/// A directory the person made joins the server's directory of the same name, and nothing needs
/// publishing. The process dies at the first write into it: the index it restarts from is a
/// valid tree, since the join's new item ID was stored before the files below it (found by the
/// fault run, seed 4385).
#[test]
fn a_crash_in_a_join_that_publishes_nothing_leaves_a_valid_index() {
    quiet_crashes();
    let mut w = World::new(1025, 2);
    assert!(w.devices[1].fs.user_mkdir(&p(&["sub"])));
    w.write(1, &["sub", "a.txt"], "a");
    w.sync(1);
    assert!(w.devices[0].fs.user_mkdir(&p(&["sub"])));
    let mut writes = 0u64;
    w.devices[0]
        .fs
        .set_call_hook(Some(Box::new(move |_: &MemFs, call: FsCall| {
            if call.mutates() {
                writes += 1;
                if writes == 1 {
                    std::panic::panic_any(SimCrash("disk"));
                }
            }
        })));
    w.catch = true;
    let before = w.log.len();
    w.sync(0);
    w.catch = false;
    assert!(w.log[before..].iter().any(|l| l.contains("crashed")));
    w.quiesce();
    w.check();
    w.check_no_duplicates();
}

/// A download run cut short (a waiting command, the budget) leaves the files still to come for
/// the next round without writing anything for them to the index: a cut run with many files
/// open costs a few saves, not two per file (acceptance review of the crash fixes).
#[test]
fn a_cut_download_run_writes_nothing_for_the_files_it_leaves() {
    let mut w = World::new(1026, 2);
    w.settings.work_budget_ms = Some(600_000);
    let n = 200;
    for i in 0..n {
        w.write(1, &[&format!("f{i:03}.txt")], &format!("file {i}"));
    }
    w.sync(1);
    // A command arrives while the first file lands: the run stops starting new downloads.
    let waiting = Arc::new(Mutex::new(None));
    let slot = Arc::clone(&waiting);
    let interrupt = w.settings.interrupt.clone();
    w.devices[0]
        .fs
        .set_call_hook(Some(Box::new(move |_: &MemFs, call: FsCall| {
            if call == FsCall::Write {
                let mut slot = slot.lock().unwrap_or_else(|e| e.into_inner());
                if slot.is_none() {
                    *slot = Some(interrupt.raise());
                }
            }
        })));
    let saves = w.devices[0].store.saves();
    w.sync(0);
    let made = w.devices[0].store.saves() - saves;
    w.devices[0].fs.set_call_hook(None);
    drop(waiting.lock().unwrap_or_else(|e| e.into_inner()).take());
    let landed = w.devices[0].fs.snapshot().len();
    assert!(landed < n / 2, "the run was cut: {landed} files landed");
    assert!(
        made <= 3 * landed as u64 + 10,
        "{made} saves for {landed} landed files of {n}"
    );
    w.quiesce();
    w.check();
    assert_eq!(w.devices[0].fs.snapshot().len(), n);
}

/// A file deleted on this device waits for its delete delay and keeps its file ID in the index;
/// the file system then gives that ID to a file that comes in from the other device (a freed
/// inode). When the person moves the new file, it is the new item moved: the item of the local
/// tree wins the file ID over the deleted one (acceptance review of the scan fixes).
#[test]
fn a_file_id_given_again_belongs_to_the_item_on_disk() {
    use hangar_drive_sync::ports::FileSystem;
    let mut w = World::new(1027, 2);
    w.write(0, &["x.txt"], "x, longer than the new file");
    w.sync(0);
    w.sync(1);
    let freed = w.devices[0]
        .fs
        .stat(&p(&["x.txt"]))
        .expect("stat")
        .and_then(|s| s.file_id)
        .expect("file id");
    let gone = w.devices[0].fs.read_all(&p(&["x.txt"]));
    assert!(w.devices[0].fs.user_delete(&p(&["x.txt"])));
    if let Some(gone) = gone {
        w.required.remove(&gone);
    }
    // The scan sees the delete; it waits for its delay (the clock stands still).
    w.sync(0);
    w.write(1, &["z.txt"], "z");
    w.sync(1);
    let original = w.devices[1]
        .folder
        .as_ref()
        .expect("folder")
        .remote()
        .lookup(&p(&["z.txt"]))
        .expect("published");
    w.devices[0].fs.reuse_file_id(freed);
    w.sync(0);
    assert_eq!(
        w.devices[0]
            .fs
            .stat(&p(&["z.txt"]))
            .expect("stat")
            .and_then(|s| s.file_id),
        Some(freed),
        "the download got the freed file ID"
    );
    assert!(w.devices[0].fs.user_rename(&p(&["z.txt"]), &p(&["w.txt"])));
    w.sync(0);
    w.quiesce();
    w.check();
    w.check_no_duplicates();
    let remote = w.devices[1].folder.as_ref().expect("folder").remote();
    assert_eq!(
        remote.lookup(&p(&["w.txt"])),
        Some(original),
        "moved, not new"
    );
}

/// Device 1 adds `d/x.txt` or edits `d/y.txt`; device 0 dies right before the file lands, with
/// its row in the index already. Returns the world after the restart, before the next scan.
fn crash_before_a_file_lands(name: &str) -> World {
    quiet_crashes();
    let mut w = World::new(1040, 2);
    assert!(w.devices[0].fs.user_mkdir(&p(&["d"])));
    w.write(0, &["d", "y.txt"], "y base");
    w.write(0, &["keep.txt"], "keep");
    w.sync(0);
    w.sync(1);
    w.write(1, &["d", name], "from 1");
    w.sync(1);
    w.devices[0]
        .fs
        .set_call_hook(Some(Box::new(|_: &MemFs, call: FsCall| {
            if call == FsCall::Write {
                std::panic::panic_any(SimCrash("disk"));
            }
        })));
    w.catch = true;
    let before = w.log.len();
    w.sync(0);
    w.catch = false;
    assert!(w.log[before..].iter().any(|l| l.contains("crashed")));
    assert_ne!(
        w.devices[0].fs.read_all(&p(&["d", name])).as_deref(),
        Some(&b"from 1"[..]),
        "the file did not land"
    );
    w
}

/// Runs `act` on device 0's disk right before the `at_list`-th listing of its next round.
fn act_during_the_scan(w: &mut World, at_list: u64, act: fn(&MemFs)) {
    let mut lists = 0u64;
    w.devices[0]
        .fs
        .set_call_hook(Some(Box::new(move |fs: &MemFs, call: FsCall| {
            if call == FsCall::List {
                lists += 1;
                if lists == at_list {
                    act(fs);
                }
            }
        })));
    w.sync(0);
    w.devices[0].fs.set_call_hook(None);
}

/// The person deletes the directory while the scan after the crash reads the folder: the scan
/// keeps what the index knew below it, but a file that never landed is not among it. Its
/// absence was taken for the person's delete, and it was lost on every device (fault simulation
/// with an excluded directory, seed 383).
#[test]
fn a_file_that_never_landed_is_not_deleted_with_its_directory() {
    for at_list in 1..6 {
        let mut w = crash_before_a_file_lands("x.txt");
        w.required.remove(&b"y base"[..]);
        act_during_the_scan(&mut w, at_list, |fs| {
            assert!(fs.user_delete(&p(&["d"])));
        });
        if w.devices[0].fs.snapshot().contains_key(&p(&["d"])) {
            // The round listed fewer directories, or the file came in after the delete.
            w.devices[0].fs.user_delete(&p(&["d", "y.txt"]));
        }
        w.quiesce();
        w.check();
    }
}

/// The same for a new version of a file the disk holds: with the directory unreadable in the
/// scan after the crash, the old version on the disk must not go out as an edit and take the
/// other device's change back.
#[test]
fn a_version_that_never_landed_is_not_taken_back_by_the_old_one() {
    for at_list in 1..6 {
        let mut w = crash_before_a_file_lands("y.txt");
        act_during_the_scan(&mut w, at_list, |fs| {
            assert!(fs.user_rename(&p(&["d"]), &p(&["away"])));
        });
        w.devices[0].fs.user_rename(&p(&["away"]), &p(&["d"]));
        w.quiesce();
        w.check();
        w.check_no_duplicates();
        assert_eq!(
            w.devices[0].fs.read_all(&p(&["d", "y.txt"])).as_deref(),
            Some(&b"from 1"[..]),
            "list {at_list}"
        );
    }
}

/// The same with the file itself edited while the scan after the crash hashes it: the scan kept
/// the version of the row, which never landed, so the person's edit counted as one of the other
/// device's version and went out over it without a conflict copy (fault simulation with an
/// excluded directory, seed 3522).
#[test]
fn a_version_that_never_landed_is_not_edited_away() {
    // Every place in the scan: before it reads the file, while it does and after it.
    for at_call in 1..12 {
        let mut w = crash_before_a_file_lands("y.txt");
        let edit = b"edited on 0 meanwhile".to_vec();
        w.written.insert(edit.clone());
        w.required.insert(edit.clone());
        let mut calls = 0;
        let replaced = Arc::new(Mutex::new(None));
        let old = Arc::clone(&replaced);
        w.devices[0]
            .fs
            .set_call_hook(Some(Box::new(move |fs: &MemFs, call: FsCall| {
                if matches!(call, FsCall::Read | FsCall::Stat) {
                    calls += 1;
                    if calls == at_call {
                        *old.lock().unwrap() = fs.read_all(&p(&["d", "y.txt"]));
                        assert!(fs.user_write(&p(&["d", "y.txt"]), &edit));
                    }
                }
            })));
        w.sync(0);
        w.devices[0].fs.set_call_hook(None);
        match replaced.lock().unwrap().as_deref() {
            // The version had landed: an ordinary edit of it.
            Some(b"from 1") => {
                w.required.remove(&b"from 1"[..]);
            }
            Some(_) => {}
            // The round made fewer calls.
            None => break,
        }
        w.quiesce();
        // Both versions are there: the other device's and the edit.
        w.check();
        w.check_no_duplicates();
    }
}

/// The person works in a directory right before the round renames it, as another device did: the
/// watcher names the old path, which leads nowhere by the next scan. The new file never left
/// this device while the folder said it was in sync, until the hourly full scan (fault
/// simulation with an excluded directory, seed 1101).
#[test]
fn a_change_below_a_directory_the_round_then_renames_is_found_by_the_next_scan() {
    let mut w = World::new(1050, 2);
    for dir in [&["d"][..], &["d", "sub"]] {
        assert!(w.devices[0].fs.user_mkdir(&p(dir)));
    }
    w.write(0, &["d", "sub", "old.txt"], "old");
    w.sync(0);
    w.sync(1);
    // Its next scan learns the file IDs of the directories that came in, so the rename is a move.
    w.sync(1);
    assert!(w.devices[1].fs.user_rename(&p(&["d"]), &p(&["e"])));
    w.sync(1);
    let new = b"new on 0".to_vec();
    let edited = b"edited on 0".to_vec();
    w.written.extend([new.clone(), edited.clone()]);
    let mut armed = true;
    let (a, b) = (new.clone(), edited.clone());
    w.devices[0]
        .fs
        .set_call_hook(Some(Box::new(move |fs: &MemFs, call: FsCall| {
            if armed && call == FsCall::Rename {
                armed = false;
                assert!(fs.user_write(&p(&["d", "sub", "new.txt"]), &a));
                assert!(fs.user_write(&p(&["d", "sub", "old.txt"]), &b));
            }
        })));
    w.sync(0);
    w.devices[0].fs.set_call_hook(None);
    // The very next rounds, not the simulation's now and then full scan.
    w.sync(0);
    w.sync(1);
    for d in &w.devices {
        for (name, body) in [("new.txt", &new), ("old.txt", &edited)] {
            assert_eq!(
                d.fs.read_all(&p(&["e", "sub", name])).as_ref(),
                Some(body),
                "{}: {:?}",
                d.name,
                d.fs.snapshot()
            );
        }
    }
}
