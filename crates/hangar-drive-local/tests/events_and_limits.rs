//! The `events` long poll and the limits over real sockets (ADR 0003, sections 2 and 3): the
//! buffer with its cursor, `reset`, the wait slots, the end of a wait when the server stops, and
//! clients that send slowly or hold connections.

mod common;

use std::io::{Read as _, Write as _};
use std::net::TcpStream;
use std::thread;
use std::time::{Duration, Instant};

use common::{closed_without_answer, connect, nonce, raw, request_bytes, Harness};
use hangar_drive_local::events::BUFFER_LEN;
use hangar_drive_local::{EventSink as _, RelPath};
use serde_json::json;

fn path(text: &str) -> RelPath {
    RelPath::new(text).unwrap()
}

#[test]
fn the_first_call_resets_and_later_calls_get_the_changes() {
    let harness = Harness::start("events");
    let client = harness.client();
    let sink = harness.server().events();
    let first = client.events(None, 25_000);
    assert_eq!(first["events"], json!([{ "kind": "reset" }]));
    let cursor = first["cursor"].as_str().unwrap().to_owned();
    assert!(cursor.len() <= 64 && cursor.is_ascii());
    // Nothing happened: the wait ends on time with the same cursor.
    let started = Instant::now();
    let quiet = client.events(Some(&cursor), 300);
    assert!(started.elapsed() >= Duration::from_millis(300));
    assert_eq!(
        quiet,
        json!({ "version": 1, "cursor": cursor, "events": [] })
    );
    // Changes that happened before the call are answered at once.
    sink.items_changed(&[path("general/Einkauf.md"), path("general/Plan.md")]);
    sink.status_changed();
    sink.items_changed(&[path("general/Einkauf.md")]);
    let started = Instant::now();
    let next = client.events(Some(&cursor), 25_000);
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(
        next["events"],
        json!([
            { "kind": "status" },
            { "kind": "items", "paths": ["general/Einkauf.md", "general/Plan.md"] }
        ])
    );
    let cursor = next["cursor"].as_str().unwrap().to_owned();
    // A waiting call wakes when a change arrives.
    let waiting = {
        let client = harness.client();
        let cursor = cursor.clone();
        thread::spawn(move || {
            let started = Instant::now();
            (client.events(Some(&cursor), 25_000), started.elapsed())
        })
    };
    thread::sleep(Duration::from_millis(300));
    sink.items_changed(&[path("3f2a9c0e5b7d41e8a6c4f0b2d9e1a7c3/Plan.md")]);
    let (woken, took) = waiting.join().unwrap();
    assert!(took < Duration::from_secs(5), "{took:?}");
    assert_eq!(
        woken["events"],
        json!([{ "kind": "items", "paths": ["3f2a9c0e5b7d41e8a6c4f0b2d9e1a7c3/Plan.md"] }])
    );
}

#[test]
fn an_overflowed_buffer_too_many_paths_and_unknown_cursors_reset() {
    let harness = Harness::start("events-reset");
    let client = harness.client();
    let sink = harness.server().events();
    let start = client.events(None, 0)["cursor"]
        .as_str()
        .unwrap()
        .to_owned();
    // More paths than one answer names: reset (with the status, which may be among them).
    let many: Vec<RelPath> = (0..257).map(|i| path(&format!("general/{i}.md"))).collect();
    sink.items_changed(&many);
    let reset = client.events(Some(&start), 0);
    assert_eq!(
        reset["events"],
        json!([{ "kind": "reset" }, { "kind": "status" }])
    );
    let after = reset["cursor"].as_str().unwrap().to_owned();
    // More changes than the buffer holds since a cursor: reset.
    let flood: Vec<RelPath> = (0..BUFFER_LEN + 1)
        .map(|i| path(&format!("general/{}.md", i % 3)))
        .collect();
    sink.items_changed(&flood);
    assert_eq!(
        client.events(Some(&after), 0)["events"],
        json!([{ "kind": "reset" }, { "kind": "status" }])
    );
    // A cursor this run never gave out, in the allowed form: reset.
    for cursor in ["c-118f2a-42", "x", &"a".repeat(64)] {
        assert_eq!(
            client.events(Some(cursor), 0)["events"],
            json!([{ "kind": "reset" }, { "kind": "status" }]),
            "{cursor}"
        );
    }
}

#[test]
fn a_fifth_waiting_events_call_is_busy() {
    let harness = Harness::start("events-busy");
    let client = harness.client();
    let cursor = client.events(None, 0)["cursor"]
        .as_str()
        .unwrap()
        .to_owned();
    let waiters: Vec<_> = (0..4)
        .map(|_| {
            let client = harness.client();
            let cursor = cursor.clone();
            thread::spawn(move || client.events(Some(&cursor), 10_000))
        })
        .collect();
    // All four wait before the fifth asks.
    thread::sleep(Duration::from_millis(700));
    let fifth = client.call(
        "/v1/events",
        &json!({ "version": 1, "cursor": cursor, "waitMs": 10_000 }),
    );
    assert_eq!(
        (fifth.status, fifth.error().as_deref()),
        (503, Some("busy"))
    );
    // The other routes still answer meanwhile.
    assert_eq!(
        client.call("/v1/status", &json!({ "version": 1 })).status,
        200
    );
    harness.server().events().status_changed();
    for waiter in waiters {
        assert_eq!(
            waiter.join().unwrap()["events"],
            json!([{ "kind": "status" }])
        );
    }
    // Their slots are free again.
    assert!(client.events(Some(&cursor), 0)["events"].is_array());
}

