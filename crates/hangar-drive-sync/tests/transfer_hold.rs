//! The hold for large transfers (UX 9, point 6): while the device's conditions ask for it (a
//! metered network, the energy saver), files larger than 50 MiB wait in both directions, are
//! counted as waiting with the reason, and small files go on; "Sync now" lets them go once.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use hangar_drive_protocol::ids::{base64url, DeviceId};
use hangar_drive_sync::api::{ApiResult, BackendEvent, FolderPhase, PairResult};
use hangar_drive_sync::engine::{EngineCore, EnginePorts, EngineSettings};
use hangar_drive_sync::memory::{
    ManualClock, MemFs, MemServer, MemStore, SeededRandom, ServerState, SharedKeychain,
};
use hangar_drive_sync::ports::{FileSystem, HoldReason, TransferConditions, LARGE_TRANSFER_BYTES};

type Disks = Rc<RefCell<BTreeMap<PathBuf, Arc<MemFs>>>>;

struct World {
    shared: Rc<RefCell<ServerState>>,
    disks: Disks,
    clock: ManualClock,
}

impl World {
    fn new() -> Self {
        Self {
            shared: MemServer::new_shared(),
            disks: Rc::default(),
            clock: ManualClock::at(1_795_651_200_000),
        }
    }

    /// A device on this server; connections are pinned like the real client's.
    fn device(&self, seed: u64, keychain: SharedKeychain) -> EngineCore {
        let server = Rc::clone(&self.shared);
        let disks = Rc::clone(&self.disks);
        let ports = EnginePorts {
            store: Box::new(MemStore::new()),
            keychain: Box::new(keychain),
            clock: Box::new(self.clock.clone()),
            entropy: Box::new(SeededRandom::new(seed)),
            fs: Box::new(move |path: &Path| {
                let fs = disks
                    .borrow_mut()
                    .entry(path.to_path_buf())
                    .or_insert_with(|| Arc::new(MemFs::new(true)))
                    .clone();
                let events =
                    Box::new(fs.clone()) as Box<dyn hangar_drive_sync::watch::ChangeSource>;
                Ok((Box::new(fs) as Box<dyn FileSystem>, Some(events)))
            }),
            server: Box::new(move |config, identity| {
                let device = identity.map_or(DeviceId::from_bytes([0; 16]), |i| i.device);
                Ok(Box::new(MemServer::connect_pinned(&server, device, config.pin)) as Box<_>)
            }),
            roots: Box::new(|path: &Path, _existing: &[PathBuf]| Ok(path.to_path_buf())),
        };
        EngineCore::open(ports, EngineSettings::default()).unwrap()
    }

    fn disk(&self, path: &str) -> Arc<MemFs> {
        self.disks.borrow()[&PathBuf::from(path)].clone()
    }

    fn settle(&self, devices: &mut [&mut EngineCore]) -> Vec<BackendEvent> {
        let mut events = Vec::new();
        for _ in 0..4 {
            self.clock.advance(20_000);
            for d in devices.iter_mut() {
                events.extend(d.tick());
            }
        }
        events
    }
}

/// The key the in-memory server presents at first.
const FIRST_KEY: [u8; 32] = [7; 32];

/// A new account on `a`, through an invite that pins `FIRST_KEY` when `pinned`.
fn set_up(a: &mut EngineCore, pinned: bool) {
    let link = if pinned {
        format!(
            "https://drive.example/join#{}.{}.{}",
            base64url(&[9; 16]),
            "5e".repeat(16),
            base64url(&FIRST_KEY)
        )
    } else {
        format!("http://localhost:8080/join#{}", base64url(&[9; 16]))
    };
    let ApiResult::Ok(code) = a.begin_account(&link, "Laptop").unwrap() else {
        panic!("begin");
    };
    let group = code.groups[code.check_group as usize - 1].clone();
    assert!(a.confirm_recovery_group(&group).unwrap());
}

