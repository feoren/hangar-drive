//! Removing a device (ADR 0001, section 4; security review N1 and N2): the job re-seals and
//! writes barriers, a removed device can no longer commit, and if the removing device goes away
//! right after the append, another current device completes the step and reports the heads of
//! the removed device it let in.

use hangar_drive_crypto::devicelog::LogDevice;
use hangar_drive_crypto::identity::DeviceIdentity;
use hangar_drive_protocol::ids::{AccountId, DeviceId, FolderId, InviteToken};
use hangar_drive_sync::account::Account;
use hangar_drive_sync::chunker::DynEntropy;
use hangar_drive_sync::error::SyncError;
use hangar_drive_sync::folder::{
    Ctx, FolderSettings, FolderState, FolderSync, RoundReport, StopReason,
};
use hangar_drive_sync::memory::{
    ManualClock, MemFs, MemKeychain, MemServer, MemStore, SeededRandom,
};
use hangar_drive_sync::ports::NoLocalRoot;
use hangar_drive_sync::removal::{accept_removed_heads, complete_pending, remove_devices, JobCtx};

const ACCOUNT: AccountId = AccountId::from_bytes([0xac; 16]);
const FOLDER: FolderId = FolderId::from_bytes([0xf0; 16]);

struct Dev {
    id: DeviceId,
    fs: MemFs,
    store: MemStore,
    keys: MemKeychain,
    server: MemServer,
    rng: SeededRandom,
    account: Account,
    folder: FolderSync,
}

fn p(names: &[&str]) -> Vec<String> {
    names.iter().map(|s| (*s).to_owned()).collect()
}

fn world() -> (Vec<Dev>, ManualClock, FolderSettings) {
    let shared = MemServer::new_shared();
    let ids: Vec<DeviceId> = (1..=3).map(|i| DeviceId::from_bytes([i; 16])).collect();
    let mut server0 = MemServer::connect(&shared, ids[0]);
    let (mut store0, mut keys0, mut rng0) = (
        MemStore::new(),
        MemKeychain::default(),
        SeededRandom::new(1),
    );
    let mut a = Account::create(
        &mut server0,
        &mut keys0,
        &mut store0,
        &mut rng0,
        0,
        InviteToken::from_bytes([9; 16]),
        ACCOUNT,
        ids[0],
        "A",
        None,
    )
    .unwrap();
    a.create_folder(&mut server0, &mut store0, FOLDER, "Docs", &mut rng0)
        .unwrap();
    let mut devs = Vec::new();
    let mut joined = Vec::new();
    for (n, id) in ids.iter().enumerate().skip(1) {
        let mut rng = SeededRandom::new(n as u64 + 10);
        let identity = DeviceIdentity::generate(&mut DynEntropy(&mut rng)).unwrap();
        a.add_device(
            &mut server0,
            &mut store0,
            LogDevice::of(&identity, &ACCOUNT, *id, false),
            &format!("D{n}"),
            0,
            &mut rng0,
        )
        .unwrap();
        joined.push((identity, *id, rng));
    }
    a.refresh(&mut server0, &mut keys0, &mut store0).unwrap();
    let folder = FolderSync::new(&a, FOLDER, "Docs");
    let fs = MemFs::new(true);
    folder.write_marker(&fs).unwrap();
    devs.push(Dev {
        id: ids[0],
        fs,
        store: store0,
        keys: keys0,
        server: server0,
        rng: rng0,
        account: a,
        folder,
    });
    for (n, (identity, id, rng)) in joined.into_iter().enumerate() {
        let mut server = MemServer::connect(&shared, id);
        let (mut store, mut keys) = (MemStore::new(), MemKeychain::default());
        let account = Account::join(
            &mut server,
            &mut keys,
            &mut store,
            identity,
            ACCOUNT,
            id,
            &format!("D{}", n + 1),
            &[],
        )
        .unwrap();
        let folder = FolderSync::new(&account, FOLDER, "Docs");
        let fs = MemFs::new(true);
        folder.write_marker(&fs).unwrap();
        devs.push(Dev {
            id,
            fs,
            store,
            keys,
            server,
            rng,
            account,
            folder,
        });
    }
    (
        devs,
        ManualClock::at(1_795_651_200_000),
        FolderSettings::default(),
    )
}

fn round(
    d: &mut Dev,
    clock: &ManualClock,
    settings: &FolderSettings,
) -> Result<RoundReport, SyncError> {
    d.account
        .refresh(&mut d.server, &mut d.keys, &mut d.store)?;
    let mut cx = Ctx {
        account: &mut d.account,
        server: &mut d.server,
        keychain: &mut d.keys,
        fs: &d.fs,
        store: &mut d.store,
        clock,
        entropy: &mut d.rng,
        settings,
    };
    d.folder.request_full_scan();
    d.folder.round(&mut cx)
}

