//! Last seen per device (ADR 0001, amendment "last seen per device"; UX 10.1): the device list
//! fills `last_seen` from the server's `GET /account/devices`, only for devices the verified log
//! lists as current, this device from its own clock, never a time in the future; the answer is
//! read at most once an hour, and an older server without the route lists no times.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use hangar_drive_protocol::api::LAST_SEEN_PRECISION_MS;
use hangar_drive_protocol::ids::{base64url, DeviceId};
use hangar_drive_sync::api::{ApiResult, BackendEvent, DeviceList, PairResult};
use hangar_drive_sync::engine::{EngineCore, EnginePorts, EngineSettings};
use hangar_drive_sync::memory::{
    ManualClock, MemFs, MemServer, MemStore, SeededRandom, ServerState, SharedKeychain,
};
use hangar_drive_sync::ports::{Clock, FileSystem};

const DAY_MS: i64 = 86_400_000;
const START_MS: i64 = 1_795_651_200_000;

struct World {
    shared: Rc<RefCell<ServerState>>,
    clock: ManualClock,
}

impl World {
    fn new() -> Self {
        Self {
            shared: MemServer::new_shared(),
            clock: ManualClock::at(START_MS),
        }
    }

    fn device(&self, seed: u64) -> EngineCore {
        let server = Rc::clone(&self.shared);
        let ports = EnginePorts {
            store: Box::new(MemStore::new()),
            keychain: Box::new(SharedKeychain::default()),
            clock: Box::new(self.clock.clone()),
            entropy: Box::new(SeededRandom::new(seed)),
            fs: Box::new(move |_path: &Path| {
                Ok((Box::new(MemFs::new(true)) as Box<dyn FileSystem>, None))
            }),
            server: Box::new(move |config, identity| {
                let device = identity.map_or(DeviceId::from_bytes([0; 16]), |i| i.device);
                Ok(Box::new(MemServer::connect_pinned(&server, device, config.pin)) as Box<_>)
            }),
            roots: Box::new(|path: &Path, _existing: &[PathBuf]| Ok(path.to_path_buf())),
        };
        EngineCore::open(ports, EngineSettings::default()).unwrap()
    }

    /// The server saw `device` at `at_ms`, rounded down to the hour as the real server keeps it.
    fn seen(&self, device: &str, at_ms: i64) {
        let at = u64::try_from(at_ms).unwrap();
        self.shared.borrow_mut().seen.insert(
            DeviceId::from_hex(device).unwrap(),
            at - at % LAST_SEEN_PRECISION_MS,
        );
    }

    fn devices_calls(&self) -> u64 {
        self.shared.borrow().devices_calls
    }
}

