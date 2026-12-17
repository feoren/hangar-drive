//! Recovery with the server address and the recovery code alone (ADR 0001, amendment 2026-12-15)
//! through the engine: what each code version needs from the server, which answers are refused,
//! and how the sheet tag of a code reaches the server without ever being in the way.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use hangar_drive_crypto::recovery::{CodeVersion, RecoveryCode};
use hangar_drive_protocol::api::ErrorCode;
use hangar_drive_protocol::ids::{base64url, DeviceId, LogHash, RecoveryTag};
use hangar_drive_sync::api::{
    ApiResult, BackendEvent, Connection, KeyRecovery, PairResult, RecoverError, RecoveryCodeView,
    SetupState,
};
use hangar_drive_sync::engine::{EngineCore, EnginePorts, EngineSettings};
use hangar_drive_sync::memory::{
    ManualClock, MemFs, MemServer, MemStore, SeededRandom, ServerState, SharedKeychain,
};
use hangar_drive_sync::ports::FileSystem;

const ADDRESS: &str = "http://localhost:8080";
const MINUTE_MS: i64 = 60 * 1000;
const DAY_MS: i64 = 24 * 60 * MINUTE_MS;
const VERIFIED: ApiResult<KeyRecovery, RecoverError> =
    ApiResult::Ok(KeyRecovery { verified: true });
const UNVERIFIED: ApiResult<KeyRecovery, RecoverError> =
    ApiResult::Ok(KeyRecovery { verified: false });

struct World {
    shared: Rc<RefCell<ServerState>>,
    clock: ManualClock,
    /// The address of every connection the engines opened.
    asked: Rc<RefCell<Vec<String>>>,
}

impl World {
    fn new() -> Self {
        Self {
            shared: MemServer::new_shared(),
            clock: ManualClock::at(1_795_651_200_000),
            asked: Rc::default(),
        }
    }

    fn device(&self, seed: u64, store: &MemStore, keychain: &SharedKeychain) -> EngineCore {
        let server = Rc::clone(&self.shared);
        let asked = Rc::clone(&self.asked);
        let ports = EnginePorts {
            store: Box::new(store.clone()),
            keychain: Box::new(keychain.clone()),
            clock: Box::new(self.clock.clone()),
            entropy: Box::new(SeededRandom::new(seed)),
            fs: Box::new(move |_path: &Path| {
                Ok((Box::new(MemFs::new(true)) as Box<dyn FileSystem>, None))
            }),
            server: Box::new(move |config, identity| {
                asked.borrow_mut().push(config.url.to_string());
                let device = identity.map_or(DeviceId::from_bytes([0; 16]), |i| i.device);
                Ok(Box::new(MemServer::connect_pinned(&server, device, config.pin)) as Box<_>)
            }),
            roots: Box::new(|path: &Path, _existing: &[PathBuf]| Ok(path.to_path_buf())),
        };
        EngineCore::open(ports, EngineSettings::default()).unwrap()
    }

    /// A new installation.
    fn fresh(&self, seed: u64) -> EngineCore {
        self.device(seed, &MemStore::new(), &SharedKeychain::default())
    }

    fn rounds(&self, device: &mut EngineCore, n: usize) {
        for _ in 0..n {
            self.clock.advance(20_000);
            device.tick();
        }
    }

    fn tag_calls(&self) -> u64 {
        self.shared.borrow().tag_calls
    }
}

fn confirm(a: &mut EngineCore, code: &RecoveryCodeView) {
    let group = code.groups[code.check_group as usize - 1].clone();
    assert!(a.confirm_recovery_group(&group).unwrap());
}

/// A new account through the setup; returns its code.
fn set_up(a: &mut EngineCore) -> RecoveryCodeView {
    let link = format!("{ADDRESS}/join#{}", base64url(&[9; 16]));
    let ApiResult::Ok(code) = a.begin_account(&link, "Laptop").unwrap() else {
        panic!("begin");
    };
    confirm(a, &code);
    code
}

fn typed(code: &RecoveryCodeView) -> String {
    code.groups.join("-")
}

/// The same code as an app before version 2 printed it.
fn version_1(code: &RecoveryCodeView) -> String {
    RecoveryCode::parse(&typed(code))
        .unwrap()
        .in_version(CodeVersion::V1)
        .reveal()
        .to_string()
}

fn device_of(code: &RecoveryCodeView) -> DeviceId {
    RecoveryCode::parse(&typed(code))
        .unwrap()
        .device_id()
        .unwrap()
}

