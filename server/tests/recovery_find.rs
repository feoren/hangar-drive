//! Finding an account by its recovery device and the stored sheet tag (ADR 0001, amendment
//! 2026-12-15 "recovery with the server address and the code"), over a real socket.

mod common;

use common::*;
use hangar_drive_crypto::devicelog::entry_hash;
use hangar_drive_protocol::api::*;
use hangar_drive_protocol::ids::{DeviceId, LogHash, RecoveryTag};
use hangar_drive_protocol::{ServerInfo, HEALTH_PATH};
use hangar_drive_server::http::ratelimit::{RateLimiter, Scope};
use hangar_drive_server::service::recovery;

fn request(device: &Device) -> RecoveryFindRequest {
    RecoveryFindRequest {
        device: device.id,
        key: device.identity.public_keys().sign,
    }
}

async fn find(server: &TestServer, device: &Device) -> Reply {
    Client::new(server.addr)
        .post(RECOVERY_FIND_PATH, &request(device))
        .await
}

async fn found(server: &TestServer, device: &Device) -> RecoveryFound {
    let reply = find(server, device).await;
    assert_eq!(
        reply.status,
        200,
        "{}",
        String::from_utf8_lossy(&reply.body)
    );
    reply.json()
}

async fn put_tag(client: &Client, device: DeviceId, tag: u8) -> Reply {
    let tag = RecoveryTag::from_bytes([tag; 16]);
    client
        .send("PUT", RECOVERY_TAG_PATH, &RecoveryTagPut { device, tag })
        .await
}

async fn genesis_of(server: &TestServer, account: &Account) -> LogHash {
    let entry: Vec<u8> =
        sqlx::query_scalar("SELECT entry FROM log_entries WHERE account_pk = ? AND idx = 1")
            .bind(server.account_pk(&account.id).await)
            .fetch_one(&server.app.db)
            .await
            .unwrap();
    entry_hash(1, None, &entry)
}

async fn rows(server: &TestServer) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM recovery_devices")
        .fetch_one(&server.app.db)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_recovery_device_is_found_from_the_first_entry_on_and_after_its_removal() {
    let mut server = TestServer::start("recovery-find").await;
    let owner = Device::new();
    let recovery = Device::with_recovery(true);
    let mut account = Account::create(&server, &owner, &[&recovery]).await;
    let client = account.sign_in(&server, &owner).await;
    assert_eq!(account.rotate(&client, &owner).await.status, 200);

    let hit = found(&server, &recovery).await;
    assert_eq!(hit.server, account.server.unwrap());
    assert_eq!(hit.account, account.id);
    assert_eq!(hit.genesis, genesis_of(&server, &account).await);
    assert_eq!(hit.tag, None);

    // A renewed code: the added recovery device is found as well.
    let renewed = Device::with_recovery(true);
    let reply = account.add(&client, &owner, &renewed).await;
    assert_eq!(reply.status, 200);
    assert_eq!(found(&server, &renewed).await.account, account.id);

    // A used or replaced code stays findable, so the sign-in can say what became of it.
    let reply = account.remove(&client, &owner, &[recovery.id]).await;
    assert_eq!(reply.status, 200);
    assert_eq!(found(&server, &recovery).await.account, account.id);
    server.stop().await.unwrap();
}

#[tokio::test]
async fn an_unknown_or_a_regular_device_is_not_found() {
    let mut server = TestServer::start("recovery-find-unknown").await;
    let owner = Device::new();
    let mut account = Account::create(&server, &owner, &[]).await;
    let client = account.sign_in(&server, &owner).await;
    assert_eq!(account.rotate(&client, &owner).await.status, 200);
    let second = Device::new();
    assert_eq!(account.add(&client, &owner, &second).await.status, 200);
    for device in [&owner, &second, &Device::with_recovery(true)] {
        let reply = find(&server, device).await;
        assert_eq!((reply.status, reply.code()), (404, ErrorCode::NotFound));
    }
    // An app tells this answer apart from a server without the call by the health reply.
    let info: ServerInfo = Client::new(server.addr).get(HEALTH_PATH).await.json();
    assert!(info.recovery_find);
    server.stop().await.unwrap();
}

