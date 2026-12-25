//! The HTTP client against local servers on 127.0.0.1: the SPKI pin inside the TLS handshake
//! (nothing is sent to a server with another key), sign-in and token renewal, retries and the
//! closed list of error codes.
//!
//! The two certificates and keys below are throwaway self-signed P-256 test certificates
//! (CN=localhost, 127.0.0.1) made only for this test; they protect nothing.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use hangar_drive_protocol::api::{ErrorCode, LogPage, RecoveryFindRequest};
use hangar_drive_protocol::ids::{AccountId, Blob, DeviceId, FolderId, PublicKey, Signature};
use hangar_drive_sync::http::{
    HttpServer, PinVerifier, RetryPolicy, ServerConfig, SessionIdentity,
};
use hangar_drive_sync::ports::{NetError, RecoveryLookup, ServerApi};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};

const CA: &str = "3082019c30820141a003020102021479d702a5e2b79a02374f0f8c60f089938ba5e344300a06082a8648ce3d04030230143112301006035504030c096c6f63616c686f73743020170d3236313132363036333433345a180f32313236313130323036333433345a30143112301006035504030c096c6f63616c686f73743059301306072a8648ce3d020106082a8648ce3d03010703420004cd761b63398e4aeb59c2afedc7033a71f5198e1f1dd24face4bd180bef43372281e323ff6f156babb07054a5324d476690bd287fbbdcd7dddbf383d6a045f36ea36f306d301d0603551d0e0416041451ada22fd80f8856196462487c5b3d6c236ed462301f0603551d2304183016801451ada22fd80f8856196462487c5b3d6c236ed462300f0603551d130101ff040530030101ff301a0603551d110413301182096c6f63616c686f737487047f000001300a06082a8648ce3d0403020349003046022100e74d9cab16fdafc06104260d7ee4ce9e3a4580d37b8b9eb3ba765d742174a21f022100dfebc8e15db95a1b2a326eb275ce00cfb307fad19146083d1ab1a9e69bf78ed3";
const KA: &str = "308187020100301306072a8648ce3d020106082a8648ce3d030107046d306b0201010420de4b5c4deeeb187b2519390b606d3136b874a6d361309fb7e35640c8bc584ac1a14403420004cd761b63398e4aeb59c2afedc7033a71f5198e1f1dd24face4bd180bef43372281e323ff6f156babb07054a5324d476690bd287fbbdcd7dddbf383d6a045f36e";
const CB: &str = "3082019b30820141a003020102021475f5c44624329d986f046019ba55c9d89991e7bd300a06082a8648ce3d04030230143112301006035504030c096c6f63616c686f73743020170d3236313132363036333433345a180f32313236313130323036333433345a30143112301006035504030c096c6f63616c686f73743059301306072a8648ce3d020106082a8648ce3d03010703420004239ea446f926b9bd169530aae6c122d37d08f487a3f8c2d1af0473991407394490edc3adcf1b0315cb4355f90ef248d104134dca3d8db4842e17961d7224f333a36f306d301d0603551d0e04160414abf4af524dccee26f5f8f6c0aad1f23ac6280f0f301f0603551d23041830168014abf4af524dccee26f5f8f6c0aad1f23ac6280f0f300f0603551d130101ff040530030101ff301a0603551d110413301182096c6f63616c686f737487047f000001300a06082a8648ce3d0403020348003045022003d22c2a4acb573281bde227b65dc452074199d9c2dc8a2d28cee6fb1c457293022100a25b6d7e74caec453e31d94a05e9d4f3ac3a6e43f2e5de6ff985fac327d7c8b4";
const KB: &str = "308187020100301306072a8648ce3d020106082a8648ce3d030107046d306b0201010420a2ff02833d11bf0e8f085049083b6cc7b64b40fcf2f55c79ddf8bc5ddcb8a4eba14403420004239ea446f926b9bd169530aae6c122d37d08f487a3f8c2d1af0473991407394490edc3adcf1b0315cb4355f90ef248d104134dca3d8db4842e17961d7224f333";

fn hex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

fn pin(cert: &str) -> [u8; 32] {
    PinVerifier::pin_of(&CertificateDer::from(hex(cert))).unwrap()
}

/// Reads one HTTP/1.1 request (head and a body of Content-Length bytes).
fn read_request(stream: &mut dyn Read) -> Option<String> {
    let mut reader = BufReader::new(stream);
    let mut head = String::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).ok()? == 0 {
            return if head.is_empty() { None } else { Some(head) };
        }
        head.push_str(&line);
        if line == "\r\n" {
            break;
        }
    }
    let len = head
        .lines()
        .find_map(|l| {
            l.to_ascii_lowercase()
                .strip_prefix("content-length:")
                .map(|v| v.trim().parse::<usize>().unwrap_or(0))
        })
        .unwrap_or(0);
    let mut body = vec![0; len];
    reader.read_exact(&mut body).ok()?;
    Some(head + &String::from_utf8_lossy(&body))
}

