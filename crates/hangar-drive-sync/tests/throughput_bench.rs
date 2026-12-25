//! Throughput measurement of the sync pipeline on this machine: the first walk, hashing,
//! sealing and a whole first sync through the engine against the real server. Every test here is
//! `#[ignore]`d: they write gigabytes and run for minutes, and their output is numbers, not a
//! verdict. Run them in release mode, which is what the app ships:
//!
//! ```text
//! cargo test -p hangar-drive-sync --release --test throughput_bench -- --ignored --nocapture --test-threads 1
//! ```
//!
//! Settings come from the environment, so a run can be repeated with other sizes:
//!
//! - `HANGAR_DRIVE_BENCH_SMALL`: small files (default 20000), 1 KiB to
//!   `HANGAR_DRIVE_BENCH_SMALL_MAX_KIB` (default 64) each, 100 per directory.
//! - `HANGAR_DRIVE_BENCH_LARGE` and `HANGAR_DRIVE_BENCH_LARGE_MIB`: large files (default 4 of
//!   512 MiB).
//! - `HANGAR_DRIVE_BENCH_THREADS`: the hash and seal widths to compare (default
//!   `1,2,4,8,12,16,23`).
//! - `HANGAR_DRIVE_BENCH_FOLDERS`: `1` syncs the data as one folder, `4` as four folders, one per
//!   part (default 1).
//! - `HANGAR_DRIVE_BENCH_UPLOADS_PER_MINUTE`: the server's upload rate per account (default
//!   12000, the highest its configuration accepts; the server's own default of 3000 caps a
//!   first sync of small files at 25 files a second). A higher value is set on the parsed
//!   configuration, to take the limit out of the way and find the client's own ceiling.
//! - `HANGAR_DRIVE_BENCH_UPLOADS_PER_ACCOUNT`: uploads in flight per account the server allows
//!   (default the server's 32).
//! - `HANGAR_DRIVE_BENCH_SERVER_DIR`: an existing directory for the server's data of
//!   `first_sync`, for example on a slow disk, while the client stays on this one (default: in
//!   the run's own directory).
//! - `HANGAR_DRIVE_BENCH_LIMIT_S`: the longest a first sync may take before the test fails
//!   (default 3600).
//! - `HANGAR_DRIVE_BENCH_STOP_AFTER_HASH=1` ends `first_sync` once every file is hashed and
//!   reports the preparation alone (the uploads run alongside it as in the app).
//! - `HANGAR_DRIVE_BENCH_KEEP=1` keeps the generated data for the next run, and the server and
//!   index of a failed run for diagnosis; without it everything is removed at the end of each
//!   test, also when it fails.
//!
//! The data lives below `tests/.tmp/bench/.git/`: this repository is itself a folder the
//! owner's Hangar Drive syncs, and `is_ignored` leaves a `.git` directory out at every depth, so
//! gigabytes of test data never travel to his server. The engine under test syncs the data
//! directory itself as its root, which is not affected. Contents are deterministic noise without
//! any meaning.
//!
//! The numbers depend on the page cache: data just written is read from memory, so hashing
//! measures the CPU path, not the disk. A disk-bound read is slower; the report says which.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::net::{SocketAddr, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use hangar_drive_crypto::folder_keys::FolderKeyRing;
use hangar_drive_crypto::object::ObjectKeys;
use hangar_drive_crypto::OsEntropy;
use hangar_drive_protocol::ids::{AccountId, FolderId, Generation};
use hangar_drive_protocol::object::CHUNK_SIZE;
use hangar_drive_server::config::{
    Config, DATA_DIR_VAR, PORT_VAR, PUBLIC_URL_VAR, SHUTDOWN_GRACE_VAR, UPLOADS_PER_MINUTE_VAR,
};
use hangar_drive_server::Deps;
use hangar_drive_sync::api::{ApiResult, FolderPhase, FolderStatus};
use hangar_drive_sync::chunker::{hash_many, seal_chunk, HashJob};
use hangar_drive_sync::engine::{
    real_fs_factory, real_root_check, real_server_factory, EngineCore, EnginePorts, EngineSettings,
};
use hangar_drive_sync::index::SqliteStore;
use hangar_drive_sync::localfs::LocalFs;
use hangar_drive_sync::ports::{Clock, EntryType, FileSystem, Keychain, KeychainError};
use zeroize::Zeroizing;

