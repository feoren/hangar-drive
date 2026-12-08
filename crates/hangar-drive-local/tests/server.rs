//! The local server over real sockets on 127.0.0.1 (ADR 0003, sections 1 to 3 and the request
//! checks of section 8): the hello proof, the admission order, every route with its error codes,
//! the path rule, the answer mapping, the end of the endpoint file.

mod common;

use std::io::{BufReader, Write as _};
use std::sync::Arc;

use common::{connect, nonce, raw, read_reply, request_bytes, Client, Harness};
use hangar_drive_local::fake::Consent;
use hangar_drive_local::files::ENDPOINT_FILE;
use hangar_drive_local::proof::{self, PROOF_HEADER};
use hangar_drive_local::scratch::ScratchDir;
use hangar_drive_local::{
    AccountState, Connection, Direction, DriveState, FolderReason, ItemQuery, ItemState, NotActive,
    NotSyncedReason, OutsideState, PauseReason, RelPath, StatusView,
};
use hangar_drive_protocol::profile::FolderProfile;
use serde_json::json;

fn sha(byte: u8) -> [u8; 32] {
    [byte; 32]
}

fn sha_hex(byte: u8) -> String {
    proof::hex(&sha(byte))
}

#[test]
fn the_hello_is_proven_and_the_connection_carries_exactly_one_request() {
    let harness = Harness::start("hello");
    let client = harness.client();
    let stream = connect(harness.port);
    let mut writer = stream.try_clone().unwrap();
    let mut reader = BufReader::new(stream);
    let hello_nonce = nonce();
    writer
        .write_all(&request_bytes(
            harness.port,
            "/v1/hello",
            &hello_nonce,
            None,
            b"",
            true,
        ))
        .unwrap();
    let hello = read_reply(&mut reader).unwrap();
    assert_eq!(hello.status, 200);
    assert_eq!(hello.body, br#"{"version":1}"#);
    assert!(hello.keep_alive());
    assert!(hello.proven(&client.key, &hello_nonce, "/v1/hello"));
    // Not proven under another nonce or path, nor under Hangar Note's own label.
    assert!(!hello.proven(&client.key, &nonce(), "/v1/hello"));
    assert!(!hello.proven(&client.key, &hello_nonce, "/v1/status"));
    let request_nonce = nonce();
    writer
        .write_all(&request_bytes(
            harness.port,
            "/v1/status",
            &request_nonce,
            Some(&harness.token),
            br#"{"version":1}"#,
            true,
        ))
        .unwrap();
    let status = read_reply(&mut reader).unwrap();
    assert_eq!(status.status, 200);
    assert!(status.proven(&client.key, &request_nonce, "/v1/status"));
    assert!(
        !status.keep_alive(),
        "a second request closes the connection"
    );
    // A third request on the same connection gets nothing.
    let _ = writer.write_all(&request_bytes(
        harness.port,
        "/v1/status",
        &nonce(),
        Some(&harness.token),
        br#"{"version":1}"#,
        false,
    ));
    assert!(read_reply(&mut reader).is_err());
}

#[test]
fn a_hello_that_asks_to_close_is_answered_and_closed() {
    let harness = Harness::start("hello-close");
    let client = harness.client();
    let n = nonce();
    let reply = raw(
        harness.port,
        &request_bytes(harness.port, "/v1/hello", &n, None, b"", false),
    )
    .unwrap();
    assert_eq!(reply.status, 200);
    assert!(!reply.keep_alive());
    assert!(reply.proven(&client.key, &n, "/v1/hello"));
}

#[test]
fn a_missing_or_wrong_token_is_a_proven_unauthorized() {
    let harness = Harness::start("token");
    let client = harness.client();
    let wrong = proof::Token::generate().unwrap();
    for token in [
        None,
        Some(wrong.as_str().to_owned()),
        Some(harness.token.to_uppercase()),
        Some(harness.token[1..].to_owned()),
        Some(format!("{}0", harness.token)),
    ] {
        let exchange = client.exchange_with("/v1/status", br#"{"version":1}"#, token.as_deref());
        assert_eq!(exchange.reply.status, 401, "{token:?}");
        assert_eq!(
            exchange.reply.body,
            br#"{"version":1,"error":"unauthorized"}"#
        );
    }
    // The routes behind it were never asked.
    assert!(harness.drive.requests().is_empty());
}

fn refused(
    port: u16,
    head: &str,
    body: &str,
    key: &[u8; 32],
    n: &str,
    path: &str,
) -> (u16, String, bool) {
    let request = format!("{head}Content-Length: {}\r\n\r\n{body}", body.len());
    let reply = raw(port, request.as_bytes()).unwrap();
    assert!(
        !reply
            .headers
            .iter()
            .any(|(name, _)| name.to_ascii_lowercase().starts_with("access-control")),
        "no CORS header ever"
    );
    let proven = reply.proven(key, n, path);
    (reply.status, reply.error().unwrap_or_default(), proven)
}

#[test]
fn browsers_foreign_hosts_media_types_and_nonces_are_refused_in_order() {
    let harness = Harness::start("admission");
    let client = harness.client();
    let port = harness.port;
    let token = &harness.token;
    let n = nonce();
    let base = |host: &str, extra: &str, content_type: &str, nonce: &str| {
        format!(
            "POST /v1/status HTTP/1.1\r\nHost: {host}\r\nAuthorization: Bearer {token}\r\n\
             {extra}Content-Type: {content_type}\r\nX-Channel-Nonce: {nonce}\r\n"
        )
    };
    let own = format!("127.0.0.1:{port}");
    let body = r#"{"version":1}"#;
    for (head, status, code) in [
        // A browser page, also with everything else right.
        (
            base(
                &own,
                "Origin: http://example.invalid\r\n",
                "application/json",
                &n,
            ),
            403,
            "forbidden",
        ),
        (
            base(&own, "Origin: null\r\n", "application/json", &n),
            403,
            "forbidden",
        ),
        (
            base(
                &own,
                "Sec-Fetch-Site: cross-site\r\n",
                "application/json",
                &n,
            ),
            403,
            "forbidden",
        ),
        // DNS rebinding: any other host name or port.
        (
            base(&format!("localhost:{port}"), "", "application/json", &n),
            403,
            "forbidden",
        ),
        (
            base(
                &format!("127.0.0.1:{}", port.wrapping_add(1)),
                "",
                "application/json",
                &n,
            ),
            403,
            "forbidden",
        ),
        (
            base("127.0.0.1", "", "application/json", &n),
            403,
            "forbidden",
        ),
        // The browser check comes before the media type.
        (
            base(&own, "Origin: x\r\n", "text/plain", &n),
            403,
            "forbidden",
        ),
        (
            base(&own, "", "text/plain", &n),
            415,
            "unsupported-media-type",
        ),
        (
            base(&own, "", "application/x-www-form-urlencoded", &n),
            415,
            "unsupported-media-type",
        ),
    ] {
        let (got, error, proven) = refused(port, &head, body, &client.key, &n, "/v1/status");
        assert_eq!((got, error.as_str()), (status, code), "{head}");
        assert!(proven, "a refusal with a nonce is proven: {head}");
    }
    // The media type before the nonce, the nonce before the token.
    let head = base(&own, "", "text/plain", "short");
    let (got, error, _) = refused(port, &head, body, &client.key, &n, "/v1/status");
    assert_eq!((got, error.as_str()), (415, "unsupported-media-type"));
    let head = format!(
        "POST /v1/status HTTP/1.1\r\nHost: {own}\r\nContent-Type: application/json\r\n\
         X-Channel-Nonce: {n}\r\n"
    );
    let (got, error, proven) = refused(port, &head, body, &client.key, &n, "/v1/status");
    assert_eq!((got, error.as_str(), proven), (401, "unauthorized", true));
    // A malformed nonce cannot be proven over; the answer says bad-request without a proof.
    let no_host_nonce = format!(
        "POST /v1/status HTTP/1.1\r\nHost: {own}\r\nContent-Type: application/json\r\n\
         X-Channel-Nonce: {}\r\n",
        n.to_uppercase()
    );
    let (got, error, _) = refused(port, &no_host_nonce, body, &client.key, &n, "/v1/status");
    assert_eq!((got, error.as_str()), (400, "bad-request"));
    let without =
        format!("POST /v1/status HTTP/1.1\r\nHost: {own}\r\nContent-Type: application/json\r\n");
    let reply = raw(
        port,
        format!("{without}Content-Length: 13\r\n\r\n{body}").as_bytes(),
    )
    .unwrap();
    assert_eq!(reply.status, 400);
    assert!(reply.header(PROOF_HEADER).is_none());
}

#[test]
fn heads_that_cannot_be_read_are_refused_without_a_proof() {
    let harness = Harness::start("heads");
    let port = harness.port;
    let n = nonce();
    let common = format!(
        "Host: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nX-Channel-Nonce: {n}\r\n"
    );
    for (request, status, code) in [
        (format!("GET /v1/status HTTP/1.1\r\n{common}Content-Length: 0\r\n\r\n"), 405, "method-not-allowed"),
        // A CORS preflight: 405 and no CORS header.
        (format!("OPTIONS /v1/status HTTP/1.1\r\n{common}Access-Control-Request-Method: POST\r\nContent-Length: 0\r\n\r\n"), 405, "method-not-allowed"),
        (format!("POST /v1/status HTTP/1.1\r\n{common}\r\n"), 411, "length-required"),
        (format!("POST /v1/status HTTP/1.1\r\n{common}Transfer-Encoding: chunked\r\n\r\n"), 400, "bad-request"),
        (format!("POST /v1/status HTTP/1.1\r\n{common}X-Large: {}\r\nContent-Length: 0\r\n\r\n", "a".repeat(17 * 1024)), 431, "headers-too-large"),
        (format!("POST /v1/status HTTP/2\r\n{common}Content-Length: 0\r\n\r\n"), 400, "bad-request"),
    ] {
        let reply = raw(port, request.as_bytes()).unwrap();
        assert_eq!((reply.status, reply.error().unwrap()), (status, code.to_owned()));
        assert!(reply.header(PROOF_HEADER).is_none());
        assert!(!reply
            .headers
            .iter()
            .any(|(name, _)| name.to_ascii_lowercase().starts_with("access-control")));
    }
}

#[test]
fn bodies_beyond_their_route_limit_are_refused_before_they_are_read() {
    let harness = Harness::start("body-limits");
    let client = harness.client();
    let port = harness.port;
    // The hello takes no body.
    let n = nonce();
    let reply = raw(
        port,
        &request_bytes(port, "/v1/hello", &n, None, b"x", true),
    )
    .unwrap();
    assert_eq!(
        (reply.status, reply.error().unwrap().as_str()),
        (413, "too-large")
    );
    assert!(reply.proven(&client.key, &n, "/v1/hello"));
    // Only the announced length counts: nothing of the body is sent, the answer comes anyway.
    for (path, limit) in [
        ("/v1/status", 4 * 1024u64),
        ("/v1/folders/request", 4 * 1024),
        ("/v1/events", 4 * 1024),
        ("/v1/items/status", 512 * 1024),
    ] {
        let n = nonce();
        let head = format!(
            "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {}\r\n\
             Content-Type: application/json\r\nX-Channel-Nonce: {n}\r\nContent-Length: {}\r\n\r\n",
            harness.token,
            limit + 1
        );
        let reply = raw(port, head.as_bytes()).unwrap();
        assert_eq!(
            (reply.status, reply.error().unwrap().as_str()),
            (413, "too-large"),
            "{path}"
        );
        assert!(reply.proven(&client.key, &n, path));
    }
    // At the limit it is read: a status body padded to exactly 4 KiB.
    let padded = format!("{}{}", r#"{"version":1}"#, " ".repeat(4 * 1024 - 13));
    assert_eq!(padded.len(), 4 * 1024);
    assert_eq!(client.call_raw("/v1/status", padded.as_bytes()).status, 200);
    // And `items/status` at its 512 KiB, which answers by the notes' state (not active here).
    let items = r#"{"version":1,"items":[]}"#;
    let padded = format!("{items}{}", " ".repeat(512 * 1024 - items.len()));
    let reply = client.call_raw("/v1/items/status", padded.as_bytes());
    assert_eq!(
        (reply.status, reply.error().unwrap().as_str()),
        (409, "not-active")
    );
}

#[test]
fn unknown_routes_versions_fields_and_broken_json_have_their_codes() {
    let harness = Harness::start("codes");
    let client = harness.client();
    for (path, body, status, code) in [
        ("/v1/nothing", r#"{"version":1}"#, 404, "unknown-route"),
        ("/v1/status/", r#"{"version":1}"#, 404, "unknown-route"),
        ("/V1/status", r#"{"version":1}"#, 404, "unknown-route"),
        ("/v1/status", r#"{"version":2}"#, 400, "unsupported-version"),
        (
            "/v1/status",
            r#"{"version":1,"extra":true}"#,
            400,
            "bad-request",
        ),
        ("/v1/status", r#"{}"#, 400, "bad-request"),
        ("/v1/status", "not json", 400, "bad-request"),
        ("/v1/status", "", 400, "bad-request"),
        (
            "/v1/folders/request",
            r#"{"version":1}"#,
            400,
            "bad-request",
        ),
        (
            "/v1/folders/request",
            r#"{"version":1,"profile":"hangar-note-1","path":"C:/x"}"#,
            400,
            "bad-request",
        ),
        (
            "/v1/folders/request",
            r#"{"version":1,"profile":"plain"}"#,
            400,
            "invalid",
        ),
        (
            "/v1/folders/request",
            r#"{"version":1,"profile":"hangar-note-2"}"#,
            400,
            "invalid",
        ),
        (
            "/v1/folders/request",
            r#"{"version":1,"profile":""}"#,
            400,
            "invalid",
        ),
        (
            "/v1/folders/request",
            r#"{"version":2,"profile":"hangar-note-1"}"#,
            400,
            "unsupported-version",
        ),
        (
            "/v1/events",
            r#"{"version":1,"cursor":null}"#,
            400,
            "bad-request",
        ),
        (
            "/v1/events",
            r#"{"version":1,"cursor":null,"waitMs":25001}"#,
            400,
            "invalid",
        ),
        (
            "/v1/events",
            r#"{"version":1,"cursor":null,"waitMs":-1}"#,
            400,
            "bad-request",
        ),
        (
            "/v1/events",
            r#"{"version":1,"cursor":7,"waitMs":0}"#,
            400,
            "bad-request",
        ),
        (
            "/v1/events",
            r#"{"version":1,"cursor":"","waitMs":0}"#,
            400,
            "invalid",
        ),
        (
            "/v1/events",
            r#"{"version":1,"cursor":"a b","waitMs":0}"#,
            400,
            "invalid",
        ),
        (
            "/v1/events",
            r#"{"version":1,"cursor":"ä","waitMs":0}"#,
            400,
            "invalid",
        ),
    ] {
        let reply = client.call_raw(path, body.as_bytes());
        assert_eq!(
            (reply.status, reply.error().unwrap_or_default()),
            (status, code.to_owned()),
            "{path} {body}"
        );
        assert_eq!(reply.json()["version"], 1);
    }
    let long = "a".repeat(65);
    let reply = client.call(
        "/v1/events",
        &json!({ "version": 1, "cursor": long, "waitMs": 0 }),
    );
    assert_eq!(reply.error().as_deref(), Some("invalid"));
    // None of the refused requests reached the engine.
    assert!(harness.drive.requests().is_empty());
}

#[test]
fn status_maps_every_state_of_the_contract() {
    let harness = Harness::start("status");
    let client = harness.client();
    let drive = &harness.drive;
    let status = || client.call("/v1/status", &json!({ "version": 1 })).json();
    assert_eq!(
        status(),
        json!({
            "version": 1, "appVersion": "0.2.3-7", "account": "ready", "connection": "online",
            "paused": false, "notes": { "state": "none" }
        })
    );
    drive.set_consent(Consent::Requested);
    drive.set_folder(Err(FolderReason::Missing));
    assert_eq!(
        status()["notes"],
        json!({ "state": "waitingForFolder", "reason": "missing" })
    );
    drive.set_folder(Ok(()));
    assert_eq!(status()["notes"], json!({ "state": "requested" }));
    drive.set_consent(Consent::Granted);
    assert_eq!(
        status()["notes"],
        json!({ "state": "active", "folderName": "Hangar Note" })
    );
    drive.set_last_sync(Some(1_764_240_000_000));
    assert_eq!(
        status()["notes"],
        json!({ "state": "active", "folderName": "Hangar Note", "lastSyncMs": 1_764_240_000_000u64 })
    );
    drive.set_folder(Err(FolderReason::HangarTooOld));
    assert_eq!(
        status()["notes"],
        json!({ "state": "unavailable", "reason": "hangarTooOld" })
    );
    drive.set_folder(Err(FolderReason::Refused));
    assert_eq!(
        status()["notes"],
        json!({ "state": "unavailable", "reason": "refused" })
    );
    drive.set_consent(Consent::Declined);
    assert_eq!(status()["notes"], json!({ "state": "declined" }));
    drive.set_account(AccountState::NotSetUp);
    assert_eq!(status()["account"], "notSetUp");
    drive.set_account(AccountState::NeedsAttention);
    assert_eq!(status()["account"], "needsAttention");
    drive.set_connection(Connection::Offline, true);
    let value = status();
    assert_eq!(
        (value["connection"].clone(), value["paused"].clone()),
        (json!("offline"), json!(true))
    );
}

#[test]
fn a_folder_request_follows_the_table_and_never_waits() {
    let harness = Harness::start("request");
    let client = harness.client();
    let request = || {
        client
            .call(
                "/v1/folders/request",
                &json!({ "version": 1, "profile": "hangar-note-1" }),
            )
            .json()
    };
    assert_eq!(request(), json!({ "version": 1, "state": "requested" }));
    assert_eq!(request(), json!({ "version": 1, "state": "requested" }));
    harness.drive.set_consent(Consent::None);
    harness.drive.set_folder(Err(FolderReason::Refused));
    assert_eq!(
        request(),
        json!({ "version": 1, "state": "waitingForFolder", "reason": "refused" })
    );
    harness.drive.set_consent(Consent::Declined);
    assert_eq!(request(), json!({ "version": 1, "state": "declined" }));
    harness.drive.set_consent(Consent::Granted);
    harness.drive.set_folder(Ok(()));
    // The answer names the state only; the folder name is the status's.
    assert_eq!(request(), json!({ "version": 1, "state": "active" }));
    assert_eq!(
        harness.drive.requests(),
        vec![FolderProfile::HangarNote1; 5]
    );
}

#[test]
fn items_status_answers_each_path_in_request_order_and_never_a_hash() {
    let harness = Harness::start("items");
    let client = harness.client();
    let drive = &harness.drive;
    drive.set_consent(Consent::Granted);
    let key = "3f2a9c0e5b7d41e8a6c4f0b2d9e1a7c3";
    let copies: Vec<RelPath> = (0..20)
        .map(|i| RelPath::new(format!("general/D ({i}).md")).unwrap())
        .collect();
    drive.set_item("general/A.md", sha(1), ItemState::Synced);
    drive.set_item(
        &format!("{key}/Plan.md"),
        sha(2),
        ItemState::Pending {
            direction: Some(Direction::Up),
        },
    );
    drive.set_item(
        "general/Riesig.md",
        sha(3),
        ItemState::NotSynced(NotSyncedReason::TooLargeForNotes),
    );
    drive.set_item(
        "general/D.md",
        sha(4),
        ItemState::Conflict {
            with: copies.clone(),
        },
    );
    drive.set_item(
        "general/E.md",
        sha(5),
        ItemState::Paused {
            reason: PauseReason::Locked,
            direction: Some(Direction::Up),
        },
    );
    drive.set_item(
        "general/F.md",
        sha(6),
        ItemState::Offline {
            direction: Some(Direction::Down),
        },
    );
    drive.set_item("general/G.md", sha(7), ItemState::Synced);
    let ask = [
        ("general/A.md", sha_hex(1)),
        (&format!("{key}/Plan.md") as &str, sha_hex(2)),
        ("general/Riesig.md", sha_hex(3)),
        ("general/D.md", sha_hex(4)),
        ("general/E.md", sha_hex(5)),
        ("general/F.md", sha_hex(6)),
        // Another version than the synced one: pending, without a direction.
        ("general/G.md", sha_hex(8)),
        ("general/Unbekannt.md", sha_hex(9)),
        // The same path twice is answered twice.
        ("general/A.md", sha_hex(1)),
    ];
    let body = json!({
        "version": 1,
        "items": ask.iter().map(|(p, h)| json!({ "path": p, "sha256": h })).collect::<Vec<_>>(),
    });
    let reply = client.call("/v1/items/status", &body);
    assert_eq!(reply.status, 200);
    let with: Vec<String> = copies.iter().take(16).map(|p| p.to_string()).collect();
    assert_eq!(
        reply.json(),
        json!({ "version": 1, "items": [
            { "path": "general/A.md", "state": "synced" },
            { "path": format!("{key}/Plan.md"), "state": "pending", "direction": "up" },
            { "path": "general/Riesig.md", "state": "notSynced", "reason": "tooLargeForNotes" },
            { "path": "general/D.md", "state": "conflict", "conflictWith": with },
            { "path": "general/E.md", "state": "paused", "direction": "up", "reason": "locked" },
            { "path": "general/F.md", "state": "offline", "direction": "down" },
            { "path": "general/G.md", "state": "pending" },
            { "path": "general/Unbekannt.md", "state": "notSynced", "reason": "unknown" },
            { "path": "general/A.md", "state": "synced" },
        ]})
    );
    let text = String::from_utf8(reply.body.clone()).unwrap();
    for (_, hash) in &ask {
        assert!(
            !text.contains(hash.as_str()),
            "an answer never carries a hash"
        );
    }
    // An empty list is answered, too.
    let empty = client.call("/v1/items/status", &json!({ "version": 1, "items": [] }));
    assert_eq!(empty.json(), json!({ "version": 1, "items": [] }));
}

#[test]
fn items_status_refuses_bad_items_and_inactive_notes() {
    let harness = Harness::start("items-refused");
    let client = harness.client();
    let one = |path: &str, hash: &str| {
        client.call(
            "/v1/items/status",
            &json!({ "version": 1, "items": [{ "path": path, "sha256": hash }] }),
        )
    };
    // Not active: a proven 409, and the engine decided it.
    let reply = one("general/A.md", &sha_hex(1));
    assert_eq!(
        (reply.status, reply.error().unwrap().as_str()),
        (409, "not-active")
    );
    assert_eq!(reply.body, br#"{"version":1,"error":"not-active"}"#);
    assert_eq!(harness.drive.item_calls(), 1);
    harness.drive.set_consent(Consent::Granted);
    let long = format!("general/{}", "a".repeat(1024));
    let deep = vec!["a"; 17].join("/");
    let bad_paths = [
        "",
        "../x.md",
        "general/../x.md",
        "general/./x.md",
        "/general/x.md",
        "//server/share/x.md",
        "general\\x.md",
        "\\\\?\\C:\\x.md",
        "C:/x.md",
        "C:x.md",
        "general//x.md",
        "general/x.md/",
        "general/a\u{0}.md",
        "general/a\u{1}.md",
        "general/a\u{7f}.md",
        "general/a\u{85}.md",
        &long,
        &deep,
    ];
    for path in bad_paths {
        let reply = one(path, &sha_hex(1));
        assert_eq!(
            (reply.status, reply.error().unwrap().as_str()),
            (400, "invalid"),
            "{path:?}"
        );
    }
    for hash in [
        sha_hex(0xab).to_uppercase(),
        sha_hex(1)[1..].to_owned(),
        format!("{}0", sha_hex(1)),
        "g".repeat(64),
        String::new(),
    ] {
        let reply = one("general/A.md", &hash);
        assert_eq!(
            (reply.status, reply.error().unwrap().as_str()),
            (400, "invalid"),
            "{hash}"
        );
    }
    // One bad item among good ones fails the whole request.
    let mixed = json!({ "version": 1, "items": [
        { "path": "general/A.md", "sha256": sha_hex(1) },
        { "path": "general/../B.md", "sha256": sha_hex(1) },
    ]});
    assert_eq!(
        client.call("/v1/items/status", &mixed).error().as_deref(),
        Some("invalid")
    );
    // 256 items are taken, 257 are not.
    let many = |n: usize| {
        json!({ "version": 1, "items": (0..n)
            .map(|i| json!({ "path": format!("general/{i}.md"), "sha256": sha_hex(1) }))
            .collect::<Vec<_>>() })
    };
    let reply = client.call("/v1/items/status", &many(256));
    assert_eq!(reply.status, 200);
    assert_eq!(reply.json()["items"].as_array().unwrap().len(), 256);
    assert_eq!(
        client
            .call("/v1/items/status", &many(257))
            .error()
            .as_deref(),
        Some("invalid")
    );
    // An unknown field in an item, or a hash that is not a string.
    let extra = json!({ "version": 1, "items": [{ "path": "general/A.md", "sha256": sha_hex(1), "x": 1 }] });
    assert_eq!(
        client.call("/v1/items/status", &extra).error().as_deref(),
        Some("bad-request")
    );
    let number = json!({ "version": 1, "items": [{ "path": "general/A.md", "sha256": 5 }] });
    assert_eq!(
        client.call("/v1/items/status", &number).error().as_deref(),
        Some("bad-request")
    );
    // Only the two good requests and the first one reached the engine.
    assert_eq!(harness.drive.item_calls(), 2);
}

/// An engine that breaks its promises: the server answers `internal`, never with its text.
struct Broken;

impl DriveState for Broken {
    fn status(&self) -> StatusView {
        panic!("marker-panic-text C:\\Users\\someone");
    }
    fn request_folder(&self, _: FolderProfile) -> OutsideState {
        OutsideState::Declined
    }
    fn items_status(&self, _: &[ItemQuery]) -> Result<Vec<ItemState>, NotActive> {
        Ok(vec![ItemState::Synced; 3])
    }
}

#[test]
fn a_broken_engine_gives_internal_without_details() {
    let dir = ScratchDir::new("broken");
    let (server, port, token) = common::start_on(&dir, Arc::new(Broken));
    let client = Client::new(port, &token);
    let reply = client.call("/v1/status", &json!({ "version": 1 }));
    assert_eq!(reply.status, 500);
    assert_eq!(reply.body, br#"{"version":1,"error":"internal"}"#);
    let reply = client.call(
        "/v1/items/status",
        &json!({ "version": 1, "items": [{ "path": "general/A.md", "sha256": sha_hex(1) }] }),
    );
    assert_eq!(reply.body, br#"{"version":1,"error":"internal"}"#);
    // The server still serves after a panic in one request.
    let reply = client.call(
        "/v1/folders/request",
        &json!({ "version": 1, "profile": "hangar-note-1" }),
    );
    assert_eq!(reply.json()["state"], "declined");
    server.stop();
}

#[test]
fn stopping_removes_the_endpoint_and_a_new_run_has_a_new_token() {
    let dir = ScratchDir::new("restart");
    let drive = Arc::new(hangar_drive_local::fake::FakeDrive::new());
    let (server, port, token) = common::start_on(&dir, drive.clone());
    let first = Client::new(port, &token).events(None, 0);
    let cursor = first["cursor"].as_str().unwrap().to_owned();
    server.stop();
    assert!(!dir.join("drive").join(ENDPOINT_FILE).exists());
    assert!(std::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, port)).is_err());
    let (server, port2, token2) = common::start_on(&dir, drive);
    assert_ne!(token, token2);
    let client = Client::new(port2, &token2);
    // The old token is refused by the new run.
    let old = client.exchange_with("/v1/status", br#"{"version":1}"#, Some(&token));
    assert_eq!(old.reply.status, 401);
    // The cursor of the old run is unknown: reset, with the status.
    let again = client.events(Some(&cursor), 0);
    assert_eq!(
        again["events"],
        json!([{ "kind": "reset" }, { "kind": "status" }])
    );
    // An endpoint.json another run wrote in the meantime stays when this one stops.
    let other = r#"{"version":1,"port":1,"pid":1,"token":"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"}"#;
    std::fs::write(dir.join("drive").join(ENDPOINT_FILE), other).unwrap();
    drop(server);
    assert_eq!(
        std::fs::read_to_string(dir.join("drive").join(ENDPOINT_FILE)).unwrap(),
        other
    );
}

#[test]
fn the_server_answers_with_the_known_proof_vector_shape() {
    // The pinned vectors (Hangar Note's `the_drive_proof_matches_pinned_vectors`) checked on the
    // bytes the server really sends: a 409 `not-active` body is exactly the vector's body.
    let harness = Harness::start("vector-shape");
    let client = harness.client();
    let exchange = client.exchange_with(
        "/v1/items/status",
        br#"{"version":1,"items":[]}"#,
        Some(&harness.token),
    );
    assert_eq!(exchange.reply.status, 409);
    assert_eq!(
        exchange.reply.body,
        br#"{"version":1,"error":"not-active"}"#
    );
    let expected = proof::proof(
        &client.key,
        &exchange.nonce,
        "/v1/items/status",
        409,
        br#"{"version":1,"error":"not-active"}"#,
    );
    assert_eq!(exchange.reply.header(PROOF_HEADER), Some(expected.as_str()));
}

#[test]
fn a_flood_of_items_requests_is_answered_busy_beyond_the_burst() {
    let rig = Harness::start("items-flood");
    let client = rig.client();
    let body = json!({ "version": 1, "items": [] });
    let started = std::time::Instant::now();
    let errors: Vec<Option<String>> = (0..80)
        .map(|_| client.call("/v1/items/status", &body).error())
        .collect();
    let busy = errors
        .iter()
        .filter(|e| e.as_deref() == Some("busy"))
        .count();
    // Burst 30 plus 10 per second while the calls ran (one more for the rounding): on a slow
    // machine more pass, never fewer are refused than the bucket allows.
    let earned = (started.elapsed().as_secs_f64() * 10.0).ceil() as usize + 1;
    let allowed = (30 + earned).min(80);
    assert!(
        busy >= 80 - allowed,
        "only {busy} of 80 were refused, at most {allowed} may pass"
    );
    assert!(busy > 0, "the flood was not limited at all");
    // The first requests of the burst are served: the answer is the notes' state, not `busy`.
    assert_ne!(errors[0].as_deref(), Some("busy"));
    // Other routes keep their own limits and are not affected.
    assert_eq!(
        client.call("/v1/status", &json!({ "version": 1 })).error(),
        None
    );
}

/// N-4 of the security review: every authenticated route but `events` has a bucket of its own,
/// so a flood of `status` or `folders/request` is answered `busy` beyond the burst, and a flood
/// of one route leaves the others' budget alone.
#[test]
fn a_flood_of_status_or_folder_requests_is_answered_busy_and_keeps_the_other_routes_open() {
    let rig = Harness::start("status-flood");
    let client = rig.client();
    let busy_of = |path: &str, body: &serde_json::Value| {
        let started = std::time::Instant::now();
        let busy = (0..80)
            .filter(|_| client.call(path, body).error().as_deref() == Some("busy"))
            .count();
        let earned = (started.elapsed().as_secs_f64() * 10.0).ceil() as usize + 1;
        (busy, (30 + earned).min(80))
    };
    let status = json!({ "version": 1 });
    let (busy, allowed) = busy_of("/v1/status", &status);
    assert!(busy > 0 && busy >= 80 - allowed, "status: {busy} busy");
    let request = json!({ "version": 1, "profile": "hangar-note-1" });
    let (busy, allowed) = busy_of("/v1/folders/request", &request);
    assert!(
        busy > 0 && busy >= 80 - allowed,
        "folders/request: {busy} busy"
    );
    // The two floods did not use up the budget of `items/status`, and `events` has no bucket.
    assert_ne!(
        client
            .call("/v1/items/status", &json!({ "version": 1, "items": [] }))
            .error()
            .as_deref(),
        Some("busy")
    );
    for _ in 0..40 {
        let answer = client.events(None, 0);
        assert!(answer["events"].is_array(), "{answer}");
    }
}

/// Security review of step 4: the installed app's folder is shared with the web view's cache, so
/// its rights are only read. A folder other users may write to (Windows: another principal with
/// `FILE_ADD_FILE`; Unix: a group-writable mode) keeps the server off, and nothing is written.
#[test]
fn the_server_does_not_start_in_a_shared_folder_others_may_write_to() {
    let dir = ScratchDir::new("shared-open-start");
    let folder = dir.join("drive");
    std::fs::create_dir_all(&folder).unwrap();
    #[cfg(windows)]
    {
        // The scratch folder inherits Authenticated Users modify from the data drive (or not, on
        // the system drive); INTERACTIVE with FILE_ADD_FILE opens it either way.
        let status = std::process::Command::new("icacls")
            .arg(&folder)
            .args(["/grant", "*S-1-5-4:(WD)"])
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "icacls");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o775)).unwrap();
    }
    let config = hangar_drive_local::ServerConfig {
        dir: folder.clone(),
        dir_kind: hangar_drive_local::files::DirKind::Shared,
        app_version: common::APP_VERSION.to_owned(),
    };
    let started = hangar_drive_local::LocalServer::start_unelevated_for_tests(
        config,
        Arc::new(hangar_drive_local::fake::FakeDrive::new()),
    );
    assert!(
        matches!(started, Err(hangar_drive_local::StartError::Endpoint(_))),
        "{started:?}"
    );
    assert!(!folder.join(ENDPOINT_FILE).exists());
}