fn respond(stream: &mut dyn Write, status: &str, body: &str) {
    let _ = write!(
        stream,
        "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.flush();
}

const HEALTH: &str = r#"{"version":"0.1.0","protocol_version":1}"#;

/// A TLS server with this certificate that answers the health check; records every request.
fn tls_server(cert: &str, key: &str) -> (u16, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let config = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_protocol_versions(&[&rustls::version::TLS13])
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(
        vec![CertificateDer::from(hex(cert))],
        PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(hex(key))),
    )
    .unwrap();
    let config = Arc::new(config);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&seen);
    std::thread::spawn(move || {
        for tcp in listener.incoming() {
            let Ok(mut tcp) = tcp else { continue };
            let Ok(mut conn) = rustls::ServerConnection::new(Arc::clone(&config)) else {
                continue;
            };
            let mut tls = rustls::Stream::new(&mut conn, &mut tcp);
            if let Some(request) = read_request(&mut tls) {
                log.lock().unwrap().push(request);
                respond(&mut tls, "200 OK", HEALTH);
            }
        }
    });
    (port, seen)
}

fn one_attempt(mut config: ServerConfig) -> ServerConfig {
    config.retry = RetryPolicy {
        attempts: 1,
        ..RetryPolicy::default()
    };
    config
}

#[test]
fn a_matching_pin_connects() {
    let (port, seen) = tls_server(CA, KA);
    let config = ServerConfig::new(&format!("https://127.0.0.1:{port}"), Some(pin(CA))).unwrap();
    let mut server = HttpServer::new(config, None).unwrap();
    let info = server.check_health().unwrap();
    assert_eq!(info.protocol_version, 1);
    assert_eq!(seen.lock().unwrap().len(), 1);
}

#[test]
fn another_key_aborts_in_the_handshake_before_anything_is_sent() {
    let (port, seen) = tls_server(CB, KB);
    let config = one_attempt(
        ServerConfig::new(&format!("https://127.0.0.1:{port}"), Some(pin(CA))).unwrap(),
    );
    let identity = SessionIdentity {
        account: AccountId::from_bytes([1; 16]),
        device: DeviceId::from_bytes([2; 16]),
        prover: Box::new(|_, _, _, _, _| Signature::from_bytes([0; 64])),
    };
    let mut server = HttpServer::new(config, Some(identity)).unwrap();
    assert_eq!(server.check_health().unwrap_err(), NetError::PinMismatch);
    // An authenticated call: still nothing reaches the server, no challenge, no token.
    assert_eq!(server.feed(0).unwrap_err(), NetError::PinMismatch);
    std::thread::sleep(Duration::from_millis(100));
    assert!(
        seen.lock().unwrap().is_empty(),
        "{:?}",
        seen.lock().unwrap()
    );
}

#[test]
fn without_a_pin_a_self_signed_server_is_refused() {
    let (port, seen) = tls_server(CA, KA);
    let config =
        one_attempt(ServerConfig::new(&format!("https://127.0.0.1:{port}"), None).unwrap());
    let mut server = HttpServer::new(config, None).unwrap();
    assert!(matches!(
        server.check_health().unwrap_err(),
        NetError::Tls(_) | NetError::Unreachable
    ));
    assert!(seen.lock().unwrap().is_empty());
}

type Script = Vec<(&'static str, &'static str)>;

/// A plain HTTP server on 127.0.0.1 that answers from a script, one answer per request.
fn script_server(answers: Script) -> (u16, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&seen);
    std::thread::spawn(move || {
        let mut answers = answers.into_iter();
        for tcp in listener.incoming() {
            let Ok(mut tcp): Result<TcpStream, _> = tcp else {
                continue;
            };
            if let Some(request) = read_request(&mut tcp) {
                log.lock().unwrap().push(request);
                let (status, body) = answers.next().unwrap_or(("500 Internal Server Error", ""));
                respond(&mut tcp, status, body);
            }
        }
    });
    (port, seen)
}