/// Parts of the data set: one folder each when the data is synced as several folders.
const PARTS: usize = 4;
/// Small files per directory.
const PER_DIR: usize = 100;
const MIB: u64 = 1024 * 1024;

fn env_usize(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(default)
}

fn keep() -> bool {
    std::env::var("HANGAR_DRIVE_BENCH_KEEP").is_ok_and(|v| v == "1")
}

fn widths() -> Vec<usize> {
    std::env::var("HANGAR_DRIVE_BENCH_THREADS")
        .ok()
        .map(|v| {
            v.split(',')
                .filter_map(|n| n.trim().parse().ok())
                .collect::<Vec<usize>>()
        })
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| vec![1, 2, 4, 8, 12, 16, 23])
}

fn cores() -> usize {
    std::thread::available_parallelism().map_or(1, |n| n.get())
}

fn mib_s(bytes: u64, d: Duration) -> f64 {
    bytes as f64 / MIB as f64 / d.as_secs_f64().max(1e-9)
}

fn per_s(n: u64, d: Duration) -> f64 {
    n as f64 / d.as_secs_f64().max(1e-9)
}

// ------------------------------------------------------------------------------------------
// The data set
// ------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Shape {
    small: usize,
    large: usize,
    large_mib: u64,
    small_max_kib: usize,
}

impl Shape {
    fn from_env() -> Self {
        Self {
            small: env_usize("HANGAR_DRIVE_BENCH_SMALL", 20_000),
            large: env_usize("HANGAR_DRIVE_BENCH_LARGE", 4),
            large_mib: env_usize("HANGAR_DRIVE_BENCH_LARGE_MIB", 512) as u64,
            small_max_kib: env_usize("HANGAR_DRIVE_BENCH_SMALL_MAX_KIB", 64).max(2),
        }
    }

    fn tag(&self) -> String {
        let tag = format!("s{}-l{}x{}", self.small, self.large, self.large_mib);
        if self.small_max_kib == 64 {
            tag
        } else {
            format!("{tag}-k{}", self.small_max_kib)
        }
    }
}

/// The generated data: `root/p<N>/src/d<M>/f<K>.bin` small files and `root/p<N>/big/b<K>.bin`
/// large ones, spread evenly over [`PARTS`] parts.
struct DataSet {
    /// `tests/.tmp/bench/.git/<shape>`: removed at the end unless [`keep`].
    base: PathBuf,
    root: PathBuf,
    files: u64,
    small_bytes: u64,
    large_bytes: u64,
}

impl Drop for DataSet {
    /// Removed also when a test fails: gigabytes left behind would stay in the repository's
    /// folder. Kept only with [`keep`].
    fn drop(&mut self) {
        if !keep() {
            let _ = std::fs::remove_dir_all(&self.base);
        }
    }
}

/// The server's data and the index of one `first_sync` run, removed with the root markers
/// when it drops, also when the run fails (after the engine and the server, which are
/// declared later and so dropped first, closed their files). With [`keep`], a failed run's
/// directory stays for diagnosis.
struct RunDir {
    dir: PathBuf,
    root: PathBuf,
}

impl Drop for RunDir {
    fn drop(&mut self) {
        if keep() && std::thread::panicking() {
            eprintln!("bench: run kept for diagnosis in {}", self.dir.display());
            return;
        }
        let _ = std::fs::remove_dir_all(&self.dir);
        clear_markers(&self.root);
    }
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("repository root")
        .to_path_buf()
}

/// Deterministic bytes that do not compress (xorshift64*).
fn noise(buf: &mut [u8], seed: u64) {
    let mut state = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
    for piece in buf.chunks_mut(8) {
        state ^= state >> 12;
        state ^= state << 25;
        state ^= state >> 27;
        let bytes = state.wrapping_mul(0x2545_f491_4f6c_dd1d).to_le_bytes();
        piece.copy_from_slice(&bytes[..piece.len()]);
    }
}