fn set_up(a: &mut EngineCore) {
    let link = format!("http://localhost:8080/join#{}", base64url(&[9; 16]));
    let ApiResult::Ok(code) = a.begin_account(&link, "Laptop").unwrap() else {
        panic!("begin");
    };
    let group = code.groups[code.check_group as usize - 1].clone();
    assert!(a.confirm_recovery_group(&group).unwrap());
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

/// A with an account, B paired; returns the IDs of A and B.
fn two_devices(world: &World) -> (EngineCore, EngineCore, String, String) {
    let mut a = world.device(1);
    let mut b = world.device(2);
    set_up(&mut a);
    pair(world, &mut a, &mut b);
    let list = a.device_list().unwrap();
    let id = |this: bool| {
        list.devices
            .iter()
            .find(|d| d.is_this == this)
            .unwrap()
            .id
            .clone()
    };
    let (a_id, b_id) = (id(true), id(false));
    (a, b, a_id, b_id)
}

fn seen_of(list: &DeviceList, id: &str) -> Option<i64> {
    list.devices.iter().find(|d| d.id == id).unwrap().last_seen
}

#[test]
fn the_device_list_shows_when_the_server_last_saw_each_current_device() {
    let world = World::new();
    let (mut a, _b, a_id, b_id) = two_devices(&world);
    let now = world.clock.now_ms();
    world.seen(&b_id, now - 3 * DAY_MS);
    // The server's time for this device is never shown: its own clock is.
    world.seen(&a_id, now - 40 * DAY_MS);
    // A device the log does not list (made up, or removed) never appears.
    world.seen(&"7a".repeat(16), now - DAY_MS);

    let list = a.list_devices().unwrap();
    let expected = now - 3 * DAY_MS;
    let expected = expected - expected % 3_600_000;
    assert_eq!(seen_of(&list, &b_id), Some(expected));
    assert_eq!(seen_of(&list, &a_id), Some(now), "this device: now");
    assert_eq!(list.devices.len(), 2, "no recovery device, no stranger");
    assert_eq!(list.not_seen_for_long, Vec::<String>::new());
    assert_eq!(list.not_seen_days, 30);
}

#[test]
fn a_time_in_the_future_is_shown_as_now() {
    let world = World::new();
    let (mut a, _b, _a_id, b_id) = two_devices(&world);
    let now = world.clock.now_ms();
    world.seen(&b_id, now + 10 * DAY_MS);
    let list = a.list_devices().unwrap();
    assert_eq!(seen_of(&list, &b_id), Some(now));
}

#[test]
fn the_times_are_read_at_most_once_an_hour() {
    let world = World::new();
    let (mut a, _b, _a_id, b_id) = two_devices(&world);
    let now = world.clock.now_ms();
    world.seen(&b_id, now - 2 * DAY_MS);
    a.list_devices().unwrap();
    assert_eq!(world.devices_calls(), 1);
    world.seen(&b_id, now);
    world.clock.advance(30 * 60 * 1000);
    let cached = a.list_devices().unwrap();
    assert_eq!(world.devices_calls(), 1, "within the hour from the cache");
    let two_days = now - 2 * DAY_MS;
    assert_eq!(
        seen_of(&cached, &b_id),
        Some(two_days - two_days % 3_600_000)
    );
    world.clock.advance(31 * 60 * 1000);
    let fresh = a.list_devices().unwrap();
    assert_eq!(world.devices_calls(), 2);
    assert_eq!(seen_of(&fresh, &b_id), Some(now - now % 3_600_000));
    // The device list of other paths reads no server.
    a.device_list().unwrap();
    assert_eq!(world.devices_calls(), 2);
}

#[test]
fn a_clock_set_back_does_not_postpone_the_next_read() {
    let world = World::new();
    let (mut a, _b, _a_id, b_id) = two_devices(&world);
    world.seen(&b_id, world.clock.now_ms() - 2 * DAY_MS);
    a.list_devices().unwrap();
    assert_eq!(world.devices_calls(), 1);
    world.clock.advance(-30 * DAY_MS);
    a.list_devices().unwrap();
    assert_eq!(world.devices_calls(), 2, "read again, not in 30 days");
    a.list_devices().unwrap();
    assert_eq!(world.devices_calls(), 2, "then once an hour again");
}

#[test]
fn an_older_server_without_the_route_lists_no_times() {
    let world = World::new();
    let (mut a, _b, a_id, b_id) = two_devices(&world);
    world.shared.borrow_mut().devices_route = false;
    let list = a.list_devices().unwrap();
    assert_eq!(seen_of(&list, &b_id), None);
    assert_eq!(seen_of(&list, &a_id), Some(world.clock.now_ms()));
    assert!(list.not_seen_for_long.is_empty());
}

#[test]
fn an_unreachable_server_leaves_the_list_as_it_was() {
    let world = World::new();
    let (mut a, _b, _a_id, b_id) = two_devices(&world);
    let now = world.clock.now_ms();
    world.seen(&b_id, now - 2 * DAY_MS);
    a.list_devices().unwrap();
    world.shared.borrow_mut().online = false;
    world.clock.advance(2 * 3_600_000);
    let list = a.list_devices().unwrap();
    assert!(seen_of(&list, &b_id).is_some(), "the last answer stays");
}

#[test]
fn devices_not_seen_for_thirty_days_are_named_for_the_hint() {
    let world = World::new();
    let (mut a, _b, a_id, b_id) = two_devices(&world);
    let now = world.clock.now_ms();
    world.seen(&b_id, now - 29 * DAY_MS);
    world.seen(&a_id, now - 90 * DAY_MS);
    let list = a.list_devices().unwrap();
    assert!(list.not_seen_for_long.is_empty(), "29 days is not long");

    world.clock.advance(2 * DAY_MS);
    let list = a.list_devices().unwrap();
    assert_eq!(list.not_seen_for_long, vec![b_id], "never this device");
}
