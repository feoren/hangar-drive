//! The local server of "drive-local 1" (ADR 0003, sections 1 to 3): loopback HTTP on
//! `127.0.0.1` with a port the system picks, the hello proof, and the routes `status`,
//! `folders/request`, `items/status` and `events`.
//!
//! - **Start:** never while the process runs elevated ([`StartError::Elevated`]); the other
//!   conditions of section 1 (Hangar Note installed, an account or setup running) are the app's
//!   ([`crate::files::note_installed`]). A fresh token per start, `endpoint.json` written once
//!   the socket listens, removed again on [`LocalServer::stop`] if it is still this run's.
//! - **Who is let in**, in this order: `Origin`, `Sec-Fetch-*` or another `Host` than
//!   `127.0.0.1:<port>` (403 `forbidden`), a content type other than JSON (415), a nonce that is
//!   not 64 lowercase hex digits (400 `bad-request`), then on every route but the hello the
//!   bearer token in constant time (401 `unauthorized`). A body beyond the route's limit is 413
//!   before it is read.
//! - **One hello, one request:** the hello answers `{"version":1}` and keeps the connection open
//!   for exactly one more request; every answer to a request with a well-formed nonce carries the
//!   proof over its nonce, path, status and body, errors included. Heads that cannot be read
//!   (a method other than `POST`, no `Content-Length`, a chunked body, an oversized head) are
//!   answered without a proof, since there is no nonce to prove.
//! - **Limits:** 16 head slots with 2 s per head, 16 request slots with 15 s per body, at most 4
//!   `events` waits at once (a fifth gets 503 `busy`), answers of at most 4 MiB (`slots.rs`).
//! - **Never logged:** a token, a nonce or a body. Nothing of a request reaches a log at all.

use std::io::{self, Read as _};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use hangar_drive_protocol::profile::FolderProfile;
use zeroize::Zeroizing;

use crate::events::EventLog;
use crate::files::{self, DirKind, FileError};
use crate::http::{self, Head, HeadError, Status, WipingReader};
use crate::limit::RateLimit;
use crate::lock;
use crate::platform;
use crate::proof::{self, Token};
use crate::slots::{Deadline, HeadSlot, HeadSlots, Slot, AFTER_HELLO_GRACE, HEAD_GRACE, HEAD_TIME};
use crate::state::{DriveState, ItemQuery, NotActive};
use crate::wire::{self, ErrorCode, RelPath};

pub use crate::slots::{MAX_AUTHENTICATED, MAX_UNAUTHENTICATED};

/// The route on which the server proves itself, before any token is sent.
pub const HELLO_PATH: &str = "/v1/hello";
/// `/v1/status`.
pub const STATUS_PATH: &str = "/v1/status";
/// `/v1/folders/request`.
pub const FOLDERS_REQUEST_PATH: &str = "/v1/folders/request";
/// `/v1/items/status`.
pub const ITEMS_STATUS_PATH: &str = "/v1/items/status";
/// `/v1/events`.
pub const EVENTS_PATH: &str = "/v1/events";
/// The body limit of `items/status`.
pub const MAX_ITEMS_BODY_BYTES: u64 = 512 * 1024;
/// The body limit of every other route but the hello, whose body is empty.
pub const MAX_SMALL_BODY_BYTES: u64 = 4 * 1024;
/// The largest answer body; a larger one goes out as `internal`.
pub const MAX_ANSWER_BYTES: usize = 4 * 1024 * 1024;
/// `events` waits at once; one more is answered `busy`.
pub const MAX_EVENT_WAITS: usize = 4;
/// A hello and one request: the most a connection carries.
const MAX_REQUESTS_PER_CONNECTION: usize = 2;
/// The whole body of a request, however slowly it arrives.
const BODY_TIME: Duration = Duration::from_secs(15);
const WRITE_TIME: Duration = Duration::from_secs(5);
/// How long an authenticated answer waits for the client to finish before the socket closes.
const LINGER_TIME: Duration = Duration::from_secs(1);
/// The same for an answer without a valid token (a hello, a refusal): short, so a stream of
/// finished hellos cannot keep threads waiting.
const QUICK_LINGER_TIME: Duration = Duration::from_millis(100);
/// Answers without a valid token that wait at once; beyond, the socket closes without waiting.
const MAX_QUICK_LINGERING: usize = 32;
const LINGER_BYTES: u64 = 64 * 1024;
/// How long [`LocalServer::stop`] waits for answers in progress (a long poll answers at once).
const STOP_WAIT: Duration = Duration::from_secs(3);