fn small_size(i: usize, max_kib: usize) -> usize {
    // 1 KiB to `max_kib`, spread by a cheap hash of the index.
    let h = (i as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 40;
    1024 + (h as usize % ((max_kib - 1) * 1024))
}

fn dataset() -> DataSet {
    let shape = Shape::from_env();
    let base = repo_root()
        .join("tests")
        .join(".tmp")
        .join("bench")
        .join(".git")
        .join(shape.tag());
    let root = base.join("data");
    let done = base.join("complete");
    let mut small_bytes = 0u64;
    let started = Instant::now();
    let fresh = !done.exists();
    if fresh {
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&root).expect("data directory");
    }
    let mut buf = vec![0u8; shape.small_max_kib * 1024];
    for i in 0..shape.small {
        let size = small_size(i, shape.small_max_kib);
        small_bytes += size as u64;
        if !fresh {
            continue;
        }
        let part = i % PARTS;
        let dir = root
            .join(format!("p{part}"))
            .join("src")
            .join(format!("d{:04}", i / PARTS / PER_DIR));
        if (i / PARTS).is_multiple_of(PER_DIR) {
            std::fs::create_dir_all(&dir).expect("directory");
        }
        noise(&mut buf[..size], i as u64 + 1);
        std::fs::write(dir.join(format!("f{i:06}.bin")), &buf[..size]).expect("small file");
    }
    let large_len = shape.large_mib * MIB;
    if fresh {
        let mut piece = vec![0u8; (8 * MIB) as usize];
        for i in 0..shape.large {
            use std::io::Write;
            let dir = root.join(format!("p{}", i % PARTS)).join("big");
            std::fs::create_dir_all(&dir).expect("directory");
            let mut file = std::io::BufWriter::new(
                std::fs::File::create(dir.join(format!("b{i:03}.bin"))).expect("large file"),
            );
            let mut written = 0u64;
            let mut seed = 1_000_000 + (i as u64) * 100_000;
            while written < large_len {
                let n = piece.len().min((large_len - written) as usize);
                noise(&mut piece[..n], seed);
                seed += 1;
                file.write_all(&piece[..n]).expect("write");
                written += n as u64;
            }
            file.flush().expect("flush");
        }
        std::fs::write(&done, b"complete").expect("marker");
        eprintln!(
            "bench: data set {} written in {:.1} s",
            shape.tag(),
            started.elapsed().as_secs_f64()
        );
    } else {
        eprintln!("bench: data set {} reused", shape.tag());
    }
    DataSet {
        base,
        root,
        files: (shape.small + shape.large) as u64,
        small_bytes,
        large_bytes: large_len * shape.large as u64,
    }
}

/// Removes the root markers an earlier sync left, so each run starts as a new folder.
fn clear_markers(root: &Path) {
    let _ = std::fs::remove_dir_all(root.join(".hangar-drive"));
    for part in 0..PARTS {
        let _ = std::fs::remove_dir_all(root.join(format!("p{part}")).join(".hangar-drive"));
    }
}

// ------------------------------------------------------------------------------------------
// Walk, hash and seal
// ------------------------------------------------------------------------------------------

/// Every file below the root as the scan's walk lists it: path and size.
fn walk(fs: &LocalFs) -> Vec<(Vec<String>, u64)> {
    let mut out = Vec::new();
    let mut dirs: Vec<Vec<String>> = vec![Vec::new()];
    while let Some(dir) = dirs.pop() {
        for entry in fs.list(&dir).expect("list") {
            let Some(name) = entry.name else { continue };
            if hangar_drive_protocol::name::is_ignored(&name, dir.is_empty()) {
                continue;
            }
            let mut path = dir.clone();
            path.push(name);
            match entry.stat.kind {
                EntryType::File => out.push((path, entry.stat.size)),
                EntryType::Directory => dirs.push(path),
                _ => {}
            }
        }
    }
    out
}

fn keys() -> BTreeMap<u32, ObjectKeys> {
    let ring = FolderKeyRing::new(FolderId::from_bytes([2; 16]), 1, &mut OsEntropy).expect("ring");
    let keys =
        ObjectKeys::from_ring(&AccountId::from_bytes([1; 16]), &ring, Generation(1)).expect("keys");
    BTreeMap::from([(1, keys)])
}

