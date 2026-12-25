//! A folder in sync gives up this device's uploads that no commit named (ADR 0001, amendment
//! 2026-12-25 "leftover uploads go early"), and nothing it, another folder or another device
//! still needs is lost by it: not after a lost answer, not when the files come back.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use hangar_drive_crypto::devicelog::LogDevice;
use hangar_drive_crypto::identity::DeviceIdentity;
use hangar_drive_protocol::ids::{AccountId, DeviceId, FolderId, InviteToken};
use hangar_drive_sync::account::Account;
use hangar_drive_sync::chunker::DynEntropy;
use hangar_drive_sync::folder::{Ctx, FolderSettings, FolderSync, RoundReport};
use hangar_drive_sync::memory::{
    MemFs, MemKeychain, MemServer, MemStore, SeededRandom, ServerState, SharedClock,
};
use hangar_drive_sync::ports::Clock;

const ACCOUNT: AccountId = AccountId::from_bytes([0xac; 16]);
const DOCS: FolderId = FolderId::from_bytes([0xf0; 16]);
const PHOTOS: FolderId = FolderId::from_bytes([0xf1; 16]);
const START_MS: i64 = 1_795_651_200_000;
const ASK_PAUSE_MS: i64 = 10 * 60_000;

struct Dev {
    store: MemStore,
    keychain: MemKeychain,
    server: MemServer,
    account: Account,
    rng: SeededRandom,
    /// One synced folder per entry of `FOLDERS`, with its disk.
    folders: Vec<(FolderSync, MemFs)>,
}

const FOLDERS: [FolderId; 2] = [DOCS, PHOTOS];

/// One account with the two folders on two devices; the first device uploads, the second one
/// checks what arrived.
fn setup(clock: &SharedClock) -> (Rc<RefCell<ServerState>>, Dev, Dev) {
    let server = MemServer::new_shared();
    let now = clock.now_ms() as u64;
    let id0 = DeviceId::from_bytes([1; 16]);
    let id1 = DeviceId::from_bytes([2; 16]);
    let mut s0 = MemServer::connect(&server, id0);
    let mut k0 = MemKeychain::default();
    let mut st0 = MemStore::new();
    let mut r0 = SeededRandom::new(7);
    let mut account = Account::create(
        &mut s0,
        &mut k0,
        &mut st0,
        &mut r0,
        now,
        InviteToken::from_bytes([9; 16]),
        ACCOUNT,
        id0,
        "Dev0",
        None,
    )
    .unwrap();
    for (folder, name) in FOLDERS.iter().zip(["Docs", "Photos"]) {
        account
            .create_folder(&mut s0, &mut st0, *folder, name, &mut r0)
            .unwrap();
    }
    let mut r1 = SeededRandom::new(8);
    let identity = DeviceIdentity::generate(&mut DynEntropy(&mut r1)).unwrap();
    let device = LogDevice::of(&identity, &ACCOUNT, id1, false);
    account
        .add_device(&mut s0, &mut st0, device, "Dev1", now, &mut r0)
        .unwrap();
    let mut s1 = MemServer::connect(&server, id1);
    let mut k1 = MemKeychain::default();
    let mut st1 = MemStore::new();
    let mut a1 = Account::join(
        &mut s1,
        &mut k1,
        &mut st1,
        identity,
        ACCOUNT,
        id1,
        "Dev1",
        &[],
    )
    .unwrap();
    account.refresh(&mut s0, &mut k0, &mut st0).unwrap();
    a1.refresh(&mut s1, &mut k1, &mut st1).unwrap();
    let folders = |a: &Account| -> Vec<(FolderSync, MemFs)> {
        FOLDERS
            .iter()
            .zip(["Docs", "Photos"])
            .map(|(folder, name)| {
                let f = FolderSync::new(a, *folder, name);
                let fs = MemFs::new(true);
                f.write_marker(&fs).unwrap();
                (f, fs)
            })
            .collect()
    };
    let f0 = folders(&account);
    let f1 = folders(&a1);
    (
        Rc::clone(&server),
        Dev {
            store: st0,
            keychain: k0,
            server: s0,
            account,
            rng: r0,
            folders: f0,
        },
        Dev {
            store: st1,
            keychain: k1,
            server: s1,
            account: a1,
            rng: r1,
            folders: f1,
        },
    )
}