#[test]
fn sign_in_renewal_retries_and_error_codes() {
    let challenge = r#"{"server":"5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e","challenge":"BwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwc","expires_in_secs":60}"#;
    let session =
        r#"{"token":"AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE","expires_in_secs":3600}"#;
    let feed = r#"{"entries":[],"sequence":4,"more":false}"#;
    let (port, seen) = script_server(vec![
        ("200 OK", challenge),
        ("200 OK", session),
        ("503 Service Unavailable", ""),
        ("200 OK", feed),
        ("401 Unauthorized", r#"{"code":"unauthorized"}"#),
        ("200 OK", challenge),
        ("200 OK", session),
        ("200 OK", feed),
        (
            "409 Conflict",
            r#"{"code":"head_moved","current_head":"0101010101010101010101010101010101010101010101010101010101010101"}"#,
        ),
    ]);
    let mut config = ServerConfig::new(&format!("http://127.0.0.1:{port}"), None).unwrap();
    config.retry = RetryPolicy {
        attempts: 3,
        base: Duration::from_millis(10),
        max: Duration::from_millis(50),
    };
    let identity = SessionIdentity {
        account: AccountId::from_bytes([1; 16]),
        device: DeviceId::from_bytes([2; 16]),
        prover: Box::new(|_, _, _, _, _| Signature::from_bytes([3; 64])),
    };
    let mut server = HttpServer::new(config, Some(identity)).unwrap();
    // Sign-in, then a 503 retried.
    assert_eq!(server.feed(0).unwrap().sequence, 4);
    // A 401 signs in again and repeats the request.
    assert_eq!(server.feed(4).unwrap().sequence, 4);
    let err = server
        .commits(&FolderId::from_bytes([5; 16]), 0)
        .unwrap_err();
    assert_eq!(err.code(), Some(ErrorCode::HeadMoved));
    let requests = seen.lock().unwrap();
    assert!(requests[0].starts_with("POST /api/v1/session/challenge"));
    assert!(requests[3].starts_with("GET /api/v1/account/feed?after=0"));
    // The token travels only in the header, never in a path or query.
    let token = "AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE";
    for r in requests.iter() {
        assert!(!r.lines().next().unwrap().contains(token));
    }
    assert!(
        requests[3].contains(&format!("Bearer {token}"))
            || requests[3].contains(&format!("bearer {token}"))
    );
}

/// A plain HTTP event server: answers sign-in, then the first event stream stays silent after
/// its head and the second one sends one event.
fn silent_then_event_server() -> (u16, Arc<Mutex<Vec<String>>>) {
    let challenge = r#"{"server":"5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e","challenge":"BwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwc","expires_in_secs":60}"#;
    let session =
        r#"{"token":"AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE","expires_in_secs":3600}"#;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&seen);
    std::thread::spawn(move || {
        let mut streams = 0;
        let mut held = Vec::new();
        for tcp in listener.incoming() {
            let Ok(mut tcp): Result<TcpStream, _> = tcp else {
                continue;
            };
            let Some(request) = read_request(&mut tcp) else {
                continue;
            };
            log.lock().unwrap().push(request.clone());
            if request.starts_with("POST /api/v1/session/challenge") {
                respond(&mut tcp, "200 OK", challenge);
            } else if request.starts_with("POST /api/v1/session/proof") {
                respond(&mut tcp, "200 OK", session);
            } else {
                streams += 1;
                let _ = write!(
                    tcp,
                    "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\r\n"
                );
                if streams > 1 {
                    let _ = write!(tcp, "data: {{\"sequence\":7}}\n\n");
                }
                let _ = tcp.flush();
                // Keep the connection open and silent.
                held.push(tcp);
            }
        }
    });
    (port, seen)
}

#[test]
fn a_silent_event_stream_times_out_and_is_opened_again() {
    let (port, seen) = silent_then_event_server();
    let mut config = ServerConfig::new(&format!("http://127.0.0.1:{port}"), None).unwrap();
    config.event_read_timeout = Duration::from_millis(300);
    config.retry = RetryPolicy {
        attempts: 1,
        base: Duration::from_millis(10),
        max: Duration::from_millis(20),
    };
    let identity = SessionIdentity {
        account: AccountId::from_bytes([1; 16]),
        device: DeviceId::from_bytes([2; 16]),
        prover: Box::new(|_, _, _, _, _| Signature::from_bytes([3; 64])),
    };
    let mut server = HttpServer::new(config, Some(identity)).unwrap();
    let started = std::time::Instant::now();
    let mut got = Vec::new();
    let mut rounds = 0;
    server
        .follow_events(
            |s| {
                got.push(s);
                false
            },
            || {
                rounds += 1;
                rounds < 5
            },
        )
        .unwrap();
    assert_eq!(got, vec![7], "the second stream delivered its event");
    assert!(started.elapsed() < Duration::from_secs(10));
    let streams = seen
        .lock()
        .unwrap()
        .iter()
        .filter(|r| r.starts_with("GET /api/v1/account/events"))
        .count();
    assert_eq!(
        streams, 2,
        "the silent stream was given up and opened again"
    );
}

#[test]
fn a_used_challenge_starts_the_sign_in_once_more() {
    let challenge = r#"{"server":"5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e","challenge":"BwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwc","expires_in_secs":60}"#;
    let session =
        r#"{"token":"AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE","expires_in_secs":3600}"#;
    let feed = r#"{"entries":[],"sequence":2,"more":false}"#;
    let (port, seen) = script_server(vec![
        ("200 OK", challenge),
        ("401 Unauthorized", r#"{"code":"challenge_invalid"}"#),
        ("200 OK", challenge),
        ("200 OK", session),
        ("200 OK", feed),
    ]);
    let config = one_attempt(ServerConfig::new(&format!("http://127.0.0.1:{port}"), None).unwrap());
    let identity = SessionIdentity {
        account: AccountId::from_bytes([1; 16]),
        device: DeviceId::from_bytes([2; 16]),
        prover: Box::new(|_, _, _, _, _| Signature::from_bytes([3; 64])),
    };
    let mut server = HttpServer::new(config, Some(identity)).unwrap();
    assert_eq!(server.feed(0).unwrap().sequence, 2);
    let requests = seen.lock().unwrap();
    let challenges = requests
        .iter()
        .filter(|r| r.starts_with("POST /api/v1/session/challenge"))
        .count();
    assert_eq!(challenges, 2);
}

/// Security review H2: `device_removed` means "removed" only as the answer to this device's own
/// proof; on any other route (here the feed, with a token) it is a protocol error, so a server
/// cannot make the device forget its account with the code on an arbitrary call.
#[test]
fn device_removed_counts_only_as_the_answer_to_the_proof() {
    let challenge = r#"{"server":"5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e","challenge":"BwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwc","expires_in_secs":60}"#;
    let session =
        r#"{"token":"AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE","expires_in_secs":3600}"#;
    let removed = r#"{"code":"device_removed"}"#;
    let identity = || SessionIdentity {
        account: AccountId::from_bytes([1; 16]),
        device: DeviceId::from_bytes([2; 16]),
        prover: Box::new(|_, _, _, _, _| Signature::from_bytes([3; 64])),
    };
    let (port, _) = script_server(vec![("200 OK", challenge), ("403 Forbidden", removed)]);
    let config = one_attempt(ServerConfig::new(&format!("http://127.0.0.1:{port}"), None).unwrap());
    let mut server = HttpServer::new(config, Some(identity())).unwrap();
    assert_eq!(server.feed(0).unwrap_err(), NetError::DeviceRemoved(None));

    // The proof names the log length this device verified, and the log the server sends with
    // the answer reaches the engine as it is (checked there against the own head).
    let removed_with_log =
        r#"{"code":"device_removed","removal_log":{"first_index":8,"entries":["AQI"],"length":9}}"#;
    let (port, seen) = script_server(vec![
        ("200 OK", challenge),
        ("403 Forbidden", removed_with_log),
    ]);
    let config = one_attempt(ServerConfig::new(&format!("http://127.0.0.1:{port}"), None).unwrap());
    let mut server = HttpServer::new(config, Some(identity())).unwrap();
    server.set_known_log_length(7);
    assert_eq!(
        server.feed(0).unwrap_err(),
        NetError::DeviceRemoved(Some(LogPage {
            first_index: 8,
            entries: vec![Blob(vec![1, 2])],
            length: 9,
        }))
    );
    let requests = seen.lock().unwrap();
    let proof = requests
        .iter()
        .find(|r| r.starts_with("POST /api/v1/session/proof"))
        .expect("a proof");
    assert!(proof.contains(r#""log_length":7"#), "{proof}");
    drop(requests);

    let (port, _) = script_server(vec![
        ("200 OK", challenge),
        ("200 OK", session),
        ("403 Forbidden", removed),
    ]);
    let config = one_attempt(ServerConfig::new(&format!("http://127.0.0.1:{port}"), None).unwrap());
    let mut server = HttpServer::new(config, Some(identity())).unwrap();
    let error = server.feed(0).unwrap_err();
    assert!(matches!(error, NetError::Protocol(_)), "{error:?}");
}

/// Security review, info: the pin mismatch flag counts only for the handshake that set it. A
/// later failure that is no TLS failure (here a server that stops answering) is "unreachable",
/// not another "the server identifies itself differently".
#[test]
fn a_later_timeout_is_not_reported_as_a_pin_mismatch() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let config = Arc::new(
        rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![CertificateDer::from(hex(CB))],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(hex(KB))),
        )
        .unwrap(),
    );
    std::thread::spawn(move || {
        let mut held = Vec::new();
        for (n, tcp) in listener.incoming().enumerate() {
            let Ok(mut tcp) = tcp else { continue };
            if n == 0 {
                // The first connection presents key B.
                let Ok(mut conn) = rustls::ServerConnection::new(Arc::clone(&config)) else {
                    continue;
                };
                let _ = conn.complete_io(&mut tcp);
            } else {
                // Later ones are accepted and never answered.
                held.push(tcp);
            }
        }
    });
    let mut config = one_attempt(
        ServerConfig::new(&format!("https://127.0.0.1:{port}"), Some(pin(CA))).unwrap(),
    );
    config.timeout = Duration::from_millis(500);
    let mut server = HttpServer::new(config, None).unwrap();
    assert_eq!(server.check_health().unwrap_err(), NetError::PinMismatch);
    assert_eq!(server.check_health().unwrap_err(), NetError::Unreachable);
}

/// The traffic line counts payload bytes only: every request body that went out and every
/// response body read, on the counter the app shares with the client.
#[test]
fn the_traffic_counter_counts_request_and_response_bodies() {
    let challenge = r#"{"server":"5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e","challenge":"BwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwc","expires_in_secs":60}"#;
    let session =
        r#"{"token":"AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE","expires_in_secs":3600}"#;
    let stored = r#"{"stored":true}"#;
    let blob = "sealed-object-bytes";
    let answers = [challenge, session, stored, blob];
    let (port, seen) = script_server(answers.iter().map(|body| ("200 OK", *body)).collect());
    let config = one_attempt(ServerConfig::new(&format!("http://127.0.0.1:{port}"), None).unwrap());
    let identity = SessionIdentity {
        account: AccountId::from_bytes([1; 16]),
        device: DeviceId::from_bytes([2; 16]),
        prover: Box::new(|_, _, _, _, _| Signature::from_bytes([3; 64])),
    };
    let traffic = Arc::new(hangar_drive_sync::traffic::TrafficCounter::default());
    let mut server = HttpServer::new(config, Some(identity))
        .unwrap()
        .with_traffic(Arc::clone(&traffic));
    let folder = FolderId::from_bytes([4; 16]);
    let id = hangar_drive_protocol::ids::ObjectId::from_bytes([5; 32]);
    assert!(
        server
            .put_object(&folder, &id, b"0123456789")
            .unwrap()
            .stored
    );
    assert_eq!(server.get_object(&folder, &id).unwrap(), blob.as_bytes());

    let sent: usize = seen
        .lock()
        .unwrap()
        .iter()
        .map(|request| {
            request
                .split_once("\r\n\r\n")
                .map_or(0, |(_, body)| body.len())
        })
        .sum();
    let received: usize = answers.iter().map(|body| body.len()).sum();
    let totals = traffic.totals();
    assert_eq!(totals.sent, sent as u64);
    assert_eq!(totals.received, received as u64);
    assert!(totals.sent >= 10, "the object's body is counted");
    assert!(Arc::ptr_eq(&server.traffic(), &traffic));
}

/// The uploader for worker threads shares the client's session and traffic counter, retries a
/// busy slot (`429`) and never signs in itself: an expired session comes back as
/// `unauthorized` for the engine thread to renew.
#[test]
fn the_uploader_shares_the_session_retries_a_busy_slot_and_never_signs_in() {
    let challenge = r#"{"server":"5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e","challenge":"BwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwc","expires_in_secs":60}"#;
    let session =
        r#"{"token":"AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE","expires_in_secs":3600}"#;
    let busy = r#"{"code":"rate_limited"}"#;
    let stored = r#"{"stored":true}"#;
    let expired = r#"{"code":"unauthorized"}"#;
    let answers = vec![
        ("200 OK", challenge),
        ("200 OK", session),
        ("429 Too Many Requests", busy),
        ("200 OK", stored),
        ("401 Unauthorized", expired),
    ];
    let received: usize = answers.iter().map(|(_, body)| body.len()).sum();
    let (port, seen) = script_server(answers);
    let mut config = ServerConfig::new(&format!("http://127.0.0.1:{port}"), None).unwrap();
    config.retry = RetryPolicy {
        attempts: 3,
        base: Duration::from_millis(10),
        max: Duration::from_millis(50),
    };
    let identity = SessionIdentity {
        account: AccountId::from_bytes([1; 16]),
        device: DeviceId::from_bytes([2; 16]),
        prover: Box::new(|_, _, _, _, _| Signature::from_bytes([3; 64])),
    };
    let traffic = Arc::new(hangar_drive_sync::traffic::TrafficCounter::default());
    let mut server = HttpServer::new(config, Some(identity))
        .unwrap()
        .with_traffic(Arc::clone(&traffic));
    // Handing out an uploader signs in first, so the workers find a token.
    let uploader = server
        .uploader()
        .unwrap()
        .expect("the HTTP client has an uploader");
    assert_eq!(seen.lock().unwrap().len(), 2);
    let folder = FolderId::from_bytes([4; 16]);
    let id = hangar_drive_protocol::ids::ObjectId::from_bytes([5; 32]);
    let blob = bytes::Bytes::from_static(b"0123456789");
    // From another thread, as the workers send.
    let sent = std::thread::scope(|scope| {
        scope
            .spawn(|| uploader.put_object(&folder, &id, blob.clone()))
            .join()
            .unwrap()
    });
    assert!(sent.unwrap().stored, "the busy slot was retried");
    let err = uploader.put_object(&folder, &id, blob.clone()).unwrap_err();
    assert_eq!(err.code(), Some(ErrorCode::Unauthorized));
    let requests = seen.lock().unwrap();
    assert_eq!(requests.len(), 5, "the uploader did not sign in again");
    let token = "AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE";
    for put in &requests[2..] {
        assert!(put.starts_with("PUT /api/v1/folders/"));
        assert!(
            put.contains(&format!("Bearer {token}")) || put.contains(&format!("bearer {token}"))
        );
        assert!(
            put.ends_with("0123456789"),
            "the same body on every attempt"
        );
    }
    let bodies: usize = requests
        .iter()
        .map(|r| r.split_once("\r\n\r\n").map_or(0, |(_, body)| body.len()))
        .sum();
    let totals = traffic.totals();
    assert_eq!(totals.sent, bodies as u64);
    assert_eq!(totals.received, received as u64);
}

/// A server that takes the connection and never answers (a hung server) costs one time limit,
/// not one per retry: the engine thread waits on such a call, and the next pass tries again
/// anyway. Before, four attempts and their backoff held it four times as long.
#[test]
fn a_request_that_times_out_is_not_tried_again() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let connections = Arc::new(Mutex::new(0usize));
    let counted = Arc::clone(&connections);
    std::thread::spawn(move || {
        let mut held = Vec::new();
        for tcp in listener.incoming() {
            let Ok(tcp) = tcp else { continue };
            *counted.lock().unwrap() += 1;
            held.push(tcp);
        }
    });
    let mut config = ServerConfig::new(&format!("http://127.0.0.1:{port}"), None).unwrap();
    config.timeout = Duration::from_millis(300);
    let mut server = HttpServer::new(config, None).unwrap();
    let started = std::time::Instant::now();
    assert_eq!(server.check_health().unwrap_err(), NetError::Unreachable);
    let took = started.elapsed();
    assert_eq!(
        *connections.lock().unwrap(),
        1,
        "the request was sent again"
    );
    assert!(
        took < Duration::from_millis(1_500),
        "the call took {took:?}"
    );
}