#[test]
fn a_new_code_recovers_with_the_address_alone() {
    let world = World::new();
    let mut a = world.fresh(1);
    let code = set_up(&mut a);
    world.rounds(&mut a, 2);
    let lost = a.list_devices().unwrap().devices[0].id.clone();
    let mut c = world.fresh(2);
    assert_eq!(
        c.recover_with_key(ADDRESS, &typed(&code), "Neu").unwrap(),
        VERIFIED
    );
    // From here on the recovery is the one with the sheet: nothing is written before the
    // choice, then this device alone is left and the code is used up.
    assert_eq!(c.snapshot().setup, SetupState::Needed);
    assert_eq!(c.recovery_devices().unwrap()[0].id, lost);
    let renewed = c.finish_recovery_cleanup(&[lost]).unwrap();
    let devices = c.list_devices().unwrap().devices;
    assert!(devices.len() == 1 && devices[0].is_this);
    world.rounds(&mut c, 2);
    let mut d = world.fresh(3);
    assert_eq!(
        d.recover_with_key(ADDRESS, &typed(&code), "Neu").unwrap(),
        ApiResult::Err(RecoverError::Used)
    );
    // The new code of the recovery has its tag on the server as well.
    assert_eq!(
        d.recover_with_key(ADDRESS, &typed(&renewed), "Neu")
            .unwrap(),
        VERIFIED
    );
}

#[test]
fn a_version_1_code_without_a_tag_recovers_unverified() {
    let world = World::new();
    let mut a = world.fresh(1);
    let code = set_up(&mut a);
    assert!(world.shared.borrow().recovery_tags.is_empty());
    let mut c = world.fresh(2);
    assert_eq!(
        c.recover_with_key(ADDRESS, &version_1(&code), "Neu")
            .unwrap(),
        UNVERIFIED
    );
    assert_eq!(c.recovery_devices().unwrap().len(), 1);
    let renewed = c.finish_recovery_cleanup(&[]).unwrap();
    assert_eq!(
        RecoveryCode::parse(&typed(&renewed)).unwrap().version(),
        CodeVersion::V2
    );
    // The used version 1 code is still told apart from a wrong one.
    assert_eq!(
        world
            .fresh(3)
            .recover_with_key(ADDRESS, &version_1(&code), "Neu")
            .unwrap(),
        ApiResult::Err(RecoverError::Used)
    );
}

#[test]
fn a_version_2_code_without_a_tag_is_refused() {
    let world = World::new();
    let mut a = world.fresh(1);
    let code = set_up(&mut a);
    world.rounds(&mut a, 2);
    // A server that keeps the tag back gets nowhere: the code itself says that it has one.
    world.shared.borrow_mut().recovery_tags.clear();
    let mut c = world.fresh(2);
    assert_eq!(
        c.recover_with_key(ADDRESS, &typed(&code), "Neu").unwrap(),
        ApiResult::Err(RecoverError::NeedsFile)
    );
    // The sheet's link still works.
    assert_eq!(
        c.recover_account(&code.sheet.link, &typed(&code), "Neu")
            .unwrap(),
        ApiResult::Ok(())
    );
}

/// A version 1 code was never promised a tag, so one that does not fit counts as a missing one:
/// whoever stored it must not be able to take the code out of use. A version 2 code stops.
#[test]
fn a_wrong_tag_stops_version_2_and_leaves_version_1_unverified() {
    let world = World::new();
    let mut a = world.fresh(1);
    let code = set_up(&mut a);
    world.rounds(&mut a, 2);
    world
        .shared
        .borrow_mut()
        .recovery_tags
        .insert(device_of(&code), RecoveryTag::from_bytes([0x44; 16]));
    for (text, answer) in [
        (typed(&code), ApiResult::Err(RecoverError::WrongSheet)),
        (version_1(&code), UNVERIFIED),
    ] {
        assert_eq!(
            world
                .fresh(2)
                .recover_with_key(ADDRESS, &text, "Neu")
                .unwrap(),
            answer
        );
    }
}

/// The tag covers the address, so a mirror that passes the real server's answers on is refused
/// before this device signs in there.
#[test]
fn the_tag_does_not_hold_at_another_address() {
    let world = World::new();
    let mut a = world.fresh(1);
    let code = set_up(&mut a);
    world.rounds(&mut a, 2);
    assert_eq!(
        world
            .fresh(2)
            .recover_with_key("https://mirror.example", &typed(&code), "Neu")
            .unwrap(),
        ApiResult::Err(RecoverError::WrongSheet)
    );
}

