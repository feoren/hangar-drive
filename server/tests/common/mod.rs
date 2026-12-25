//! Helpers for the integration tests: a server on a real socket with a manual clock and a
//! fake disk, a minimal HTTP/1.1 client, and devices that build real signed log entries and
//! commits with the crypto crate. Test data lives under `tests/.tmp/` of the repository.

#![allow(dead_code)]

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use hangar_drive_crypto::commit::{ChainEntry, Commit, CommitContent, DeltaDigest, SignedCommit};
use hangar_drive_crypto::devicelog::{AccountState, EntryKind, LogDevice};
use hangar_drive_crypto::epoch::{self, AccountSecret};
use hangar_drive_crypto::identity::DeviceIdentity;
use hangar_drive_crypto::object::blob_len;
use hangar_drive_crypto::{Entropy, OsEntropy};
use hangar_drive_protocol::api::*;
use hangar_drive_protocol::ids::*;
use hangar_drive_protocol::object::ObjectType;
use hangar_drive_server::app::AppState;
use hangar_drive_server::clock::ManualClock;
use hangar_drive_server::config::{Concurrency, Config, Limits};
use hangar_drive_server::disk::FixedDiskSpace;
use hangar_drive_server::http::ratelimit::RateLimiter;
use hangar_drive_server::{Deps, Server};
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

pub const START_MS: u64 = 1_800_000_000_000;
pub const DAY_MS: u64 = 86_400_000;
/// The base URL the test devices sign their session proofs for.
pub const TEST_URL: &str = "https://drive.example/";

pub fn random<const N: usize>() -> [u8; N] {
    let mut bytes = [0u8; N];
    OsEntropy.fill(&mut bytes).unwrap();
    bytes
}