/// One round of folder `index`.
fn try_round(
    d: &mut Dev,
    index: usize,
    clock: &SharedClock,
    settings: &FolderSettings,
) -> Result<RoundReport, hangar_drive_sync::error::SyncError> {
    let (folder, fs) = &mut d.folders[index];
    let events = fs.take_events();
    folder.note_changes(events);
    d.account
        .refresh(&mut d.server, &mut d.keychain, &mut d.store)
        .unwrap();
    let mut cx = Ctx {
        account: &mut d.account,
        server: &mut d.server,
        keychain: &mut d.keychain,
        fs: &*fs,
        store: &mut d.store,
        clock,
        entropy: &mut d.rng,
        settings,
    };
    folder.round(&mut cx)
}

fn round(d: &mut Dev, index: usize, clock: &SharedClock, settings: &FolderSettings) -> RoundReport {
    try_round(d, index, clock, settings).unwrap()
}

fn files(fs: &MemFs) -> Vec<(String, Vec<u8>)> {
    fs.snapshot()
        .into_iter()
        .filter(|(k, _)| !k[0].starts_with('.'))
        .filter_map(|(k, v)| v.map(|v| (k.join("/"), v)))
        .collect()
}

fn write_files(fs: &MemFs, count: usize) {
    for i in 0..count {
        assert!(fs.user_write(&[name(i)], format!("text {i} ").repeat(40).as_bytes()));
    }
}

fn delete_files(fs: &MemFs, count: usize) {
    for i in 0..count {
        assert!(fs.user_delete(&[name(i)]));
    }
}

fn name(i: usize) -> String {
    format!("doc-{i:03}.txt")
}

/// Rounds of a second each, so an upload is cut part way.
fn short() -> FolderSettings {
    FolderSettings {
        hash_threads: 1,
        upload_workers: 1,
        work_budget_ms: Some(1_000),
        ..FolderSettings::default()
    }
}

/// Rounds until the folder is in sync and has nothing to go on with.
fn settle(d: &mut Dev, index: usize, clock: &SharedClock) {
    for _ in 0..100 {
        let report = round(d, index, clock, &short());
        clock.advance(1_000);
        if report.in_sync {
            return;
        }
    }
    panic!("the folder did not get in sync");
}

/// The first device wrote 40 files into folder `index` and sent some of their objects; the first
/// round ends before any commit.
fn upload_part(d: &mut Dev, index: usize, clock: &SharedClock) {
    write_files(&d.folders[index].1, 40);
    let report = round(d, index, clock, &short());
    assert!(report.more && !report.in_sync, "the upload is cut");
}

/// `setup` with uploads that take 100 ms of the clock each.
fn slow_setup() -> (SharedClock, Rc<RefCell<ServerState>>, Dev, Dev) {
    let clock = SharedClock::at(START_MS);
    let (server, d0, d1) = setup(&clock);
    server.borrow_mut().put_cost = Some(clock.cost(100, Duration::ZERO));
    (clock, server, d0, d1)
}

/// Objects on the server outside the current version. Up to a folder's first commit, and right
/// after it, those are the ones no commit named.
fn left_over(server: &Rc<RefCell<ServerState>>, folder: &FolderId) -> usize {
    let s = server.borrow();
    s.object_count(folder) - s.live_set(folder).len()
}

