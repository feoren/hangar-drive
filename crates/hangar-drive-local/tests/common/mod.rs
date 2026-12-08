//! A client of "drive-local 1" for the tests, built like Hangar Note's (`channel::exchange` and
//! `drive/client.rs` in that repository): the same request head byte for byte, a hello with a
//! nonce and no token on a keep-alive connection, then one request with a new nonce, the token
//! and `Connection: close`, every answer checked against the proof. Plus raw requests for the
//! refusals. Real sockets on 127.0.0.1; files only below `tests/.tmp/`.

#![allow(dead_code)]

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, TcpStream};
use std::sync::Arc;
use std::time::Duration;

use hangar_drive_local::fake::FakeDrive;
use hangar_drive_local::files::ENDPOINT_FILE;
use hangar_drive_local::proof::{self, Token, PROOF_HEADER};
use hangar_drive_local::scratch::ScratchDir;
use hangar_drive_local::{DriveState, LocalServer, ServerConfig};
use serde_json::Value;

pub const APP_VERSION: &str = "0.2.3-7";

/// A running server on a fake engine, in a folder of its own.
pub struct Harness {
    pub dir: ScratchDir,
    pub drive: Arc<FakeDrive>,
    pub server: Option<LocalServer>,
    pub port: u16,
    pub token: String,
}

impl Harness {
    pub fn start(tag: &str) -> Self {
        let dir = ScratchDir::new(tag);
        let drive = Arc::new(FakeDrive::new());
        let (server, port, token) = start_on(&dir, drive.clone());
        Self {
            dir,
            drive,
            server: Some(server),
            port,
            token,
        }
    }

    pub fn server(&self) -> &LocalServer {
        self.server.as_ref().unwrap()
    }

    pub fn client(&self) -> Client {
        Client::new(self.port, &self.token)
    }

    pub fn endpoint_dir(&self) -> std::path::PathBuf {
        self.dir.join("drive")
    }
}

/// Starts a server for `state` with its files in `<dir>/drive`, and reads port and token back
/// from `endpoint.json` the way Hangar Note does. Takes the start of the tests, which skips only
/// the elevation check: GitHub's Windows runners run the suite elevated.
pub fn start_on(dir: &ScratchDir, state: Arc<dyn DriveState>) -> (LocalServer, u16, String) {
    let config = ServerConfig {
        dir: dir.join("drive"),
        dir_kind: hangar_drive_local::files::DirKind::Exclusive,
        app_version: APP_VERSION.to_owned(),
    };
    let server = LocalServer::start_unelevated_for_tests(config, state).unwrap();
    let endpoint: Value =
        serde_json::from_slice(&std::fs::read(dir.join("drive").join(ENDPOINT_FILE)).unwrap())
            .unwrap();
    assert_eq!(endpoint["version"], 1);
    assert_eq!(endpoint["pid"], std::process::id());
    let port = u16::try_from(endpoint["port"].as_u64().unwrap()).unwrap();
    assert_eq!(port, server.port());
    let token = endpoint["token"].as_str().unwrap().to_owned();
    assert!(proof::is_hex64(&token));
    (server, port, token)
}

pub fn nonce() -> String {
    Token::generate().unwrap().as_str().to_owned()
}

/// One answer as read from the socket.
#[derive(Debug)]
pub struct Reply {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Reply {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    pub fn keep_alive(&self) -> bool {
        self.header("connection")
            .is_some_and(|v| v.eq_ignore_ascii_case("keep-alive"))
    }

    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap()
    }

    pub fn proven(&self, key: &[u8; 32], nonce: &str, path: &str) -> bool {
        self.header(PROOF_HEADER).is_some_and(|claimed| {
            proof::verify(key, nonce, path, self.status, &self.body, claimed)
        })
    }

    pub fn error(&self) -> Option<String> {
        self.json()["error"].as_str().map(str::to_owned)
    }
}