fn job<'a>(
    d: &'a mut Dev,
    clock: &'a ManualClock,
    settings: &'a FolderSettings,
) -> (JobCtx<'a>, &'a mut FolderSync, &'a MemFs) {
    (
        JobCtx {
            account: &mut d.account,
            server: &mut d.server,
            keychain: &mut d.keys,
            store: &mut d.store,
            clock,
            entropy: &mut d.rng,
            settings,
        },
        &mut d.folder,
        &d.fs,
    )
}

#[test]
fn a_removed_device_can_no_longer_commit_and_the_others_go_on() {
    let (mut devs, clock, settings) = world();
    devs[0].fs.user_write(&p(&["a.txt"]), b"a");
    for d in devs.iter_mut() {
        round(d, &clock, &settings).unwrap();
    }
    let target = devs[2].id;
    {
        let (mut jx, folder, fs) = job(&mut devs[0], &clock, &settings);
        let outcome = remove_devices(&mut jx, &mut [(folder, fs)], &[target]).unwrap();
        assert!(outcome.resealed);
        assert_eq!(outcome.barriers, 1);
        assert!(outcome.removed_heads.is_empty());
    }
    // The removed device's next commit is refused by the server.
    devs[2].fs.user_write(&p(&["evil.txt"]), b"x");
    let result = round(&mut devs[2], &clock, &settings);
    assert!(result.is_err() || !devs[2].folder.in_sync());
    // The other device takes the barrier and keeps syncing under the new generation.
    devs[1].fs.user_write(&p(&["b.txt"]), b"b");
    let r = round(&mut devs[1], &clock, &settings).unwrap();
    assert!(r.published, "{r:?}");
    round(&mut devs[0], &clock, &settings).unwrap();
    assert_eq!(devs[0].fs.read_all(&p(&["b.txt"])).unwrap(), b"b");
    assert!(devs[0].fs.read_all(&p(&["evil.txt"])).is_none());
    assert_eq!(devs[1].account.newest_generation(&FOLDER).unwrap().0, 2);
}

#[test]
fn a_folder_without_a_sync_root_here_gets_its_barrier_without_touching_a_disk() {
    let (mut devs, clock, settings) = world();
    devs[0].fs.user_write(&p(&["a.txt"]), b"a");
    for d in devs.iter_mut() {
        round(d, &clock, &settings).unwrap();
    }
    let target = devs[2].id;
    let (mut jx, folder, _) = job(&mut devs[0], &clock, &settings);
    // The engine passes this for folders of the account that are not synced on this device;
    // every call on it fails, so the barrier path must not need the disk.
    let nowhere = NoLocalRoot;
    let outcome = remove_devices(&mut jx, &mut [(folder, &nowhere)], &[target]).unwrap();
    assert!(outcome.resealed);
    assert_eq!(outcome.barriers, 1);
}