#[test]
fn the_server_decides_which_error_is_shown() {
    let world = World::new();
    let mut a = world.fresh(1);
    let code = set_up(&mut a);
    world.rounds(&mut a, 2);
    let abandoned = a.renew_recovery_code().unwrap();
    let mut c = world.fresh(2);
    let mut answer = |text: &str| match c.recover_with_key(ADDRESS, text, "Neu").unwrap() {
        ApiResult::Err(e) => e,
        ApiResult::Ok(v) => panic!("recovered: {v:?}"),
    };
    assert_eq!(answer(&typed(&abandoned)), RecoverError::Unknown);
    world.shared.borrow_mut().recovery_find = false;
    assert_eq!(answer(&typed(&code)), RecoverError::ServerTooOld);
    world.shared.borrow_mut().recovery_find = true;
    world.shared.borrow_mut().self_signed = true;
    assert_eq!(answer(&typed(&code)), RecoverError::NeedsFile);
    world.shared.borrow_mut().self_signed = false;
    world.shared.borrow_mut().refuse_all = Some(ErrorCode::RateLimited);
    assert_eq!(answer(&typed(&code)), RecoverError::Unreachable);
    world.shared.borrow_mut().refuse_all = None;
    world.shared.borrow_mut().online = false;
    assert_eq!(answer(&typed(&code)), RecoverError::Unreachable);
}

#[test]
fn the_typed_address_is_read_forgivingly() {
    let world = World::new();
    let mut a = world.fresh(1);
    let code = version_1(&set_up(&mut a));
    for (text, url) in [
        (" http://localhost:8080/ \n", "http://localhost:8080/"),
        ("drive.example", "https://drive.example/"),
        (
            "drive.example:8443/files/",
            "https://drive.example:8443/files/",
        ),
        ("HTTPS://Drive.Example", "https://drive.example/"),
    ] {
        world.asked.borrow_mut().clear();
        assert_eq!(
            world.fresh(2).recover_with_key(text, &code, "Neu").unwrap(),
            UNVERIFIED,
            "{text}"
        );
        assert_eq!(world.asked.borrow()[0], url, "{text}");
    }
    world.asked.borrow_mut().clear();
    for (text, error) in [
        ("", RecoverError::BadAddress),
        ("   ", RecoverError::BadAddress),
        ("my drive", RecoverError::BadAddress),
        ("https://", RecoverError::BadAddress),
        ("ftp://drive.example", RecoverError::BadAddress),
        ("https://drive.example/?a=b", RecoverError::BadAddress),
        ("https://me@drive.example", RecoverError::BadAddress),
        ("http://drive.example", RecoverError::Insecure),
    ] {
        assert_eq!(
            world.fresh(2).recover_with_key(text, &code, "Neu").unwrap(),
            ApiResult::Err(error),
            "{text}"
        );
    }
    let mut c = world.fresh(2);
    for (key, name, error) in [
        ("0000-0000", "Neu", RecoverError::Typo),
        (code.as_str(), " ", RecoverError::Blank),
        (code.as_str(), "Neu ", RecoverError::EdgeWhitespace),
    ] {
        assert_eq!(
            c.recover_with_key(ADDRESS, key, name).unwrap(),
            ApiResult::Err(error)
        );
    }
    assert!(world.asked.borrow().is_empty(), "nothing was sent anywhere");
}

#[test]
fn a_failed_tag_upload_is_tried_again_and_disturbs_nothing() {
    let world = World::new();
    let (store, keys) = (MemStore::new(), SharedKeychain::default());
    let mut a = world.device(1, &store, &keys);
    world.shared.borrow_mut().refuse_tags = Some(ErrorCode::Internal);
    let code = set_up(&mut a);
    a.add_folder("mem:/a/Docs", "Docs").unwrap();
    world.rounds(&mut a, 3);
    assert_eq!(world.tag_calls(), 1, "one failure is not repeated at once");
    assert_eq!(a.snapshot().sync.connection, Connection::Online);
    assert!(a.snapshot().warnings.is_empty());

    world.clock.advance(16 * MINUTE_MS);
    a.tick();
    assert_eq!(world.tag_calls(), 2);
    // The tag survives the end of the app.
    drop(a);
    world.shared.borrow_mut().refuse_tags = None;
    let mut a = world.device(2, &store, &keys);
    world.rounds(&mut a, 2);
    assert_eq!(world.tag_calls(), 3);
    assert!(world
        .shared
        .borrow()
        .recovery_tags
        .contains_key(&device_of(&code)));
    // Stored once, sent never again.
    world.clock.advance(2 * DAY_MS);
    world.rounds(&mut a, 2);
    assert_eq!(world.tag_calls(), 3);
    assert_eq!(
        world
            .fresh(3)
            .recover_with_key(ADDRESS, &typed(&code), "Neu")
            .unwrap(),
        VERIFIED
    );
}