#[test]
fn a_given_up_upload_is_released_once_the_folder_is_in_sync() {
    let (clock, server, mut d0, mut d1) = slow_setup();
    upload_part(&mut d0, 0, &clock);
    let sent = left_over(&server, &DOCS);
    assert!(sent > 0);
    assert!(
        server.borrow().release_calls.is_empty(),
        "not while the upload runs"
    );
    // The person deletes the files again; one other file stays.
    delete_files(&d0.folders[0].1, 40);
    assert!(d0.folders[0].1.user_write(&["kept.txt".into()], b"kept"));
    settle(&mut d0, 0, &clock);
    assert_eq!(server.borrow().folder_sequence(&DOCS), 1);
    assert_eq!(left_over(&server, &DOCS), 0);
    let calls = server.borrow().release_calls.clone();
    assert_eq!(calls, [(DOCS, None), (DOCS, Some(1))]);

    // The same files come back: everything released goes up again, and the commit is whole.
    write_files(&d0.folders[0].1, 40);
    settle(&mut d0, 0, &clock);
    round(&mut d1, 0, &clock, &FolderSettings::default());
    assert_eq!(files(&d0.folders[0].1).len(), 41);
    assert_eq!(files(&d0.folders[0].1), files(&d1.folders[0].1));
    assert_eq!(
        left_over(&server, &DOCS),
        1,
        "only the replaced directory of the first version"
    );
}

/// The index still says that the released objects landed. After a restart the folder believes it
/// once, the server names what it lacks, and those objects go up again.
#[test]
fn released_files_that_come_back_after_a_restart_go_up_again() {
    let (clock, server, mut d0, mut d1) = slow_setup();
    upload_part(&mut d0, 0, &clock);
    delete_files(&d0.folders[0].1, 40);
    assert!(d0.folders[0].1.user_write(&["kept.txt".into()], b"kept"));
    settle(&mut d0, 0, &clock);
    assert_eq!(left_over(&server, &DOCS), 0);
    d0.folders[0].0 = FolderSync::load(&d0.account, DOCS, &d0.store)
        .unwrap()
        .unwrap();
    write_files(&d0.folders[0].1, 40);
    settle(&mut d0, 0, &clock);
    round(&mut d1, 0, &clock, &FolderSettings::default());
    assert_eq!(files(&d1.folders[0].1).len(), 41);
    assert_eq!(files(&d0.folders[0].1), files(&d1.folders[0].1));
}

#[test]
fn a_finished_upload_costs_one_read_and_not_more_often_than_the_pause() {
    let (clock, server, mut d0, _d1) = slow_setup();
    for turn in 0..5 {
        let text = format!("version {turn}");
        assert!(d0.folders[0]
            .1
            .user_write(&["a.txt".into()], text.as_bytes()));
        settle(&mut d0, 0, &clock);
    }
    assert_eq!(server.borrow().release_calls, [(DOCS, None)]);
    clock.advance(ASK_PAUSE_MS);
    settle(&mut d0, 0, &clock);
    assert_eq!(server.borrow().release_calls.len(), 2, "after the pause");
    clock.advance(ASK_PAUSE_MS);
    settle(&mut d0, 0, &clock);
    assert_eq!(
        server.borrow().release_calls.len(),
        2,
        "nothing went up since"
    );
}

#[test]
fn an_unfinished_upload_of_another_folder_keeps_its_parts() {
    let (clock, server, mut d0, mut d1) = slow_setup();
    upload_part(&mut d0, 1, &clock);
    let parts = left_over(&server, &PHOTOS);
    assert!(parts > 0);
    assert!(d0.folders[0].1.user_write(&["a.txt".into()], b"a"));
    settle(&mut d0, 0, &clock);
    assert!(!server.borrow().release_calls.is_empty());
    assert_eq!(left_over(&server, &PHOTOS), parts);
    settle(&mut d0, 1, &clock);
    assert_eq!(
        server.borrow().object_puts.values().max(),
        Some(&1),
        "no part went up twice"
    );
    round(&mut d1, 1, &clock, &FolderSettings::default());
    assert_eq!(files(&d0.folders[1].1), files(&d1.folders[1].1));
}

#[test]
fn a_part_another_device_counts_on_stays() {
    let (clock, server, mut d0, mut d1) = slow_setup();
    upload_part(&mut d0, 0, &clock);
    // The same files on the second device: it finds the first one's parts on the server and
    // sends only others.
    upload_part(&mut d1, 0, &clock);
    delete_files(&d0.folders[0].1, 40);
    settle(&mut d0, 0, &clock);
    assert!(!server.borrow().release_calls.is_empty());
    settle(&mut d1, 0, &clock);
    assert_eq!(
        server.borrow().object_puts.values().max(),
        Some(&1),
        "nothing the second device counted on was taken away"
    );
    settle(&mut d0, 0, &clock);
    assert_eq!(files(&d0.folders[0].1).len(), 40);
    assert_eq!(files(&d0.folders[0].1), files(&d1.folders[0].1));
}