/// A fresh data folder under the repository's `tests/.tmp/`.
pub fn data_dir(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../tests/.tmp/server-it")
        .join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// The data folder of a test server, without clearing it.
pub fn data_dir_of(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../tests/.tmp/server-it")
        .join(name)
}

pub struct Options {
    pub limits: Limits,
    pub limiter: RateLimiter,
    pub trusted: &'static str,
    pub header_timeout: Option<Duration>,
    pub tls: bool,
    pub concurrency: Concurrency,
    /// `HANGAR_DRIVE_PUBLIC_URL`, which `serve` needs; the test devices sign for [`TEST_URL`].
    pub public_url: &'static str,
    /// Wraps the object store (`Deps::store_layer`).
    pub store_layer: Option<hangar_drive_server::StoreLayer>,
    /// Test hooks (`Deps::hooks`).
    pub hooks: hangar_drive_server::app::Hooks,
    /// `HANGAR_DRIVE_UPLOADS_PER_MINUTE`, if set.
    pub uploads_per_minute: Option<u32>,
    /// The store's intake log (`Deps::intake`).
    pub intake: hangar_drive_server::store::IntakeOptions,
    /// Start on the data folder as an earlier server left it instead of on an empty one.
    pub keep_data: bool,
    /// Changes the parsed configuration last, for values its parser refuses (the upload
    /// benchmark lifts the upload rate out of the way).
    pub configure: Option<fn(&mut Config)>,
}

impl Default for Options {
    fn default() -> Self {
        let mut limits = Limits::for_quota(1 << 30);
        limits.headroom = 1 << 20;
        Self {
            limits,
            limiter: RateLimiter::new(),
            trusted: "",
            header_timeout: None,
            tls: false,
            concurrency: Concurrency::default(),
            public_url: TEST_URL,
            store_layer: None,
            hooks: Default::default(),
            uploads_per_minute: None,
            intake: Default::default(),
            keep_data: false,
            configure: None,
        }
    }
}

pub struct TestServer {
    pub addr: SocketAddr,
    pub app: AppState,
    pub clock: ManualClock,
    pub disk: Arc<FixedDiskSpace>,
    stop: Option<oneshot::Sender<()>>,
    pub task: Option<JoinHandle<std::io::Result<()>>>,
}

impl TestServer {
    pub async fn start(name: &str) -> Self {
        Self::with(name, Options::default()).await
    }

    pub async fn with(name: &str, options: Options) -> Self {
        let dir = if options.keep_data {
            data_dir_of(name)
        } else {
            data_dir(name)
        };
        let mut vars: Vec<(&str, String)> =
            vec![("HANGAR_DRIVE_DATA_DIR", dir.display().to_string())];
        if !options.trusted.is_empty() {
            vars.push(("HANGAR_DRIVE_TRUSTED_PROXIES", options.trusted.to_owned()));
        }
        if options.tls {
            let testdata = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/testdata");
            vars.push((
                "HANGAR_DRIVE_TLS_CERT",
                testdata.join("cert.pem").display().to_string(),
            ));
            vars.push((
                "HANGAR_DRIVE_TLS_KEY",
                testdata.join("key.pem").display().to_string(),
            ));
        }
        vars.push(("HANGAR_DRIVE_SHUTDOWN_GRACE_SECS", "3".into()));
        if let Some(uploads) = options.uploads_per_minute {
            vars.push(("HANGAR_DRIVE_UPLOADS_PER_MINUTE", uploads.to_string()));
        }
        vars.push(("HANGAR_DRIVE_PUBLIC_URL", options.public_url.to_owned()));
        let mut config = Config::from_lookup(|name| {
            vars.iter().find(|(k, _)| *k == name).map(|(_, v)| v.into())
        })
        .unwrap();
        config.limits = options.limits;
        config.concurrency = options.concurrency;
        if let Some(configure) = options.configure {
            configure(&mut config);
        }
        let clock = ManualClock::new(START_MS);
        let disk = Arc::new(FixedDiskSpace::new(u64::MAX / 2));
        let deps = Deps {
            clock: Arc::new(clock.clone()),
            disk: Some(disk.clone()),
            limiter: options.limiter,
            gc_job: false,
            store_layer: options.store_layer,
            hooks: options.hooks,
            intake: options.intake,
        };
        let mut server: Server = hangar_drive_server::build(&config, deps).await.unwrap();
        if let Some(timeout) = options.header_timeout {
            server = server.with_header_timeout(timeout);
        }
        let app = server.app.clone();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (stop, stopped) = oneshot::channel::<()>();
        let task = tokio::spawn(hangar_drive_server::serve(server, listener, async {
            let _ = stopped.await;
        }));
        Self {
            addr,
            app,
            clock,
            disk,
            stop: Some(stop),
            task: Some(task),
        }
    }

    pub async fn stop(&mut self) -> std::io::Result<()> {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        match self.task.take() {
            Some(task) => tokio::time::timeout(Duration::from_secs(10), task)
                .await
                .expect("the server did not stop in time")
                .unwrap(),
            None => Ok(()),
        }
    }

    pub async fn invite(&self) -> InviteToken {
        hangar_drive_server::service::accounts::create_invite(&self.app.db, self.clock.now(), 7)
            .await
            .unwrap()
            .0
    }

    /// The account's row key in the database.
    pub async fn account_pk(&self, account: &AccountId) -> i64 {
        sqlx::query_scalar("SELECT pk FROM accounts WHERE id = ?")
            .bind(account.as_bytes().as_slice())
            .fetch_one(&self.app.db)
            .await
            .unwrap()
    }

    pub async fn gc(&self) -> hangar_drive_server::service::retention::Outcome {
        hangar_drive_server::service::retention::run_step(&self.app)
            .await
            .unwrap()
    }
}

pub trait Now {
    fn now(&self) -> u64;
}

impl Now for ManualClock {
    fn now(&self) -> u64 {
        use hangar_drive_server::clock::Clock;
        self.now_ms()
    }
}

/// A reply.
#[derive(Debug)]
pub struct Reply {
    pub status: u16,
    pub headers: String,
    pub body: Vec<u8>,
}

impl Reply {
    pub fn json<T: DeserializeOwned>(&self) -> T {
        serde_json::from_slice(&self.body).unwrap_or_else(|e| {
            panic!(
                "{e}: {} {}",
                self.status,
                String::from_utf8_lossy(&self.body)
            )
        })
    }

    pub fn value(&self) -> Value {
        self.json()
    }

    /// The error code of an error reply.
    pub fn code(&self) -> ErrorCode {
        self.json::<ErrorBody>().code
    }

    pub fn header(&self, name: &str) -> Option<String> {
        self.headers.lines().find_map(|line| {
            let (k, v) = line.split_once(':')?;
            k.trim()
                .eq_ignore_ascii_case(name)
                .then(|| v.trim().to_owned())
        })
    }
}

fn dechunk(mut body: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let Some(end) = body.windows(2).position(|w| w == b"\r\n") else {
            return out;
        };
        let size = usize::from_str_radix(std::str::from_utf8(&body[..end]).unwrap().trim(), 16)
            .unwrap_or(0);
        if size == 0 {
            return out;
        }
        out.extend_from_slice(&body[end + 2..end + 2 + size]);
        body = &body[end + 2 + size + 2..];
    }
}