#[tokio::test]
async fn the_tag_is_written_once_by_a_regular_device_for_a_current_recovery_device() {
    let mut server = TestServer::start("recovery-tag").await;
    let owner = Device::new();
    let recovery = Device::with_recovery(true);
    let mut account = Account::create(&server, &owner, &[&recovery]).await;
    let client = account.sign_in(&server, &owner).await;
    assert_eq!(account.rotate(&client, &owner).await.status, 200);

    // Without a session, with a recovery session, for a regular or an unknown device: refused.
    let nobody = put_tag(&Client::new(server.addr), recovery.id, 1).await;
    assert_eq!(
        (nobody.status, nobody.code()),
        (401, ErrorCode::Unauthorized)
    );
    let rec = account.sign_in(&server, &recovery).await;
    let reply = put_tag(&rec, recovery.id, 1).await;
    assert_eq!((reply.status, reply.code()), (403, ErrorCode::Forbidden));
    for device in [owner.id, DeviceId::from_bytes(random())] {
        let reply = put_tag(&client, device, 1).await;
        assert_eq!((reply.status, reply.code()), (404, ErrorCode::NotFound));
    }
    assert_eq!(found(&server, &recovery).await.tag, None);

    // Stored once; a repeat passes, another tag does not replace it.
    assert_eq!(put_tag(&client, recovery.id, 1).await.status, 204);
    assert_eq!(put_tag(&client, recovery.id, 1).await.status, 204);
    let reply = put_tag(&client, recovery.id, 2).await;
    assert_eq!(
        (reply.status, reply.code()),
        (409, ErrorCode::AlreadyExists)
    );
    let tag = Some(RecoveryTag::from_bytes([1; 16]));
    assert_eq!(found(&server, &recovery).await.tag, tag);

    // Another account cannot write it.
    let stranger = Device::new();
    let mut other = Account::create(&server, &stranger, &[]).await;
    let foreign = other.sign_in(&server, &stranger).await;
    assert_eq!(other.rotate(&foreign, &stranger).await.status, 200);
    let reply = put_tag(&foreign, recovery.id, 3).await;
    assert_eq!((reply.status, reply.code()), (404, ErrorCode::NotFound));

    // A removed recovery device takes no tag any more, and keeps the one it had.
    let renewed = Device::with_recovery(true);
    assert_eq!(account.add(&client, &owner, &renewed).await.status, 200);
    let gone = [recovery.id, renewed.id];
    assert_eq!(account.remove(&client, &owner, &gone).await.status, 200);
    let reply = put_tag(&client, renewed.id, 4).await;
    assert_eq!((reply.status, reply.code()), (404, ErrorCode::NotFound));
    assert_eq!(found(&server, &recovery).await.tag, tag);
    server.stop().await.unwrap();
}

// The security review's M2: any paired device could store a wrong tag and so take a valid code
// out of use. Only the device that put the recovery device into the log takes part.
#[tokio::test]
async fn only_the_device_that_issued_the_code_stores_its_tag() {
    let mut server = TestServer::start("recovery-tag-issuer").await;
    let owner = Device::new();
    let recovery = Device::with_recovery(true);
    let mut account = Account::create(&server, &owner, &[&recovery]).await;
    let client = account.sign_in(&server, &owner).await;
    assert_eq!(account.rotate(&client, &owner).await.status, 200);
    let second = Device::new();
    assert_eq!(account.add(&client, &owner, &second).await.status, 200);
    let paired = account.sign_in(&server, &second).await;

    let reply = put_tag(&paired, recovery.id, 9).await;
    assert_eq!((reply.status, reply.code()), (403, ErrorCode::Forbidden));
    assert_eq!(put_tag(&client, recovery.id, 1).await.status, 204);

    // The same for a code the paired device renewed, the other way round.
    let renewed = Device::with_recovery(true);
    let reply = account.add(&paired, &second, &renewed).await;
    assert_eq!(reply.status, 200);
    let reply = put_tag(&client, renewed.id, 9).await;
    assert_eq!((reply.status, reply.code()), (403, ErrorCode::Forbidden));
    assert_eq!(put_tag(&paired, renewed.id, 2).await.status, 204);
    server.stop().await.unwrap();
}

// The recovery device's ID is public in the account's log: whoever reads the log can list the
// same ID in an account of their own. That must neither displace the owner's account nor keep
// the owner from anything.
#[tokio::test]
async fn a_foreign_account_with_the_same_device_id_never_displaces_the_owner() {
    let mut server = TestServer::start("recovery-find-duplicate").await;
    let owner = Device::new();
    let recovery = Device::with_recovery(true);
    let mut account = Account::create(&server, &owner, &[&recovery]).await;
    let client = account.sign_in(&server, &owner).await;
    assert_eq!(account.rotate(&client, &owner).await.status, 200);

    let mut copy = Device::with_recovery(true);
    copy.id = recovery.id;
    let stranger = Device::new();
    let mut other = Account::create(&server, &stranger, &[&copy]).await;
    let foreign = other.sign_in(&server, &stranger).await;
    assert_eq!(other.rotate(&foreign, &stranger).await.status, 200);
    assert_eq!(put_tag(&foreign, recovery.id, 9).await.status, 204);
    // The stranger's tag sits in the stranger's row only.
    let hit = found(&server, &recovery).await;
    assert_eq!((hit.account, hit.tag), (account.id, None));
    assert_eq!(put_tag(&client, recovery.id, 1).await.status, 204);
    let hit = found(&server, &recovery).await;
    assert_eq!(hit.account, account.id);
    assert_eq!(hit.tag, Some(RecoveryTag::from_bytes([1; 16])));

    // The owner can still append, also a device whose ID a stranger already holds.
    let renewed = Device::with_recovery(true);
    let mut taken = Device::with_recovery(true);
    taken.id = renewed.id;
    assert_eq!(other.add(&foreign, &stranger, &taken).await.status, 200);
    assert_eq!(account.add(&client, &owner, &renewed).await.status, 200);

    // A deleted account takes its rows along; the copy is found only with its own key.
    hangar_drive_server::service::admin::purge_account(&server.app, &account.id)
        .await
        .unwrap();
    assert_eq!(find(&server, &recovery).await.status, 404);
    assert_eq!(found(&server, &copy).await.account, other.id);
    server.stop().await.unwrap();
}