#[test]
fn a_lost_answer_is_asked_again_later_and_harms_nothing() {
    let (clock, server, mut d0, mut d1) = slow_setup();
    upload_part(&mut d0, 0, &clock);
    delete_files(&d0.folders[0].1, 40);
    server.borrow_mut().lose_next_release_reply = true;
    settle(&mut d0, 0, &clock);
    assert_eq!(left_over(&server, &DOCS), 0, "released, but not known here");
    // The files come back before the next try.
    write_files(&d0.folders[0].1, 40);
    settle(&mut d0, 0, &clock);
    assert_eq!(server.borrow().release_calls.len(), 2, "still in the pause");
    clock.advance(ASK_PAUSE_MS);
    settle(&mut d0, 0, &clock);
    assert_eq!(server.borrow().release_calls.len(), 3);
    round(&mut d1, 0, &clock, &FolderSettings::default());
    assert_eq!(files(&d1.folders[0].1).len(), 40);
}

/// The server limits the calls per account. A refusal of either step holds up nothing else and is
/// tried again after the pause.
#[test]
fn a_refused_call_leaves_the_folder_in_sync_and_is_made_again_later() {
    for (second, refused_after) in [(false, 1), (true, 2)] {
        let (clock, server, mut d0, _d1) = slow_setup();
        upload_part(&mut d0, 0, &clock);
        delete_files(&d0.folders[0].1, 40);
        server.borrow_mut().limit_release_step = Some(second);
        settle(&mut d0, 0, &clock);
        assert_eq!(server.borrow().release_calls.len(), refused_after);
        assert!(left_over(&server, &DOCS) > 0, "refused");
        settle(&mut d0, 0, &clock);
        assert_eq!(server.borrow().release_calls.len(), refused_after);
        clock.advance(ASK_PAUSE_MS);
        settle(&mut d0, 0, &clock);
        assert_eq!(server.borrow().release_calls.len(), refused_after + 2);
        assert_eq!(left_over(&server, &DOCS), 0);
    }
}

/// A commit whose answer was lost may still be on its way or have landed: nothing is released
/// before the folder knows.
#[test]
fn a_commit_without_an_answer_holds_the_release_back() {
    let (clock, server, mut d0, mut d1) = slow_setup();
    write_files(&d0.folders[0].1, 3);
    server.borrow_mut().lose_next_commit_reply = true;
    let whole = FolderSettings {
        work_budget_ms: None,
        ..short()
    };
    let report = round(&mut d0, 0, &clock, &whole);
    assert!(!report.in_sync);
    assert!(server.borrow().release_calls.is_empty());
    settle(&mut d0, 0, &clock);
    assert_eq!(server.borrow().release_calls, [(DOCS, None)]);
    round(&mut d1, 0, &clock, &FolderSettings::default());
    assert_eq!(files(&d0.folders[0].1), files(&d1.folders[0].1));
}

#[test]
fn an_old_server_is_left_alone_for_a_day() {
    let (clock, server, mut d0, _d1) = slow_setup();
    server.borrow_mut().release_route = false;
    upload_part(&mut d0, 0, &clock);
    delete_files(&d0.folders[0].1, 40);
    settle(&mut d0, 0, &clock);
    assert!(left_over(&server, &DOCS) > 0, "the old rules hold");
    // The server is updated; within the day nobody asks it again.
    server.borrow_mut().release_route = true;
    clock.advance(23 * 3_600_000);
    settle(&mut d0, 0, &clock);
    assert!(server.borrow().release_calls.is_empty());
    clock.advance(3_600_000);
    settle(&mut d0, 0, &clock);
    assert_eq!(left_over(&server, &DOCS), 0);
}
