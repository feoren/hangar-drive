//! The operator's minimum app version (ADR 0001, amendment "minimum app version"):
//!
//! - against the real server, this app's own `User-Agent` is what the server compares: below
//!   the minimum every call but the health check ends in `client_outdated`, which the window
//!   shows as "update required";
//! - the engine stops at that answer: the window shows the banner at once, sync stays still,
//!   and the server is asked again only once an hour, never at every pass, until it serves this
//!   version again.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::net::{SocketAddr, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use hangar_drive_protocol::api::ErrorCode;
use hangar_drive_protocol::ids::{base64url, AccountId, DeviceId, FolderId};
use hangar_drive_protocol::version::{AppVersion, USER_AGENT_PRODUCT};
use hangar_drive_server::config::{
    Config, DATA_DIR_VAR, MIN_CLIENT_VERSION_VAR, PORT_VAR, PUBLIC_URL_VAR, SHUTDOWN_GRACE_VAR,
};
use hangar_drive_server::Deps;
use hangar_drive_sync::api::{ApiResult, Warning};
use hangar_drive_sync::engine::{EngineCore, EnginePorts, EngineSettings, UPDATE_PROBE_MS};
use hangar_drive_sync::error::{ErrorKind, SyncError};
use hangar_drive_sync::http::{HttpServer, RetryPolicy, ServerConfig, USER_AGENT};
use hangar_drive_sync::memory::{
    ManualClock, MemFs, MemKeychain, MemServer, MemStore, SeededRandom, ServerState,
};
use hangar_drive_sync::ports::{FileSystem, NetError, ServerApi};
use hangar_drive_sync::scratch::ScratchDir;

// ------------------------------------------------------------------------------------------
// Against the real server
// ------------------------------------------------------------------------------------------

/// The real server on `localhost` with the minimum `minimum`, and the client's answer to one
/// sign-in challenge and one health check.
fn ask_real_server(tag: &str, minimum: Option<&str>) -> (Result<(), NetError>, bool) {
    let scratch = ScratchDir::new(tag);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("runtime");
    // The client allows plain HTTP only to `localhost`, at the first address it resolves to.
    let ip = ("localhost", 0)
        .to_socket_addrs()
        .expect("localhost resolves")
        .next()
        .expect("an address for localhost")
        .ip();
    let listener = runtime
        .block_on(tokio::net::TcpListener::bind(SocketAddr::new(ip, 0)))
        .expect("listen");
    let port = listener.local_addr().expect("address").port();
    let url = format!("http://localhost:{port}/");
    let mut vars: Vec<(&str, String)> = vec![
        (DATA_DIR_VAR, scratch.join("server").display().to_string()),
        (PORT_VAR, port.to_string()),
        (PUBLIC_URL_VAR, url.clone()),
        (SHUTDOWN_GRACE_VAR, "2".into()),
    ];
    if let Some(minimum) = minimum {
        vars.push((MIN_CLIENT_VERSION_VAR, minimum.to_owned()));
    }
    let config = Config::from_lookup(|name| {
        vars.iter()
            .find(|(k, _)| *k == name)
            .map(|(_, v)| OsString::from(v))
    })
    .expect("server configuration");
    let server = runtime
        .block_on(hangar_drive_server::build(&config, Deps::default()))
        .expect("server build");
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let task = runtime.spawn(hangar_drive_server::serve(server, listener, async move {
        let _ = stopped.await;
    }));

    let mut config = ServerConfig::new(&url, None).expect("client configuration");
    config.retry = RetryPolicy {
        attempts: 1,
        ..RetryPolicy::default()
    };
    let mut client = HttpServer::new(config, None).expect("client");
    let health = client.check_health().is_ok();
    let challenge = client
        .challenge(
            &AccountId::from_bytes([7; 16]),
            &DeviceId::from_bytes([8; 16]),
        )
        .map(|_| ());

    let _ = stop.send(());
    runtime
        .block_on(async { tokio::time::timeout(Duration::from_secs(30), task).await })
        .expect("the server stopped in time")
        .expect("the server task did not panic")
        .expect("the server stopped cleanly");
    (challenge, health)
}