/// One HTTP/1.1 request on a new connection.
pub async fn raw(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, String)],
    body: &[u8],
) -> Reply {
    raw_slow(addr, method, path, headers, body, Duration::ZERO).await
}

/// [`raw`] from a slow client: it pauses `late` before each step after the head (reading the
/// interim answer, sending the body, reading the reply), as a test task on a loaded machine may.
///
/// A body is announced with `Expect: 100-continue` and sent only once the server asks for it
/// (RFC 9110, section 10.1.1). A server that refuses from the head alone (413 on a length above
/// the limit, a rate limit, a missing session) answers and closes; a body sent unasked would
/// arrive at its closed socket, which answers with a reset, and Windows drops received data
/// that was not read before a reset arrives: the test lost the 413 that way on a loaded
/// machine. Unasked, no byte arrives after the close, and the answer stays readable however
/// late it is read. Once asked, the body goes out while the reply is read, as before: should
/// the server stop reading part way, whatever answer arrived is the result.
pub async fn raw_slow(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, String)],
    body: &[u8],
    late: Duration,
) -> Reply {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let mut head = format!("{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Length: {}\r\n", body.len());
    if !body.is_empty() {
        head.push_str("Expect: 100-continue\r\n");
    }
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes()).await.unwrap();
    let (mut reader, mut writer) = stream.into_split();
    let mut reply = Vec::new();
    let mut buf = [0u8; 8192];
    let mut sender = None;
    if !body.is_empty() {
        tokio::time::sleep(late).await;
        let first = loop {
            if let Some(end) = reply.windows(4).position(|w| w == b"\r\n\r\n") {
                break Some(end);
            }
            match reader.read(&mut buf).await {
                Ok(0) | Err(_) => break None,
                Ok(n) => reply.extend_from_slice(&buf[..n]),
            }
        };
        let asked = first.is_some_and(|end| {
            String::from_utf8_lossy(&reply[..end])
                .split_whitespace()
                .nth(1)
                == Some("100")
        });
        if let (true, Some(end)) = (asked, first) {
            reply.drain(..end + 4);
            let body = body.to_vec();
            sender = Some(tokio::spawn(async move {
                tokio::time::sleep(late).await;
                // Aborted (WSAECONNABORTED) when the server closes part way; its answer counts.
                let _ = writer.write_all(&body).await;
                writer
            }));
        }
        // Otherwise the final answer came without the body asked for; it is never sent.
    }
    tokio::time::sleep(late).await;
    loop {
        match reader.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => reply.extend_from_slice(&buf[..n]),
        }
    }
    if let Some(sender) = sender {
        let _ = sender.await;
    }
    let split = reply
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("no header end");
    let head = String::from_utf8_lossy(&reply[..split]).into_owned();
    let mut body = reply[split + 4..].to_vec();
    if head
        .to_ascii_lowercase()
        .contains("transfer-encoding: chunked")
    {
        body = dechunk(&body);
    }
    let status = head.split_whitespace().nth(1).unwrap().parse().unwrap();
    Reply {
        status,
        headers: head,
        body,
    }
}

/// A client with an optional session token.
#[derive(Clone)]
pub struct Client {
    pub addr: SocketAddr,
    pub token: Option<String>,
    pub extra: Vec<(&'static str, String)>,
}

impl Client {
    pub fn new(addr: SocketAddr) -> Self {
        Self {
            addr,
            token: None,
            extra: Vec::new(),
        }
    }

    fn headers(&self, content_type: Option<&str>) -> Vec<(&str, String)> {
        let mut headers: Vec<(&str, String)> =
            self.extra.iter().map(|(k, v)| (*k, v.clone())).collect();
        if let Some(token) = &self.token {
            headers.push(("Authorization", format!("Bearer {token}")));
        }
        if let Some(ct) = content_type {
            headers.push(("Content-Type", ct.to_owned()));
        }
        headers
    }