/// Reads one answer: head to the blank line, then exactly `Content-Length` bytes.
pub fn read_reply(reader: &mut impl BufRead) -> io::Result<Reply> {
    let mut line = String::new();
    if reader.read_line(&mut line)? == 0 {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    let mut parts = line.trim_end().splitn(3, ' ');
    let _version = parts.next();
    let status: u16 = parts
        .next()
        .and_then(|code| code.parse().ok())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "no status"))?;
    let mut headers = Vec::new();
    loop {
        line.clear();
        reader.read_line(&mut line)?;
        let text = line.trim_end_matches(['\r', '\n']);
        if text.is_empty() {
            break;
        }
        let (name, value) = text
            .split_once(':')
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "bad header"))?;
        headers.push((name.trim().to_owned(), value.trim().to_owned()));
    }
    let length: usize = headers
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, v)| v.parse().ok())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "no length"))?;
    let mut body = vec![0u8; length];
    reader.read_exact(&mut body)?;
    Ok(Reply {
        status,
        headers,
        body,
    })
}

/// The request head exactly as Hangar Note's `write_request` builds it, plus the body.
pub fn request_bytes(
    port: u16,
    path: &str,
    nonce: &str,
    token: Option<&str>,
    body: &[u8],
    keep_alive: bool,
) -> Vec<u8> {
    let mut out = format!("POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n");
    if let Some(token) = token {
        out.push_str(&format!("Authorization: Bearer {token}\r\n"));
    }
    out.push_str(&format!(
        "Content-Type: application/json\r\n{}: {nonce}\r\nContent-Length: {}\r\nConnection: {}\r\n\r\n",
        proof::NONCE_HEADER,
        body.len(),
        if keep_alive { "keep-alive" } else { "close" }
    ));
    let mut out = out.into_bytes();
    out.extend_from_slice(body);
    out
}

pub fn connect(port: u16) -> TcpStream {
    let stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(40)))
        .unwrap();
    stream
}

/// Sends `bytes` on a fresh connection and reads one answer; `None` if the server closed without
/// one.
pub fn raw(port: u16, bytes: &[u8]) -> Option<Reply> {
    let mut stream = connect(port);
    stream.write_all(bytes).ok()?;
    let mut reader = BufReader::new(stream);
    read_reply(&mut reader).ok()
}

/// The client of one endpoint.
pub struct Client {
    pub port: u16,
    pub token: String,
    pub key: [u8; 32],
}

/// One proven exchange: the request's answer and the nonce it was sent with.
pub struct Exchange {
    pub reply: Reply,
    pub nonce: String,
}

impl Client {
    pub fn new(port: u16, token: &str) -> Self {
        Self {
            port,
            token: token.to_owned(),
            key: *proof::key(token),
        }
    }

    /// Hello, then the request on the same connection with `token`; both answers must be proven.
    pub fn exchange_with(&self, path: &str, body: &[u8], token: Option<&str>) -> Exchange {
        let stream = connect(self.port);
        let mut writer = stream.try_clone().unwrap();
        let mut reader = BufReader::new(stream);
        let hello_nonce = nonce();
        writer
            .write_all(&request_bytes(
                self.port,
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
        assert!(hello.proven(&self.key, &hello_nonce, "/v1/hello"));
        assert!(hello.keep_alive());
        let nonce = nonce();
        writer
            .write_all(&request_bytes(self.port, path, &nonce, token, body, false))
            .unwrap();
        let reply = read_reply(&mut reader).unwrap();
        assert!(
            reply.proven(&self.key, &nonce, path),
            "unproven answer {} {}",
            reply.status,
            String::from_utf8_lossy(&reply.body)
        );
        assert!(!reply.keep_alive());
        Exchange { reply, nonce }
    }

    pub fn call_raw(&self, path: &str, body: &[u8]) -> Reply {
        self.exchange_with(path, body, Some(&self.token)).reply
    }

    pub fn call(&self, path: &str, body: &Value) -> Reply {
        self.call_raw(path, body.to_string().as_bytes())
    }

    pub fn events(&self, cursor: Option<&str>, wait_ms: u64) -> Value {
        let reply = self.call(
            "/v1/events",
            &serde_json::json!({ "version": 1, "cursor": cursor, "waitMs": wait_ms }),
        );
        assert_eq!(
            reply.status,
            200,
            "{}",
            String::from_utf8_lossy(&reply.body)
        );
        reply.json()
    }
}

/// Reads until the server closes; `true` if nothing but the close came.
pub fn closed_without_answer(stream: &mut TcpStream) -> bool {
    let mut buffer = [0u8; 64];
    match stream.read(&mut buffer) {
        Ok(0) => true,
        Ok(_) => false,
        Err(error) => matches!(
            error.kind(),
            io::ErrorKind::ConnectionReset | io::ErrorKind::ConnectionAborted
        ),
    }
}