#[test]
fn the_real_server_refuses_this_app_below_its_minimum() {
    // This app names its own version, the one the server compares.
    let own = AppVersion::from_user_agent(USER_AGENT).expect("a version in the user agent");
    assert!(USER_AGENT.starts_with(USER_AGENT_PRODUCT));

    let above = AppVersion::new(own.major + 1, 0, 0).to_string();
    let (refused, health) = ask_real_server("min-version-above", Some(&above));
    assert!(health, "the health check stays open");
    let error = refused.expect_err("refused");
    assert_eq!(error.code(), Some(ErrorCode::ClientOutdated), "{error:?}");
    assert!(!error.is_transient(), "nothing to try again at once");
    assert_eq!(SyncError::Net(error).code(), ErrorKind::UpdateRequired);

    // At the minimum itself the call goes through to the server's own answer.
    let (served, health) = ask_real_server("min-version-equal", Some(&own.to_string()));
    assert!(health);
    let code = served.err().and_then(|e| e.code());
    assert_ne!(code, Some(ErrorCode::ClientOutdated), "{code:?}");

    // Without a minimum, too.
    let (served, _) = ask_real_server("min-version-off", None);
    let code = served.err().and_then(|e| e.code());
    assert_ne!(code, Some(ErrorCode::ClientOutdated), "{code:?}");
}

// ------------------------------------------------------------------------------------------
// The engine
// ------------------------------------------------------------------------------------------

type Disks = Rc<RefCell<BTreeMap<PathBuf, Arc<MemFs>>>>;

fn core(shared: &Rc<RefCell<ServerState>>, disks: &Disks, clock: &ManualClock) -> EngineCore {
    let server = Rc::clone(shared);
    let disks = Rc::clone(disks);
    let ports = EnginePorts {
        store: Box::new(MemStore::new()),
        keychain: Box::new(MemKeychain::default()),
        clock: Box::new(clock.clone()),
        entropy: Box::new(SeededRandom::new(77)),
        fs: Box::new(move |path: &Path| {
            let fs = disks
                .borrow_mut()
                .entry(path.to_path_buf())
                .or_insert_with(|| Arc::new(MemFs::new(true)))
                .clone();
            let events = Box::new(fs.clone()) as Box<dyn hangar_drive_sync::watch::ChangeSource>;
            Ok((Box::new(fs) as Box<dyn FileSystem>, Some(events)))
        }),
        server: Box::new(move |config, identity| {
            let device = identity.map_or(DeviceId::from_bytes([0; 16]), |i| i.device);
            Ok(Box::new(MemServer::connect_pinned(&server, device, config.pin)) as Box<_>)
        }),
        roots: Box::new(|path: &Path, _: &[PathBuf]| Ok(path.to_path_buf())),
    };
    EngineCore::open(ports, EngineSettings::default()).expect("engine")
}

fn disk(disks: &Disks, path: &str) -> Arc<MemFs> {
    disks
        .borrow_mut()
        .entry(PathBuf::from(path))
        .or_insert_with(|| Arc::new(MemFs::new(true)))
        .clone()
}

fn needs_update(engine: &EngineCore) -> bool {
    engine
        .snapshot()
        .warnings
        .iter()
        .any(|w| matches!(w, Warning::UpdateRequired { .. }))
}

/// One device with a synced folder whose server then refuses it as too old; the device wrote a
/// second file meanwhile.
struct Refused {
    shared: Rc<RefCell<ServerState>>,
    clock: ManualClock,
    engine: EngineCore,
    folder: FolderId,
    synced: u64,
    _disks: Disks,
}

