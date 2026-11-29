//! The token review: session tags carry their expiry and only a live session's token skips the
//! address limits, a device keeps a bounded number of sessions, uploads must announce their
//! length, and the disk reserve warning is logged at most once a minute.

mod common;

use std::io::Write;
use std::sync::{Arc, Mutex};

use common::*;
use hangar_drive_protocol::api::*;
use hangar_drive_protocol::ids::{FolderId, SessionToken};
use hangar_drive_protocol::object::ObjectType;
use hangar_drive_server::http::ratelimit::{RateLimiter, Scope};
use hangar_drive_server::service::sessions::{self, MAX_SESSIONS_PER_DEVICE};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// A server with every limit divided by 30 (100 calls per address or token and minute).
async fn scaled_server(name: &str) -> TestServer {
    TestServer::with(
        name,
        Options {
            limiter: RateLimiter::scaled(30),
            ..Options::default()
        },
    )
    .await
}

fn token_of(client: &Client) -> SessionToken {
    SessionToken::from_base64url(client.token.as_deref().unwrap()).unwrap()
}

fn with_token(server: &TestServer, token: &SessionToken) -> Client {
    let mut client = Client::new(server.addr);
    client.token = Some(token.expose_base64url().to_string());
    client
}

#[tokio::test]
async fn the_tokens_of_a_removed_device_count_against_the_address_limits() {
    // A device collected many tokens, each with a limit of its own; after its removal they
    // went on skipping the address limits, and every call cost a database read.
    let mut server = scaled_server("token-removed-many").await;
    let a = Device::new();
    let thief = Device::new();
    let mut account = Account::create(&server, &a, &[&thief]).await;
    let ca = account.sign_in(&server, &a).await;
    // Sign-ins are limited per address (2 a minute here), so the thief collects slowly.
    let mut tokens = Vec::new();
    for _ in 0..MAX_SESSIONS_PER_DEVICE + 2 {
        tokens.push(account.sign_in(&server, &thief).await);
        server.clock.advance_ms(61_000);
    }
    assert_eq!(account.remove(&ca, &a, &[thief.id]).await.status, 200);
    let address_limit = Scope::CallIp.rule().limit / 30;
    let mut admitted = 0;
    for _ in 0..3 {
        for client in &tokens {
            for _ in 0..10 {
                let reply = client.get(FEED_PATH).await;
                match reply.code() {
                    ErrorCode::RateLimited => {}
                    ErrorCode::Unauthorized => admitted += 1,
                    other => panic!("unexpected {other:?}"),
                }
            }
        }
    }
    assert!(
        admitted <= address_limit,
        "{admitted} lookups beyond the address limit of {address_limit}"
    );
    assert_eq!(
        tokens[0].get(FEED_PATH).await.code(),
        ErrorCode::RateLimited
    );
    assert_eq!(
        ca.get(FEED_PATH).await.status,
        200,
        "the honest session behind the same address keeps its own limit"
    );
    server.stop().await.unwrap();
}

#[tokio::test]
async fn an_expired_token_counts_against_the_address_limits() {
    let mut server = scaled_server("token-expired").await;
    let a = Device::new();
    let account = Account::create(&server, &a, &[]).await;
    let ca = account.sign_in(&server, &a).await;
    let token = token_of(&ca);
    assert!(sessions::issued_here(&server.app, &token));
    server
        .clock
        .advance_ms(u64::from(sessions::SESSION_SECS) * 1000);
    assert!(
        !sessions::issued_here(&server.app, &token),
        "an expired tag no longer counts as issued"
    );
    let address_limit = Scope::CallIp.rule().limit / 30;
    for _ in 0..address_limit {
        assert_eq!(ca.get(FEED_PATH).await.code(), ErrorCode::Unauthorized);
    }
    assert_eq!(ca.get(FEED_PATH).await.code(), ErrorCode::RateLimited);
    // The address is used up for every token that is not a live session's, made-up ones too.
    let made_up = with_token(&server, &SessionToken::from_bytes(random()));
    assert_eq!(made_up.get(FEED_PATH).await.code(), ErrorCode::RateLimited);
    server.stop().await.unwrap();
}

#[tokio::test]
async fn a_token_without_a_valid_tag_is_refused_without_a_lookup() {
    let mut server = TestServer::start("token-no-lookup").await;
    let made_up = with_token(&server, &SessionToken::from_bytes(random()));
    // Without a database every lookup fails with `internal`; a made-up token never gets there.
    server.app.db.close().await;
    let reply = made_up.get(FEED_PATH).await;
    assert_eq!(reply.code(), ErrorCode::Unauthorized);
    server.stop().await.unwrap();
}