    pub async fn get(&self, path: &str) -> Reply {
        raw(self.addr, "GET", path, &self.headers(None), b"").await
    }

    pub async fn delete(&self, path: &str) -> Reply {
        raw(self.addr, "DELETE", path, &self.headers(None), b"").await
    }

    pub async fn send<T: Serialize>(&self, method: &str, path: &str, body: &T) -> Reply {
        let body = serde_json::to_vec(body).unwrap();
        raw(
            self.addr,
            method,
            path,
            &self.headers(Some("application/json")),
            &body,
        )
        .await
    }

    pub async fn post<T: Serialize>(&self, path: &str, body: &T) -> Reply {
        self.send("POST", path, body).await
    }

    pub async fn put_bytes(&self, path: &str, body: &[u8]) -> Reply {
        raw(
            self.addr,
            "PUT",
            path,
            &self.headers(Some("application/octet-stream")),
            body,
        )
        .await
    }
}

/// A device with its keys.
pub struct Device {
    pub id: DeviceId,
    pub identity: DeviceIdentity,
    pub recovery: bool,
    pub counter: u64,
}

impl Device {
    pub fn new() -> Self {
        Self::with_recovery(false)
    }

    pub fn with_recovery(recovery: bool) -> Self {
        Self {
            id: DeviceId::from_bytes(random()),
            identity: DeviceIdentity::generate(&mut OsEntropy).unwrap(),
            recovery,
            counter: 0,
        }
    }

    pub fn log_device(&self, account: &AccountId) -> LogDevice {
        LogDevice::of(&self.identity, account, self.id, self.recovery)
    }

    pub fn next_counter(&mut self) -> u64 {
        self.counter += 1;
        self.counter
    }
}

/// An account as the test sees it: its verified log, the current epoch secret and the devices.
pub struct Account {
    pub id: AccountId,
    pub state: AccountState,
    pub secret: Option<AccountSecret>,
    pub server: Option<ServerId>,
}

impl Account {
    /// Creates the account on the server with `first` (and `others`) in the genesis entry.
    pub async fn create(server: &TestServer, first: &Device, others: &[&Device]) -> Self {
        let invite = server.invite().await;
        match Self::create_from(server, first, others, invite).await {
            Ok(account) => account,
            Err(reply) => panic!(
                "creating the account failed: {} {}",
                reply.status,
                String::from_utf8_lossy(&reply.body)
            ),
        }
    }

    /// Creates the account with `first` alone and the given invite; the refusal on error.
    pub async fn create_with_invite(
        server: &TestServer,
        first: &Device,
        invite: InviteToken,
    ) -> Result<Self, Reply> {
        Self::create_from(server, first, &[], invite).await
    }

    async fn create_from(
        server: &TestServer,
        first: &Device,
        others: &[&Device],
        invite: InviteToken,
    ) -> Result<Self, Reply> {
        let id = AccountId::from_bytes(random());
        let mut state = AccountState::new(id);
        let mut devices = vec![first.log_device(&id)];
        devices.extend(others.iter().map(|d| d.log_device(&id)));
        let genesis = state
            .next_entry(
                &first.identity,
                first.id,
                START_MS,
                EntryKind::Create { devices },
            )
            .unwrap();
        let reply = Client::new(server.addr)
            .post(
                ACCOUNTS_PATH,
                &CreateAccountRequest {
                    invite,
                    account: id,
                    genesis: Blob(genesis.clone()),
                },
            )
            .await;
        if reply.status != 201 {
            return Err(reply);
        }
        let created: CreateAccountResponse = reply.json();
        state.apply(&genesis).unwrap();
        Ok(Self {
            id,
            state,
            secret: None,
            server: Some(created.server),
        })
    }

