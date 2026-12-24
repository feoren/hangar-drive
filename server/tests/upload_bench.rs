//! Measurement of the server's upload path: how many small objects one account stores a second
//! with 1, 4, 8 or more uploads in flight, over keep-alive connections on `127.0.0.1`. The real
//! server with its real object store and SQLite as shipped (WAL, `synchronous = FULL`); the
//! upload rate limit is lifted out of the way, so the disk path is what is measured.
//!
//! `#[ignore]`d: its output is numbers, not a verdict. Run it with
//!
//! ```text
//! cargo test -p hangar-drive-server --release --test upload_bench -- --ignored --nocapture
//! ```
//!
//! - `HANGAR_DRIVE_BENCH_OBJECTS`: objects per width (default 4000).
//! - `HANGAR_DRIVE_BENCH_OBJECT_BYTES`: plaintext bytes per object (default 4096).
//! - `HANGAR_DRIVE_BENCH_WIDTHS`: uploads in flight to compare (default `1,4,8,16`).
//! - `HANGAR_DRIVE_BENCH_WAIT_S`: seconds between the installs and settling them
//!   (`settling_and_replaying_the_intake_log`, default 45).
//!
//! A run longer than a minute also prints the rate of each half minute: once the background
//! work flushes the files of the intake log, it shares the disk with the uploads.

mod common;

use std::time::{Duration, Instant};

use common::*;
use hangar_drive_protocol::api::object_path;
use hangar_drive_protocol::ids::{AccountId, FolderId, ObjectId};
use hangar_drive_protocol::object::ObjectType;
use hangar_drive_server::config::{Concurrency, Config, Limits};
use hangar_drive_server::store::{FsStore, IntakeOptions, ObjectKey, ObjectStore};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

fn env_usize(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(default)
}

fn widths() -> Vec<usize> {
    std::env::var("HANGAR_DRIVE_BENCH_WIDTHS")
        .ok()
        .map(|v| {
            v.split(',')
                .filter_map(|w| w.trim().parse().ok())
                .filter(|w| *w > 0)
                .collect()
        })
        .unwrap_or_else(|| vec![1, 4, 8, 16])
}

/// One keep-alive HTTP/1.1 connection that sends uploads one after the other.
struct Conn {
    stream: TcpStream,
    buf: Vec<u8>,
    token: String,
}

impl Conn {
    async fn open(addr: std::net::SocketAddr, token: String) -> Self {
        let stream = TcpStream::connect(addr).await.unwrap();
        stream.set_nodelay(true).unwrap();
        Self {
            stream,
            buf: Vec::with_capacity(4096),
            token,
        }
    }

    /// Sends one upload and returns the reply's status.
    async fn put(&mut self, path: &str, body: &[u8]) -> u16 {
        let head = format!(
            "PUT {path} HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {}\r\n\
             Content-Type: application/octet-stream\r\nContent-Length: {}\r\n\r\n",
            self.token,
            body.len()
        );
        self.stream.write_all(head.as_bytes()).await.unwrap();
        self.stream.write_all(body).await.unwrap();
        let mut chunk = [0u8; 4096];
        loop {
            if let Some(end) = self.buf.windows(4).position(|w| w == b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&self.buf[..end]).to_ascii_lowercase();
                let status: u16 = head.split_whitespace().nth(1).unwrap().parse().unwrap();
                let len: usize = head
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length:"))
                    .map_or(0, |v| v.trim().parse().unwrap());
                while self.buf.len() < end + 4 + len {
                    let n = self.stream.read(&mut chunk).await.unwrap();
                    assert!(n > 0, "the server closed the connection");
                    self.buf.extend_from_slice(&chunk[..n]);
                }
                if status >= 400 {
                    panic!(
                        "upload refused: {status} {}",
                        String::from_utf8_lossy(&self.buf[end + 4..end + 4 + len])
                    );
                }
                self.buf.drain(..end + 4 + len);
                return status;
            }
            let n = self.stream.read(&mut chunk).await.unwrap();
            assert!(n > 0, "the server closed the connection");
            self.buf.extend_from_slice(&chunk[..n]);
        }
    }
}

fn lift_upload_rate(config: &mut Config) {
    // Above 12000 the configuration's parser refuses the value; set here it takes the rate
    // limit out of the way, so the disk path is what is measured.
    config.uploads_per_minute = 100_000_000;
}

fn quantile(sorted: &[Duration], q: f64) -> Duration {
    if sorted.is_empty() {
        return Duration::ZERO;
    }
    let i = ((sorted.len() - 1) as f64 * q).round() as usize;
    sorted[i.min(sorted.len() - 1)]
}