#[tokio::test]
async fn a_device_keeps_only_its_newest_sessions() {
    let mut server = TestServer::start("token-newest-sessions").await;
    let a = Device::new();
    let b = Device::new();
    let account = Account::create(&server, &a, &[&b]).await;
    let other = account.sign_in(&server, &b).await;
    let mut clients = Vec::new();
    for _ in 0..=MAX_SESSIONS_PER_DEVICE {
        clients.push(account.sign_in(&server, &a).await);
        server.clock.advance_ms(1);
    }
    assert_eq!(
        clients[0].get(FEED_PATH).await.status,
        401,
        "the oldest session made room for the newest"
    );
    for client in &clients[1..] {
        assert_eq!(client.get(FEED_PATH).await.status, 200);
    }
    assert_eq!(
        other.get(FEED_PATH).await.status,
        200,
        "another device's session is not touched"
    );
    // The client signs in again after a 401, as it does after an expired session.
    let again = account.sign_in(&server, &a).await;
    assert_eq!(again.get(FEED_PATH).await.status, 200);
    server.stop().await.unwrap();
}

/// A chunked upload, without `Content-Length`.
async fn chunked_upload(server: &TestServer, client: &Client, folder: &FolderId, obj: &Obj) -> u16 {
    let mut stream = TcpStream::connect(server.addr).await.unwrap();
    let head = format!(
        "PUT {} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nAuthorization: Bearer {}\r\n\
         Content-Type: application/octet-stream\r\nTransfer-Encoding: chunked\r\n\r\n",
        object_path(folder, &obj.id),
        client.token.clone().unwrap(),
    );
    stream.write_all(head.as_bytes()).await.unwrap();
    let mut body = format!("{:x}\r\n", obj.blob.len()).into_bytes();
    body.extend_from_slice(&obj.blob);
    body.extend_from_slice(b"\r\n0\r\n\r\n");
    let _ = stream.write_all(&body).await;
    let mut reply = Vec::new();
    let _ = stream.read_to_end(&mut reply).await;
    let text = String::from_utf8_lossy(&reply);
    text.split_whitespace().nth(1).unwrap().parse().unwrap()
}

#[tokio::test]
async fn an_upload_without_a_length_is_refused() {
    // Without a length an upload reserved the largest blob in the staging area, so a few slots
    // of such uploads pushed every account into the disk reserve.
    let mut server = TestServer::start("upload-no-length").await;
    let a = Device::new();
    let account = Account::create(&server, &a, &[]).await;
    let ca = account.sign_in(&server, &a).await;
    let folder = FolderId::from_bytes(random());
    let obj = Obj::new(ObjectType::Chunk, 1000);
    assert_eq!(chunked_upload(&server, &ca, &folder, &obj).await, 411);
    assert_eq!(
        server.app.staging.outstanding(),
        0,
        "nothing stays reserved"
    );
    assert_eq!(
        upload(&ca, &folder, &obj).await.status,
        201,
        "the same upload with its length"
    );
    server.stop().await.unwrap();
}

/// Log lines written to a shared buffer.
#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl Write for Captured {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Captured {
    fn count(&self, needle: &str) -> usize {
        String::from_utf8_lossy(&self.0.lock().unwrap())
            .matches(needle)
            .count()
    }
}

// The default `#[tokio::test]` runtime has one thread, so the server's tasks log through the
// subscriber this test sets for its thread.
#[tokio::test]
async fn the_disk_reserve_warning_is_logged_at_most_once_a_minute() {
    let captured = Captured::default();
    let writer = captured.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || writer.clone())
        .with_ansi(false)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    let mut server = TestServer::start("disk-warning-throttle").await;
    let a = Device::new();
    let account = Account::create(&server, &a, &[]).await;
    let ca = account.sign_in(&server, &a).await;
    let folder = FolderId::from_bytes(random());
    server.disk.set(0);
    let warning = "operator warning: the disk is below its free reserve; uploads are refused";
    for _ in 0..5 {
        let obj = Obj::new(ObjectType::Chunk, 1000);
        assert_eq!(
            upload(&ca, &folder, &obj).await.code(),
            ErrorCode::DiskReserve
        );
    }
    assert_eq!(captured.count(warning), 1, "one line for five refusals");
    server.clock.advance_ms(59_000);
    let obj = Obj::new(ObjectType::Chunk, 1000);
    upload(&ca, &folder, &obj).await;
    assert_eq!(captured.count(warning), 1, "still within the minute");
    server.clock.advance_ms(1_000);
    upload(&ca, &folder, &obj).await;
    assert_eq!(captured.count(warning), 2, "the next minute warns again");
    server.stop().await.unwrap();
}