    /// Signs in `device` and returns a client with its token.
    pub async fn sign_in(&self, server: &TestServer, device: &Device) -> Client {
        let client = Client::new(server.addr);
        let reply = client
            .post(
                CHALLENGE_PATH,
                &ChallengeRequest {
                    account: self.id,
                    device: device.id,
                },
            )
            .await;
        assert_eq!(reply.status, 200);
        let challenge: ChallengeResponse = reply.json();
        let signature = device.identity.prove_session(
            &challenge.server,
            TEST_URL,
            &self.id,
            &device.id,
            &challenge.challenge,
        );
        let reply = client
            .post(
                PROOF_PATH,
                &ProofRequest {
                    account: self.id,
                    device: device.id,
                    challenge: challenge.challenge,
                    server_url: TEST_URL.into(),
                    signature,
                    log_length: None,
                },
            )
            .await;
        assert_eq!(
            reply.status,
            200,
            "{}",
            String::from_utf8_lossy(&reply.body)
        );
        let session: SessionResponse = reply.json();
        Client {
            addr: server.addr,
            token: Some(session.token.expose_base64url().to_string()),
            extra: Vec::new(),
        }
    }

    /// Rotates the epoch through `client` (issued by `device`).
    pub async fn rotate(&mut self, client: &Client, device: &Device) -> Reply {
        let rotation = epoch::rotate(
            &self.state,
            &device.identity,
            device.id,
            START_MS,
            &mut OsEntropy,
        )
        .unwrap();
        let request = LogAppendRequest {
            entries: vec![Blob(rotation.entry.clone())],
            wraps: rotation
                .wraps
                .iter()
                .map(|(d, w)| WrappedKeyEntry {
                    device: *d,
                    data: Blob(w.clone()),
                })
                .collect(),
            device_wrap: None,
        };
        let reply = client.post(LOG_PATH, &request).await;
        if reply.status == 200 {
            self.state.apply(&rotation.entry).unwrap();
            self.secret = Some(rotation.secret);
        }
        reply
    }

    /// Adds `new` through `client` (issued by `issuer`).
    pub async fn add(&mut self, client: &Client, issuer: &Device, new: &Device) -> Reply {
        let addition = epoch::add_device(
            &self.state,
            &issuer.identity,
            issuer.id,
            START_MS,
            new.log_device(&self.id),
            self.secret.as_ref(),
            &mut OsEntropy,
        )
        .unwrap();
        let request = LogAppendRequest {
            entries: vec![Blob(addition.entry.clone())],
            wraps: Vec::new(),
            device_wrap: addition.wrap.map(|w| WrappedKeyEntry {
                device: new.id,
                data: Blob(w),
            }),
        };
        let reply = client.post(LOG_PATH, &request).await;
        if reply.status == 200 {
            self.state.apply(&addition.entry).unwrap();
        }
        reply
    }

    /// Removes `targets` and rotates through `client` (issued by `issuer`).
    pub async fn remove(
        &mut self,
        client: &Client,
        issuer: &Device,
        targets: &[DeviceId],
    ) -> Reply {
        let removal = epoch::remove_devices(
            &self.state,
            &issuer.identity,
            issuer.id,
            START_MS,
            targets,
            &mut OsEntropy,
        )
        .unwrap();
        let request = LogAppendRequest {
            entries: removal.entries.iter().cloned().map(Blob).collect(),
            wraps: removal
                .rotation
                .wraps
                .iter()
                .map(|(d, w)| WrappedKeyEntry {
                    device: *d,
                    data: Blob(w.clone()),
                })
                .collect(),
            device_wrap: None,
        };
        let reply = client.post(LOG_PATH, &request).await;
        if reply.status == 200 {
            self.state = removal.state;
            self.secret = Some(removal.rotation.secret);
        }
        reply
    }

    /// The recovery in one append call through the recovery session `client`: `recovery` adds
    /// `new`, which removes `targets` and rotates (`epoch::recover`).
    pub async fn recover(
        &mut self,
        client: &Client,
        recovery: &Device,
        new: &Device,
        targets: &[DeviceId],
    ) -> Reply {
        let recovered = epoch::recover(
            &self.state,
            &recovery.identity,
            recovery.id,
            &new.identity,
            new.log_device(&self.id),
            targets,
            self.secret.as_ref(),
            START_MS,
            &mut OsEntropy,
        )
        .unwrap();
        let request = LogAppendRequest {
            entries: recovered.entries.iter().cloned().map(Blob).collect(),
            wraps: recovered
                .rotation
                .wraps
                .iter()
                .map(|(d, w)| WrappedKeyEntry {
                    device: *d,
                    data: Blob(w.clone()),
                })
                .collect(),
            device_wrap: recovered.device_wrap.map(|w| WrappedKeyEntry {
                device: new.id,
                data: Blob(w),
            }),
        };
        let reply = client.post(LOG_PATH, &request).await;
        if reply.status == 200 {
            self.state = recovered.state;
            self.secret = Some(recovered.rotation.secret);
        }
        reply
    }