#[test]
fn stopping_ends_a_long_poll_at_once() {
    let mut harness = Harness::start("events-stop");
    let client = harness.client();
    let cursor = client.events(None, 0)["cursor"]
        .as_str()
        .unwrap()
        .to_owned();
    let waiting = {
        let client = harness.client();
        thread::spawn(move || {
            let started = Instant::now();
            (client.events(Some(&cursor), 25_000), started.elapsed())
        })
    };
    thread::sleep(Duration::from_millis(300));
    let started = Instant::now();
    harness.server.take().unwrap().stop();
    let stop_took = started.elapsed();
    let (answer, took) = waiting.join().unwrap();
    assert!(stop_took < Duration::from_secs(4), "{stop_took:?}");
    assert!(took < Duration::from_secs(5), "{took:?}");
    // A proven, empty answer: the client keeps its cursor until it finds the next run.
    assert_eq!(answer["events"], json!([]));
    assert!(!harness.endpoint_dir().join("endpoint.json").exists());
}

/// A head that trickles in one byte at a time gets 2 s in total, then the connection closes
/// without an answer.
#[test]
fn a_trickling_head_is_cut_after_its_total_time() {
    let harness = Harness::start("trickle-head");
    let mut stream = connect(harness.port);
    let head = request_bytes(harness.port, "/v1/hello", &nonce(), None, b"", false);
    let started = Instant::now();
    let mut reader = stream.try_clone().unwrap();
    let writer = thread::spawn(move || {
        for byte in head {
            if stream.write_all(&[byte]).is_err() {
                return;
            }
            thread::sleep(Duration::from_millis(100));
        }
    });
    assert!(closed_without_answer(&mut reader));
    let took = started.elapsed();
    assert!(took >= Duration::from_millis(1800), "{took:?}");
    assert!(took < Duration::from_secs(6), "{took:?}");
    let _ = writer.join();
}

/// After a proven hello, a body that trickles in gets 15 s in total, then the connection closes
/// without an answer.
#[test]
fn a_trickling_body_is_cut_after_its_total_time() {
    let harness = Harness::start("trickle-body");
    let client = harness.client();
    let stream = connect(harness.port);
    let mut writer = stream.try_clone().unwrap();
    let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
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
    let hello = common::read_reply(&mut reader).unwrap();
    assert!(hello.proven(&client.key, &hello_nonce, "/v1/hello"));
    let body = br#"{"version":1}                                                           "#;
    let mut request = request_bytes(
        harness.port,
        "/v1/status",
        &nonce(),
        Some(&harness.token),
        body,
        false,
    );
    let body_start = request.len() - body.len();
    let rest = request.split_off(body_start);
    writer.write_all(&request).unwrap();
    let started = Instant::now();
    let trickle = thread::spawn(move || {
        for byte in rest {
            if writer.write_all(&[byte]).is_err() {
                return;
            }
            thread::sleep(Duration::from_millis(500));
        }
    });
    let mut stream = stream;
    assert!(closed_without_answer(&mut stream));
    let took = started.elapsed();
    assert!(took >= Duration::from_secs(14), "{took:?}");
    assert!(took < Duration::from_secs(25), "{took:?}");
    let _ = trickle.join();
}

/// Connections that never send hold their head slot only for their grace: a real client still
/// gets through while more than 16 sit there silently.
#[test]
fn silent_connections_do_not_lock_out_a_real_client() {
    let harness = Harness::start("silent");
    let silent: Vec<TcpStream> = (0..24).map(|_| connect(harness.port)).collect();
    thread::sleep(Duration::from_millis(1200));
    let reply = harness
        .client()
        .call("/v1/status", &json!({ "version": 1 }));
    assert_eq!(reply.status, 200);
    drop(silent);
}

/// A request that comes without a hello is still answered and proven: the hello protects the
/// client, not the server.
#[test]
fn a_request_without_a_hello_is_answered_once() {
    let harness = Harness::start("no-hello");
    let client = harness.client();
    let n = nonce();
    let reply = raw(
        harness.port,
        &request_bytes(
            harness.port,
            "/v1/status",
            &n,
            Some(&harness.token),
            br#"{"version":1}"#,
            true,
        ),
    )
    .unwrap();
    assert_eq!(reply.status, 200);
    assert!(reply.proven(&client.key, &n, "/v1/status"));
    assert!(!reply.keep_alive());
}

/// Reading what remains of a closed connection never yields a second answer.
#[test]
fn nothing_follows_an_answer() {
    let harness = Harness::start("after-answer");
    let mut stream = connect(harness.port);
    let n = nonce();
    stream
        .write_all(&request_bytes(
            harness.port,
            "/v1/status",
            &n,
            Some(&harness.token),
            br#"{"version":1}"#,
            false,
        ))
        .unwrap();
    let mut all = Vec::new();
    let _ = stream.read_to_end(&mut all);
    let text = String::from_utf8_lossy(&all);
    assert_eq!(text.matches("HTTP/1.1 ").count(), 1, "{text}");
}