/// What the server needs besides the engine.
#[derive(Debug, Clone)]
pub struct ServerConfig {
    /// The folder of the contract's files ([`crate::files::contract_dir`]); `endpoint.json`
    /// goes there.
    pub dir: PathBuf,
    /// What else the folder holds, which decides how it is protected.
    pub dir_kind: DirKind,
    /// The version `/v1/status` names (`X.Y.Z-B`).
    pub app_version: String,
}

/// Why the server did not start. Carries no token and no folder.
#[derive(Debug, thiserror::Error)]
pub enum StartError {
    /// The process runs elevated (administrator token, effective UID 0): an elevated listener
    /// would be open to every process of the user (threat model, I5a).
    #[error("the local server does not start while Hangar Drive runs elevated")]
    Elevated,
    /// Whether the process runs elevated could not be told; the server stays off.
    #[error("could not tell whether Hangar Drive runs elevated: {0}")]
    ElevationUnknown(#[source] io::Error),
    /// No random bytes for the token.
    #[error("no random token: {0}")]
    Random(#[source] io::Error),
    /// The socket could not be made or bound.
    #[error("could not listen on 127.0.0.1: {0}")]
    Listen(#[source] io::Error),
    /// The accept thread could not be started.
    #[error("could not start the server thread: {0}")]
    Thread(#[source] io::Error),
    /// `endpoint.json` could not be written.
    #[error(transparent)]
    Endpoint(FileError),
}

/// The decision of section 1 on the elevation check's result: an error counts as elevated.
fn refuse_elevated(elevated: io::Result<bool>) -> Result<(), StartError> {
    match elevated {
        Ok(false) => Ok(()),
        Ok(true) => Err(StartError::Elevated),
        Err(error) => Err(StartError::ElevationUnknown(error)),
    }
}

/// A running server. Stops when dropped.
pub struct LocalServer {
    port: u16,
    pid: u32,
    dir: PathBuf,
    shared: Arc<Server>,
    accept: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for LocalServer {
    // The token stays out of every debug print.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalServer")
            .field("port", &self.port)
            .field("pid", &self.pid)
            .finish_non_exhaustive()
    }
}

impl LocalServer {
    /// Binds 127.0.0.1, serves `state` on threads of its own and writes `endpoint.json` into
    /// `config.dir`. Refuses while the process runs elevated.
    pub fn start(config: ServerConfig, state: Arc<dyn DriveState>) -> Result<Self, StartError> {
        Self::start_after(platform::is_elevated(), config, state)
    }

    /// [`LocalServer::start`] as if the process did not run elevated, for tests only (feature
    /// `test-support`, which only this crate's own dev-dependency turns on, so the app never
    /// compiles it). CI runs the suite as an elevated administrator (GitHub's Windows runners),
    /// where [`LocalServer::start`] refuses, as it must; the refusal itself is tested on its own.
    #[cfg(any(test, feature = "test-support"))]
    pub fn start_unelevated_for_tests(
        config: ServerConfig,
        state: Arc<dyn DriveState>,
    ) -> Result<Self, StartError> {
        Self::start_after(Ok(false), config, state)
    }

    /// The start once the elevation check has answered `elevated`: nothing is bound, generated
    /// or written before it passes.
    fn start_after(
        elevated: io::Result<bool>,
        config: ServerConfig,
        state: Arc<dyn DriveState>,
    ) -> Result<Self, StartError> {
        refuse_elevated(elevated)?;
        let token = Token::generate().map_err(StartError::Random)?;
        let events = Arc::new(EventLog::new().map_err(StartError::Random)?);
        let listener = platform::bind_loopback().map_err(StartError::Listen)?;
        let port = listener.local_addr().map_err(StartError::Listen)?.port();
        let shared = Arc::new(Server {
            port,
            key: token.proof_key(),
            token,
            app_version: config.app_version,
            state,
            events,
            heads: Arc::default(),
            authenticated: Arc::default(),
            event_waits: Arc::default(),
            limits: RouteLimits::new(),
            lingering: Arc::default(),
            stopping: AtomicBool::new(false),
            connections: Mutex::new(0),
            ended: Condvar::new(),
        });
        let accepting = Arc::clone(&shared);
        let accept = thread::Builder::new()
            .name("drive-local-accept".to_owned())
            .spawn(move || accepting.accept(&listener))
            .map_err(StartError::Thread)?;
        let mut server = Self {
            port,
            pid: std::process::id(),
            dir: config.dir.clone(),
            shared,
            accept: Some(accept),
        };
        if let Err(error) = files::write_endpoint(
            &server.dir,
            config.dir_kind,
            port,
            server.pid,
            &server.shared.token,
        ) {
            server.shutdown();
            return Err(StartError::Endpoint(error));
        }
        Ok(server)
    }

    /// The port it listens on.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// The buffer behind `events`; the engine reports its changes here ([`crate::EventSink`]).
    pub fn events(&self) -> Arc<EventLog> {
        Arc::clone(&self.shared.events)
    }

    /// Removes `endpoint.json` if it is still this run's, ends every long poll with an empty
    /// answer, stops listening, and waits up to 3 s for the answers in progress.
    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        let Some(accept) = self.accept.take() else {
            return;
        };
        // First, so no client finds the port of a server that is going away.
        let _ = files::remove_endpoint_if_ours(&self.dir, self.port, self.pid, &self.shared.token);
        self.shared.stopping.store(true, Ordering::SeqCst);
        self.shared.events.close();
        // Wakes the accept thread, which looks at `stopping` before it takes a connection.
        let address = SocketAddr::from((Ipv4Addr::LOCALHOST, self.port));
        let _ = TcpStream::connect_timeout(&address, Duration::from_secs(1));
        let _ = accept.join();
        let until = Instant::now() + STOP_WAIT;
        let mut open = lock(&self.shared.connections);
        while *open > 0 {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            open = self
                .shared
                .ended
                .wait_timeout(open, left)
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .0;
        }
    }
}

impl Drop for LocalServer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct Server {
    port: u16,
    token: Token,
    key: Zeroizing<[u8; 32]>,
    app_version: String,
    state: Arc<dyn DriveState>,
    events: Arc<EventLog>,
    heads: Arc<HeadSlots>,
    authenticated: Arc<AtomicUsize>,
    event_waits: Arc<AtomicUsize>,
    /// A bucket per route for the one token of this run.
    limits: RouteLimits,
    /// Answers without a valid token waiting for their client to finish.
    lingering: Arc<AtomicUsize>,
    stopping: AtomicBool,
    /// Connection threads alive, for the wait in [`LocalServer::stop`].
    connections: Mutex<usize>,
    ended: Condvar,
}

/// The rate limits of the authenticated routes but `events` (ADR 0003, section 2; security review
/// N-4): a bucket per route, so a flood of one route cannot use up the others' budget. Any
/// process that holds the token can still empty the bucket of the route it floods and so keep
/// Hangar Note from that route for as long as it floods: the server cannot tell two callers with
/// the same token apart (no peer check in contract 1), so a per-caller share is not possible.
/// What the buckets do guarantee is the cost: no route can keep the engine busy beyond the burst
/// and the rate, and `status` and `folders/request` answer from a cache of the folder check
/// ([`crate::notes`]) instead of reading the disk at every request.
struct RouteLimits {
    status: RateLimit,
    folders_request: RateLimit,
    items_status: RateLimit,
}

impl RouteLimits {
    fn new() -> Self {
        Self {
            status: RateLimit::new(),
            folders_request: RateLimit::new(),
            items_status: RateLimit::new(),
        }
    }

    /// The bucket of `path`, `None` for a route without one (`events` waits on its own slots, a
    /// path no route has costs nothing).
    fn of(&self, path: &str) -> Option<&RateLimit> {
        match path {
            STATUS_PATH => Some(&self.status),
            FOLDERS_REQUEST_PATH => Some(&self.folders_request),
            ITEMS_STATUS_PATH => Some(&self.items_status),
            _ => None,
        }
    }
}

/// What a request head is admitted to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Admitted {
    /// `/v1/hello`: the proof alone, without a token.
    Hello,
    /// A route, with the token.
    Request,
}

/// What follows one answer on a connection.
enum After {
    /// A hello was answered and the connection stays open for the request, which keeps the head
    /// thread of its connection.
    Next(HeadSlot),
    Closed,
}

type ConnectionReader<'a> = WipingReader<Deadline<'a>>;

/// Counts a connection thread from before it starts until it ends.
struct Alive(Arc<Server>);

impl Alive {
    fn new(server: &Arc<Server>) -> Self {
        *lock(&server.connections) += 1;
        Self(Arc::clone(server))
    }
}

impl Drop for Alive {
    fn drop(&mut self) {
        let mut open = lock(&self.0.connections);
        *open = open.saturating_sub(1);
        drop(open);
        self.0.ended.notify_all();
    }
}

impl Server {
    fn accept(self: &Arc<Self>, listener: &TcpListener) {
        for stream in listener.incoming() {
            if self.stopping.load(Ordering::SeqCst) {
                return;
            }
            let stream = match stream {
                Ok(stream) => stream,
                Err(_) => {
                    // Out of handles and similar: do not spin.
                    thread::sleep(Duration::from_millis(100));
                    continue;
                }
            };
            let loopback = stream
                .peer_addr()
                .is_ok_and(|peer: SocketAddr| peer.ip().is_loopback());
            if !loopback {
                continue;
            }
            // Waits for a head thread while all are busy and none silent, at most
            // MAX_HEAD_WAIT; then closed unanswered.
            let Some(slot) = HeadSlot::take(&self.heads, &stream, HEAD_GRACE) else {
                continue;
            };
            let alive = Alive::new(self);
            // A failed spawn drops the closure with its slot, its count and its stream.
            let _ = thread::Builder::new()
                .name("drive-local-conn".to_owned())
                .spawn(move || {
                    let server = Arc::clone(&alive.0);
                    server.serve(&stream, slot);
                    drop(alive);
                });
        }
    }

    fn admit(&self, head: &Head) -> Result<Admitted, ErrorCode> {
        let expected = format!("127.0.0.1:{}", self.port);
        if head.from_browser || head.host.as_deref() != Some(expected.as_str()) {
            return Err(ErrorCode::Forbidden);
        }
        if !head.json {
            return Err(ErrorCode::UnsupportedMediaType);
        }
        if !head.nonce.as_deref().is_some_and(proof::is_hex64) {
            return Err(ErrorCode::BadRequest);
        }
        if head.path == HELLO_PATH {
            return Ok(Admitted::Hello);
        }
        let presented = head.token.as_ref().map(|token| token.as_str());
        if presented.is_some_and(|presented| self.token.matches(presented)) {
            Ok(Admitted::Request)
        } else {
            Err(ErrorCode::Unauthorized)
        }
    }

    /// At most a hello whose client asked to keep the connection, then one more request.
    fn serve(&self, stream: &TcpStream, first: HeadSlot) {
        let _ = stream.set_write_timeout(Some(WRITE_TIME));
        let deadline = Deadline::for_head(stream, HEAD_TIME, Arc::clone(&first.state));
        let mut reader = WipingReader::new(deadline);
        let mut slot = first;
        for turn in 1..=MAX_REQUESTS_PER_CONNECTION {
            let may_continue = turn < MAX_REQUESTS_PER_CONNECTION;
            match self.serve_one(stream, &mut reader, slot, may_continue) {
                After::Next(next) => {
                    reader
                        .get_mut()
                        .watch_head(HEAD_TIME, Arc::clone(&next.state));
                    slot = next;
                }
                After::Closed => return,
            }
        }
    }

    /// One request on the connection, from its head to its answer.
    fn serve_one(
        &self,
        stream: &TcpStream,
        reader: &mut ConnectionReader<'_>,
        unauthenticated: HeadSlot,
        may_continue: bool,
    ) -> After {
        let read = http::read_head(reader);
        // Out of the head slots before the answer is written. `false`: a newer connection closed
        // this one first.
        if !unauthenticated.head_read() {
            return After::Closed;
        }
        let head = match read {
            Ok(head) => head,
            Err(error) => {
                drop(unauthenticated);
                if let Some(code) = head_error_code(&error) {
                    let (status, body) = wire::error_body(code);
                    self.answer_quickly(stream, &http::response(status, &body, None, false));
                }
                return After::Closed;
            }
        };
        let nonce = head.nonce.clone().filter(|nonce| proof::is_hex64(nonce));
        let respond = |(status, body): (Status, Vec<u8>), keep_alive: bool| {
            let proof = nonce
                .as_deref()
                .map(|nonce| proof::proof(&self.key, nonce, &head.path, status.code(), &body));
            http::response(status, &body, proof.as_deref(), keep_alive)
        };
        let refusal = match self.admit(&head) {
            Err(code) => code,
            Ok(_) if head.content_length > body_limit(&head.path) => ErrorCode::TooLarge,
            Ok(Admitted::Hello) => {
                // The request that may follow keeps this connection's head thread, with the short
                // grace of a client that just checked the proof. Without it, the hello says so
                // and the connection closes.
                let next = if may_continue && !head.close {
                    unauthenticated.rearm(stream, AFTER_HELLO_GRACE)
                } else {
                    drop(unauthenticated);
                    None
                };
                let response = respond((Status::Ok, wire::HELLO_BODY.to_vec()), next.is_some());
                return match next {
                    Some(next) if write_all(stream, &response) => After::Next(next),
                    Some(_) => After::Closed,
                    None => {
                        self.answer_quickly(stream, &response);
                        After::Closed
                    }
                };
            }
            Ok(Admitted::Request) => {
                drop(unauthenticated);
                let Some(_authenticated) = Slot::take(&self.authenticated, MAX_AUTHENTICATED)
                else {
                    self.answer_quickly(stream, &respond(wire::error_body(ErrorCode::Busy), false));
                    return After::Closed;
                };
                reader.get_mut().restart(BODY_TIME);
                // The length was checked against the route's limit above.
                let Ok(bytes) =
                    http::read_body(reader, head.content_length, body_limit(&head.path))
                else {
                    return After::Closed;
                };
                let response = respond(self.answer(&head.path, &bytes), false);
                // The request slot is held until the socket closes: such an answer may wait the
                // full linger time for its client.
                answer_and_close(stream, &response, LINGER_TIME);
                return After::Closed;
            }
        };
        drop(unauthenticated);
        self.answer_quickly(stream, &respond(wire::error_body(refusal), false));
        After::Closed
    }

    /// The answer of an authenticated request. A panic of the engine or an answer beyond
    /// [`MAX_ANSWER_BYTES`] is `internal`, never with its text.
    fn answer(&self, path: &str, bytes: &[u8]) -> (Status, Vec<u8>) {
        match catch_unwind(AssertUnwindSafe(|| self.route(path, bytes))) {
            Ok(Ok(body)) if body.len() <= MAX_ANSWER_BYTES => (Status::Ok, body),
            Ok(Ok(_)) | Err(_) => wire::error_body(ErrorCode::Internal),
            Ok(Err(code)) => wire::error_body(code),
        }
    }

    fn route(&self, path: &str, bytes: &[u8]) -> Result<Vec<u8>, ErrorCode> {
        let internal = |_| ErrorCode::Internal;
        if self.limits.of(path).is_some_and(|limit| !limit.allow()) {
            return Err(ErrorCode::Busy);
        }
        match path {
            STATUS_PATH => {
                let _: wire::StatusIn = wire::parse(bytes)?;
                wire::status_body(&self.state.status(), &self.app_version).map_err(internal)
            }
            FOLDERS_REQUEST_PATH => {
                let request: wire::FolderRequestIn = wire::parse(bytes)?;
                let profile =
                    FolderProfile::from_name(&request.profile).ok_or(ErrorCode::Invalid)?;
                wire::request_body(&self.state.request_folder(profile)).map_err(internal)
            }
            ITEMS_STATUS_PATH => {
                let request: wire::ItemsIn = wire::parse(bytes)?;
                let queries = item_queries(&request.items)?;
                let states = self
                    .state
                    .items_status(&queries)
                    .map_err(|NotActive| ErrorCode::NotActive)?;
                if states.len() != queries.len() {
                    return Err(ErrorCode::Internal);
                }
                let paths: Vec<&str> = request.items.iter().map(|i| i.path.as_str()).collect();
                wire::items_body(&paths, &states).map_err(internal)
            }
            EVENTS_PATH => {
                let request: wire::EventsIn = wire::parse(bytes)?;
                if request
                    .cursor
                    .as_deref()
                    .is_some_and(|cursor| !wire::is_cursor(cursor))
                    || request.wait_ms > wire::MAX_WAIT_MS
                {
                    return Err(ErrorCode::Invalid);
                }
                let Some(_waiting) = Slot::take(&self.event_waits, MAX_EVENT_WAITS) else {
                    return Err(ErrorCode::Busy);
                };
                let answer = self.events.poll(
                    request.cursor.as_deref(),
                    Duration::from_millis(request.wait_ms),
                );
                wire::events_body(&answer.cursor, &answer.events).map_err(internal)
            }
            _ => Err(ErrorCode::UnknownRoute),
        }
    }

    /// Answers a request without a valid token and closes: it waits at most
    /// [`QUICK_LINGER_TIME`] for the client, and only while fewer than [`MAX_QUICK_LINGERING`]
    /// others do; beyond, the socket closes at once.
    fn answer_quickly(&self, stream: &TcpStream, response: &[u8]) {
        match Slot::take(&self.lingering, MAX_QUICK_LINGERING) {
            Some(_lingering) => answer_and_close(stream, response, QUICK_LINGER_TIME),
            None => {
                if write_all(stream, response) {
                    let _ = stream.shutdown(Shutdown::Write);
                }
            }
        }
    }
}

/// The items of an `items/status` request, checked: at most [`wire::MAX_ITEMS`], every path by
/// the rule, every hash 64 lowercase hex digits. One that fails fails the request (`invalid`),
/// so a caller's bug shows.
fn item_queries(items: &[wire::ItemIn]) -> Result<Vec<ItemQuery>, ErrorCode> {
    if items.len() > wire::MAX_ITEMS {
        return Err(ErrorCode::Invalid);
    }
    items
        .iter()
        .map(|item| {
            Ok(ItemQuery {
                path: RelPath::new(item.path.as_str()).map_err(|_| ErrorCode::Invalid)?,
                sha256: proof::parse_hex32(&item.sha256).ok_or(ErrorCode::Invalid)?,
            })
        })
        .collect()
}

/// The answer to a head that could not be read; `None`: the connection is gone or timed out.
fn head_error_code(error: &HeadError) -> Option<ErrorCode> {
    match error {
        HeadError::Malformed | HeadError::Encoding => Some(ErrorCode::BadRequest),
        HeadError::TooLarge => Some(ErrorCode::HeadersTooLarge),
        HeadError::Method => Some(ErrorCode::MethodNotAllowed),
        HeadError::NoLength => Some(ErrorCode::LengthRequired),
        HeadError::Io(_) => None,
    }
}

fn body_limit(path: &str) -> u64 {
    match path {
        HELLO_PATH => 0,
        ITEMS_STATUS_PATH => MAX_ITEMS_BODY_BYTES,
        _ => MAX_SMALL_BODY_BYTES,
    }
}

fn write_all(stream: &TcpStream, bytes: &[u8]) -> bool {
    use std::io::Write as _;
    let mut writer = stream;
    writer
        .write_all(bytes)
        .and_then(|()| writer.flush())
        .is_ok()
}

/// Writes the answer and closes gracefully: the write side first, then whatever the client still
/// sends within `linger` is read and dropped, so Windows does not reset the connection on close
/// and the client gets the whole answer.
fn answer_and_close(stream: &TcpStream, response: &[u8], linger: Duration) {
    if !write_all(stream, response) {
        return;
    }
    let _ = stream.shutdown(Shutdown::Write);
    let mut rest = Deadline::new(stream, linger).take(LINGER_BYTES);
    let _ = io::copy(&mut rest, &mut io::sink());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_elevated_or_unknown_process_does_not_start() {
        assert!(refuse_elevated(Ok(false)).is_ok());
        assert!(matches!(
            refuse_elevated(Ok(true)),
            Err(StartError::Elevated)
        ));
        assert!(matches!(
            refuse_elevated(Err(io::ErrorKind::PermissionDenied.into())),
            Err(StartError::ElevationUnknown(_))
        ));
    }

    /// The check of this process answers, elevated or not (GitHub's Windows runners run the
    /// suite as an elevated administrator, a developer's machine usually not).
    #[test]
    fn the_elevation_check_answers() {
        assert!(platform::is_elevated().is_ok());
    }

    /// The start itself refuses on the check's answer before it binds, generates or writes
    /// anything: no folder, no `endpoint.json`.
    #[test]
    fn a_start_refused_for_elevation_leaves_nothing_behind() {
        let dir = crate::scratch::ScratchDir::new("elevated-start");
        let config = || ServerConfig {
            dir: dir.join("drive"),
            dir_kind: DirKind::Exclusive,
            app_version: "0.0.0-0".to_owned(),
        };
        let state = || Arc::new(crate::fake::FakeDrive::new()) as Arc<dyn DriveState>;
        assert!(matches!(
            LocalServer::start_after(Ok(true), config(), state()),
            Err(StartError::Elevated)
        ));
        assert!(matches!(
            LocalServer::start_after(
                Err(io::ErrorKind::PermissionDenied.into()),
                config(),
                state()
            ),
            Err(StartError::ElevationUnknown(_))
        ));
        assert!(!dir.join("drive").exists());
        // The path the tests take differs from the real start in the check's answer only.
        let server = LocalServer::start_unelevated_for_tests(config(), state()).unwrap();
        assert!(dir.join("drive").join(files::ENDPOINT_FILE).exists());
        server.stop();
    }

    /// [`LocalServer::start`] answers as the check of this process does: it refuses exactly when
    /// the process runs elevated, and otherwise starts.
    #[test]
    fn the_real_start_follows_this_processs_elevation() {
        let dir = crate::scratch::ScratchDir::new("real-start");
        let config = ServerConfig {
            dir: dir.join("drive"),
            dir_kind: DirKind::Exclusive,
            app_version: "0.0.0-0".to_owned(),
        };
        let started = LocalServer::start(config, Arc::new(crate::fake::FakeDrive::new()));
        if platform::is_elevated().unwrap() {
            assert!(matches!(started, Err(StartError::Elevated)), "{started:?}");
            assert!(!dir.join("drive").exists());
        } else {
            started.unwrap().stop();
        }
    }

    #[test]
    fn body_limits_follow_the_contract() {
        assert_eq!(body_limit(HELLO_PATH), 0);
        assert_eq!(body_limit(ITEMS_STATUS_PATH), 512 * 1024);
        for path in [STATUS_PATH, FOLDERS_REQUEST_PATH, EVENTS_PATH, "/v1/other"] {
            assert_eq!(body_limit(path), 4 * 1024, "{path}");
        }
    }

    /// Security review T1: the server's port cannot be bound a second time while it runs, not even
    /// by a socket that asks for `SO_REUSEADDR` (threat model: another user takes the port).
    #[cfg(windows)]
    #[test]
    fn the_port_cannot_be_bound_twice_while_the_server_runs() {
        use socket2::{Domain, Protocol, Socket, Type};
        let dir = crate::scratch::ScratchDir::new("exclusive");
        let config = ServerConfig {
            dir: dir.join("drive"),
            dir_kind: DirKind::Exclusive,
            app_version: "0.0.0-0".to_owned(),
        };
        let server = LocalServer::start_unelevated_for_tests(
            config,
            Arc::new(crate::fake::FakeDrive::new()),
        )
        .unwrap();
        let address = SocketAddr::from((Ipv4Addr::LOCALHOST, server.port()));
        // With `SO_REUSEADDR` against an `SO_EXCLUSIVEADDRUSE` socket, Winsock refuses with
        // WSAEACCES (10013, measured on Windows 11), not WSAEADDRINUSE; either way the bind fails.
        let squatter = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP)).unwrap();
        squatter.set_reuse_address(true).unwrap();
        let error = squatter.bind(&address.into()).unwrap_err();
        assert!(
            matches!(
                error.kind(),
                io::ErrorKind::AddrInUse | io::ErrorKind::PermissionDenied
            ),
            "{error:?}"
        );
        // A plain second socket gets WSAEADDRINUSE.
        let plain = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP)).unwrap();
        let error = plain.bind(&address.into()).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AddrInUse, "{error:?}");
        server.stop();
    }
}