/// Pairs `b` into the account of `a`; returns the devices `b` was shown (N2).
fn pair(world: &World, a: &mut EngineCore, b: &mut EngineCore) -> Vec<String> {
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
    b.tick()
        .into_iter()
        .find_map(|e| match e {
            BackendEvent::PairResult {
                result: PairResult::Joined { devices },
            } => Some(devices.into_iter().map(|d| d.name).collect()),
            _ => None,
        })
        .expect("joined")
}

fn p(names: &[&str]) -> Vec<String> {
    names.iter().map(|s| (*s).to_owned()).collect()
}

/// A with an account and a folder "Docs" holding `plan.txt`, B paired and syncing it too.
fn two_devices(world: &World) -> (EngineCore, EngineCore, String) {
    let mut a = world.device(1, SharedKeychain::default());
    let mut b = world.device(2, SharedKeychain::default());
    // Whole rounds per tick: under load the time budget cuts a round short, and the fixed
    // rounds these tests count would not finish the work (as in `engine_budget.rs`).
    a.set_work_budget(None);
    b.set_work_budget(None);
    set_up(&mut a, false);
    let folder = a.add_folder("mem:/a/Docs", "Docs").unwrap();
    world
        .disk("mem:/a/Docs")
        .user_write(&p(&["plan.txt"]), b"v1");
    a.tick();
    pair(world, &mut a, &mut b);
    b.add_account_folder(&folder, "mem:/b/Docs").unwrap();
    world.settle(&mut [&mut a, &mut b]);
    assert_eq!(
        world
            .disk("mem:/b/Docs")
            .read_all(&p(&["plan.txt"]))
            .unwrap(),
        b"v1"
    );
    (a, b, folder)
}

/// Conditions the test sets.
#[derive(Default)]
struct Fake(Mutex<Option<HoldReason>>);

impl Fake {
    fn set(&self, reason: Option<HoldReason>) {
        *self.0.lock().unwrap() = reason;
    }
}

impl TransferConditions for Fake {
    fn hold_large(&self) -> Option<HoldReason> {
        *self.0.lock().unwrap()
    }
}

/// Only held files are left: they wait, so they count as waiting and not as work under way
/// (the window shows "up to date" with the line about the held files, and "Sync now").
fn assert_held_only(core: &EngineCore) {
    let sync = core.snapshot().sync;
    assert_eq!(sync.pending_files, 0, "{sync:?}");
    assert_eq!(sync.bytes_left, 0, "{sync:?}");
    assert!(sync.waiting_metered > 0, "{sync:?}");
}

fn large(tag: u8) -> Vec<u8> {
    vec![tag; usize::try_from(LARGE_TRANSFER_BYTES).unwrap() + 1]
}

