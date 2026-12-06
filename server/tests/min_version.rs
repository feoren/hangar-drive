//! The operator's minimum app version (`HANGAR_DRIVE_MIN_CLIENT_VERSION`, ADR 0001, amendment
//! "minimum app version"): an app whose `User-Agent` names an older version gets
//! `client_outdated` on every route but the health check, before its session is looked at;
//! every other client is served as before, and without the setting every version is.

mod common;

use common::*;
use hangar_drive_protocol::api::*;
use hangar_drive_protocol::version::AppVersion;
use hangar_drive_protocol::HEALTH_PATH;

fn minimum_0_2_0(config: &mut hangar_drive_server::config::Config) {
    config.min_client_version = Some(AppVersion::new(0, 2, 0));
}

fn naming(client: &Client, user_agent: &str) -> Client {
    let mut named = client.clone();
    named.extra.push(("User-Agent", user_agent.to_owned()));
    named
}

#[tokio::test]
async fn an_app_below_the_minimum_is_refused_on_every_call_but_the_health_check() {
    let server = TestServer::with(
        "min-version-refused",
        Options {
            configure: Some(minimum_0_2_0),
            ..Options::default()
        },
    )
    .await;
    let a = Device::new();
    let account = Account::create(&server, &a, &[]).await;
    // The test client names no version, so it signs in as before.
    let session = account.sign_in(&server, &a).await;
    let old = naming(&session, "hangar-drive/0.1.0");

    let reply = old.get(&format!("{FEED_PATH}?after=0")).await;
    assert_eq!(
        reply.status,
        403,
        "{}",
        String::from_utf8_lossy(&reply.body)
    );
    assert_eq!(reply.code(), ErrorCode::ClientOutdated);
    // Before the session: a sign-in of the old app is refused the same way.
    let anonymous = naming(&Client::new(server.addr), "hangar-drive/0.1.0+44");
    let reply = anonymous
        .post(
            CHALLENGE_PATH,
            &ChallengeRequest {
                account: account.id,
                device: a.id,
            },
        )
        .await;
    assert_eq!(reply.code(), ErrorCode::ClientOutdated);
    // The health check answers every client, for the operator's probes and the app's own.
    let health = old.get(HEALTH_PATH).await;
    assert_eq!(health.status, 200);

    // The minimum itself and newer versions are served.
    for user_agent in [
        "hangar-drive/0.2.0",
        "hangar-drive/0.2.3+133",
        "hangar-drive/1.0.0",
    ] {
        let reply = naming(&session, user_agent)
            .get(&format!("{FEED_PATH}?after=0"))
            .await;
        assert_eq!(reply.status, 200, "{user_agent}");
    }
    // A client that names no app version (a script, a browser) is served as before.
    let reply = naming(&session, "curl/8.5.0")
        .get(&format!("{FEED_PATH}?after=0"))
        .await;
    assert_eq!(reply.status, 200);
}

#[tokio::test]
async fn without_a_minimum_every_version_is_served() {
    let server = TestServer::start("min-version-off").await;
    assert_eq!(server.app.min_client_version, None);
    let a = Device::new();
    let account = Account::create(&server, &a, &[]).await;
    let session = account.sign_in(&server, &a).await;
    let reply = naming(&session, "hangar-drive/0.1.0")
        .get(&format!("{FEED_PATH}?after=0"))
        .await;
    assert_eq!(reply.status, 200);
}

#[tokio::test]
async fn the_health_check_tells_the_minimum_so_an_app_can_gate_records_old_apps_cannot_read() {
    let server = TestServer::with(
        "min-version-health",
        Options {
            configure: Some(minimum_0_2_0),
            ..Options::default()
        },
    )
    .await;
    let reply = Client::new(server.addr).get(HEALTH_PATH).await;
    let info: serde_json::Value = serde_json::from_slice(&reply.body).unwrap();
    assert_eq!(info["min_client_version"], "0.2.0");
    // Without the setting the field is left out.
    let plain = TestServer::start("min-version-health-off").await;
    let reply = Client::new(plain.addr).get(HEALTH_PATH).await;
    let info: serde_json::Value = serde_json::from_slice(&reply.body).unwrap();
    assert!(info.get("min_client_version").is_none(), "{info}");
}