async fn run(width: usize, objects: usize, bytes: usize) {
    let name = format!("bench-upload-{width}");
    let mut server = TestServer::with(
        &name,
        Options {
            limits: Limits::for_quota(1 << 40),
            concurrency: Concurrency {
                uploads_per_account: u32::try_from(width.max(8)).unwrap(),
                ..Concurrency::default()
            },
            configure: Some(lift_upload_rate),
            ..Options::default()
        },
    )
    .await;
    let device = Device::new();
    let account = Account::create(&server, &device, &[]).await;
    let client = account.sign_in(&server, &device).await;
    let token = client.token.clone().unwrap();
    let folder = FolderId::from_bytes(random());
    // Bodies made up front, so the clock only runs for the uploads.
    let per_worker = objects.div_ceil(width);
    let mut work: Vec<Vec<(String, Vec<u8>)>> = (0..width)
        .map(|_| {
            (0..per_worker)
                .map(|_| {
                    let id = ObjectId::from_bytes(random());
                    (object_path(&folder, &id), blob(ObjectType::Chunk, bytes))
                })
                .collect()
        })
        .collect();
    let mut conns = Vec::new();
    for _ in 0..width {
        conns.push(Conn::open(server.addr, token.clone()).await);
    }
    let started = Instant::now();
    let mut tasks = Vec::new();
    for (mut conn, items) in conns.into_iter().zip(work.drain(..)) {
        tasks.push(tokio::spawn(async move {
            let mut took = Vec::with_capacity(items.len());
            for (path, body) in items {
                let t = Instant::now();
                assert_eq!(conn.put(&path, &body).await, 201);
                took.push((t.elapsed(), started.elapsed()));
            }
            took
        }));
    }
    let mut took = Vec::new();
    for task in tasks {
        took.extend(task.await.unwrap());
    }
    let total = started.elapsed();
    if total > Duration::from_secs(60) {
        let mut halves = vec![0u32; total.as_secs() as usize / 30 + 1];
        for (_, at) in &took {
            halves[at.as_secs() as usize / 30] += 1;
        }
        // The last one is not a whole half minute.
        halves.pop();
        let rates: Vec<String> = halves.iter().map(|n| (n / 30).to_string()).collect();
        eprintln!(
            "bench: width {width:>2}: objects/s per half minute: {}",
            rates.join(" ")
        );
    }
    let mut took: Vec<Duration> = took.into_iter().map(|(took, _)| took).collect();
    took.sort();
    let stored: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM objects")
        .fetch_one(&server.app.db)
        .await
        .unwrap();
    assert_eq!(stored as usize, took.len(), "every upload has its row");
    eprintln!(
        "bench: uploads width {width:>2}: {} objects of {} B in {:.2} s, {:.0} objects/s; \
         latency p50 {:.1} ms, p90 {:.1} ms, p99 {:.1} ms, max {:.1} ms",
        took.len(),
        blob(ObjectType::Chunk, bytes).len(),
        total.as_secs_f64(),
        took.len() as f64 / total.as_secs_f64(),
        quantile(&took, 0.5).as_secs_f64() * 1000.0,
        quantile(&took, 0.9).as_secs_f64() * 1000.0,
        quantile(&took, 0.99).as_secs_f64() * 1000.0,
        took.last().copied().unwrap_or_default().as_secs_f64() * 1000.0,
    );
    server.stop().await.unwrap();
    let _ = std::fs::remove_dir_all(data_dir_of(&name));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "measurement: run with --release --ignored --nocapture"]
async fn uploads_per_second() {
    let objects = env_usize("HANGAR_DRIVE_BENCH_OBJECTS", 4000);
    let bytes = env_usize("HANGAR_DRIVE_BENCH_OBJECT_BYTES", 4096);
    for width in widths() {
        run(width, objects, bytes).await;
    }
}

/// How long the background work needs to flush what the intake log protects, and how long a
/// start needs to write it again. The store alone, without HTTP and database.
#[test]
#[ignore = "measurement: run with --release --ignored --nocapture"]
fn settling_and_replaying_the_intake_log() {
    let objects = env_usize("HANGAR_DRIVE_BENCH_OBJECTS", 4000);
    let bytes = env_usize("HANGAR_DRIVE_BENCH_OBJECT_BYTES", 4096);
    let wait = env_usize("HANGAR_DRIVE_BENCH_WAIT_S", 45);
    let dir = data_dir("bench-settle");
    let intake = dir.join("intake");
    let options = IntakeOptions {
        segment_records: usize::MAX,
        rotate_after: Duration::ZERO,
        settle_after: Duration::ZERO,
        max_records: usize::MAX,
        job: false,
        ..IntakeOptions::default()
    };
    let open = |sizes| {
        let mut store = FsStore::open(dir.join("objects"), dir.join("staging")).unwrap();
        let left = FsStore::left_over(&intake).unwrap();
        store
            .start_intake(&intake, left, &sizes, &[], options.clone())
            .unwrap();
        store
    };
    let store = open(Default::default());
    let (account, folder) = (
        AccountId::from_bytes(random()),
        FolderId::from_bytes(random()),
    );
    let keys: Vec<ObjectKey> = (0..objects)
        .map(|_| ObjectKey {
            account,
            folder,
            id: ObjectId::from_bytes(random()),
        })
        .collect();
    let body = blob(ObjectType::Chunk, bytes);
    let started = Instant::now();
    std::thread::scope(|scope| {
        for part in keys.chunks(objects.div_ceil(32)) {
            let (store, body) = (&store, &body);
            scope.spawn(move || {
                for key in part {
                    let staged = store.staging_path().unwrap();
                    std::fs::write(&staged, body).unwrap();
                    store.install(&staged, key).unwrap();
                }
            });
        }
    });
    eprintln!(
        "bench: {objects} objects installed by 32 threads in {:.1} s",
        started.elapsed().as_secs_f64()
    );
    drop(store);
    let sizes = keys.iter().map(|k| (*k, body.len() as u64)).collect();
    let started = Instant::now();
    let store = open(sizes);
    eprintln!(
        "bench: a start wrote {objects} objects again in {:.2} s",
        started.elapsed().as_secs_f64()
    );
    std::thread::sleep(Duration::from_secs(wait as u64));
    let started = Instant::now();
    store.maintain(&std::sync::atomic::AtomicBool::new(false));
    assert_eq!(store.intake_segments(), 1);
    let took = started.elapsed().as_secs_f64();
    eprintln!(
        "bench: settled {objects} objects {wait} s later in {took:.1} s, {:.0} objects/s",
        objects as f64 / took
    );
    let _ = std::fs::remove_dir_all(&dir);
}