#[test]
fn an_older_server_is_asked_once_a_day_for_the_tag() {
    let world = World::new();
    world.shared.borrow_mut().recovery_find = false;
    let mut a = world.fresh(1);
    set_up(&mut a);
    world.rounds(&mut a, 3);
    world.clock.advance(60 * MINUTE_MS);
    a.tick();
    assert_eq!(world.tag_calls(), 1);
    assert_eq!(a.snapshot().sync.connection, Connection::Online);
    world.shared.borrow_mut().recovery_find = true;
    world.clock.advance(DAY_MS);
    a.tick();
    assert_eq!(world.shared.borrow().recovery_tags.len(), 1);
}

#[test]
fn a_renewed_code_gets_its_own_tag() {
    let world = World::new();
    world.shared.borrow_mut().refuse_tags = Some(ErrorCode::Internal);
    let mut a = world.fresh(1);
    let old = set_up(&mut a);
    world.rounds(&mut a, 1);
    world.shared.borrow_mut().refuse_tags = None;
    // Renewed while the old code's tag still waits: only the new one is needed now.
    let renewed = a.renew_recovery_code().unwrap();
    confirm(&mut a, &renewed);
    world.rounds(&mut a, 2);
    let tags = world.shared.borrow().recovery_tags.clone();
    assert_eq!(
        tags.keys().copied().collect::<Vec<_>>(),
        [device_of(&renewed)]
    );
    assert!(!tags.contains_key(&device_of(&old)));
    assert_eq!(
        world
            .fresh(2)
            .recover_with_key(ADDRESS, &typed(&renewed), "Neu")
            .unwrap(),
        VERIFIED
    );
}

/// The person saved the renewed code before the confirmation failed, so the same confirmation
/// must still work, whether the append never arrived or only its answer was lost.
#[test]
fn a_renewal_that_failed_is_confirmed_by_the_next_try() {
    for arrived in [false, true] {
        let world = World::new();
        let mut a = world.fresh(1);
        set_up(&mut a);
        world.rounds(&mut a, 1);
        let renewed = a.renew_recovery_code().unwrap();
        let group = renewed.groups[renewed.check_group as usize - 1].clone();
        if arrived {
            world.shared.borrow_mut().lose_next_append_reply = true;
        } else {
            world.shared.borrow_mut().drop_next_append = true;
        }
        assert!(a.confirm_recovery_group(&group).is_err());
        assert!(
            a.confirm_recovery_group(&group).unwrap(),
            "arrived: {arrived}"
        );
        let codes: Vec<DeviceId> = world
            .shared
            .borrow()
            .account_state()
            .unwrap()
            .current_devices()
            .filter(|d| d.recovery)
            .map(|d| d.id)
            .collect();
        assert_eq!(codes, [device_of(&renewed)], "arrived: {arrived}");
        world.rounds(&mut a, 2);
        assert_eq!(renew_key(&a), None);
        assert_eq!(
            world
                .fresh(2)
                .recover_with_key(ADDRESS, &typed(&renewed), "Neu")
                .unwrap(),
            VERIFIED
        );
    }
}

/// A pinned server's tag could never be checked without the pin, so none is stored and the
/// window asks for the sheet's link.
#[test]
fn a_pinned_server_gets_no_tag() {
    let world = World::new();
    let mut a = world.fresh(1);
    let link = format!(
        "https://drive.example/join#{}.{}.{}",
        base64url(&[9; 16]),
        "5e".repeat(16),
        base64url(&[8; 32])
    );
    let ApiResult::Ok(code) = a.begin_account(&link, "Laptop").unwrap() else {
        panic!("begin");
    };
    assert!(code.sheet.pin.is_some());
    confirm(&mut a, &code);
    world.rounds(&mut a, 2);
    assert_eq!(world.tag_calls(), 0);
    assert_eq!(
        world
            .fresh(2)
            .recover_with_key("drive.example", &typed(&code), "Neu")
            .unwrap(),
        ApiResult::Err(RecoverError::NeedsFile)
    );
}