#[test]
fn another_device_completes_the_step_when_the_remover_goes_away() {
    let (mut devs, clock, settings) = world();
    devs[0].fs.user_write(&p(&["a.txt"]), b"a");
    for d in devs.iter_mut() {
        round(d, &clock, &settings).unwrap();
    }
    // C commits; B has not pulled it yet.
    devs[2].fs.user_write(&p(&["from-c.txt"]), b"c");
    assert!(round(&mut devs[2], &clock, &settings).unwrap().published);
    // A removes C and goes away right after the append (no re-seal, no barrier).
    let target = devs[2].id;
    {
        let d = &mut devs[0];
        d.account
            .rotate(&mut d.server, &mut d.keys, &[target], 0, &mut d.rng)
            .unwrap();
    }
    // B completes the re-seal (N1), but writes no barrier just because its log saw a removal.
    {
        let d = &mut devs[1];
        d.account
            .refresh(&mut d.server, &mut d.keys, &mut d.store)
            .unwrap();
    }
    {
        let (mut jx, folder, fs) = job(&mut devs[1], &clock, &settings);
        let outcome = complete_pending(&mut jx, &mut [(folder, fs)])
            .unwrap()
            .expect("the re-seal was due");
        assert!(outcome.resealed);
        assert_eq!(outcome.barriers, 0);
        assert!(complete_pending(&mut jx, &mut [(folder, fs)])
            .unwrap()
            .is_none());
    }
    // B: the head of the removed device has no barrier after it. Only this real refusal makes
    // B look at it without the rule, and B asks the person instead of writing a barrier (H1).
    let sequence_before = devs[1].server.state().folder_sequence(&FOLDER);
    let r = round(&mut devs[1], &clock, &settings).unwrap();
    assert_eq!(r.removed_heads.len(), 1, "{r:?}");
    assert_eq!(r.removed_heads[0].device, target);
    assert_eq!(
        devs[1].folder.state(),
        FolderState::Stopped(StopReason::RemovedHeads)
    );
    assert!(devs[1].fs.read_all(&p(&["from-c.txt"])).is_none());
    assert_eq!(
        devs[1].server.state().folder_sequence(&FOLDER),
        sequence_before,
        "no barrier without the person"
    );
    // The person takes C's head in: the barrier covers it (N2) and the folder syncs again.
    {
        let (mut jx, folder, fs) = job(&mut devs[1], &clock, &settings);
        let outcome = accept_removed_heads(&mut jx, folder, fs).unwrap();
        assert_eq!(outcome.barriers, 1);
        assert_eq!(outcome.removed_heads.len(), 1);
        assert_eq!(outcome.removed_heads[0].device, target);
    }
    assert_eq!(devs[1].folder.state(), FolderState::Active);
    // "Undo a device" finds C's head on the timeline.
    assert!(devs[1]
        .folder
        .meta()
        .timeline
        .iter()
        .any(|t| t.device == target));
    round(&mut devs[1], &clock, &settings).unwrap();
    assert_eq!(devs[1].fs.read_all(&p(&["from-c.txt"])).unwrap(), b"c");
    // A comes back and syncs normally after B's barrier.
    round(&mut devs[0], &clock, &settings).unwrap();
    assert_eq!(devs[0].fs.read_all(&p(&["from-c.txt"])).unwrap(), b"c");
    devs[0].fs.user_write(&p(&["after.txt"]), b"z");
    assert!(round(&mut devs[0], &clock, &settings).unwrap().published);
}

#[test]
fn a_server_that_hides_the_barrier_from_an_offline_device_gets_nothing_in() {
    let (mut devs, clock, settings) = world();
    devs[0].fs.user_write(&p(&["a.txt"]), b"a");
    for d in devs.iter_mut() {
        round(d, &clock, &settings).unwrap();
    }
    let synced = devs[0].server.state().folder_sequence(&FOLDER);
    // C (whose key the attacker holds) commits while it is still current.
    devs[2].fs.user_write(&p(&["evil.txt"]), b"x");
    assert!(round(&mut devs[2], &clock, &settings).unwrap().published);
    let with_c = devs[0].server.state().folder_commits(&FOLDER);
    // The malicious server hides C's commit from A, so A's barrier covers nothing of C.
    devs[0].server.state().rewind_folder(&FOLDER, synced);
    let target = devs[2].id;
    {
        let (mut jx, folder, fs) = job(&mut devs[0], &clock, &settings);
        let outcome = remove_devices(&mut jx, &mut [(folder, fs)], &[target]).unwrap();
        assert_eq!(outcome.barriers, 1);
        assert!(outcome.removed_heads.is_empty());
    }
    // B was offline all along. The server now hides A's barrier from B and shows C's commit.
    devs[0]
        .server
        .state()
        .set_folder_commits(&FOLDER, with_c.clone());
    let sequence = devs[1].server.state().folder_sequence(&FOLDER);
    {
        // Nothing for B to complete on its own: A re-sealed, and B never writes a barrier
        // because its log saw a removal.
        let (mut jx, folder, fs) = job(&mut devs[1], &clock, &settings);
        let pending = complete_pending(&mut jx, &mut [(folder, fs)]).unwrap();
        assert!(pending.is_none_or(|o| o.barriers == 0));
    }
    let r = round(&mut devs[1], &clock, &settings).unwrap();
    assert_eq!(r.removed_heads.len(), 1, "{r:?}");
    assert_eq!(r.removed_heads[0].device, target);
    assert_eq!(
        devs[1].folder.state(),
        FolderState::Stopped(StopReason::RemovedHeads)
    );
    // Nothing of C reached B's disk, and B wrote no barrier that would take it in.
    assert!(devs[1].fs.read_all(&p(&["evil.txt"])).is_none());
    assert_eq!(devs[1].server.state().folder_sequence(&FOLDER), sequence);
    assert_eq!(devs[1].server.state().folder_commits(&FOLDER), with_c);
    // Further rounds stay stopped until the person decides.
    let again = round(&mut devs[1], &clock, &settings).unwrap();
    assert!(again.removed_heads.is_empty() && !again.published);
    assert!(devs[1].fs.read_all(&p(&["evil.txt"])).is_none());
}