    pub fn head(&self) -> LogHead {
        self.state.head().unwrap()
    }
}

/// A blob with a valid header and a valid Padmé length for a plaintext of `len` bytes. The
/// server cannot open objects, so random contents are as good as real ones here.
pub fn blob(kind: ObjectType, len: usize) -> Vec<u8> {
    let total = blob_len(len).unwrap();
    let mut bytes = vec![0u8; total];
    OsEntropy.fill(&mut bytes).unwrap();
    bytes[0] = 1;
    bytes[1..5].copy_from_slice(&1u32.to_be_bytes());
    bytes[5] = kind.to_byte();
    bytes
}

/// An object to upload: ID and blob.
pub struct Obj {
    pub id: ObjectId,
    pub blob: Vec<u8>,
}

impl Obj {
    pub fn new(kind: ObjectType, len: usize) -> Self {
        Self {
            id: ObjectId::from_bytes(random()),
            blob: blob(kind, len),
        }
    }

    pub fn size(&self) -> u64 {
        self.blob.len() as u64
    }

    /// What the object counts for in quota and budget: at least one block of the disk.
    pub fn charge(&self) -> u64 {
        self.size().max(4096)
    }
}

pub async fn upload(client: &Client, folder: &FolderId, obj: &Obj) -> Reply {
    let reply = client
        .put_bytes(&object_path(folder, &obj.id), &obj.blob)
        .await;
    if reply.status >= 400 {
        eprintln!(
            "upload refused: {} {}",
            reply.status,
            String::from_utf8_lossy(&reply.body)
        );
    }
    reply
}

/// The folder as the test tracks it: its chain.
pub struct Folder {
    pub id: FolderId,
    pub head: Option<(SignedCommit, u64)>,
}

impl Folder {
    pub fn new() -> Self {
        Self {
            id: FolderId::from_bytes(random()),
            head: None,
        }
    }

    pub fn entry(&self) -> Option<ChainEntry> {
        self.head.as_ref().map(|(c, seq)| ChainEntry {
            commit: c.id,
            height: c.commit.height,
            sequence: *seq,
            generation: c.commit.generation,
            log_index: c.commit.log_head.index,
        })
    }

    /// The next normal commit by `device` (first commit if there is no head) with an empty
    /// delta.
    pub fn next(&self, account: &Account, device: &mut Device) -> SignedCommit {
        self.next_with(account, device, &[], &[])
    }

    /// The content of a commit with the diff `added`, `dropped` (ADR 0001, amendment "reference
    /// deltas bound to the tree"): its delta digest, and a root that is live after the diff, the
    /// head's root unless the diff drops it, else the first added object (the server sees no
    /// tree, so any live object stands for the root).
    pub fn content(
        &self,
        account: &Account,
        device: &mut Device,
        added: &[&Obj],
        dropped: &[&Obj],
    ) -> CommitContent {
        let (added, dropped) = (sorted(added), sorted(dropped));
        let root = self
            .head
            .as_ref()
            .map(|(c, _)| c.commit.root)
            .filter(|r| !dropped.contains(r))
            .or_else(|| added.first().copied())
            .unwrap_or_else(|| ObjectId::from_bytes(random()));
        CommitContent {
            root,
            generation: Generation(1),
            device: device.id,
            log_head: account.head(),
            counter: device.next_counter(),
            delta: DeltaDigest::of(false, &added, &dropped).unwrap(),
        }
    }

    /// The next normal commit by `device` with the diff `added`, `dropped`.
    pub fn next_with(
        &self,
        account: &Account,
        device: &mut Device,
        added: &[&Obj],
        dropped: &[&Obj],
    ) -> SignedCommit {
        let content = self.content(account, device, added, dropped);
        let commit = match self.entry() {
            None => Commit::first(account.id, self.id, content),
            Some(entry) => Commit::on(account.id, self.id, &entry, content),
        };
        commit.sign(&device.identity).unwrap()
    }