/// The security review's M1: the person steps back from an unverified answer and types another
/// address, where nobody answers. The first choice must be gone, or the cleanup would still
/// write to the account the person declined.
#[test]
fn a_declined_recovery_is_dropped_by_the_next_attempt() {
    let world = World::new();
    let mut a = world.fresh(1);
    let code = version_1(&set_up(&mut a));
    let entries = world.shared.borrow().account_state().unwrap().len();
    for next in ["key", "link", "typo"] {
        let mut c = world.fresh(2);
        assert_eq!(
            c.recover_with_key(ADDRESS, &code, "Neu").unwrap(),
            UNVERIFIED
        );
        world.shared.borrow_mut().online = next != "key";
        match next {
            "key" => assert_eq!(
                c.recover_with_key("https://other.example", &code, "Neu")
                    .unwrap(),
                ApiResult::Err(RecoverError::Unreachable)
            ),
            "link" => assert!(matches!(
                c.recover_account("no link", &code, "Neu").unwrap(),
                ApiResult::Err(_)
            )),
            _ => assert_eq!(
                c.recover_with_key(ADDRESS, "0000", "Neu").unwrap(),
                ApiResult::Err(RecoverError::Typo)
            ),
        }
        world.shared.borrow_mut().online = true;
        assert!(c.finish_recovery_cleanup(&[]).is_err(), "{next}");
        assert_eq!(
            world.shared.borrow().account_state().unwrap().len(),
            entries,
            "{next}: nothing was written"
        );
    }
}

/// The same for a new account after a declined recovery: its code gets its tag and can be
/// renewed.
#[test]
fn a_new_account_after_a_declined_recovery_is_not_held_up() {
    let old = World::new();
    let mut a = old.fresh(1);
    let code = version_1(&set_up(&mut a));
    let mut world = World::new();
    let mut c = old.fresh(2);
    assert_eq!(
        c.recover_with_key(ADDRESS, &code, "Neu").unwrap(),
        UNVERIFIED
    );
    // The invite leads to a server without an account yet.
    std::mem::swap(
        &mut *old.shared.borrow_mut(),
        &mut *world.shared.borrow_mut(),
    );
    world.shared = Rc::clone(&old.shared);
    let fresh = set_up(&mut c);
    old.rounds(&mut c, 2);
    assert!(world
        .shared
        .borrow()
        .recovery_tags
        .contains_key(&device_of(&fresh)));
    let renewed = c.renew_recovery_code().unwrap();
    confirm(&mut c, &renewed);
}

#[test]
fn pairing_drops_a_declined_recovery() {
    let world = World::new();
    let mut a = world.fresh(1);
    let code = version_1(&set_up(&mut a));
    let mut c = world.fresh(2);
    assert_eq!(
        c.recover_with_key(ADDRESS, &code, "Neu").unwrap(),
        UNVERIFIED
    );
    let offer = a.create_pairing_offer().unwrap();
    assert!(matches!(
        c.start_pairing(&offer.link, "Neu").unwrap(),
        ApiResult::Ok(_)
    ));
    assert!(c.finish_recovery_cleanup(&[]).is_err());
}

/// A recovery whose one append went out and whose device has not joined yet.
fn cut_off(world: &World) -> (EngineCore, String) {
    let mut a = world.fresh(1);
    let code = set_up(&mut a);
    let mut c = world.fresh(2);
    assert_eq!(
        c.recover_account(&code.sheet.link, &typed(&code), "Neu")
            .unwrap(),
        ApiResult::Ok(())
    );
    world.shared.borrow_mut().offline_after_next_append = true;
    assert!(c.finish_recovery_cleanup(&[]).is_err());
    world.shared.borrow_mut().online = true;
    (c, version_1(&code))
}

/// The security review's N2: a recovery that was sent goes on at the server it was sent to,
/// whatever address is typed now, and the new code's sheet names that server.
#[test]
fn a_resumed_recovery_keeps_its_own_server() {
    let world = World::new();
    let (mut c, code) = cut_off(&world);
    assert_eq!(
        c.recover_with_key("https://other.example", &code, "Neu")
            .unwrap(),
        UNVERIFIED
    );
    let renewed = c.finish_recovery_cleanup(&[]).unwrap();
    assert_eq!(renewed.sheet.server_url, format!("{ADDRESS}/"));
    world.rounds(&mut c, 2);
    assert_eq!(
        world
            .fresh(3)
            .recover_with_key(ADDRESS, &typed(&renewed), "Neu")
            .unwrap(),
        VERIFIED
    );
}