#[test]
fn content_hashed_before_a_rotation_but_not_uploaded_still_goes_up() {
    let (mut devs, clock, settings) = world();
    devs[0].fs.user_write(&p(&["a.txt"]), b"a");
    for d in devs.iter_mut() {
        round(d, &clock, &settings).unwrap();
    }
    // B writes more files than one round has publish attempts; its round hashes them under
    // generation 1, then fails at the pull.
    let names: Vec<String> = (0..8).map(|i| format!("late-{i}.txt")).collect();
    for name in &names {
        devs[1].fs.user_write(&p(&[name]), name.as_bytes());
    }
    devs[1].server.state().online = false;
    {
        let d = &mut devs[1];
        let mut cx = Ctx {
            account: &mut d.account,
            server: &mut d.server,
            keychain: &mut d.keys,
            fs: &d.fs,
            store: &mut d.store,
            clock: &clock,
            entropy: &mut d.rng,
            settings: &settings,
        };
        d.folder.request_full_scan();
        let r = d.folder.round(&mut cx).unwrap();
        assert!(r.offline && !r.published, "{r:?}");
    }
    devs[1].server.state().online = true;
    // A removes C: the ring gets generation 2 while B's new content is still unpublished.
    let target = devs[2].id;
    {
        let (mut jx, folder, fs) = job(&mut devs[0], &clock, &settings);
        assert!(
            remove_devices(&mut jx, &mut [(folder, fs)], &[target])
                .unwrap()
                .resealed
        );
    }
    // B's next round publishes the unchanged files under generation 2, all in one round.
    let r = round(&mut devs[1], &clock, &settings).unwrap();
    assert!(r.published, "{r:?}");
    assert_eq!(devs[1].account.newest_generation(&FOLDER).unwrap().0, 2);
    round(&mut devs[0], &clock, &settings).unwrap();
    for name in &names {
        assert_eq!(
            devs[0].fs.read_all(&p(&[name])).as_deref(),
            Some(name.as_bytes())
        );
    }
}

#[test]
fn a_repair_after_a_rotation_uploads_lost_old_chunks_under_the_new_generation() {
    let (mut devs, clock, settings) = world();
    devs[0]
        .fs
        .user_write(&p(&["a.txt"]), b"sealed under generation 1");
    for d in devs.iter_mut() {
        round(d, &clock, &settings).unwrap();
    }
    let target = devs[2].id;
    {
        let (mut jx, folder, fs) = job(&mut devs[0], &clock, &settings);
        assert!(
            remove_devices(&mut jx, &mut [(folder, fs)], &[target])
                .unwrap()
                .resealed
        );
    }
    // A broken server view: nothing is live and the collection deleted every object, also
    // the chunk of a.txt that only generation 1 can name.
    let all = devs[0].server.state().live_set(&FOLDER);
    devs[0]
        .server
        .state()
        .set_live(&FOLDER, std::collections::BTreeSet::new());
    devs[0].server.state().delete_objects(&FOLDER, &all);
    // A's next publish needs the full repair, which uploads a.txt again under generation 2.
    devs[0].fs.user_write(&p(&["b.txt"]), b"b");
    let r = round(&mut devs[0], &clock, &settings).unwrap();
    assert!(r.published, "{r:?}");
    round(&mut devs[1], &clock, &settings).unwrap();
    assert_eq!(
        devs[1].fs.read_all(&p(&["a.txt"])).unwrap(),
        b"sealed under generation 1"
    );
    assert_eq!(devs[1].fs.read_all(&p(&["b.txt"])).unwrap(), b"b");
}

/// Crypto review LOW 1, the open point of the sync engine: a server showed A a version of the
/// device names that it does not keep (a compromised C bumped it, the server went back to the
/// older record). A removes B and C and is the last current device; its re-seal at its own
/// version plus one is refused, so it re-seals at the server's version plus one under the new
/// epoch, and nothing is left due. Before, the record stayed in the old epoch for good.
#[test]
fn the_last_device_reseals_at_the_server_version_after_a_forged_one() {
    let (mut devs, clock, settings) = world();
    for d in devs.iter_mut() {
        round(d, &clock, &settings).unwrap();
    }
    let key = hangar_drive_crypto::device_names::device_names_key();
    let earlier = devs[0].server.state().stored_record(&key).unwrap();
    {
        let c = &mut devs[2];
        c.account
            .refresh(&mut c.server, &mut c.keys, &mut c.store)
            .unwrap();
        for n in 0..5 {
            let me = c.id;
            c.account
                .set_device_name(
                    &mut c.server,
                    &mut c.store,
                    &me,
                    &format!("C{n}"),
                    &mut c.rng,
                )
                .unwrap();
        }
    }
    let a = &mut devs[0];
    a.account
        .refresh(&mut a.server, &mut a.keys, &mut a.store)
        .unwrap();
    // The server keeps the earlier record again.
    a.server
        .state()
        .set_stored_record(key, earlier.0, earlier.1.clone());
    let targets = [devs[1].id, devs[2].id];
    let (mut jx, folder, fs) = job(&mut devs[0], &clock, &settings);
    let outcome = remove_devices(&mut jx, &mut [(folder, fs)], &targets).unwrap();
    assert!(outcome.resealed);
    assert!(
        !devs[0].account.reseal_due(),
        "nothing is left in the old epoch"
    );
    let (version, _) = devs[0].server.state().stored_record(&key).unwrap();
    assert_eq!(version, earlier.0 + 1);
}

