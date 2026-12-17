//! The invite link that is always in the data folder, for container hosts without a terminal
//! (`service::invites`).

mod common;

use common::*;
use hangar_drive_protocol::ids::InviteToken;
use hangar_drive_server::service::invites::{self, Current, DAYS, FILE};

async fn unused_invites(server: &TestServer) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM invites WHERE used_ms IS NULL")
        .fetch_one(&server.app.db)
        .await
        .unwrap()
}

/// One check of the file, which must hold exactly the link the check returns.
async fn refresh(server: &TestServer, name: &str) -> Current {
    let dir = data_dir_of(name);
    let current = invites::refresh(&server.app, &dir).await.unwrap().unwrap();
    let text = std::fs::read_to_string(dir.join(FILE)).unwrap();
    assert_eq!(text, format!("{}\n", current.link));
    current
}

fn token(current: &Current) -> InviteToken {
    let (_, fragment) = current.link.split_once('#').unwrap();
    InviteToken::from_base64url(fragment.split('.').next().unwrap()).unwrap()
}

#[tokio::test]
async fn the_link_of_a_fresh_server_survives_restarts_and_creates_the_account() {
    let name = "invite-file-fresh";
    let mut server = TestServer::start(name).await;
    let first = refresh(&server, name).await;
    assert!(first.first);
    assert!(first.link.starts_with(&format!("{TEST_URL}join#")));
    assert_eq!(
        first.expires_ms,
        server.clock.now() + u64::from(DAYS) * DAY_MS
    );
    let again = refresh(&server, name).await;
    assert!(again == first, "a restart keeps the link");
    assert_eq!(unused_invites(&server).await, 1);

    assert!(
        Account::create_with_invite(&server, &Device::new(), token(&first))
            .await
            .is_ok()
    );
    // The next person gets a link of their own, without a command.
    let next = refresh(&server, name).await;
    assert!(!next.first && next.link != first.link);
    assert!(
        Account::create_with_invite(&server, &Device::new(), token(&next))
            .await
            .is_ok()
    );
    server.stop().await.unwrap();
}

#[tokio::test]
async fn an_ageing_deleted_or_damaged_link_is_replaced() {
    let name = "invite-file-renewed";
    let mut server = TestServer::start(name).await;
    Account::create(&server, &Device::new(), &[]).await;
    let first = refresh(&server, name).await;
    server.clock.advance_ms(7 * DAY_MS);
    assert!(refresh(&server, name).await == first, "seven days are left");
    server.clock.advance_ms(1);
    let second = refresh(&server, name).await;
    assert!(second.link != first.link);
    assert!(
        Account::create_with_invite(&server, &Device::new(), token(&first))
            .await
            .is_ok(),
        "a link sent the day before still works"
    );
    for text in [
        None,
        Some("something else"),
        Some("https://other.example/join#x"),
        Some(&"x".repeat(1 << 20)),
    ] {
        let path = data_dir_of(name).join(FILE);
        match text {
            None => std::fs::remove_file(&path).unwrap(),
            Some(text) => std::fs::write(&path, text).unwrap(),
        }
        assert!(refresh(&server, name).await.link != second.link);
    }
    server.stop().await.unwrap();
}

#[tokio::test]
async fn a_link_for_an_old_address_ends_with_it() {
    let name = "invite-file-moved";
    let mut server = TestServer::start(name).await;
    Account::create(&server, &Device::new(), &[]).await;
    let current = refresh(&server, name).await;
    let old = current.link.replace(TEST_URL, "https://old.example/");
    assert_ne!(old, current.link);
    std::fs::write(data_dir_of(name).join(FILE), old).unwrap();
    assert!(refresh(&server, name).await.link != current.link);
    assert_eq!(unused_invites(&server).await, 1);
    server.stop().await.unwrap();
}

#[tokio::test]
async fn a_link_from_the_log_ends_with_the_first_account_and_operator_invites_stay() {
    let name = "invite-file-logged";
    let mut server = TestServer::start(name).await;
    let logged = refresh(&server, name).await;
    let operator = server.invite().await;
    // The account came another way, so the link in the log is still unused.
    Account::create(&server, &Device::new(), &[]).await;
    let next = refresh(&server, name).await;
    assert!(next.link != logged.link);
    assert!(
        Account::create_with_invite(&server, &Device::new(), token(&logged))
            .await
            .is_err(),
        "whoever reads an old log gets no account"
    );
    assert!(
        Account::create_with_invite(&server, &Device::new(), operator)
            .await
            .is_ok()
    );
    server.stop().await.unwrap();
}

#[tokio::test]
async fn a_file_that_cannot_be_written_leaves_no_invite_behind() {
    let name = "invite-file-blocked";
    let mut server = TestServer::start(name).await;
    let missing = data_dir_of(name).join("missing");
    assert!(invites::refresh(&server.app, &missing).await.is_err());
    assert_eq!(unused_invites(&server).await, 0);
    server.stop().await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn only_the_servers_user_reads_the_file() {
    use std::os::unix::fs::PermissionsExt;
    let name = "invite-file-mode";
    let mut server = TestServer::start(name).await;
    refresh(&server, name).await;
    let mode = std::fs::metadata(data_dir_of(name).join(FILE))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
    server.stop().await.unwrap();
}