/// A sheet with another first log entry is another account, so it finishes nothing.
#[test]
fn a_pending_recovery_is_not_resumed_for_another_genesis() {
    let world = World::new();
    let (mut c, code) = cut_off(&world);
    world.shared.borrow_mut().forged_genesis = Some(LogHash::from_bytes([0x33; 32]));
    let calls = world.shared.borrow().calls;
    assert_eq!(
        c.recover_with_key(ADDRESS, &code, "Neu").unwrap(),
        ApiResult::Err(RecoverError::WrongSheet)
    );
    assert_eq!(c.snapshot().setup, SetupState::Needed);
    assert_eq!(
        world.shared.borrow().calls,
        calls + 1,
        "only the search was asked"
    );
    // The loop still finishes it.
    world.rounds(&mut c, 4);
    assert_eq!(c.snapshot().setup, SetupState::Done);
}

/// The server keeps the first tag; a refusal is never taken for "stored".
#[test]
fn a_refused_tag_stays_waiting() {
    let world = World::new();
    world.shared.borrow_mut().refuse_tags = Some(ErrorCode::AlreadyExists);
    let mut a = world.fresh(1);
    set_up(&mut a);
    world.rounds(&mut a, 3);
    assert_eq!(world.tag_calls(), 1);
    world.shared.borrow_mut().refuse_tags = None;
    world.clock.advance(DAY_MS);
    a.tick();
    assert_eq!(world.shared.borrow().recovery_tags.len(), 1);
}

/// The reason of the one `renewKey` warning, as the window reads it.
fn renew_key(core: &EngineCore) -> Option<String> {
    let found: Vec<serde_json::Value> = core
        .snapshot()
        .warnings
        .iter()
        .map(|w| serde_json::to_value(w).unwrap())
        .filter(|w| w["kind"] == "renewKey")
        .collect();
    assert!(found.len() <= 1, "{found:?}");
    let warning = found.first()?;
    assert_eq!(warning["id"], "renewKey");
    Some(warning["reason"].as_str().unwrap().to_owned())
}

fn not_saved() -> Option<String> {
    Some("notSaved".to_owned())
}

fn server_changed() -> Option<String> {
    Some("serverChanged".to_owned())
}

fn pair(world: &World, a: &mut EngineCore, b: &mut EngineCore) {
    let offer = a.create_pairing_offer().unwrap();
    assert!(matches!(
        b.start_pairing(&offer.link, "Desktop").unwrap(),
        ApiResult::Ok(_)
    ));
    let request = a
        .tick()
        .into_iter()
        .find_map(|e| match e {
            BackendEvent::PairRequest { request } => Some(request),
            _ => None,
        })
        .expect("pair request");
    a.answer_pair_request(&request.offer_id, true).unwrap();
    world.clock.advance(1_000);
    assert!(b.tick().into_iter().any(|e| matches!(
        e,
        BackendEvent::PairResult {
            result: PairResult::Joined { .. }
        }
    )));
}

/// A recovery puts its new key into the log before the person saved it. An end of the app in
/// between must not pass unnoticed: the old key is used up and nobody has the new one.
#[test]
fn a_recoverys_key_not_confirmed_before_the_app_ended_is_named() {
    let world = World::new();
    let mut a = world.fresh(1);
    let code = set_up(&mut a);
    let (store, keys) = (MemStore::new(), SharedKeychain::default());
    let mut c = world.device(2, &store, &keys);
    assert_eq!(
        c.recover_account(&code.sheet.link, &typed(&code), "Neu")
            .unwrap(),
        ApiResult::Ok(())
    );
    c.finish_recovery_cleanup(&[]).unwrap();
    assert_eq!(
        renew_key(&c),
        not_saved(),
        "named at once: a window that reloads lost the step"
    );
    drop(c);

    let mut c = world.device(3, &store, &keys);
    assert_eq!(renew_key(&c), not_saved());
    assert!(
        c.dismiss_warning("renewKey").is_err(),
        "it cannot be hidden"
    );
    // A new key that is only shown changes nothing; the confirmed one ends it for good.
    let fresh = c.renew_recovery_code().unwrap();
    assert_eq!(renew_key(&c), not_saved());
    confirm(&mut c, &fresh);
    assert_eq!(renew_key(&c), None);
    drop(c);
    assert_eq!(renew_key(&world.device(4, &store, &keys)), None);
}