/// Security review L1: a server that names a version near the top for a record it cannot show
/// does not get it: the last device re-seals nothing at that version (which would have frozen
/// the record for good, or panicked one version later), and the step stays due.
#[test]
fn a_bare_high_version_from_the_server_is_not_taken() {
    let (mut devs, clock, settings) = world();
    for d in devs.iter_mut() {
        round(d, &clock, &settings).unwrap();
    }
    let key = hangar_drive_crypto::device_names::device_names_key();
    let earlier = devs[0].server.state().stored_record(&key).unwrap();
    devs[0]
        .server
        .state()
        .set_stored_record(key, u64::MAX - 1, earlier.1.clone());
    let targets = [devs[1].id, devs[2].id];
    let (mut jx, folder, fs) = job(&mut devs[0], &clock, &settings);
    remove_devices(&mut jx, &mut [(folder, fs)], &targets).unwrap();
    let (version, _) = devs[0].server.state().stored_record(&key).unwrap();
    assert_eq!(version, u64::MAX - 1, "nothing sealed at the top");
    assert!(devs[0].account.reseal_due(), "the step stays due");
}

/// The ID the chunk `data` has under generation 1, the one the removed device knows.
fn old_id(d: &Dev, data: &[u8]) -> hangar_drive_protocol::ids::ObjectId {
    d.account
        .folder_reader(&FOLDER)
        .unwrap()
        .keys(hangar_drive_protocol::ids::Generation(1))
        .unwrap()
        .object_id(hangar_drive_protocol::object::ObjectType::Chunk, data)
        .unwrap()
}

/// Touches the file at `path` (same bytes, a new modification time) at the start of the second
/// pass over it: a small file takes two reads (its bytes, then the end), so the third read of
/// the disk from now on starts a second pass, as a hash under another generation, which then
/// sees the file changed. The flag tells whether it happened.
fn touch_at_second_pass(
    fs: &MemFs,
    path: Vec<String>,
    data: &'static [u8],
) -> std::sync::Arc<std::sync::atomic::AtomicBool> {
    let touched = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = std::sync::Arc::clone(&touched);
    let mut reads = 0u32;
    fs.set_call_hook(Some(Box::new(move |fs, call| {
        if call == hangar_drive_sync::memory::FsCall::Read {
            reads += 1;
            if reads == 3 {
                fs.user_write(&path, data);
                flag.store(true, std::sync::atomic::Ordering::SeqCst);
            }
        }
    })));
    touched
}