#[test]
fn large_uploads_wait_while_held_and_go_once_released() {
    let world = World::new();
    let (mut a, mut b, _) = two_devices(&world);
    let held = Arc::new(Fake::default());
    a.set_transfer_conditions(held.clone());
    held.set(Some(HoldReason::MeteredNetwork));
    let disk = world.disk("mem:/a/Docs");
    disk.user_write(&p(&["big.bin"]), &large(1));
    disk.user_write(&p(&["small.txt"]), b"small");
    // Exactly the limit is not large.
    let limit = vec![3u8; usize::try_from(LARGE_TRANSFER_BYTES).unwrap()];
    disk.user_write(&p(&["limit.bin"]), &limit);
    world.settle(&mut [&mut a, &mut b]);
    let b_disk = world.disk("mem:/b/Docs");
    assert_eq!(b_disk.read_all(&p(&["small.txt"])).unwrap(), b"small");
    assert_eq!(b_disk.read_all(&p(&["limit.bin"])).unwrap(), limit);
    assert!(b_disk.read_all(&p(&["big.bin"])).is_none(), "held");
    assert_eq!(a.snapshot().sync.waiting_metered, 1);
    assert_held_only(&a);
    assert_eq!(a.transfer_hold(), Some(HoldReason::MeteredNetwork));
    assert_eq!(
        a.snapshot().sync.waiting_reason,
        Some(HoldReason::MeteredNetwork),
        "the summary names the reason for the window"
    );
    // The row says it waits instead of reading as up to date.
    assert_eq!(
        a.snapshot().folders[0].phase,
        FolderPhase::Waiting {
            reason: HoldReason::MeteredNetwork
        }
    );
    // A change to a held file keeps it held; the old content was never sent.
    disk.user_write(&p(&["big.bin"]), &large(2));
    world.settle(&mut [&mut a, &mut b]);
    assert!(b_disk.read_all(&p(&["big.bin"])).is_none());

    // "Sync now" lets it go once.
    a.release_held_transfers();
    world.settle(&mut [&mut a, &mut b]);
    assert_eq!(b_disk.read_all(&p(&["big.bin"])).unwrap(), large(2));
    assert_eq!(a.snapshot().sync.waiting_metered, 0);
    assert_eq!(a.transfer_hold(), None);
    assert_eq!(a.snapshot().sync.waiting_reason, None);
    // Once: the next large file waits again.
    disk.user_write(&p(&["second.bin"]), &large(4));
    world.settle(&mut [&mut a, &mut b]);
    assert!(b_disk.read_all(&p(&["second.bin"])).is_none());
    assert_eq!(a.snapshot().sync.waiting_metered, 1);
    assert_held_only(&a);
    // When the conditions lift, it goes by itself.
    held.set(None);
    world.settle(&mut [&mut a, &mut b]);
    assert_eq!(b_disk.read_all(&p(&["second.bin"])).unwrap(), large(4));
    assert_eq!(a.snapshot().sync.waiting_metered, 0);
}

#[test]
fn large_downloads_wait_while_held_and_small_ones_go() {
    let world = World::new();
    let (mut a, mut b, _) = two_devices(&world);
    let held = Arc::new(Fake::default());
    b.set_transfer_conditions(held.clone());
    held.set(Some(HoldReason::EnergySaver));
    let disk = world.disk("mem:/a/Docs");
    disk.user_write(&p(&["big.bin"]), &large(5));
    disk.user_write(&p(&["small.txt"]), b"small");
    world.settle(&mut [&mut a, &mut b]);
    let b_disk = world.disk("mem:/b/Docs");
    assert_eq!(b_disk.read_all(&p(&["small.txt"])).unwrap(), b"small");
    assert!(b_disk.read_all(&p(&["big.bin"])).is_none(), "held");
    assert_eq!(b.snapshot().sync.waiting_metered, 1);
    assert_held_only(&b);
    assert_eq!(b.transfer_hold(), Some(HoldReason::EnergySaver));
    assert_eq!(
        b.snapshot().sync.waiting_reason,
        Some(HoldReason::EnergySaver)
    );
    assert_eq!(
        b.snapshot().folders[0].phase,
        FolderPhase::Waiting {
            reason: HoldReason::EnergySaver
        }
    );
    // B's own small change still goes up while the large download waits.
    b_disk.user_write(&p(&["from-b.txt"]), b"b");
    world.settle(&mut [&mut a, &mut b]);
    assert_eq!(disk.read_all(&p(&["from-b.txt"])).unwrap(), b"b");
    assert!(b_disk.read_all(&p(&["big.bin"])).is_none());
    // B never deleted it on the server by holding it.
    assert_eq!(disk.read_all(&p(&["big.bin"])).unwrap(), large(5));

    held.set(None);
    world.settle(&mut [&mut a, &mut b]);
    assert_eq!(b_disk.read_all(&p(&["big.bin"])).unwrap(), large(5));
    assert_eq!(b.snapshot().sync.waiting_metered, 0);
    assert_eq!(b.snapshot().folders[0].phase, FolderPhase::Idle);
}