#[test]
fn a_recoverys_confirmed_key_is_not_named() {
    let world = World::new();
    let mut a = world.fresh(1);
    let code = set_up(&mut a);
    let (store, keys) = (MemStore::new(), SharedKeychain::default());
    let mut c = world.device(2, &store, &keys);
    assert_eq!(
        c.recover_account(&code.sheet.link, &typed(&code), "Neu")
            .unwrap(),
        ApiResult::Ok(())
    );
    let renewed = c.finish_recovery_cleanup(&[]).unwrap();
    confirm(&mut c, &renewed);
    drop(c);
    assert_eq!(renew_key(&world.device(3, &store, &keys)), None);
}

/// A joined device whose append of the new key went through while its answer was lost: the state
/// on disk is the one of an app that ended right after the append.
fn key_append_cut_off(world: &World, store: &MemStore, keys: &SharedKeychain) -> EngineCore {
    let mut a = world.fresh(1);
    let code = set_up(&mut a);
    let mut c = world.device(2, store, keys);
    let recover = |c: &mut EngineCore| {
        assert_eq!(
            c.recover_account(&code.sheet.link, &typed(&code), "Neu")
                .unwrap(),
            ApiResult::Ok(())
        );
    };
    recover(&mut c);
    world.shared.borrow_mut().offline_after_next_append = true;
    assert!(c.finish_recovery_cleanup(&[]).is_err());
    world.shared.borrow_mut().online = true;
    recover(&mut c);
    assert_eq!(c.snapshot().setup, SetupState::Done);
    let entries = world.shared.borrow().account_state().unwrap().len();
    world.shared.borrow_mut().lose_next_append_reply = true;
    assert!(c.finish_recovery_cleanup(&[]).is_err());
    assert_eq!(
        world.shared.borrow().account_state().unwrap().len(),
        entries + 1,
        "the key is in the log"
    );
    c
}

#[test]
fn an_end_right_after_the_append_of_the_key_is_named() {
    let world = World::new();
    let (store, keys) = (MemStore::new(), SharedKeychain::default());
    drop(key_append_cut_off(&world, &store, &keys));
    let mut c = world.device(3, &store, &keys);
    world.rounds(&mut c, 1);
    assert_eq!(renew_key(&c), not_saved());
}

/// The next attempt finds the key nobody saw and replaces it, so it never stays behind unnamed.
#[test]
fn the_next_attempt_replaces_a_key_nobody_saw() {
    let world = World::new();
    let (store, keys) = (MemStore::new(), SharedKeychain::default());
    let mut c = key_append_cut_off(&world, &store, &keys);
    let renewed = c.finish_recovery_cleanup(&[]).unwrap();
    let codes: Vec<DeviceId> = world
        .shared
        .borrow()
        .account_state()
        .unwrap()
        .current_devices()
        .filter(|d| d.recovery)
        .map(|d| d.id)
        .collect();
    assert_eq!(codes, [device_of(&renewed)]);
    confirm(&mut c, &renewed);
    assert_eq!(renew_key(&c), None);
}

/// [`set_up`] at a server this device pins.
fn set_up_pinned(a: &mut EngineCore) {
    let link = format!(
        "https://drive.example/join#{}.{}.{}",
        base64url(&[9; 16]),
        "5e".repeat(16),
        base64url(&[8; 32])
    );
    let ApiResult::Ok(code) = a.begin_account(&link, "Laptop").unwrap() else {
        panic!("begin");
    };
    confirm(a, &code);
}

/// The key and the sheet's link name the server's pin: every device that takes a new one says
/// so, until the log lists a newer key.
#[test]
fn a_changed_pin_asks_for_a_new_key_on_every_device() {
    const NEW_KEY: [u8; 32] = [0x77; 32];
    let world = World::new();
    let (store, keys) = (MemStore::new(), SharedKeychain::default());
    let mut a = world.device(1, &store, &keys);
    set_up_pinned(&mut a);
    let mut b = world.fresh(2);
    pair(&world, &mut a, &mut b);
    world.rounds(&mut a, 1);
    world.shared.borrow_mut().presented_pin = Some(NEW_KEY);
    world.rounds(&mut a, 1);
    let shown = a.server_number().unwrap();
    a.confirm_server_number(&shown.pin).unwrap();
    assert_eq!(renew_key(&a), server_changed());
    drop(a);
    let mut a = world.device(3, &store, &keys);
    assert_eq!(renew_key(&a), server_changed(), "kept across a restart");
    assert!(a.dismiss_warning("renewKey").is_err());
    a.tick();

    let offer = a.create_pairing_offer().unwrap();
    assert_eq!(
        b.fix_server_with_offer(&offer.link).unwrap(),
        ApiResult::Ok(())
    );
    assert_eq!(renew_key(&b), server_changed());

    let fresh = a.renew_recovery_code().unwrap();
    assert_eq!(renew_key(&a), server_changed(), "only shown yet");
    confirm(&mut a, &fresh);
    assert_eq!(renew_key(&a), None);
    world.rounds(&mut b, 2);
    assert_eq!(renew_key(&b), None, "the log lists a newer key");
}