/// Security review "chunk IDs of new content under a generation a removed device knows": after
/// D is removed and the folder rotated to generation 2, new content (a changed file, or a
/// device's own file at the path of a remote one, a join) is never named to the server by its
/// generation 1 ID, which the server and D together could check guesses of the content against.
/// Not when the server answers "nothing is missing", nor when the file changes between two
/// reads of it.
#[test]
fn new_content_after_a_removal_is_never_named_by_an_old_generation_id() {
    const SECRET: &[u8] = b"the new content nobody may guess";
    for (claim_all_present, race) in [(false, false), (true, false), (false, true)] {
        let what = format!("claim_all_present {claim_all_present}, race {race}");
        // A changed file.
        let (mut devs, clock, settings) = world();
        devs[0].fs.user_write(&p(&["a.txt"]), b"before the removal");
        for d in devs.iter_mut() {
            round(d, &clock, &settings).unwrap();
        }
        let target = devs[2].id;
        {
            let (mut jx, folder, fs) = job(&mut devs[0], &clock, &settings);
            remove_devices(&mut jx, &mut [(folder, fs)], &[target]).unwrap();
        }
        assert_eq!(devs[0].account.newest_generation(&FOLDER).unwrap().0, 2);
        devs[0].fs.user_write(&p(&["a.txt"]), SECRET);
        let touched = race.then(|| touch_at_second_pass(&devs[0].fs, p(&["a.txt"]), SECRET));
        {
            let mut s = devs[0].server.state();
            s.missing_asked.clear();
            s.claim_all_present = claim_all_present;
        }
        let _ = round(&mut devs[0], &clock, &settings);
        devs[0].fs.set_call_hook(None);
        if let Some(t) = &touched {
            assert!(t.load(std::sync::atomic::Ordering::SeqCst) || !race);
        }
        let leaked = old_id(&devs[0], SECRET);
        let asked = devs[0].server.state().missing_asked.clone();
        assert!(!asked.is_empty() || claim_all_present || race, "{what}");
        assert!(!asked.contains(&leaked), "changed file, {what}");
        if !claim_all_present {
            // The change still goes up, under generation 2.
            for _ in 0..3 {
                round(&mut devs[0], &clock, &settings).unwrap();
            }
            round(&mut devs[1], &clock, &settings).unwrap();
            assert_eq!(
                devs[1].fs.read_all(&p(&["a.txt"])).as_deref(),
                Some(SECRET),
                "{what}"
            );
            assert!(!devs[0].server.state().missing_asked.contains(&leaked));
        }

        // A join: B has not synced yet and holds its own file at the path of A's.
        let (mut devs, clock, settings) = world();
        devs[0].fs.user_write(&p(&["a.txt"]), b"before the removal");
        round(&mut devs[0], &clock, &settings).unwrap();
        let target = devs[2].id;
        {
            let (mut jx, folder, fs) = job(&mut devs[0], &clock, &settings);
            remove_devices(&mut jx, &mut [(folder, fs)], &[target]).unwrap();
        }
        devs[1].fs.user_write(&p(&["a.txt"]), SECRET);
        let touched = race.then(|| touch_at_second_pass(&devs[1].fs, p(&["a.txt"]), SECRET));
        {
            let mut s = devs[1].server.state();
            s.missing_asked.clear();
            s.claim_all_present = claim_all_present;
        }
        let _ = round(&mut devs[1], &clock, &settings);
        devs[1].fs.set_call_hook(None);
        if let Some(t) = &touched {
            assert!(t.load(std::sync::atomic::Ordering::SeqCst) || !race);
        }
        let leaked = old_id(&devs[1], SECRET);
        assert!(
            !devs[1].server.state().missing_asked.contains(&leaked),
            "join, {what}"
        );

        // An edit while offline: B does not know of the rotation yet and hashes under
        // generation 1, the newest it knows; once online it learns generation 2 and uploads.
        let (mut devs, clock, settings) = world();
        devs[0].fs.user_write(&p(&["a.txt"]), b"before the removal");
        for d in devs.iter_mut() {
            round(d, &clock, &settings).unwrap();
        }
        let target = devs[2].id;
        {
            let (mut jx, folder, fs) = job(&mut devs[0], &clock, &settings);
            remove_devices(&mut jx, &mut [(folder, fs)], &[target]).unwrap();
        }
        devs[1].fs.user_write(&p(&["a.txt"]), SECRET);
        devs[1].server.state().online = false;
        let _ = offline_round(&mut devs[1], &clock, &settings);
        assert_eq!(devs[1].account.newest_generation(&FOLDER).unwrap().0, 1);
        {
            let mut s = devs[1].server.state();
            s.online = true;
            s.missing_asked.clear();
            s.claim_all_present = claim_all_present;
        }
        for _ in 0..3 {
            let _ = round(&mut devs[1], &clock, &settings);
        }
        let leaked = old_id(&devs[1], SECRET);
        assert!(
            !devs[1].server.state().missing_asked.contains(&leaked),
            "offline edit, {what}"
        );
        if !claim_all_present {
            round(&mut devs[0], &clock, &settings).unwrap();
            assert_eq!(
                devs[0].fs.read_all(&p(&["a.txt"])).as_deref(),
                Some(SECRET),
                "{what}"
            );
        }
    }
}

/// A round without the refresh of the account first, as a device without a connection runs
/// it: the scan hashes under the newest generation this device knows.
fn offline_round(
    d: &mut Dev,
    clock: &ManualClock,
    settings: &FolderSettings,
) -> Result<RoundReport, SyncError> {
    let mut cx = Ctx {
        account: &mut d.account,
        server: &mut d.server,
        keychain: &mut d.keys,
        fs: &d.fs,
        store: &mut d.store,
        clock,
        entropy: &mut d.rng,
        settings,
    };
    d.folder.request_full_scan();
    d.folder.round(&mut cx)
}