/// A busy server asks to come back in 5 s (`Retry-After`): the wait gives way to a command
/// that starts waiting for the engine thread, so the call ends with `Interrupted` at once
/// instead of after the wait, and nothing is sent again.
#[test]
fn a_retry_after_wait_gives_way_to_a_waiting_command() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let requests = Arc::new(Mutex::new(0usize));
    let counted = Arc::clone(&requests);
    std::thread::spawn(move || {
        for tcp in listener.incoming() {
            let Ok(mut tcp) = tcp else { continue };
            if read_request(&mut tcp).is_none() {
                continue;
            }
            *counted.lock().unwrap() += 1;
            let body = r#"{"code":"rate_limited"}"#;
            let _ = write!(
                tcp,
                "HTTP/1.1 429 Too Many Requests\r\nretry-after: 5\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = tcp.flush();
        }
    });
    let config = ServerConfig::new(&format!("http://127.0.0.1:{port}"), None).unwrap();
    let mut server = HttpServer::new(config, None).unwrap();
    let interrupt = hangar_drive_sync::interrupt::Interrupt::default();
    server.set_interrupt(interrupt.clone());
    let raiser = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        let waiting = interrupt.raise();
        std::thread::sleep(Duration::from_secs(2));
        drop(waiting);
    });
    let started = std::time::Instant::now();
    assert_eq!(server.check_health().unwrap_err(), NetError::Interrupted);
    let took = started.elapsed();
    assert!(
        took < Duration::from_millis(1_000),
        "the call took {took:?}"
    );
    assert_eq!(*requests.lock().unwrap(), 1, "the request was sent again");
    raiser.join().unwrap();
}