/// The first walk, then hashing and sealing at several widths, for small and large files apart.
#[test]
#[ignore = "measurement: writes gigabytes, run with --release --ignored --nocapture"]
fn walk_hash_and_seal() {
    let data = dataset();
    eprintln!(
        "bench: {} logical CPUs; {} files, small {:.0} MiB, large {:.0} MiB",
        cores(),
        data.files,
        data.small_bytes as f64 / MIB as f64,
        data.large_bytes as f64 / MIB as f64
    );
    let fs = LocalFs::new(&data.root).expect("local fs");
    for run in 1..=2 {
        let started = Instant::now();
        let files = walk(&fs);
        let took = started.elapsed();
        eprintln!(
            "bench: walk {run}: {} files in {:.3} s ({:.0} files/s)",
            files.len(),
            took.as_secs_f64(),
            per_s(files.len() as u64, took)
        );
    }
    let files = walk(&fs);
    let keys = keys();
    let (small, large): (Vec<_>, Vec<_>) = files.iter().partition(|(_, size)| *size < CHUNK_SIZE);
    let jobs = |set: &[&(Vec<String>, u64)]| -> (Vec<HashJob>, u64) {
        let bytes = set.iter().map(|(_, s)| *s).sum();
        let jobs = set
            .iter()
            .map(|(p, _)| HashJob::whole(p.clone(), Generation(1)))
            .collect();
        (jobs, bytes)
    };
    let (small_jobs, small_bytes) = jobs(&small);
    let (large_jobs, large_bytes) = jobs(&large);
    // One pass untimed first: the first open of a freshly written file pays for the virus
    // scanner on Windows, which would count against whichever width runs first.
    let _ = hash_many(&fs, &small_jobs, &keys, 8, &|| false);
    for width in widths() {
        for (label, set, bytes) in [
            ("small", &small_jobs, small_bytes),
            ("large", &large_jobs, large_bytes),
        ] {
            if set.is_empty() {
                continue;
            }
            let started = Instant::now();
            let results = hash_many(&fs, set, &keys, width, &|| false);
            let took = started.elapsed();
            assert!(results.iter().all(Result::is_ok), "every file hashed");
            eprintln!(
                "bench: hash {label} width {width:>2}: {} files, {:.3} s, {:.0} files/s, {:.0} MiB/s",
                set.len(),
                took.as_secs_f64(),
                per_s(set.len() as u64, took),
                mib_s(bytes, took)
            );
        }
    }
    // Sealing reads each chunk again and encrypts it: what the upload's sealing threads do.
    if let Some(job) = large_jobs.first() {
        let hashed = hash_many(&fs, std::slice::from_ref(job), &keys, 1, &|| false)
            .pop()
            .expect("one result")
            .expect("hashed");
        let key = keys.get(&1).expect("generation 1");
        let chunks = hashed.chunks.len();
        for width in widths() {
            let started = Instant::now();
            std::thread::scope(|scope| {
                for t in 0..width {
                    let (fs, hashed, path) = (&fs, &hashed, &job.path);
                    scope.spawn(move || {
                        let mut entropy = OsEntropy;
                        for index in (t..chunks).step_by(width) {
                            seal_chunk(
                                fs,
                                path,
                                index as u64,
                                &hashed.chunks[index],
                                key,
                                &mut entropy,
                            )
                            .expect("sealed");
                        }
                    });
                }
            });
            let took = started.elapsed();
            eprintln!(
                "bench: seal width {width:>2}: {chunks} chunks of 4 MiB, {:.3} s, {:.0} MiB/s",
                took.as_secs_f64(),
                mib_s(hashed.stat.size, took)
            );
        }
    }
}

// ------------------------------------------------------------------------------------------
// First sync through the engine against the real server
// ------------------------------------------------------------------------------------------

struct Running {
    stop: tokio::sync::oneshot::Sender<()>,
    task: tokio::task::JoinHandle<std::io::Result<()>>,
    app: hangar_drive_server::app::AppState,
}

/// The server as the binary runs it, in this process, on a free port of `localhost`.
struct BenchServer {
    runtime: tokio::runtime::Runtime,
    url: String,
    running: Option<Running>,
}

