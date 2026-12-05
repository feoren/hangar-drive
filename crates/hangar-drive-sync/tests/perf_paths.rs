//! Measurement of the engine's main paths on a real disk with the real local index: the first
//! scan and upload of many small files, an idle full scan, a scan after one change, the download
//! of the same files on a second device, and the planner on large trees. The server is the
//! in-memory one, so the numbers are the device's own work (file system, SQLite, hashing,
//! sealing), not the network's.
//!
//! Not part of the check suite; run with
//! `cargo test --release -p hangar-drive-sync --test perf_paths -- --ignored --nocapture`
//! (`HANGAR_DRIVE_PERF_FILES` sets the number of files, 20000 by default).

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
use hangar_drive_sync::scratch::ScratchDir;
use hangar_drive_sync::tree::{ContentKey, FileVersion, Node, Tree, ROOT};

/// A directory under `tests/.tmp/`, removed afterwards, also when the measurement fails.
fn tmp(name: &str) -> ScratchDir {
    ScratchDir::new(&format!("perf-{name}"))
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
    let (a_dir, b_dir) = (base.join("a"), base.join("b"));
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
    let mut a_store = SqliteStore::open(&base.join("index-a").join("index.db")).unwrap();
    let mut b_store = SqliteStore::open(&base.join("index-b").join("index.db")).unwrap();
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

/// The whole-tree steps after a scan of a large new folder, each on its own, with the real local
/// index: copying a tree, planning the first sync, encoding the merged tree cold (every node and
/// manifest sealed) and warm (every object known), and the chunk list lookups of an upload's
/// check for stale contents. `HANGAR_DRIVE_PERF_ITEMS` sets the number of files (184,000 by
/// default, the owner's large folder), 100 per directory.
#[test]
#[ignore]
fn measure_the_whole_tree_steps_of_a_large_first_sync() {
    use hangar_drive_crypto::folder_keys::FolderKeyRing;
    use hangar_drive_protocol::ids::{Generation, ObjectId};
    use hangar_drive_sync::codec::{self, FolderCrypto};
    use hangar_drive_sync::ports::{ChunkList, Store};
    let n: u64 = std::env::var("HANGAR_DRIVE_PERF_ITEMS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(184_000);
    let dirs = n.div_ceil(100);
    let base = tmp("whole-tree");
    let mut store = SqliteStore::open(&base.join("index").join("index.db")).unwrap();
    let account = AccountId::from_bytes([0xac; 16]);
    let folder = FolderId::from_bytes([0xf0; 16]);
    let ring = FolderKeyRing::new(folder, 1, &mut hangar_drive_crypto::entropy::OsEntropy).unwrap();
    let crypto = FolderCrypto::new(&account, &ring, Generation(1)).unwrap();
    let mut local = Tree::new();
    for d in 0..dirs {
        local.insert(id(d), Node::dir(ROOT, format!("p{d:05}")));
    }
    let start = Instant::now();
    for i in 0..n {
        let mut content = [0u8; 32];
        content[..8].copy_from_slice(&i.to_be_bytes());
        let content = ContentKey(content);
        let mut chunk = [0x5c; 32];
        chunk[..8].copy_from_slice(&i.to_be_bytes());
        store
            .put_chunk_list(
                &folder,
                &content,
                &ChunkList {
                    generation: Some(1),
                    chunks: vec![ObjectId::from_bytes(chunk)],
                },
            )
            .unwrap();
        let mut node = file(i, id(i % dirs), 0);
        if let hangar_drive_sync::tree::NodeKind::File(v) = &mut node.kind {
            v.content = content;
        }
        local.insert(id(dirs + i), node);
    }
    local.clear_dirty();
    println!(
        "{} items, chunk lists stored in {:.0} ms",
        local.len(),
        ms(start)
    );
    let start = Instant::now();
    let copy = local.clone();
    println!("clone of the local tree: {:.0} ms", ms(start));
    drop(copy);
    let empty_tree = Tree::new();
    let words = LabelWords::default();
    let labels = MergeLabels {
        words: &words,
        device: "Laptop",
        date: "2026-12-03",
    };
    let empty = Default::default();
    let start = Instant::now();
    let p = plan(
        PlanInput {
            remote: &empty_tree,
            synced: &empty_tree,
            local: &local,
            delayed: &empty,
            restore: &empty,
            excluded: &hangar_drive_sync::exclusions::Excluded::none(),
            suspended: &empty,
        },
        &labels,
        &mut Ids(0),
    );
    println!("plan of the first sync: {:.0} ms", ms(start));
    let start = Instant::now();
    let cold = codec::encode(
        &p.merged,
        &crypto,
        &store,
        &mut hangar_drive_crypto::entropy::OsEntropy,
    )
    .unwrap();
    println!(
        "encoding, every object sealed: {:.0} ms ({} sealed)",
        ms(start),
        cold.sealed.len()
    );
    let start = Instant::now();
    codec::remember_uploaded(&cold, &folder, &mut store).unwrap();
    println!("remembering them in one write: {:.0} ms", ms(start));
    // A round's worth of landed objects at the server's highest upload rate (12,000 a minute).
    let some: std::collections::BTreeSet<ObjectId> =
        cold.digests.keys().take(200).copied().collect();
    let start = Instant::now();
    codec::remember_some(&cold, &folder, &mut store, &|id| some.contains(id)).unwrap();
    println!("remembering 200 of them: {:.1} ms", ms(start));
    let contents: Vec<ContentKey> = cold.fresh_contents.iter().copied().collect();
    let start = Instant::now();
    store.mark_committed_all(&folder, &contents).unwrap();
    println!(
        "marking {} contents committed in one write: {:.0} ms",
        contents.len(),
        ms(start)
    );
    let start = Instant::now();
    let warm = codec::encode(
        &p.merged,
        &crypto,
        &store,
        &mut hangar_drive_crypto::entropy::OsEntropy,
    )
    .unwrap();
    println!(
        "encoding, every object known: {:.0} ms ({} sealed)",
        ms(start),
        warm.sealed.len()
    );
    let start = Instant::now();
    let mut found = 0usize;
    for content in warm.chunks.keys() {
        found += usize::from(store.chunk_list(&folder, content).unwrap().is_some());
    }
    println!(
        "a chunk list lookup per content: {:.0} ms ({found})",
        ms(start)
    );
    // The local tree of a first sync stored as a scan's end does: item IDs at random, with a
    // file ID each, once in one transaction and once in pieces into a second folder.
    let random = |i: u64| {
        let mut x = i.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut bytes = [0u8; 16];
        for half in bytes.chunks_mut(8) {
            x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            half.copy_from_slice(&(x ^ (x >> 31)).to_be_bytes());
        }
        ItemId::from_bytes(bytes)
    };
    let rows: Vec<(ItemId, Node, u128)> = local
        .iter()
        .map(|(id, node)| {
            (
                random(u64::from_be_bytes(id.as_bytes()[8..].try_into().unwrap())),
                node.clone(),
                u128::from(id.as_bytes()[15]),
            )
        })
        .collect();
    let batch = |rows: &[(ItemId, Node, u128)]| hangar_drive_sync::ports::SaveBatch {
        local: hangar_drive_sync::tree::TreeDelta {
            upsert: rows.iter().map(|(id, n, _)| (*id, n.clone())).collect(),
            remove: Vec::new(),
        },
        file_ids: rows.iter().map(|(id, _, f)| (*id, Some(*f))).collect(),
        ..Default::default()
    };
    let start = Instant::now();
    store
        .save_folder(&FolderId::from_bytes([0xf1; 16]), &batch(&rows))
        .unwrap();
    println!(
        "storing the local tree in one transaction: {:.0} ms",
        ms(start)
    );
    for step in [4096usize, 1024] {
        let other = FolderId::from_bytes([if step == 4096 { 0xf2 } else { 0xf3 }; 16]);
        let mut times: Vec<f64> = rows
            .chunks(step)
            .map(|piece| {
                let start = Instant::now();
                store.save_folder(&other, &batch(piece)).unwrap();
                ms(start)
            })
            .collect();
        times.sort_by(f64::total_cmp);
        println!(
            "storing it in pieces of {step}: {} pieces, median {:.1} ms, max {:.1} ms, sum {:.0} ms",
            times.len(),
            times[times.len() / 2],
            times[times.len() - 1],
            times.iter().sum::<f64>()
        );
    }
    // The same pieces with the IDs a scan gives its new items, against IDs below a common
    // prefix that count up: the order of the IDs decides how many pages of the index a piece
    // writes.
    let prefixed = |lower: &dyn Fn(u64) -> [u8; 8]| -> Vec<(ItemId, Node, u128)> {
        rows.iter()
            .enumerate()
            .map(|(n, (_, node, f))| {
                let mut bytes = [0x7a; 16];
                bytes[8..].copy_from_slice(&lower(n as u64 + 1));
                (ItemId::from_bytes(bytes), node.clone(), *f)
            })
            .collect()
    };
    let hashed = |n: u64| {
        use sha2::Digest;
        let digest = sha2::Sha256::new()
            .chain_update(b"scan-item-ids")
            .chain_update([5u8; 32])
            .chain_update(n.to_be_bytes())
            .finalize();
        let mut lower = [0u8; 8];
        lower.copy_from_slice(&digest[..8]);
        lower
    };
    // As a scan makes them (`identify::ScanIds`): a counter of 32 bits, then 32 hashed bits.
    let counted_then_hashed = |n: u64| {
        let mut lower = hashed(n);
        lower.copy_within(..4, 4);
        lower[..4].copy_from_slice(&(n as u32).to_be_bytes());
        lower
    };
    for (name, folder, ids) in [
        ("counting up", 0xf4u8, prefixed(&|n: u64| n.to_be_bytes())),
        ("hashed", 0xf5u8, prefixed(&hashed)),
        (
            "counting up, then hashed",
            0xf6u8,
            prefixed(&counted_then_hashed),
        ),
    ] {
        let other = FolderId::from_bytes([folder; 16]);
        let mut times: Vec<f64> = ids
            .chunks(4096)
            .map(|piece| {
                let start = Instant::now();
                store.save_folder(&other, &batch(piece)).unwrap();
                ms(start)
            })
            .collect();
        times.sort_by(f64::total_cmp);
        println!(
            "storing it in pieces of 4096, IDs below a prefix {name}: median {:.1} ms, max {:.1} ms, sum {:.0} ms",
            times[times.len() / 2],
            times[times.len() - 1],
            times.iter().sum::<f64>()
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
    let root = base.join("root");
    std::fs::create_dir_all(&root).unwrap();
    let fs = LocalFs::new(&root).unwrap();
    let account_id = AccountId::from_bytes([0xac; 16]);
    let folder = FolderId::from_bytes([0xf0; 16]);
    let device = DeviceId::from_bytes([1; 16]);
    let shared = MemServer::new_shared();
    let mut server = MemServer::connect(&shared, device);
    let mut store = SqliteStore::open(&base.join("index").join("index.db")).unwrap();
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
    let root = base.join("root");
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
    let plain_dir = base.join("plain");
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

/// What the folder's ignore file costs the planner: `ignored_items` (run several times per
/// round) on a tree of about 160,000 items, without the file, with the default patterns (names
/// only) and with patterns that need the walk from the root down. Most of the
/// tree is projects with sources; one in ten has a `node_modules` with 40 files.
#[test]
#[ignore]
fn measure_ignored_items_with_the_ignore_file() {
    use std::sync::Arc;

    use hangar_drive_sync::exclusions::Excluded;
    use hangar_drive_sync::ignore_file::IgnoreRules;
    use hangar_drive_sync::ignored::ignored_items;
    let mut tree = Tree::new();
    let mut next = 1u128;
    let mut id = || {
        next += 1;
        ItemId::from_bytes(next.to_be_bytes())
    };
    let version = FileVersion {
        size: 1024,
        mtime_ms: 1_795_651_200_000,
        executable: false,
        content: ContentKey([7; 32]),
    };
    for p in 0..2000 {
        let project = id();
        tree.insert(project, Node::dir(ROOT, format!("project-{p}")));
        for d in 0..4 {
            let dir = id();
            tree.insert(dir, Node::dir(project, format!("src-{d}")));
            for f in 0..18 {
                tree.insert(id(), Node::file(dir, format!("file-{f}.rs"), version));
            }
        }
        if p % 10 == 0 {
            let modules = id();
            tree.insert(modules, Node::dir(project, "node_modules"));
            for f in 0..40 {
                tree.insert(id(), Node::file(modules, format!("m-{f}.js"), version));
            }
        }
    }
    let items = tree.iter().count();
    let none = Excluded::none();
    let with = Excluded::none().with_file(Some(Arc::new(IgnoreRules::global_defaults())));
    // A pattern on a path and a `!` line: the walk from the root down.
    let walked = IgnoreRules::parse(
        "node_modules/
*.log
/project-1/src-0/
!keep.log
",
    )
    .map(Arc::new);
    let walked = Excluded::none().with_file(walked);
    for (label, rule) in [
        ("without the file", &none),
        ("with the defaults", &with),
        ("with a path pattern and a `!` line", &walked),
    ] {
        let start = Instant::now();
        let mut ignored = 0;
        for _ in 0..5 {
            ignored = ignored_items(&tree, rule).len();
        }
        println!(
            "{items} items, {label}: {:.1} ms per call, {ignored} ignored",
            ms(start) / 5.0
        );
    }
}