    /// The next normal commit by `device` that adds `ids` (ascending), its root the first.
    pub fn next_adding(
        &self,
        account: &Account,
        device: &mut Device,
        ids: &[ObjectId],
    ) -> SignedCommit {
        let content = CommitContent {
            root: ids[0],
            delta: DeltaDigest::of(false, ids, &[]).unwrap(),
            ..self.content(account, device, &[], &[])
        };
        let commit = match self.entry() {
            None => Commit::first(account.id, self.id, content),
            Some(entry) => Commit::on(account.id, self.id, &entry, content),
        };
        commit.sign(&device.identity).unwrap()
    }

    pub fn request(
        &self,
        commit: &SignedCommit,
        added: &[&Obj],
        dropped: &[&Obj],
    ) -> CommitRequest {
        CommitRequest {
            expected_head: self.head.as_ref().map(|(c, _)| c.id),
            head: CommitUpload {
                commit: Blob(commit.wire.clone()),
                delta: ReferenceDelta {
                    added: sorted(added),
                    dropped: sorted(dropped),
                },
            },
            side: None,
        }
    }

    /// Commits a merge by `device`: a side commit on `base` that adds `side_added`, and a
    /// merge commit on the current head with the head delta `added`, `dropped`.
    #[allow(clippy::too_many_arguments)]
    pub async fn merge(
        &mut self,
        client: &Client,
        account: &Account,
        device: &mut Device,
        base: &ChainEntry,
        side_added: &[&Obj],
        added: &[&Obj],
        dropped: &[&Obj],
    ) -> Reply {
        let side_content = CommitContent {
            root: ObjectId::from_bytes(random()),
            ..self.content(account, device, side_added, &[])
        };
        let side = Commit::side(account.id, self.id, base, side_content)
            .sign(&device.identity)
            .unwrap();
        let head = self.entry().expect("a merge needs a head");
        let merge_content = self.content(account, device, added, dropped);
        let merge = Commit::merge(account.id, self.id, &head, &side, merge_content)
            .sign(&device.identity)
            .unwrap();
        let mut request = self.request(&merge, added, dropped);
        request.side = Some(CommitUpload {
            commit: Blob(side.wire.clone()),
            delta: ReferenceDelta {
                added: sorted(side_added),
                dropped: Vec::new(),
            },
        });
        let reply = client.post(&commit_path(&self.id), &request).await;
        if reply.status == 200 {
            let response: CommitResponse = reply.json();
            self.head = Some((merge, response.sequence));
        }
        reply
    }

    /// Commits a normal commit with the given delta and records it as the head.
    pub async fn commit(
        &mut self,
        client: &Client,
        account: &Account,
        device: &mut Device,
        added: &[&Obj],
        dropped: &[&Obj],
    ) -> Reply {
        // A diff that leaves no live root (it drops the head's root and adds nothing) gets a new
        // directory node as its root, as a real tree would.
        let fresh_root;
        let mut added: Vec<&Obj> = added.to_vec();
        let keeps_root = self
            .head
            .as_ref()
            .is_some_and(|(c, _)| !dropped.iter().any(|o| o.id == c.commit.root));
        if !keeps_root && added.is_empty() {
            fresh_root = Obj::new(ObjectType::DirectoryNode, 1);
            upload(client, &self.id, &fresh_root).await;
            added.push(&fresh_root);
        }
        let commit = self.next_with(account, device, &added, dropped);
        let request = self.request(&commit, &added, dropped);
        let reply = client.post(&commit_path(&self.id), &request).await;
        if reply.status == 200 {
            let response: CommitResponse = reply.json();
            self.head = Some((commit, response.sequence));
        }
        reply
    }
}

/// The IDs of `objects` in ascending order, as a reference delta lists them.
pub fn sorted(objects: &[&Obj]) -> Vec<ObjectId> {
    let mut ids: Vec<ObjectId> = objects.iter().map(|o| o.id).collect();
    ids.sort();
    ids
}

/// The feed entries after `after`.
pub async fn feed(client: &Client, after: u64) -> FeedPage {
    let reply = client.get(&format!("{FEED_PATH}?after={after}")).await;
    assert_eq!(reply.status, 200);
    reply.json()
}