/// A session that ran out while commands keep waiting: the call gives way, but the refused token
/// is dropped, so the next call signs in. Kept, it would be sent again by every pass, each one
/// refused and given up in turn, for as long as a command waits at that moment.
#[test]
fn an_expired_session_is_renewed_although_commands_keep_waiting() {
    let challenge = r#"{"server":"5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e","challenge":"BwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwc","expires_in_secs":60}"#;
    let session =
        r#"{"token":"AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE","expires_in_secs":3600}"#;
    let (port, seen) = script_server(vec![
        ("200 OK", challenge),
        ("200 OK", session),
        ("200 OK", r#"{"entries":[],"sequence":2,"more":false}"#),
        ("401 Unauthorized", r#"{"code":"unauthorized"}"#),
        ("200 OK", challenge),
        ("200 OK", session),
        ("200 OK", r#"{"entries":[],"sequence":3,"more":false}"#),
    ]);
    let config = one_attempt(ServerConfig::new(&format!("http://127.0.0.1:{port}"), None).unwrap());
    let identity = SessionIdentity {
        account: AccountId::from_bytes([1; 16]),
        device: DeviceId::from_bytes([2; 16]),
        prover: Box::new(|_, _, _, _, _| Signature::from_bytes([3; 64])),
    };
    let mut server = HttpServer::new(config, Some(identity)).unwrap();
    let interrupt = hangar_drive_sync::interrupt::Interrupt::default();
    server.set_interrupt(interrupt.clone());
    assert_eq!(server.feed(0).unwrap().sequence, 2);
    let _waiting = interrupt.raise();
    assert_eq!(server.feed(2).unwrap_err(), NetError::Interrupted);
    assert_eq!(
        seen.lock().unwrap().len(),
        4,
        "the sign-in gives way to the waiting command"
    );
    assert_eq!(server.feed(2).unwrap().sequence, 3);
    let requests = seen.lock().unwrap();
    assert!(requests[4].starts_with("POST /api/v1/session/challenge"));
}

/// The client gives up a connection that stayed idle longer than its pool limit, so it never
/// sends on one the server (10 s) or a proxy closed meanwhile: after the limit the next
/// request opens a new connection instead of reusing the old one.
#[test]
fn an_idle_connection_is_not_reused_after_the_pool_limit() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let connections = Arc::new(Mutex::new(0usize));
    let counted = Arc::clone(&connections);
    std::thread::spawn(move || {
        for tcp in listener.incoming() {
            let Ok(mut tcp) = tcp else { continue };
            *counted.lock().unwrap() += 1;
            std::thread::spawn(move || {
                // Keep-alive: answers every request on the connection until it closes.
                while read_request(&mut tcp).is_some() {
                    let _ = write!(
                        tcp,
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{HEALTH}",
                        HEALTH.len()
                    );
                    let _ = tcp.flush();
                }
            });
        }
    });
    let mut config = ServerConfig::new(&format!("http://127.0.0.1:{port}"), None).unwrap();
    config.idle_timeout = Duration::from_millis(300);
    let mut server = HttpServer::new(config, None).unwrap();
    server.check_health().unwrap();
    server.check_health().unwrap();
    assert_eq!(
        *connections.lock().unwrap(),
        1,
        "a busy connection is reused"
    );
    std::thread::sleep(Duration::from_millis(900));
    server.check_health().unwrap();
    assert_eq!(
        *connections.lock().unwrap(),
        2,
        "an idle connection past the limit was reused"
    );
}

/// The storage report is asked once: a busy server's `rate_limited` comes back at once for the
/// engine to ask again later, instead of retries that hold its thread (security re-check N2).
/// Other calls still retry afterwards.
#[test]
fn a_busy_storage_report_is_not_retried_and_other_calls_still_are() {
    let challenge = r#"{"server":"5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e","challenge":"BwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwc","expires_in_secs":60}"#;
    let session =
        r#"{"token":"AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE","expires_in_secs":3600}"#;
    let feed = r#"{"entries":[],"sequence":4,"more":false}"#;
    let (port, seen) = script_server(vec![
        ("200 OK", challenge),
        ("200 OK", session),
        ("429 Too Many Requests", r#"{"code":"rate_limited"}"#),
        ("503 Service Unavailable", ""),
        ("200 OK", feed),
    ]);
    let mut config = ServerConfig::new(&format!("http://127.0.0.1:{port}"), None).unwrap();
    config.retry = RetryPolicy {
        attempts: 3,
        base: Duration::from_millis(10),
        max: Duration::from_millis(50),
    };
    let identity = SessionIdentity {
        account: AccountId::from_bytes([1; 16]),
        device: DeviceId::from_bytes([2; 16]),
        prover: Box::new(|_, _, _, _, _| Signature::from_bytes([3; 64])),
    };
    let mut server = HttpServer::new(config, Some(identity)).unwrap();
    let err = server.usage().unwrap_err();
    assert_eq!(err.code(), Some(ErrorCode::RateLimited));
    assert_eq!(seen.lock().unwrap().len(), 3, "the report was asked again");
    assert_eq!(
        server.feed(0).unwrap().sequence,
        4,
        "the feed still retries"
    );
    let requests = seen.lock().unwrap();
    assert!(requests[2].starts_with("GET /api/v1/account/usage"));
    assert_eq!(requests.len(), 5);
}

/// `POST .../uploads/release` (ADR 0001, amendment "leftover uploads go early"): the first step
/// names no round, a busy server is not asked again at once, and the `not_found` of an older
/// server without the route reads as "not supported".
#[test]
fn a_release_of_uploads_is_asked_once_and_an_older_server_has_none() {
    let challenge = r#"{"server":"5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e","challenge":"BwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwc","expires_in_secs":60}"#;
    let session =
        r#"{"token":"AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE","expires_in_secs":3600}"#;
    let (port, seen) = script_server(vec![
        ("200 OK", challenge),
        ("200 OK", session),
        ("200 OK", r#"{"round":3,"objects":2,"bytes":8192}"#),
        ("200 OK", r#"{"round":3,"objects":2,"bytes":8192}"#),
        ("429 Too Many Requests", r#"{"code":"rate_limited"}"#),
        ("404 Not Found", r#"{"code":"not_found"}"#),
    ]);
    let config = ServerConfig::new(&format!("http://127.0.0.1:{port}"), None).unwrap();
    let identity = SessionIdentity {
        account: AccountId::from_bytes([1; 16]),
        device: DeviceId::from_bytes([2; 16]),
        prover: Box::new(|_, _, _, _, _| Signature::from_bytes([3; 64])),
    };
    let mut server = HttpServer::new(config, Some(identity)).unwrap();
    let folder = FolderId::from_bytes([4; 16]);
    let open = server.release_uploads(&folder, None).unwrap().unwrap();
    assert_eq!((open.round, open.objects, open.bytes), (3, 2, 8192));
    assert!(server.release_uploads(&folder, Some(3)).unwrap().is_some());
    let busy = server.release_uploads(&folder, None).unwrap_err();
    assert_eq!(busy.code(), Some(ErrorCode::RateLimited));
    assert_eq!(server.release_uploads(&folder, None).unwrap(), None);
    let requests = seen.lock().unwrap();
    assert_eq!(requests.len(), 6, "each step is sent once");
    let path = format!("POST /api/v1/folders/{folder}/uploads/release HTTP/1.1");
    assert!(requests[2..].iter().all(|r| r.starts_with(&path)));
}

/// `GET /api/v1/account/devices` (ADR 0001, amendment "last seen per device"): with the bearer
/// token like the feed, a 401 signs in again, and the `not_found` of an older server without
/// the route reads as "no times", not as a failure.
#[test]
fn last_seen_times_are_read_with_the_session_and_an_older_server_has_none() {
    let challenge = r#"{"server":"5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e","challenge":"BwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwc","expires_in_secs":60}"#;
    let session =
        r#"{"token":"AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE","expires_in_secs":3600}"#;
    let seen_reply =
        r#"{"devices":[{"device":"02020202020202020202020202020202","last_seen_ms":7200000}]}"#;
    let (port, seen) = script_server(vec![
        ("200 OK", challenge),
        ("200 OK", session),
        ("200 OK", seen_reply),
        ("401 Unauthorized", r#"{"code":"unauthorized"}"#),
        ("200 OK", challenge),
        ("200 OK", session),
        ("200 OK", r#"{"devices":[]}"#),
        ("404 Not Found", r#"{"code":"not_found"}"#),
    ]);
    let config = one_attempt(ServerConfig::new(&format!("http://127.0.0.1:{port}"), None).unwrap());
    let identity = SessionIdentity {
        account: AccountId::from_bytes([1; 16]),
        device: DeviceId::from_bytes([2; 16]),
        prover: Box::new(|_, _, _, _, _| Signature::from_bytes([3; 64])),
    };
    let mut server = HttpServer::new(config, Some(identity)).unwrap();
    let first = server.devices_seen().unwrap().expect("times");
    assert_eq!(first.devices.len(), 1);
    assert_eq!(first.devices[0].device, DeviceId::from_bytes([2; 16]));
    assert_eq!(first.devices[0].last_seen_ms, 7_200_000);
    assert_eq!(server.devices_seen().unwrap().expect("times").devices, []);
    assert_eq!(server.devices_seen().unwrap(), None, "an older server");
    let requests = seen.lock().unwrap();
    assert!(requests[2].starts_with("GET /api/v1/account/devices HTTP/1.1"));
    assert!(requests[2].to_ascii_lowercase().contains("bearer aqebaq"));
    assert!(requests[6].starts_with("GET /api/v1/account/devices"));
}

fn recovery_device() -> RecoveryFindRequest {
    RecoveryFindRequest {
        device: DeviceId::from_bytes([3; 16]),
        key: PublicKey::from_bytes([4; 32]),
    }
}

/// ADR 0001, amendment 2026-12-15: the search for an account by its recovery device. A server
/// older than the call answers the same `not_found` as one that knows no such device; the health
/// check tells them apart, and also that no Hangar Drive server answers at all.
#[test]
fn finding_a_recovery_device_tells_unknown_from_an_older_server() {
    let found = r#"{"server":"5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e","account":"01010101010101010101010101010101","genesis":"0202020202020202020202020202020202020202020202020202020202020202"}"#;
    let with_find = r#"{"version":"0.3.2","protocol_version":1,"recovery_find":true}"#;
    let not_found = ("404 Not Found", r#"{"code":"not_found"}"#);
    let (port, seen) = script_server(vec![
        ("200 OK", found),
        not_found,
        ("200 OK", with_find),
        not_found,
        ("200 OK", HEALTH),
        ("404 Not Found", "<html></html>"),
        ("404 Not Found", "<html></html>"),
        ("429 Too Many Requests", r#"{"code":"rate_limited"}"#),
    ]);
    let config = one_attempt(ServerConfig::new(&format!("http://127.0.0.1:{port}"), None).unwrap());
    let mut server = HttpServer::new(config, None).unwrap();
    let device = recovery_device();
    let RecoveryLookup::Found(account) = server.find_recovery(&device).unwrap() else {
        panic!("not found");
    };
    assert_eq!(account.account, AccountId::from_bytes([1; 16]));
    assert_eq!(account.tag, None);
    assert_eq!(
        server.find_recovery(&device).unwrap(),
        RecoveryLookup::Unknown
    );
    assert_eq!(
        server.find_recovery(&device).unwrap(),
        RecoveryLookup::Unsupported
    );
    assert!(matches!(
        server.find_recovery(&device).unwrap_err(),
        NetError::Protocol(_)
    ));
    assert_eq!(
        server.find_recovery(&device).unwrap_err().code(),
        Some(ErrorCode::RateLimited)
    );
    let seen = seen.lock().unwrap();
    assert!(seen[0].starts_with("POST /api/v1/recovery/find "));
    assert!(!seen[0].to_ascii_lowercase().contains("authorization:"));
}

/// The engine asks for the sheet's link when the certificate is not trusted without a pin, so
/// the search must report it as a certificate error, never as "not reachable".
#[test]
fn finding_on_a_self_signed_server_reports_the_certificate() {
    let (port, seen) = tls_server(CA, KA);
    let config =
        one_attempt(ServerConfig::new(&format!("https://127.0.0.1:{port}"), None).unwrap());
    let mut server = HttpServer::new(config, None).unwrap();
    let error = server.find_recovery(&recovery_device()).unwrap_err();
    assert!(matches!(error, NetError::Tls(_)), "{error:?}");
    assert!(seen.lock().unwrap().is_empty());
}

/// The sheet tag goes up with the device's session and in one attempt; an older server's
/// `not_found` is an answer, not an error.
#[test]
fn storing_a_recovery_tag_takes_one_attempt() {
    use hangar_drive_protocol::api::RecoveryTagPut;
    use hangar_drive_protocol::ids::RecoveryTag;
    let challenge = r#"{"server":"5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e","challenge":"BwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwc","expires_in_secs":60}"#;
    let session =
        r#"{"token":"AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE","expires_in_secs":3600}"#;
    let (port, seen) = script_server(vec![
        ("200 OK", challenge),
        ("200 OK", session),
        ("204 No Content", ""),
        ("404 Not Found", r#"{"code":"not_found"}"#),
        ("503 Service Unavailable", ""),
    ]);
    let config = ServerConfig::new(&format!("http://127.0.0.1:{port}"), None).unwrap();
    let identity = SessionIdentity {
        account: AccountId::from_bytes([1; 16]),
        device: DeviceId::from_bytes([2; 16]),
        prover: Box::new(|_, _, _, _, _| Signature::from_bytes([0; 64])),
    };
    let mut server = HttpServer::new(config, Some(identity)).unwrap();
    let put = RecoveryTagPut {
        device: DeviceId::from_bytes([3; 16]),
        tag: RecoveryTag::from_bytes([4; 16]),
    };
    assert_eq!(server.put_recovery_tag(&put), Ok(true));
    assert_eq!(server.put_recovery_tag(&put), Ok(false));
    assert!(server.put_recovery_tag(&put).is_err());
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 5, "no second attempt");
    assert!(seen[2].starts_with("PUT /api/v1/account/recovery-tag "));
    assert!(seen[2].to_ascii_lowercase().contains("authorization:"));
}