/// A tag that waits for the old address is dropped with it; an offer with the same address
/// changes nothing.
#[test]
fn a_changed_address_asks_for_a_new_key_and_drops_the_waiting_tag() {
    const MOVED: &str = "http://127.0.0.1:8080";
    let world = World::new();
    let mut a = world.fresh(1);
    let code = version_1(&set_up(&mut a));
    // A second device of the account that reaches the same server by another address.
    let mut b = world.fresh(2);
    assert_eq!(b.recover_with_key(MOVED, &code, "Neu").unwrap(), UNVERIFIED);
    let renewed = b.finish_recovery_cleanup(&[]).unwrap();
    confirm(&mut b, &renewed);
    world.rounds(&mut a, 2);
    world.shared.borrow_mut().refuse_tags = Some(ErrorCode::Internal);
    let newest = a.renew_recovery_code().unwrap();
    confirm(&mut a, &newest);
    world.rounds(&mut a, 2);
    world.rounds(&mut b, 2);

    // The same address again: no warning, and the tag still waits.
    let mut c = world.fresh(3);
    pair(&world, &mut a, &mut c);
    let offer = c.create_pairing_offer().unwrap();
    assert_eq!(
        a.fix_server_with_offer(&offer.link).unwrap(),
        ApiResult::Ok(())
    );
    assert_eq!(renew_key(&a), None);
    let calls = world.tag_calls();
    world.clock.advance(DAY_MS);
    a.tick();
    assert_eq!(world.tag_calls(), calls + 1, "the tag still waits");

    world.rounds(&mut b, 2);
    let offer = b.create_pairing_offer().unwrap();
    assert_eq!(
        a.fix_server_with_offer(&offer.link).unwrap(),
        ApiResult::Ok(())
    );
    assert_eq!(renew_key(&a), server_changed());
    world.shared.borrow_mut().refuse_tags = None;
    let calls = world.tag_calls();
    world.clock.advance(DAY_MS);
    world.rounds(&mut a, 2);
    assert_eq!(world.tag_calls(), calls, "the old address's tag is gone");

    let last = a.renew_recovery_code().unwrap();
    confirm(&mut a, &last);
    assert_eq!(renew_key(&a), None);
    world.rounds(&mut a, 2);
    assert_eq!(
        world
            .fresh(4)
            .recover_with_key(MOVED, &typed(&last), "Neu")
            .unwrap(),
        VERIFIED
    );
}

/// A key shown before the server changed and confirmed after it still names the old server; of
/// two reasons the key nobody saved goes first.
#[test]
fn a_key_shown_before_the_change_is_still_bound_to_the_old_server() {
    const NEW_KEY: [u8; 32] = [0x77; 32];
    let world = World::new();
    let mut a = world.fresh(1);
    set_up_pinned(&mut a);
    let shown = a.renew_recovery_code().unwrap();
    world.shared.borrow_mut().presented_pin = Some(NEW_KEY);
    world.rounds(&mut a, 1);
    let number = a.server_number().unwrap();
    a.confirm_server_number(&number.pin).unwrap();
    confirm(&mut a, &shown);
    assert_eq!(renew_key(&a), server_changed());

    let fresh = a.renew_recovery_code().unwrap();
    confirm(&mut a, &fresh);
    assert_eq!(renew_key(&a), None);

    // The same change after a recovery whose key nobody saved.
    let (store, keys) = (MemStore::new(), SharedKeychain::default());
    let mut c = world.device(2, &store, &keys);
    assert_eq!(
        c.recover_account(&fresh.sheet.link, &typed(&fresh), "Neu")
            .unwrap(),
        ApiResult::Ok(())
    );
    c.finish_recovery_cleanup(&[]).unwrap();
    drop(c);
    let mut c = world.device(3, &store, &keys);
    world.shared.borrow_mut().presented_pin = Some([0x78; 32]);
    world.rounds(&mut c, 1);
    let number = c.server_number().unwrap();
    c.confirm_server_number(&number.pin).unwrap();
    assert_eq!(renew_key(&c), not_saved());
}