impl BenchServer {
    fn start(data_dir: &Path, uploads_per_minute: u32) -> Self {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .max_blocking_threads(hangar_drive_server::MAX_BLOCKING_THREADS)
            .enable_all()
            .build()
            .expect("runtime");
        let ip = ("localhost", 0)
            .to_socket_addrs()
            .expect("localhost resolves")
            .next()
            .expect("an address for localhost")
            .ip();
        let listener = runtime
            .block_on(tokio::net::TcpListener::bind(SocketAddr::new(ip, 0)))
            .expect("listen");
        let port = listener.local_addr().expect("local address").port();
        let url = format!("http://localhost:{port}/");
        let vars: Vec<(&str, String)> = vec![
            (DATA_DIR_VAR, data_dir.display().to_string()),
            (PORT_VAR, port.to_string()),
            (PUBLIC_URL_VAR, url.clone()),
            (SHUTDOWN_GRACE_VAR, "2".into()),
            (
                UPLOADS_PER_MINUTE_VAR,
                uploads_per_minute.min(12_000).to_string(),
            ),
        ];
        let mut config = Config::from_lookup(|name| {
            vars.iter()
                .find(|(k, _)| *k == name)
                .map(|(_, v)| OsString::from(v))
        })
        .expect("server configuration");
        // Above 12000 the server's configuration refuses the value; set on the parsed
        // configuration it lifts the limit out of the way, to find the client's own ceiling.
        config.uploads_per_minute = uploads_per_minute;
        config.concurrency.uploads_per_account = env_usize(
            "HANGAR_DRIVE_BENCH_UPLOADS_PER_ACCOUNT",
            config.concurrency.uploads_per_account as usize,
        ) as u32;
        let server = runtime
            .block_on(hangar_drive_server::build(&config, Deps::default()))
            .expect("server build");
        let app = server.app.clone();
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let task = runtime.spawn(hangar_drive_server::serve(server, listener, async move {
            let _ = stopped.await;
        }));
        Self {
            runtime,
            url,
            running: Some(Running { stop, task, app }),
        }
    }

    fn invite(&self) -> String {
        let running = self.running.as_ref().expect("server running");
        let (token, _) = self
            .runtime
            .block_on(hangar_drive_server::service::accounts::create_invite(
                &running.app.db,
                running.app.now_ms(),
                7,
            ))
            .expect("invite");
        hangar_drive_server::links::invite_link(&self.url, &token, &running.app.server_id, None)
    }
}

impl Drop for BenchServer {
    fn drop(&mut self) {
        if let Some(running) = self.running.take() {
            let _ = running.stop.send(());
            let _ = self.runtime.block_on(async {
                tokio::time::timeout(Duration::from_secs(10), running.task).await
            });
        }
    }
}

#[derive(Clone, Default)]
struct SystemClock;

impl Clock for SystemClock {
    fn now_ms(&self) -> i64 {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis());
        i64::try_from(now).unwrap_or(i64::MAX)
    }
}

#[derive(Clone, Default)]
struct FakeKeychain(Rc<std::cell::RefCell<BTreeMap<String, Vec<u8>>>>);

impl Keychain for FakeKeychain {
    fn load(&self, key: &str) -> Result<Option<Zeroizing<Vec<u8>>>, KeychainError> {
        Ok(self.0.borrow().get(key).map(|v| Zeroizing::new(v.clone())))
    }
    fn store(&mut self, key: &str, secret: &[u8]) -> Result<(), KeychainError> {
        self.0.borrow_mut().insert(key.to_owned(), secret.to_vec());
        Ok(())
    }
    fn delete(&mut self, key: &str) -> Result<(), KeychainError> {
        self.0.borrow_mut().remove(key);
        Ok(())
    }
}

/// Whether every folder of the snapshot is up to date with nothing left to prepare.
fn all_done(core: &EngineCore) -> bool {
    let snap = core.snapshot();
    !snap.folders.is_empty()
        && snap
            .folders
            .iter()
            .all(|f| f.status == FolderStatus::UpToDate && f.phase == FolderPhase::Idle)
        && !core.has_more_work()
}