fn refused() -> Refused {
    let shared = MemServer::new_shared();
    let disks: Disks = Rc::default();
    let clock = ManualClock::at(1_795_651_200_000);
    let mut a = core(&shared, &disks, &clock);
    let link = format!("http://localhost:8080/join#{}", base64url(&[9; 16]));
    let ApiResult::Ok(code) = a.begin_account(&link, "Laptop").expect("begin") else {
        panic!("begin");
    };
    let group = code.groups[code.check_group as usize - 1].clone();
    assert!(a.confirm_recovery_group(&group).expect("group"));
    let folder = a.add_folder("mem:/a/Docs", "Docs").expect("folder");
    let folder = FolderId::from_hex(&folder).expect("folder id");
    let docs = disk(&disks, "mem:/a/Docs");
    docs.user_write(&["first.txt".to_owned()], b"one");
    for _ in 0..3 {
        clock.advance(5_000);
        a.tick();
    }
    let synced = shared.borrow().folder_sequence(&folder);
    assert!(synced > 0, "the first file went out");
    assert!(!needs_update(&a));
    shared.borrow_mut().refuse_all = Some(ErrorCode::ClientOutdated);
    docs.user_write(&["second.txt".to_owned()], b"two");
    clock.advance(5_000);
    a.tick();
    assert!(needs_update(&a), "the window asks for the update at once");
    Refused {
        shared,
        clock,
        engine: a,
        folder,
        synced,
        _disks: disks,
    }
}

#[test]
fn try_again_asks_a_server_that_serves_this_version_again_at_once() {
    let Refused {
        shared,
        clock,
        engine: mut a,
        folder,
        synced,
        ..
    } = refused();
    let calls = shared.borrow().calls;
    clock.advance(5_000);
    a.tick();
    assert_eq!(shared.borrow().calls, calls, "waiting for the hour");

    // The operator lowered the minimum (or the app was just updated) and the person presses
    // "try again": no hour of waiting.
    shared.borrow_mut().refuse_all = None;
    a.ask_server_now();
    for _ in 0..3 {
        clock.advance(5_000);
        a.tick();
    }
    assert!(!needs_update(&a), "the banner goes");
    assert!(
        shared.borrow().folder_sequence(&folder) > synced,
        "the file written meanwhile went out within seconds"
    );
}

#[test]
fn below_the_minimum_the_engine_shows_the_update_and_asks_again_only_hourly() {
    let Refused {
        shared,
        clock,
        engine: mut a,
        folder: folder_id,
        synced,
        ..
    } = refused();
    let calls = shared.borrow().calls;
    // Passes five seconds apart for most of the hour ask nothing.
    for _ in 0..100 {
        clock.advance(5_000);
        a.tick();
    }
    assert_eq!(
        shared.borrow().calls,
        calls,
        "no call before the hour is up"
    );
    assert!(needs_update(&a));

    // After the hour one question, refused again: the banner stays.
    clock.advance(UPDATE_PROBE_MS);
    a.tick();
    let asked = shared.borrow().calls - calls;
    assert!(
        (1..=3).contains(&asked),
        "one short question, {asked} calls"
    );
    assert!(needs_update(&a));
    clock.advance(5_000);
    a.tick();
    assert_eq!(shared.borrow().calls - calls, asked, "then quiet again");
    assert_eq!(
        shared.borrow().folder_sequence(&folder_id),
        synced,
        "nothing went out meanwhile"
    );

    // "Try again" while the server still refuses: one question at once, the banner stays, and
    // the hourly wait starts over.
    let before = shared.borrow().calls;
    a.ask_server_now();
    clock.advance(5_000);
    a.tick();
    assert!(shared.borrow().calls > before, "asked at once");
    assert!(needs_update(&a), "still refused");
    let asked = shared.borrow().calls;
    clock.advance(5_000);
    a.tick();
    assert_eq!(shared.borrow().calls, asked, "then quiet again");

    // The operator lowers the minimum again (or the app was updated): at the next hourly
    // question sync goes on by itself and the banner goes.
    shared.borrow_mut().refuse_all = None;
    clock.advance(UPDATE_PROBE_MS);
    for _ in 0..3 {
        a.tick();
        clock.advance(5_000);
    }
    assert!(!needs_update(&a));
    assert!(
        shared.borrow().folder_sequence(&folder_id) > synced,
        "the file written meanwhile went out"
    );
}