#[tokio::test]
async fn accounts_from_before_the_lookup_are_added_at_the_next_start() {
    const NAME: &str = "recovery-find-backfill";
    let mut server = TestServer::start(NAME).await;
    let owner = Device::new();
    let first = Device::with_recovery(true);
    // A foreign account with a copy of the owner's device ID, older than the owner's own: the
    // stored logs do not say who was first.
    let mut copy = Device::with_recovery(true);
    copy.id = first.id;
    Account::create(&server, &Device::new(), &[&copy]).await;
    let mut account = Account::create(&server, &owner, &[&first]).await;
    let client = account.sign_in(&server, &owner).await;
    assert_eq!(account.rotate(&client, &owner).await.status, 200);
    let second = Device::with_recovery(true);
    assert_eq!(account.add(&client, &owner, &second).await.status, 200);
    assert_eq!(
        account.remove(&client, &owner, &[first.id]).await.status,
        200
    );
    let stranger = Device::new();
    let damaged = Account::create(&server, &stranger, &[]).await;

    // The state an older server leaves: logs, but no rows; one of the logs does not decode.
    for sql in [
        "DELETE FROM recovery_devices",
        "DELETE FROM server_meta WHERE key = 'recovery_devices_filled'",
    ] {
        sqlx::query(sql).execute(&server.app.db).await.unwrap();
    }
    sqlx::query("UPDATE log_entries SET entry = x'00' WHERE account_pk = ?")
        .bind(server.account_pk(&damaged.id).await)
        .execute(&server.app.db)
        .await
        .unwrap();
    assert_eq!(find(&server, &first).await.status, 404);
    server.stop().await.unwrap();
    server.app.db.close().await;

    // The next start of the server fills them in, before it answers anyone.
    let dir = data_dir_of(NAME);
    let config = hangar_drive_server::config::Config::from_lookup(|name| match name {
        "HANGAR_DRIVE_DATA_DIR" => Some(dir.clone().into_os_string()),
        "HANGAR_DRIVE_PUBLIC_URL" => Some(TEST_URL.into()),
        _ => None,
    })
    .unwrap();
    let deps = hangar_drive_server::Deps {
        gc_job: false,
        ..hangar_drive_server::Deps::default()
    };
    let started = hangar_drive_server::build(&config, deps).await.unwrap();
    for device in [&first, &second] {
        let hit = recovery::find(&started.app, &request(device))
            .await
            .unwrap();
        assert_eq!(hit.account, account.id);
    }
    // Once per database; a repeat changes nothing, with or without its marker.
    let db = &started.app.db;
    assert_eq!(recovery::backfill(db).await.unwrap(), 0);
    sqlx::query("DELETE FROM server_meta WHERE key = 'recovery_devices_filled'")
        .execute(db)
        .await
        .unwrap();
    assert_eq!(recovery::backfill(db).await.unwrap(), 0);
}

#[tokio::test]
async fn finding_is_limited_per_address_before_the_lookup() {
    let mut server = TestServer::with(
        "recovery-find-limit",
        Options {
            limiter: RateLimiter::scaled(30),
            ..Options::default()
        },
    )
    .await;
    let limit = Scope::RecoveryFindIp.rule().limit / 30;
    let unknown = Device::with_recovery(true);
    for _ in 0..limit {
        assert_eq!(find(&server, &unknown).await.status, 404);
    }
    let reply = find(&server, &unknown).await;
    assert_eq!((reply.status, reply.code()), (429, ErrorCode::RateLimited));
    assert!(reply.header("retry-after").is_some());
    // The sign-in has limits of its own and goes on.
    let owner = Device::new();
    let account = Account::create(&server, &owner, &[]).await;
    account.sign_in(&server, &owner).await;
    assert_eq!(rows(&server).await, 0);
    server.stop().await.unwrap();
}
