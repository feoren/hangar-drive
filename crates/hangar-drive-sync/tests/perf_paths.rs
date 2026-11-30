//! Measurement of the engine's main paths on a real disk with the real local index: the first
//! scan and upload of many small files, an idle full scan, a scan after one change, the download
//! of the same files on a second device, and the planner on large trees. The server is the
//! in-memory one, so the numbers are the device's own work (file system, SQLite, hashing,
//! sealing), not the network's.
//!
//! Not part of the check suite; run with
//! `cargo test --release -p hangar-drive-sync --test perf_paths -- --ignored --nocapture`
//! (`HANGAR_DRIVE_PERF_FILES` sets the number of files, 20000 by default).

use std::path::PathBuf;
use std::time::Instant;

use hangar_drive_crypto::devicelog::LogDevice;
use hangar_drive_crypto::identity::DeviceIdentity;
use hangar_drive_protocol::ids::{AccountId, DeviceId, FolderId, InviteToken, ItemId};
use hangar_drive_sync::account::Account;
use hangar_drive_sync::chunker::DynEntropy;
use hangar_drive_sync::folder::{Ctx, FolderSettings, FolderSync};
use hangar_drive_sync::index::SqliteStore;
use hangar_drive_sync::localfs::LocalFs;
use hangar_drive_sync::memory::{ManualClock, MemKeychain, MemServer, SeededRandom};
use hangar_drive_sync::merge::{ItemIds, MergeLabels};
use hangar_drive_sync::names::LabelWords;
use hangar_drive_sync::planner::{plan, PlanInput};
use hangar_drive_sync::tree::{ContentKey, FileVersion, Node, Tree, ROOT};

/// A directory under `tests/.tmp/`, removed afterwards.
struct TmpDir(PathBuf);

