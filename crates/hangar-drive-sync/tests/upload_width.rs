//! How many uploads a device sends at once against servers that allow many or few (ADR 0001,
//! amendment "more small uploads at once"): the HTTP uploader's gate, over real connections to a
//! small stand-in server that counts what is in flight.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use hangar_drive_protocol::ids::{AccountId, DeviceId, FolderId, ObjectId, Signature};
use hangar_drive_server::http::ratelimit::MIN_UPLOAD_RETRY_AFTER_S;
use hangar_drive_sync::http::{HttpServer, ServerConfig, SessionIdentity};
use hangar_drive_sync::ports::{ObjectUploader, ServerApi};
use hangar_drive_sync::upload::{FALLBACK_UPLOADS, UPLOAD_WORKERS};

/// Uploads per account servers before 0.4.0 allow at once.
const OLD_SLOTS: usize = 8;
/// What the server allows since then.
const NEW_SLOTS: usize = 32;

#[derive(Default)]
struct Seen {
    in_flight: usize,
    max_in_flight: usize,
    stored: usize,
    refused: usize,
    /// Uploads of the current window, and when it began.
    window: Option<(Instant, usize)>,
}

struct Rules {
    slots: usize,
    /// Time one upload takes.
    work: Duration,
    /// Uploads per window and its length, refused ones included.
    rate: Option<(usize, Duration)>,
}

struct Stand {
    port: u16,
    seen: Arc<Mutex<Seen>>,
}

impl Stand {
    fn start(rules: Rules) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Seen::default()));
        let (rules, shared) = (Arc::new(rules), Arc::clone(&seen));
        std::thread::spawn(move || {
            for tcp in listener.incoming().flatten() {
                let (rules, seen) = (Arc::clone(&rules), Arc::clone(&shared));
                std::thread::spawn(move || while serve(&tcp, &rules, &seen).is_some() {});
            }
        });
        Self { port, seen }
    }

    /// The uploader of one device; `width` as its app sets it.
    fn device(&self, width: usize) -> Arc<dyn ObjectUploader> {
        let mut config = ServerConfig::new(&format!("http://127.0.0.1:{}", self.port), None);
        config.as_mut().unwrap().upload_slots = width;
        let identity = SessionIdentity {
            account: AccountId::from_bytes([1; 16]),
            device: DeviceId::from_bytes([2; 16]),
            prover: Box::new(|_, _, _, _, _| Signature::from_bytes([3; 64])),
        };
        let mut server = HttpServer::new(config.unwrap(), Some(identity)).unwrap();
        server.uploader().unwrap().unwrap()
    }

    /// The counters since the last call.
    fn take(&self) -> Seen {
        let mut seen = self.seen.lock().unwrap();
        let in_flight = seen.in_flight;
        std::mem::replace(
            &mut *seen,
            Seen {
                in_flight,
                ..Seen::default()
            },
        )
    }
}

