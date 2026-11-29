//! Last seen per device (ADR 0001, amendment 2026-11-29): the server keeps the start of the hour
//! of each device's last admitted call, writes it at most once an hour and device, shows it only
//! to the device's own account and forgets it with the device.

mod common;

use std::time::Duration;

use common::*;
use hangar_drive_protocol::api::*;
use hangar_drive_protocol::ids::{DeviceId, SessionToken};
use hangar_drive_server::service::devices;

const HOUR_MS: u64 = LAST_SEEN_PRECISION_MS;
const MINUTE_MS: u64 = 60_000;

/// The stored last seen time of a device, if any.
async fn stored(server: &TestServer, account_pk: i64, device: &DeviceId) -> Option<i64> {
    sqlx::query_scalar("SELECT seen_ms FROM device_seen WHERE account_pk = ? AND device = ?")
        .bind(account_pk)
        .bind(device.as_bytes().as_slice())
        .fetch_optional(&server.app.db)
        .await
        .unwrap()
}

/// Waits for the background write of a device's last seen time to reach `expected`.
async fn wait_for(server: &TestServer, account_pk: i64, device: &DeviceId, expected: u64) {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        if stored(server, account_pk, device).await == Some(expected as i64) {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the last seen time never became {expected}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn seen_list(client: &Client) -> DevicesSeen {
    let reply = client.get(DEVICES_PATH).await;
    assert_eq!(
        reply.status,
        200,
        "{}",
        String::from_utf8_lossy(&reply.body)
    );
    reply.json()
}

#[test]
fn the_start_is_on_an_hour() {
    // The tests below rely on it.
    assert_eq!(START_MS % HOUR_MS, 0);
}

#[tokio::test]
async fn the_last_call_is_kept_rounded_down_to_the_hour() {
    let server = TestServer::start("seen-rounded").await;
    let a = Device::new();
    let b = Device::new();
    let account = Account::create(&server, &a, &[&b]).await;
    let pk = server.account_pk(&account.id).await;
    server.clock.advance_ms(25 * MINUTE_MS + 1234);
    let ca = account.sign_in(&server, &a).await;
    // The sign-in itself is no call with a session.
    assert_eq!(stored(&server, pk, &a.id).await, None);
    feed(&ca, 0).await;
    wait_for(&server, pk, &a.id, START_MS).await;
    let list = seen_list(&ca).await;
    assert_eq!(
        list.devices,
        [DeviceSeen {
            device: a.id,
            last_seen_ms: START_MS
        }],
        "only the device that called, never one that did not"
    );
    // The reply carries the time and the device, nothing else.
    let value = ca.get(DEVICES_PATH).await.value();
    assert_eq!(
        value,
        serde_json::json!({ "devices": [{ "device": a.id.to_string(), "last_seen_ms": START_MS }] })
    );
}

#[tokio::test]
async fn a_device_is_written_at_most_once_an_hour() {
    let server = TestServer::start("seen-once-an-hour").await;
    // Counts every row the server inserts or changes in the table.
    for statement in [
        "CREATE TABLE seen_writes (n INTEGER)",
        "CREATE TRIGGER seen_insert AFTER INSERT ON device_seen BEGIN INSERT INTO seen_writes VALUES (1); END",
        "CREATE TRIGGER seen_update AFTER UPDATE ON device_seen BEGIN INSERT INTO seen_writes VALUES (1); END",
    ] {
        sqlx::query(statement).execute(&server.app.db).await.unwrap();
    }
    let writes = || async {
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM seen_writes")
            .fetch_one(&server.app.db)
            .await
            .unwrap()
    };
    let a = Device::new();
    let account = Account::create(&server, &a, &[]).await;
    let pk = server.account_pk(&account.id).await;
    server.clock.advance_ms(10 * MINUTE_MS);
    let ca = account.sign_in(&server, &a).await;
    feed(&ca, 0).await;
    wait_for(&server, pk, &a.id, START_MS).await;
    assert_eq!(writes().await, 1);
    // Many calls in the same hour, one after the other and at once, write nothing more.
    for _ in 0..20 {
        feed(&ca, 0).await;
    }
    server.clock.advance_ms(40 * MINUTE_MS);
    let (x, y, z) = tokio::join!(feed(&ca, 0), feed(&ca, 0), ca.get(LOG_PATH));
    assert!(x.sequence == y.sequence && z.status == 200);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(writes().await, 1, "no write within the hour");
    assert_eq!(stored(&server, pk, &a.id).await, Some(START_MS as i64));
    // The next hour writes once more, with that hour.
    server.clock.advance_ms(15 * MINUTE_MS);
    let (x, y) = tokio::join!(feed(&ca, 0), feed(&ca, 0));
    assert_eq!(x.sequence, y.sequence);
    wait_for(&server, pk, &a.id, START_MS + HOUR_MS).await;
    for _ in 0..5 {
        feed(&ca, 0).await;
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(writes().await, 2);
}

#[tokio::test]
async fn another_account_sees_none_of_these_times() {
    let server = TestServer::start("seen-other-account").await;
    let a = Device::new();
    let x = Device::new();
    let mine = Account::create(&server, &a, &[]).await;
    let theirs = Account::create(&server, &x, &[]).await;
    let (pk_mine, pk_theirs) = (
        server.account_pk(&mine.id).await,
        server.account_pk(&theirs.id).await,
    );
    let ca = mine.sign_in(&server, &a).await;
    let cx = theirs.sign_in(&server, &x).await;
    feed(&ca, 0).await;
    feed(&cx, 0).await;
    wait_for(&server, pk_mine, &a.id, START_MS).await;
    wait_for(&server, pk_theirs, &x.id, START_MS).await;
    let list = seen_list(&cx).await;
    assert_eq!(list.devices.len(), 1);
    assert_eq!(list.devices[0].device, x.id);
    assert!(list.devices.iter().all(|d| d.device != a.id));
    // The route takes no account or device, so there is nothing to point at another account;
    // a query that tries is ignored, and a path below the route does not exist.
    let tried = cx
        .get(&format!("{DEVICES_PATH}?account={}", mine.id))
        .await
        .json::<DevicesSeen>();
    assert_eq!(tried, list);
    assert_eq!(
        cx.get(&format!("{DEVICES_PATH}/{}", a.id)).await.status,
        404
    );
    // Without a session nobody sees anything.
    let anonymous = Client::new(server.addr);
    assert_eq!(anonymous.get(DEVICES_PATH).await.status, 401);
}

#[tokio::test]
async fn a_recovery_session_may_not_read_the_list() {
    let server = TestServer::start("seen-recovery").await;
    let a = Device::new();
    let r = Device::with_recovery(true);
    let account = Account::create(&server, &a, &[&r]).await;
    let cr = account.sign_in(&server, &r).await;
    assert_eq!(cr.get(DEVICES_PATH).await.code(), ErrorCode::Forbidden);
}

#[tokio::test]
async fn a_removed_device_is_forgotten_and_never_listed() {
    let server = TestServer::start("seen-removed").await;
    let a = Device::new();
    let b = Device::new();
    let mut account = Account::create(&server, &a, &[&b]).await;
    let pk = server.account_pk(&account.id).await;
    let ca = account.sign_in(&server, &a).await;
    let cb = account.sign_in(&server, &b).await;
    feed(&ca, 0).await;
    feed(&cb, 0).await;
    wait_for(&server, pk, &a.id, START_MS).await;
    wait_for(&server, pk, &b.id, START_MS).await;
    assert_eq!(seen_list(&ca).await.devices.len(), 2);
    assert_eq!(account.remove(&ca, &a, &[b.id]).await.status, 200);
    assert_eq!(
        stored(&server, pk, &b.id).await,
        None,
        "deleted with the device"
    );
    let list = seen_list(&ca).await;
    assert_eq!(list.devices.len(), 1);
    assert_eq!(list.devices[0].device, a.id);
    // A write that was under way when the device went (its session already checked) finds
    // the session gone and writes nothing.
    let token = SessionToken::from_base64url(cb.token.as_deref().unwrap()).unwrap();
    let hash = hangar_drive_server::app::sha256(token.expose());
    server.clock.advance_ms(HOUR_MS);
    let written = devices::record_seen(&server.app, pk, &b.id, &hash, START_MS + HOUR_MS)
        .await
        .unwrap();
    assert!(!written);
    assert_eq!(stored(&server, pk, &b.id).await, None);
}

#[tokio::test]
async fn a_row_left_for_a_device_no_longer_current_is_not_listed() {
    // A row written before this server deleted rows with the device (or by hand) stays hidden:
    // the list follows the verified device log, not the table.
    let server = TestServer::start("seen-stale-row").await;
    let a = Device::new();
    let b = Device::new();
    let mut account = Account::create(&server, &a, &[&b]).await;
    let pk = server.account_pk(&account.id).await;
    let ca = account.sign_in(&server, &a).await;
    assert_eq!(account.remove(&ca, &a, &[b.id]).await.status, 200);
    let stranger = DeviceId::from_bytes(random());
    for device in [b.id, stranger] {
        sqlx::query("INSERT INTO device_seen (account_pk, device, seen_ms) VALUES (?, ?, ?)")
            .bind(pk)
            .bind(device.as_bytes().as_slice())
            .bind(START_MS as i64)
            .execute(&server.app.db)
            .await
            .unwrap();
    }
    let list = seen_list(&ca).await;
    assert!(list.devices.iter().all(|d| d.device == a.id), "{list:?}");
}

#[tokio::test]
async fn the_migration_runs_on_an_existing_database() {
    // A database of the previous release: migrations up to 0006, with an account and a session.
    let dir = data_dir("seen-migration");
    let migrations = dir.join("migrations");
    std::fs::create_dir_all(&migrations).unwrap();
    let source = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("migrations");
    for entry in std::fs::read_dir(&source).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if name.as_str() < "0007" {
            std::fs::copy(&path, migrations.join(&name)).unwrap();
        }
    }
    let file = dir.join("meta.db");
    {
        let options = sqlx::sqlite::SqliteConnectOptions::new()
            .filename(&file)
            .create_if_missing(true)
            .foreign_keys(true);
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .unwrap();
        sqlx::migrate::Migrator::new(migrations.as_path())
            .await
            .unwrap()
            .run(&pool)
            .await
            .unwrap();
        let missing: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'device_seen'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(missing, 0, "the old database has no table yet");
        sqlx::query("INSERT INTO accounts (pk, id, created_ms) VALUES (1, ?, 0)")
            .bind([7u8; 16].as_slice())
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO sessions (token_hash, account_pk, device, recovery, expires_ms) \
             VALUES (?, 1, ?, 0, 1)",
        )
        .bind([1u8; 32].as_slice())
        .bind([2u8; 16].as_slice())
        .execute(&pool)
        .await
        .unwrap();
        pool.close().await;
    }
    let db = hangar_drive_server::db::connect(&file).await.unwrap();
    let sessions: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sessions")
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(sessions, 1, "the old rows stay");
    let seen: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM device_seen")
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(seen, 0);
    sqlx::query("INSERT INTO device_seen (account_pk, device, seen_ms) VALUES (1, ?, 0)")
        .bind([2u8; 16].as_slice())
        .execute(&db)
        .await
        .unwrap();
    // The row goes with its account.
    sqlx::query("DELETE FROM accounts WHERE pk = 1")
        .execute(&db)
        .await
        .unwrap();
    let seen: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM device_seen")
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(seen, 0);
    db.close().await;
    // A second start applies nothing twice.
    let db = hangar_drive_server::db::connect(&file).await.unwrap();
    db.close().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn a_clock_that_went_back_never_lowers_the_stored_hour() {
    let server = TestServer::start("seen-clock-back").await;
    let a = Device::new();
    let account = Account::create(&server, &a, &[]).await;
    let pk = server.account_pk(&account.id).await;
    let ca = account.sign_in(&server, &a).await;
    let token = SessionToken::from_base64url(ca.token.as_deref().unwrap()).unwrap();
    let hash = hangar_drive_server::app::sha256(token.expose());
    let later = START_MS + 3 * HOUR_MS;
    assert!(devices::record_seen(&server.app, pk, &a.id, &hash, later)
        .await
        .unwrap());
    // A second server, or this one after its clock went back, writes an earlier hour: no change.
    let written = devices::record_seen(&server.app, pk, &a.id, &hash, START_MS)
        .await
        .unwrap();
    assert!(!written);
    assert_eq!(stored(&server, pk, &a.id).await, Some(later as i64));
}