impl Drop for TmpDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn tmp(name: &str) -> TmpDir {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("tests")
        .join(".tmp")
        .join(format!("perf-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("test dir");
    TmpDir(dir)
}

fn files() -> usize {
    std::env::var("HANGAR_DRIVE_PERF_FILES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(20_000)
}

fn ms(start: Instant) -> f64 {
    start.elapsed().as_secs_f64() * 1000.0
}

#[test]
#[ignore]
fn measure_scan_upload_and_download_of_many_small_files() {
    let n = files();
    let base = tmp("roots");
    let (a_dir, b_dir) = (base.0.join("a"), base.0.join("b"));
    std::fs::create_dir_all(&a_dir).unwrap();
    std::fs::create_dir_all(&b_dir).unwrap();
    let a_fs = LocalFs::new(&a_dir).unwrap();
    let b_fs = LocalFs::new(&b_dir).unwrap();
    let account_id = AccountId::from_bytes([0xac; 16]);
    let folder = FolderId::from_bytes([0xf0; 16]);
    let (a_id, b_id) = (DeviceId::from_bytes([1; 16]), DeviceId::from_bytes([2; 16]));
    let shared = MemServer::new_shared();
    let mut a_server = MemServer::connect(&shared, a_id);
    let mut b_server = MemServer::connect(&shared, b_id);
    let mut a_store = SqliteStore::open(&base.0.join("index-a").join("index.db")).unwrap();
    let mut b_store = SqliteStore::open(&base.0.join("index-b").join("index.db")).unwrap();
    let (mut a_keys, mut b_keys) = (MemKeychain::default(), MemKeychain::default());
    let (mut a_rng, mut b_rng) = (SeededRandom::new(1), SeededRandom::new(2));
    let mut a = Account::create(
        &mut a_server,
        &mut a_keys,
        &mut a_store,
        &mut a_rng,
        0,
        InviteToken::from_bytes([9; 16]),
        account_id,
        a_id,
        "Laptop",
        None,
    )
    .unwrap();
    a.create_folder(&mut a_server, &mut a_store, folder, "Docs", &mut a_rng)
        .unwrap();
    let b_identity = DeviceIdentity::generate(&mut DynEntropy(&mut b_rng)).unwrap();
    a.add_device(
        &mut a_server,
        &mut a_store,
        LogDevice::of(&b_identity, &account_id, b_id, false),
        "Desktop",
        0,
        &mut a_rng,
    )
    .unwrap();
    let mut b = Account::join(
        &mut b_server,
        &mut b_keys,
        &mut b_store,
        b_identity,
        account_id,
        b_id,
        "Desktop",
        &[],
    )
    .unwrap();
    a.refresh(&mut a_server, &mut a_keys, &mut a_store).unwrap();
    b.refresh(&mut b_server, &mut b_keys, &mut b_store).unwrap();
    let mut a_folder = FolderSync::new(&a, folder, "Docs");
    let mut b_folder = FolderSync::new(&b, folder, "Docs");
    a_folder.write_marker(&a_fs).unwrap();
    b_folder.write_marker(&b_fs).unwrap();
    let start = Instant::now();
    for i in 0..n {
        let dir = a_dir.join(format!("dir{:03}", i % 200));
        if i < 200 {
            std::fs::create_dir(&dir).unwrap();
        }
        std::fs::write(
            dir.join(format!("file{i:06}.txt")),
            vec![(i % 251) as u8; 1024],
        )
        .unwrap();
    }
    println!(
        "{n} files of 1 KiB in 200 directories written: {:.0} ms",
        ms(start)
    );
    let clock = ManualClock::at(1_795_651_200_000);
    let settings = FolderSettings::default();
    macro_rules! round {
        ($label:expr, $acc:expr, $server:expr, $keys:expr, $fs:expr, $store:expr, $rng:expr, $folder:expr, $full:expr) => {{
            if $full {
                $folder.request_full_scan();
            }
            let mut cx = Ctx {
                account: &mut $acc,
                server: &mut $server,
                keychain: &mut $keys,
                fs: &$fs,
                store: &mut $store,
                clock: &clock,
                entropy: &mut $rng,
                settings: &settings,
            };
            let start = Instant::now();
            let report = $folder.round(&mut cx).unwrap();
            println!(
                "{}: {:.0} ms (published {}, applied {}, in sync {})",
                $label,
                ms(start),
                report.published,
                report.applied,
                report.in_sync
            );
        }};
    }
    round!(
        "first scan, hash and upload on A",
        a,
        a_server,
        a_keys,
        a_fs,
        a_store,
        a_rng,
        a_folder,
        true
    );
    round!(
        "idle full scan on A",
        a,
        a_server,
        a_keys,
        a_fs,
        a_store,
        a_rng,
        a_folder,
        true
    );
    std::fs::write(a_dir.join("dir007").join("file000007.txt"), b"changed").unwrap();
    a_folder.note_changes([vec!["dir007".to_owned(), "file000007.txt".to_owned()]]);
    round!(
        "scan of one change and publish on A",
        a,
        a_server,
        a_keys,
        a_fs,
        a_store,
        a_rng,
        a_folder,
        false
    );
    b.refresh(&mut b_server, &mut b_keys, &mut b_store).unwrap();
    round!(
        "download of every file on B",
        b,
        b_server,
        b_keys,
        b_fs,
        b_store,
        b_rng,
        b_folder,
        true
    );
    round!(
        "idle full scan on B",
        b,
        b_server,
        b_keys,
        b_fs,
        b_store,
        b_rng,
        b_folder,
        true
    );
}

struct Ids(u64);

impl ItemIds for Ids {
    fn new_item_id(&mut self) -> ItemId {
        self.0 += 1;
        let mut bytes = [0xee; 16];
        bytes[..8].copy_from_slice(&self.0.to_be_bytes());
        ItemId::from_bytes(bytes)
    }
}

fn id(i: u64) -> ItemId {
    let mut bytes = [0u8; 16];
    bytes[..8].copy_from_slice(&(i + 1).to_be_bytes());
    ItemId::from_bytes(bytes)
}

fn file(i: u64, parent: ItemId, content: u8) -> Node {
    Node::file(
        parent,
        format!("file{i:06}.txt"),
        FileVersion {
            size: 1024,
            mtime_ms: 1_795_651_200_000,
            executable: false,
            content: ContentKey([content; 32]),
        },
    )
}

#[test]
#[ignore]
fn measure_the_planner_on_large_trees() {
    let n = (files() as u64).max(1000) * 5;
    let dirs = 500u64;
    let mut base = Tree::new();
    for d in 0..dirs {
        base.insert(id(d), Node::dir(ROOT, format!("dir{d:03}")));
    }
    for i in dirs..dirs + n {
        base.insert(id(i), file(i, id(i % dirs), 1));
    }
    let words = LabelWords::default();
    let labels = MergeLabels {
        words: &words,
        device: "Laptop",
        date: "2026-11-29",
    };
    let empty = Default::default();
    for (label, changed) in [("unchanged", 0u64), ("1 % changed on both sides", n / 100)] {
        let mut remote = base.clone();
        let mut local = base.clone();
        for i in dirs..dirs + changed {
            remote.insert(id(i), file(i, id(i % dirs), 2));
            local.insert(
                id(i + changed),
                file(i + changed, id((i + changed) % dirs), 3),
            );
        }
        let start = Instant::now();
        let p = plan(
            PlanInput {
                remote: &remote,
                synced: &base,
                local: &local,
                delayed: &empty,
                restore: &empty,
                excluded: &hangar_drive_sync::exclusions::Excluded::none(),
                suspended: &empty,
            },
            &labels,
            &mut Ids(0),
        );
        println!(
            "plan of {} items, {label}: {:.0} ms (publish {}, copies {})",
            n + dirs,
            ms(start),
            p.publish,
            p.copies.len()
        );
    }
}

/// How a round's cost grows with the folder's history: one device commits a changed file again
/// and again (a log file, say), and every so often an idle round and a round with one change
/// are timed. `HANGAR_DRIVE_PERF_COMMITS` sets the number of commits (5000 by default).
#[test]
#[ignore]
fn measure_rounds_as_the_history_grows() {
    let commits: usize = std::env::var("HANGAR_DRIVE_PERF_COMMITS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(5000);
    let base = tmp("history");
    let root = base.0.join("root");
    std::fs::create_dir_all(&root).unwrap();
    let fs = LocalFs::new(&root).unwrap();
    let account_id = AccountId::from_bytes([0xac; 16]);
    let folder = FolderId::from_bytes([0xf0; 16]);
    let device = DeviceId::from_bytes([1; 16]);
    let shared = MemServer::new_shared();
    let mut server = MemServer::connect(&shared, device);
    let mut store = SqliteStore::open(&base.0.join("index").join("index.db")).unwrap();
    let mut keys = MemKeychain::default();
    let mut rng = SeededRandom::new(1);
    let mut account = Account::create(
        &mut server,
        &mut keys,
        &mut store,
        &mut rng,
        0,
        InviteToken::from_bytes([9; 16]),
        account_id,
        device,
        "Laptop",
        None,
    )
    .unwrap();
    account
        .create_folder(&mut server, &mut store, folder, "Docs", &mut rng)
        .unwrap();
    let mut sync = FolderSync::new(&account, folder, "Docs");
    sync.write_marker(&fs).unwrap();
    std::fs::write(root.join("app.log"), b"line 0").unwrap();
    let clock = ManualClock::at(1_795_651_200_000);
    let settings = FolderSettings::default();
    let mut round = |sync: &mut FolderSync, change: Option<usize>| -> f64 {
        if let Some(i) = change {
            std::fs::write(root.join("app.log"), format!("line {i}")).unwrap();
            sync.note_changes([vec!["app.log".to_owned()]]);
        }
        clock.advance(10_000);
        let mut cx = Ctx {
            account: &mut account,
            server: &mut server,
            keychain: &mut keys,
            fs: &fs,
            store: &mut store,
            clock: &clock,
            entropy: &mut rng,
            settings: &settings,
        };
        let start = Instant::now();
        sync.round(&mut cx).unwrap();
        ms(start)
    };
    round(&mut sync, None);
    let mut total = 0.0;
    for i in 1..=commits {
        total += round(&mut sync, Some(i));
        if i % (commits / 5).max(1) == 0 {
            let idle = round(&mut sync, None);
            let one = round(&mut sync, Some(i + commits));
            println!(
                "after {i} commits: idle round {idle:.2} ms, round with one change {one:.2} ms, \
                 mean round so far {:.2} ms",
                total / i as f64
            );
        }
    }
}

/// What the download path's file system part costs alone: atomic writes of new small files
/// through `LocalFs` (temporary file, checks, rename), against plain `std::fs::write`.
#[test]
#[ignore]
fn measure_atomic_writes_of_small_files() {
    use hangar_drive_sync::ports::FileSystem;
    let n = files().min(5000);
    let base = tmp("writes");
    let root = base.0.join("root");
    std::fs::create_dir_all(&root).unwrap();
    let fs = LocalFs::new(&root).unwrap();
    for d in 0..20 {
        fs.create_dir(&[format!("d{d}")]).unwrap();
    }
    let data = vec![7u8; 1024];
    let start = Instant::now();
    for i in 0..n {
        let path = vec![format!("d{}", i % 20), format!("f{i}.txt")];
        fs.write_atomic(
            &path,
            &mut |w| {
                w.write_all(&data)
                    .map_err(|e| hangar_drive_sync::ports::FsError::Io(e.to_string()))
            },
            1_795_651_200_000,
            false,
            None,
        )
        .unwrap();
    }
    let atomic = ms(start);
    let plain_dir = base.0.join("plain");
    std::fs::create_dir_all(&plain_dir).unwrap();
    let start = Instant::now();
    for i in 0..n {
        std::fs::write(plain_dir.join(format!("f{i}.txt")), &data).unwrap();
    }
    let plain = ms(start);
    println!(
        "{n} files: LocalFs::write_atomic {:.3} ms per file, std::fs::write {:.3} ms per file",
        atomic / n as f64,
        plain / n as f64
    );
}