/// A whole first sync: the account, the folder(s), then the engine's loop as the app runs it
/// (a pass right after a pass that left work) until every folder is up to date. Reports when
/// the walk ended, when hashing ended and when the last upload was committed.
#[test]
#[ignore = "measurement: writes gigabytes, run with --release --ignored --nocapture"]
fn first_sync() {
    let data = dataset();
    clear_markers(&data.root);
    let folders = env_usize("HANGAR_DRIVE_BENCH_FOLDERS", 1);
    let rate = env_usize("HANGAR_DRIVE_BENCH_UPLOADS_PER_MINUTE", 12_000) as u32;
    let run = RunDir {
        dir: data.base.join(format!("run-{}", std::process::id())),
        root: data.root.clone(),
    };
    let run_dir = run.dir.clone();
    let _ = std::fs::remove_dir_all(&run_dir);
    std::fs::create_dir_all(run_dir.join("index")).expect("index directory");
    let server_dir = std::env::var_os("HANGAR_DRIVE_BENCH_SERVER_DIR").map_or_else(
        || run_dir.join("server"),
        |dir| PathBuf::from(dir).join(format!("server-{}", std::process::id())),
    );
    let server = BenchServer::start(&server_dir, rate);
    let store = SqliteStore::open(&run_dir.join("index").join("index.sqlite3")).expect("index");
    let ports = EnginePorts {
        store: Box::new(store),
        keychain: Box::new(FakeKeychain::default()),
        clock: Box::new(SystemClock),
        entropy: Box::new(OsEntropy),
        fs: real_fs_factory(),
        server: real_server_factory(),
        roots: real_root_check(),
    };
    let mut core = EngineCore::open(ports, EngineSettings::default()).expect("engine");
    let ApiResult::Ok(code) = core
        .begin_account(&server.invite(), "Bench")
        .expect("begin")
    else {
        panic!("the invite was refused");
    };
    let group = code.groups[code.check_group as usize - 1].clone();
    assert!(core.confirm_recovery_group(&group).expect("account"));
    let roots: Vec<PathBuf> = if folders <= 1 {
        vec![data.root.clone()]
    } else {
        (0..PARTS)
            .map(|p| data.root.join(format!("p{p}")))
            .collect()
    };
    let mut ids = Vec::new();
    let started = Instant::now();
    for (i, root) in roots.iter().enumerate() {
        ids.push(
            core.add_folder(&root.to_string_lossy(), &format!("Bench {i}"))
                .expect("a folder"),
        );
    }
    eprintln!(
        "bench: first sync of {} files ({:.0} MiB) as {} folder(s), server at {} uploads/min, {} CPUs",
        data.files,
        (data.small_bytes + data.large_bytes) as f64 / MIB as f64,
        roots.len(),
        rate,
        cores()
    );
    let walked = Cell::new(None::<Duration>);
    let hashed = Cell::new(None::<Duration>);
    let mut passes = 0u64;
    let mut last_report = Instant::now();
    let limit = Duration::from_secs(env_usize("HANGAR_DRIVE_BENCH_LIMIT_S", 3600) as u64);
    let stop_after_hash =
        std::env::var("HANGAR_DRIVE_BENCH_STOP_AFTER_HASH").is_ok_and(|v| v == "1");
    loop {
        let _ = core.tick();
        passes += 1;
        let snap = core.snapshot();
        let scanning = snap
            .folders
            .iter()
            .any(|f| f.phase == FolderPhase::Scanning || f.file_count.is_none());
        let preparing = snap
            .folders
            .iter()
            .any(|f| matches!(f.phase, FolderPhase::Preparing { .. }));
        if walked.get().is_none() && !scanning {
            walked.set(Some(started.elapsed()));
        }
        if walked.get().is_some() && hashed.get().is_none() && !preparing {
            hashed.set(Some(started.elapsed()));
            if stop_after_hash {
                break;
            }
        }
        if all_done(&core) {
            break;
        }
        if last_report.elapsed() > Duration::from_secs(10) {
            last_report = Instant::now();
            eprintln!(
                "bench:   {:>6.1} s, pass {passes}: {:?}",
                started.elapsed().as_secs_f64(),
                snap.folders
                    .iter()
                    .map(|f| (f.status, f.phase))
                    .collect::<Vec<_>>()
            );
        }
        assert!(started.elapsed() < limit, "the first sync took too long");
        if !core.has_more_work() {
            // The app's loop pauses after a pass without more work; a short wait stands in
            // for the watcher's wake-up.
            std::thread::sleep(Duration::from_millis(20));
        } else {
            core.note_continuation();
        }
    }
    let total = started.elapsed();
    let bytes = data.small_bytes + data.large_bytes;
    let at = |c: &Cell<Option<Duration>>| c.get().map_or(f64::NAN, |d| d.as_secs_f64());
    if stop_after_hash {
        eprintln!(
            "bench: preparation done in {:.1} s ({passes} passes): walk until {:.1} s; {:.0} files/s, {:.1} MiB/s hashed",
            total.as_secs_f64(),
            at(&walked),
            per_s(data.files, total),
            mib_s(bytes, total)
        );
        drop(core);
        drop(server);
        drop(run);
        return;
    }
    // Every file is on the server: the head tree of each folder lists them all.
    let mut on_server = 0usize;
    for id in &ids {
        let timeline = core.get_timeline(id, 1).expect("timeline");
        let head = timeline.entries.first().expect("a head").id.clone();
        let tree = core.get_tree_at(id, &head).expect("tree");
        on_server += tree
            .nodes
            .iter()
            .filter(|n| matches!(n.kind, hangar_drive_sync::api::TreeNodeKind::File))
            .count();
    }
    assert_eq!(on_server as u64, data.files, "every file on the server");
    eprintln!(
        "bench: first sync done in {:.1} s ({passes} passes): walk until {:.1} s, hashing until {:.1} s; {:.0} files/s, {:.1} MiB/s overall",
        total.as_secs_f64(),
        at(&walked),
        at(&hashed),
        per_s(data.files, total),
        mib_s(bytes, total)
    );
    drop(core);
    drop(server);
    drop(run);
    if !keep() {
        let _ = std::fs::remove_dir_all(&server_dir);
    }
}