/// Answers one request; `None` once the connection is over.
fn serve(tcp: &TcpStream, rules: &Rules, seen: &Mutex<Seen>) -> Option<()> {
    let mut reader = BufReader::new(tcp);
    let mut head = String::new();
    while !head.ends_with("\r\n\r\n") {
        if reader.read_line(&mut head).ok()? == 0 {
            return None;
        }
    }
    let head = head.to_ascii_lowercase();
    let length = head
        .lines()
        .find_map(|l| l.strip_prefix("content-length:"))
        .map_or(0, |v| v.trim().parse().unwrap());
    let mut body = vec![0u8; length];
    reader.read_exact(&mut body).ok()?;
    if head.contains("/challenge") {
        return answer(
            tcp,
            "200 OK",
            None,
            r#"{"server":"5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e","challenge":"BwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwc","expires_in_secs":60}"#,
        );
    }
    if !head.starts_with("put ") {
        return answer(
            tcp,
            "200 OK",
            None,
            r#"{"token":"AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE","expires_in_secs":3600}"#,
        );
    }
    let refusal = {
        let mut seen = seen.lock().unwrap();
        let mut refusal = None;
        if let Some((most, length)) = rules.rate {
            let now = Instant::now();
            let (began, count) = match seen.window {
                Some((began, count)) if now - began < length => (began, count + 1),
                _ => (now, 1),
            };
            seen.window = Some((began, count));
            if count > most {
                let left = length.saturating_sub(now - began);
                // As the real server answers an upload its limit refuses.
                refusal = Some((left.as_secs() + 1).max(MIN_UPLOAD_RETRY_AFTER_S));
            }
        }
        if refusal.is_none() && seen.in_flight >= rules.slots {
            refusal = Some(1);
        }
        if refusal.is_some() {
            seen.refused += 1;
        } else {
            seen.in_flight += 1;
            seen.max_in_flight = seen.max_in_flight.max(seen.in_flight);
        }
        refusal
    };
    if refusal.is_some() {
        let busy = r#"{"code":"rate_limited"}"#;
        return answer(tcp, "429 Too Many Requests", refusal, busy);
    }
    std::thread::sleep(rules.work);
    {
        let mut seen = seen.lock().unwrap();
        seen.in_flight -= 1;
        seen.stored += 1;
    }
    answer(tcp, "201 Created", None, r#"{"stored":true}"#)
}

fn answer(mut tcp: &TcpStream, status: &str, retry_after: Option<u64>, body: &str) -> Option<()> {
    let retry = retry_after.map_or(String::new(), |s| format!("retry-after: {s}\r\n"));
    let reply = format!(
        "HTTP/1.1 {status}\r\n{retry}content-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
        body.len()
    );
    tcp.write_all(reply.as_bytes()).ok()
}

/// Sends `count` small objects from as many threads as a lane has; every one must arrive.
fn send(device: &dyn ObjectUploader, count: usize) {
    let next = AtomicUsize::new(0);
    let folder = FolderId::from_bytes([4; 16]);
    std::thread::scope(|scope| {
        for _ in 0..UPLOAD_WORKERS {
            scope.spawn(|| {
                while next.fetch_add(1, Ordering::SeqCst) < count {
                    let id = ObjectId::from_bytes([5; 32]);
                    let blob = bytes::Bytes::from_static(&[7; 500]);
                    let stored = device.put_object(&folder, &id, blob);
                    assert!(stored.expect("the upload arrives").stored);
                }
            });
        }
    });
}

#[test]
fn a_server_with_enough_slots_takes_two_devices_at_full_width() {
    let server = Stand::start(Rules {
        slots: NEW_SLOTS,
        work: Duration::from_millis(30),
        rate: None,
    });
    let (a, b) = (server.device(UPLOAD_WORKERS), server.device(UPLOAD_WORKERS));
    std::thread::scope(|scope| {
        scope.spawn(|| send(&*a, 150));
        scope.spawn(|| send(&*b, 150));
    });
    let seen = server.take();
    assert_eq!((seen.stored, seen.refused), (300, 0));
    assert!(
        seen.max_in_flight > UPLOAD_WORKERS,
        "{}",
        seen.max_in_flight
    );
}

#[test]
fn an_older_server_refuses_one_burst_and_then_no_upload_any_more() {
    let server = Stand::start(Rules {
        slots: OLD_SLOTS,
        work: Duration::from_millis(30),
        rate: None,
    });
    let device = server.device(UPLOAD_WORKERS);
    send(&*device, 60);
    let first = server.take();
    assert_eq!(first.stored, 60);
    assert!(
        (1..=UPLOAD_WORKERS).contains(&first.refused),
        "one burst: {}",
        first.refused
    );
    send(&*device, 60);
    let then = server.take();
    assert_eq!((then.stored, then.refused), (60, 0));
    assert!(
        then.max_in_flight <= FALLBACK_UPLOADS,
        "{}",
        then.max_in_flight
    );
}

#[test]
fn a_second_device_finds_slots_on_an_older_server() {
    let server = Stand::start(Rules {
        slots: OLD_SLOTS,
        work: Duration::from_millis(30),
        rate: None,
    });
    let first = server.device(UPLOAD_WORKERS);
    // The first refusal tells the first device how narrow this server is.
    send(&*first, 60);
    server.take();
    // An app before 0.4.0 sends 4 at once.
    let older_app = server.device(4);
    std::thread::scope(|scope| {
        scope.spawn(|| send(&*first, 200));
        scope.spawn(|| send(&*older_app, 100));
    });
    let seen = server.take();
    assert_eq!((seen.stored, seen.refused), (300, 0));
}

#[test]
fn a_used_up_rate_costs_one_refusal_per_object_in_flight_and_window() {
    let window = Duration::from_secs(4);
    let server = Stand::start(Rules {
        slots: NEW_SLOTS,
        work: Duration::from_millis(5),
        rate: Some((60, window)),
    });
    let device = server.device(UPLOAD_WORKERS);
    let started = Instant::now();
    send(&*device, 150);
    let seen = server.take();
    assert_eq!(seen.stored, 150);
    assert!(started.elapsed() >= window, "three windows were needed");
    assert!(
        (1..=2 * UPLOAD_WORKERS).contains(&seen.refused),
        "{}",
        seen.refused
    );
}

#[test]
fn a_rate_used_up_shortly_before_its_window_ends_leaves_the_width() {
    let window = Duration::from_secs(4);
    let server = Stand::start(Rules {
        slots: NEW_SLOTS,
        work: Duration::from_millis(30),
        rate: Some((40, window)),
    });
    let device = server.device(UPLOAD_WORKERS);
    // Opens the window; the rest of it is used up with about a second left.
    send(&*device, 1);
    std::thread::sleep(Duration::from_millis(3_000));
    send(&*device, 60);
    {
        let mut seen = server.seen.lock().unwrap();
        assert!(seen.refused > 0, "the window was not used up");
        seen.max_in_flight = 0;
    }
    // Room in the window again; not through `take`, which would open a new one.
    std::thread::sleep(window);
    send(&*device, 30);
    let seen = server.take();
    assert!(
        seen.max_in_flight > FALLBACK_UPLOADS,
        "{}",
        seen.max_in_flight
    );
}