/// The local check against the previous version keeps what generation 2 hashing would cost: a
/// file whose content did not change after a rotation (only its modification time moved) is
/// no new version, and nothing goes up for it.
#[test]
fn an_unchanged_content_after_a_rotation_is_not_uploaded_again() {
    let (mut devs, clock, settings) = world();
    devs[0].fs.user_write(&p(&["a.txt"]), b"the same bytes");
    for d in devs.iter_mut() {
        round(d, &clock, &settings).unwrap();
    }
    let target = devs[2].id;
    {
        let (mut jx, folder, fs) = job(&mut devs[0], &clock, &settings);
        remove_devices(&mut jx, &mut [(folder, fs)], &[target]).unwrap();
    }
    round(&mut devs[0], &clock, &settings).unwrap();
    devs[0].fs.user_write(&p(&["a.txt"]), b"the same bytes");
    round(&mut devs[0], &clock, &settings).unwrap();
    // Only the new modification time goes up, in a new manifest; the chunk stays the one of
    // generation 1 the server holds, and is neither asked about nor sent under generation 2.
    let new_id = devs[0]
        .account
        .folder_reader(&FOLDER)
        .unwrap()
        .keys(hangar_drive_protocol::ids::Generation(2))
        .unwrap()
        .object_id(
            hangar_drive_protocol::object::ObjectType::Chunk,
            b"the same bytes",
        )
        .unwrap();
    assert!(!devs[0].server.state().put_log.contains(&new_id));
    assert!(!devs[0].server.state().missing_asked.contains(&new_id));
    round(&mut devs[1], &clock, &settings).unwrap();
    assert_eq!(
        devs[1].fs.read_all(&p(&["a.txt"])).as_deref(),
        Some(&b"the same bytes"[..])
    );
}