// ------------------------------------------------------------------------------------------
// How long a command waits for the engine thread while it prepares a large folder
// ------------------------------------------------------------------------------------------

/// One command of [`command_latency`]: when it was sent, how long it waited for the engine
/// thread, and what the folder showed then.
struct Probe {
    at: Duration,
    waited: Duration,
    phase: &'static str,
}

fn phase_label(phase: &FolderPhase, file_count: Option<u64>) -> &'static str {
    match phase {
        FolderPhase::Scanning => "walk",
        FolderPhase::Preparing { .. } => "prepare",
        FolderPhase::Waiting { .. } => "wait",
        FolderPhase::Idle if file_count.is_none() => "walk",
        FolderPhase::Idle => "upload",
    }
}

fn quantile(sorted: &[Duration], q: f64) -> Duration {
    if sorted.is_empty() {
        return Duration::ZERO;
    }
    let at = ((sorted.len() - 1) as f64 * q).round() as usize;
    sorted[at.min(sorted.len() - 1)]
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

/// The app's engine thread ([`Engine::spawn`], 5 s pause, live progress) syncs the data set as
/// one new folder, while this thread sends a command every `HANGAR_DRIVE_BENCH_PROBE_MS` (default
/// 1000 ms) after the last answer, as a person clicking in the window would, and measures how long
/// each waits until the engine thread starts it. The command itself does nothing, so the figures
/// are the engine's answer time alone. Ends when the preparation is over (every file hashed), or
/// with `HANGAR_DRIVE_BENCH_LATENCY_FULL=1` when the first sync is done, or at
/// `HANGAR_DRIVE_BENCH_LIMIT_S` with what it measured so far.
#[test]
#[ignore = "measurement: writes gigabytes, run with --release --ignored --nocapture"]
fn command_latency() {
    use hangar_drive_sync::api::BackendEvent;
    use hangar_drive_sync::engine::Engine;

    let data = dataset();
    clear_markers(&data.root);
    let rate = env_usize("HANGAR_DRIVE_BENCH_UPLOADS_PER_MINUTE", 12_000) as u32;
    let full = std::env::var("HANGAR_DRIVE_BENCH_LATENCY_FULL").is_ok_and(|v| v == "1");
    let run = RunDir {
        dir: data.base.join(format!("run-{}", std::process::id())),
        root: data.root.clone(),
    };
    let run_dir = run.dir.clone();
    let _ = std::fs::remove_dir_all(&run_dir);
    std::fs::create_dir_all(run_dir.join("index")).expect("index directory");
    let server = BenchServer::start(&run_dir.join("server"), rate);
    let invite = server.invite();
    let index = run_dir.join("index").join("index.sqlite3");
    let root = data.root.to_string_lossy().into_owned();
    let (handle, events) = Engine::spawn(
        move || {
            let ports = EnginePorts {
                store: Box::new(SqliteStore::open(&index)?),
                keychain: Box::new(FakeKeychain::default()),
                clock: Box::new(SystemClock),
                entropy: Box::new(OsEntropy),
                fs: real_fs_factory(),
                server: real_server_factory(),
                roots: real_root_check(),
            };
            let mut core = EngineCore::open(ports, EngineSettings::default())?;
            let ApiResult::Ok(code) = core.begin_account(&invite, "Bench")? else {
                panic!("the invite was refused");
            };
            let group = code.groups[code.check_group as usize - 1].clone();
            assert!(core.confirm_recovery_group(&group)?);
            core.add_folder(&root, "Bench")?;
            Ok(core)
        },
        Duration::from_secs(5),
    )
    .expect("engine");
    eprintln!(
        "bench: command latency over {} files ({:.0} MiB), {} CPUs",
        data.files,
        (data.small_bytes + data.large_bytes) as f64 / MIB as f64,
        cores()
    );
    let limit = Duration::from_secs(env_usize("HANGAR_DRIVE_BENCH_LIMIT_S", 3600) as u64);
    let started = Instant::now();
    let mut probes: Vec<Probe> = Vec::new();
    let mut phase = "walk";
    let mut prepared = false;
    let mut done = false;
    let mut walked = None::<Duration>;
    let mut hashed = None::<Duration>;
    let pause = Duration::from_millis(env_usize("HANGAR_DRIVE_BENCH_PROBE_MS", 1000) as u64);
    let mut last_report = Instant::now();
    let mut files_done = 0u64;
    while !done {
        // A run that reaches the limit reports what it measured so far.
        if started.elapsed() >= limit {
            eprintln!("bench: stopped at the limit of {} s", limit.as_secs());
            break;
        }
        std::thread::sleep(pause);
        let sent = Instant::now();
        let begun = handle.call(|_| Instant::now()).expect("engine answers");
        probes.push(Probe {
            at: sent - started,
            waited: begun.saturating_duration_since(sent),
            phase,
        });
        for event in events.try_iter() {
            let BackendEvent::Snapshot { snapshot } = event else {
                continue;
            };
            let Some(folder) = snapshot.folders.first() else {
                continue;
            };
            phase = phase_label(&folder.phase, folder.file_count);
            if let FolderPhase::Preparing { files_done: n, .. } = folder.phase {
                files_done = n;
            }
            if phase != "walk" && walked.is_none() {
                walked = Some(started.elapsed());
            }
            prepared |= matches!(folder.phase, FolderPhase::Preparing { .. });
            let preparing = phase == "walk" || phase == "prepare";
            if prepared && !preparing && hashed.is_none() {
                hashed = Some(started.elapsed());
                done |= !full;
            }
            // The first snapshots show the new folder as up to date before its first walk.
            done |= hashed.is_some()
                && folder.status == FolderStatus::UpToDate
                && folder.phase == FolderPhase::Idle;
        }
        if last_report.elapsed() > Duration::from_secs(30) {
            last_report = Instant::now();
            eprintln!(
                "bench:   {:>6.1} s: {phase}, {files_done} files hashed",
                started.elapsed().as_secs_f64()
            );
        }
    }
    let total = started.elapsed();
    eprintln!(
        "bench: ran {:.1} s: walk until {:.1} s, hashing until {:.1} s; {} commands",
        total.as_secs_f64(),
        walked.map_or(f64::NAN, |d| d.as_secs_f64()),
        hashed.map_or(f64::NAN, |d| d.as_secs_f64()),
        probes.len()
    );
    let mut labels: Vec<&str> = vec!["all"];
    for p in &probes {
        if !labels.contains(&p.phase) {
            labels.push(p.phase);
        }
    }
    for label in labels {
        let mut waits: Vec<Duration> = probes
            .iter()
            .filter(|p| label == "all" || p.phase == label)
            .map(|p| p.waited)
            .collect();
        waits.sort();
        let over = |bound: u64| {
            waits
                .iter()
                .filter(|w| **w > Duration::from_millis(bound))
                .count()
        };
        eprintln!(
            "bench: wait {label:>7}: n {:>5}, p50 {:>6.0} ms, p90 {:>6.0} ms, p99 {:>6.0} ms, max {:>6.0} ms; over 100 ms {}, over 250 ms {}, over 1 s {}",
            waits.len(),
            ms(quantile(&waits, 0.5)),
            ms(quantile(&waits, 0.9)),
            ms(quantile(&waits, 0.99)),
            ms(waits.last().copied().unwrap_or_default()),
            over(100),
            over(250),
            over(1000)
        );
    }
    let mut longest: Vec<&Probe> = probes.iter().collect();
    longest.sort_by_key(|p| std::cmp::Reverse(p.waited));
    for p in longest.iter().take(10) {
        eprintln!(
            "bench:   {:>7.0} ms at {:>6.1} s ({})",
            ms(p.waited),
            p.at.as_secs_f64(),
            p.phase
        );
    }
    drop(handle);
    drop(events);
    drop(server);
    drop(run);
}