/// A [`Ctx`] for `d` after a refresh of its account, for the history commands.
fn with_ctx<T>(
    d: &mut Dev,
    clock: &ManualClock,
    settings: &FolderSettings,
    run: impl FnOnce(&mut FolderSync, &mut Ctx<'_>) -> Result<T, SyncError>,
) -> Result<T, SyncError> {
    d.account
        .refresh(&mut d.server, &mut d.keys, &mut d.store)?;
    let mut cx = Ctx {
        account: &mut d.account,
        server: &mut d.server,
        keychain: &mut d.keys,
        fs: &d.fs,
        store: &mut d.store,
        clock,
        entropy: &mut d.rng,
        settings,
    };
    run(&mut d.folder, &mut cx)
}

/// A world where A wrote `a.txt` (with other files around it), deleted it again, and then
/// removed C, which rotated the folder to generation 2. Returns the commit that still held
/// `a.txt`, its item, and the commit before `a.txt` came.
fn deleted_before_a_rotation() -> (
    Vec<Dev>,
    ManualClock,
    FolderSettings,
    hangar_drive_protocol::ids::CommitId,
    hangar_drive_protocol::ids::ItemId,
    hangar_drive_protocol::ids::CommitId,
) {
    let (mut devs, clock, settings) = world();
    for n in 0..20 {
        devs[0].fs.user_write(&p(&[&format!("keep{n}.txt")]), b"k");
    }
    round(&mut devs[0], &clock, &settings).unwrap();
    let before = devs[0].folder.meta().timeline.last().unwrap().commit;
    devs[0].fs.user_write(&p(&["a.txt"]), b"old version bytes");
    for d in devs.iter_mut() {
        round(d, &clock, &settings).unwrap();
    }
    let item = devs[0]
        .folder
        .remote()
        .lookup_exact(&p(&["a.txt"]))
        .unwrap();
    let commit = devs[0].folder.meta().timeline.last().unwrap().commit;
    devs[0].fs.user_delete(&p(&["a.txt"]));
    for _ in 0..5 {
        clock.advance(120_000);
        round(&mut devs[0], &clock, &settings).unwrap();
    }
    assert!(devs[0]
        .folder
        .remote()
        .lookup_exact(&p(&["a.txt"]))
        .is_none());
    let target = devs[2].id;
    {
        let (mut jx, folder, fs) = job(&mut devs[0], &clock, &settings);
        remove_devices(&mut jx, &mut [(folder, fs)], &[target]).unwrap();
    }
    round(&mut devs[0], &clock, &settings).unwrap();
    (devs, clock, settings, commit, item, before)
}

/// Follow-up review of the fix above, MEDIUM: the device that hashed a content itself must
/// still restore an old version of it after a rotation. Its chunk list names generation 1 and
/// the content is in neither the remote nor the synced tree any more, but a commit named it, so
/// the server holds its chunks and asking about them tells it nothing new. Restoring the item,
/// a list of items, the whole folder, and undoing an action that removed it all work on the
/// device that hashed it and on another one.
#[test]
fn an_old_version_hashed_here_comes_back_after_a_rotation() {
    let (mut devs, clock, settings, commit, item, _) = deleted_before_a_rotation();
    let here = with_ctx(&mut devs[0], &clock, &settings, |f, cx| {
        f.restore_item(cx, &commit, &item)
    });
    let there = with_ctx(&mut devs[1], &clock, &settings, |f, cx| {
        f.restore_item(cx, &commit, &item)
    });
    assert!(here.is_ok() && there.is_ok(), "{here:?} {there:?}");

    let (mut devs, clock, settings, commit, item, _) = deleted_before_a_rotation();
    let back = with_ctx(&mut devs[0], &clock, &settings, |f, cx| {
        f.restore_items(cx, &commit, &[item])
    });
    assert_eq!(back.unwrap(), 1);
    round(&mut devs[1], &clock, &settings).unwrap();
    assert_eq!(
        devs[1].fs.read_all(&p(&["a.txt"])).as_deref(),
        Some(&b"old version bytes"[..])
    );

    let (mut devs, clock, settings, commit, _, _) = deleted_before_a_rotation();
    with_ctx(&mut devs[0], &clock, &settings, |f, cx| {
        f.restore_folder(cx, &commit)
    })
    .unwrap();
    round(&mut devs[0], &clock, &settings).unwrap();
    assert_eq!(
        devs[0].fs.read_all(&p(&["a.txt"])).as_deref(),
        Some(&b"old version bytes"[..])
    );

    // Undo of an action that removed it: the folder goes back to before `a.txt`, then the
    // undo brings it back.
    let (mut devs, clock, settings, commit, _, before) = deleted_before_a_rotation();
    with_ctx(&mut devs[0], &clock, &settings, |f, cx| {
        f.restore_folder(cx, &commit)
    })
    .unwrap();
    round(&mut devs[0], &clock, &settings).unwrap();
    with_ctx(&mut devs[0], &clock, &settings, |f, cx| {
        f.restore_folder(cx, &before)
    })
    .unwrap();
    let undo = devs[0].folder.take_last_action().expect("an undo");
    round(&mut devs[0], &clock, &settings).unwrap();
    assert!(devs[0].fs.read_all(&p(&["a.txt"])).is_none());
    with_ctx(&mut devs[0], &clock, &settings, |f, cx| f.revert(cx, &undo)).unwrap();
    round(&mut devs[0], &clock, &settings).unwrap();
    assert_eq!(
        devs[0].fs.read_all(&p(&["a.txt"])).as_deref(),
        Some(&b"old version bytes"[..])
    );
}

/// An index from before the note that a commit named a content: the contents committed then
/// carry no note. Restoring an old version after a rotation still works, since reading the old
/// commit notes its contents first; so does undoing an action whose state was taken before.
#[test]
fn an_old_version_comes_back_with_an_index_from_before_the_note() {
    let (mut devs, clock, settings, commit, item, _) = deleted_before_a_rotation();
    devs[0].store.forget_committed();
    let back = with_ctx(&mut devs[0], &clock, &settings, |f, cx| {
        f.restore_item(cx, &commit, &item)
    });
    assert!(back.is_ok(), "{back:?}");
    round(&mut devs[0], &clock, &settings).unwrap();
    assert_eq!(
        devs[0].fs.read_all(&p(&["a.txt"])).as_deref(),
        Some(&b"old version bytes"[..])
    );

    let (mut devs, clock, settings, commit, _, before) = deleted_before_a_rotation();
    with_ctx(&mut devs[0], &clock, &settings, |f, cx| {
        f.restore_folder(cx, &commit)
    })
    .unwrap();
    round(&mut devs[0], &clock, &settings).unwrap();
    with_ctx(&mut devs[0], &clock, &settings, |f, cx| {
        f.restore_folder(cx, &before)
    })
    .unwrap();
    let undo = devs[0].folder.take_last_action().expect("an undo");
    round(&mut devs[0], &clock, &settings).unwrap();
    devs[0].store.forget_committed();
    let undone = with_ctx(&mut devs[0], &clock, &settings, |f, cx| f.revert(cx, &undo));
    assert!(undone.is_ok(), "{undone:?}");
    round(&mut devs[0], &clock, &settings).unwrap();
    assert_eq!(
        devs[0].fs.read_all(&p(&["a.txt"])).as_deref(),
        Some(&b"old version bytes"[..])
    );
}
