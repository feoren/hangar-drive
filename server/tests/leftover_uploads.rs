//! Early release of uploads no commit named (ADR 0001, amendment 2026-12-25 "leftover uploads go
//! early"): it frees the device's share at once, touches only its own uploads, and never takes an
//! object the server confirmed to some device since.

mod common;

use std::sync::Arc;

use common::*;
use hangar_drive_protocol::api::*;
use hangar_drive_protocol::ids::*;
use hangar_drive_protocol::object::ObjectType;
use hangar_drive_server::app::{Hook, Hooks};
use hangar_drive_server::config::Limits;
use hangar_drive_server::service::retention::IDLE_MS;
use tokio::sync::Semaphore;

fn chunk() -> Obj {
    Obj::new(ObjectType::Chunk, 4000)
}

fn limits() -> Limits {
    let mut limits = Limits::for_quota(1 << 30);
    limits.min_commits = 1;
    limits
}

async fn with_limits(name: &str, limits: Limits) -> TestServer {
    TestServer::with(
        name,
        Options {
            limits,
            ..Options::default()
        },
    )
    .await
}

async fn release(client: &Client, folder: &FolderId, round: Option<u64>) -> ReleaseUploadsResponse {
    let reply = client
        .post(
            &release_uploads_path(folder),
            &ReleaseUploadsRequest { round },
        )
        .await;
    assert_eq!(
        reply.status,
        200,
        "{}",
        String::from_utf8_lossy(&reply.body)
    );
    reply.json()
}

/// Both steps, as a device in sync sends them; how many objects went.
async fn release_all(client: &Client, folder: &FolderId) -> u64 {
    let open = release(client, folder, None).await;
    release(client, folder, Some(open.round)).await.objects
}

async fn missing(client: &Client, folder: &FolderId, objects: &[&Obj]) -> Vec<ObjectId> {
    let ids = objects.iter().map(|o| o.id).collect();
    let reply = client
        .post(
            &missing_objects_path(folder),
            &MissingObjectsRequest { ids },
        )
        .await;
    assert_eq!(reply.status, 200);
    reply.json::<MissingObjectsResponse>().missing
}

async fn held(server: &TestServer, obj: &Obj) -> bool {
    let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM objects WHERE object_id = ?")
        .bind(obj.id.as_bytes().as_slice())
        .fetch_one(&server.app.db)
        .await
        .unwrap();
    rows == 1
}

/// Bytes waiting for a commit: the account's counter and the sum of its devices'.
async fn pending(server: &TestServer) -> (i64, i64) {
    sqlx::query_as(
        "SELECT (SELECT SUM(pending_data_bytes) FROM accounts), \
                (SELECT COALESCE(SUM(data_bytes), 0) FROM device_pending)",
    )
    .fetch_one(&server.app.db)
    .await
    .unwrap()
}

/// Account with the devices `a` and `b`, both signed in.
async fn two_devices(server: &TestServer) -> (Account, Device, Client, Device, Client) {
    let a = Device::new();
    let mut account = Account::create(server, &a, &[]).await;
    let ca = account.sign_in(server, &a).await;
    let b = Device::new();
    assert_eq!(account.add(&ca, &a, &b).await.status, 200);
    let cb = account.sign_in(server, &b).await;
    (account, a, ca, b, cb)
}

#[tokio::test]
async fn a_release_frees_the_share_and_the_files_and_leaves_committed_objects() {
    let mut quota = Limits::for_quota(3 * 4142);
    quota.device_budget = 1 << 40;
    quota.account_budget = 1 << 40;
    let mut server = with_limits("leftover-share", quota).await;
    let mut a = Device::new();
    let account = Account::create(&server, &a, &[]).await;
    let ca = account.sign_in(&server, &a).await;
    let mut folder = Folder::new();
    let (kept, x, y) = (chunk(), chunk(), chunk());
    for o in [&kept, &x, &y] {
        assert_eq!(upload(&ca, &folder.id, o).await.status, 201);
    }
    let reply = folder.commit(&ca, &account, &mut a, &[&kept], &[]).await;
    assert_eq!(reply.status, 200);
    let next = chunk();
    assert_eq!(
        upload(&ca, &folder.id, &next).await.code(),
        ErrorCode::QuotaExceeded
    );

    let open = release(&ca, &folder.id, None).await;
    assert_eq!((open.objects, open.bytes), (2, 2 * 4142));
    assert!(held(&server, &x).await, "the first step deletes nothing");
    let done = release(&ca, &folder.id, Some(open.round)).await;
    assert_eq!((done.objects, done.bytes), (2, 2 * 4142));
    assert_eq!(pending(&server).await, (0, 0));
    assert!(held(&server, &kept).await && !held(&server, &x).await);
    let reply = ca.get(&object_path(&folder.id, &kept.id)).await;
    assert_eq!((reply.status, reply.body), (200, kept.blob.clone()));
    assert_eq!(
        ca.get(&object_path(&folder.id, &x.id)).await.code(),
        ErrorCode::NotFound
    );
    // The files follow in the background.
    let mut files = usize::MAX;
    for _ in 0..200 {
        files = object_files(&server);
        if files == 1 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(files, 1);
    // The room is there at once, and a released object can come back.
    for o in [&next, &x] {
        assert_eq!(upload(&ca, &folder.id, o).await.status, 201);
    }
    // Nothing left to release: no second step is needed, and it would do nothing.
    let reply = folder
        .commit(&ca, &account, &mut a, &[&next, &x], &[])
        .await;
    assert_eq!(reply.status, 200);
    assert_eq!(release(&ca, &folder.id, None).await.objects, 0);
    server.stop().await.unwrap();
}

fn object_files(server: &TestServer) -> usize {
    let mut count = 0;
    server.app.store.walk(&mut |_, _| count += 1).unwrap();
    count
}

#[tokio::test]
async fn a_release_touches_only_the_own_uploads_of_this_folder() {
    let mut server = with_limits("leftover-own", limits()).await;
    let (account, _a, ca, _b, cb) = two_devices(&server).await;
    let (folder, other) = (Folder::new().id, Folder::new().id);
    let (mine, elsewhere, theirs) = (chunk(), chunk(), chunk());
    assert_eq!(upload(&ca, &folder, &mine).await.status, 201);
    assert_eq!(upload(&ca, &other, &elsewhere).await.status, 201);
    assert_eq!(upload(&cb, &folder, &theirs).await.status, 201);

    // Another account that names the same folder ID, and even the right round, reaches nothing.
    let s = Device::new();
    let stranger = Account::create(&server, &s, &[]).await;
    let cs = stranger.sign_in(&server, &s).await;
    let open = release(&ca, &folder, None).await;
    assert_eq!(
        release(&cs, &folder, None).await,
        ReleaseUploadsResponse::default()
    );
    for client in [&cs, &cb] {
        assert_eq!(release(client, &folder, Some(open.round)).await.objects, 0);
    }
    assert!(held(&server, &mine).await && held(&server, &theirs).await);

    assert_eq!(release(&ca, &folder, Some(open.round)).await.objects, 1);
    assert!(!held(&server, &mine).await);
    assert!(held(&server, &elsewhere).await, "another folder");
    assert!(held(&server, &theirs).await, "another device");
    assert_eq!(pending(&server).await, (2 * 4142, 2 * 4142));

    // Without a session nothing is served.
    let anonymous = Client::new(server.addr);
    let reply = anonymous
        .post(
            &release_uploads_path(&folder),
            &ReleaseUploadsRequest::default(),
        )
        .await;
    assert_eq!(reply.status, 401);
    let _ = account;
    server.stop().await.unwrap();
}

/// A repeated, delayed or guessed second step never takes what the device was told since.
#[tokio::test]
async fn a_late_second_step_leaves_what_the_device_uploaded_or_asked_about_since() {
    let mut server = with_limits("leftover-late", limits()).await;
    let mut a = Device::new();
    let account = Account::create(&server, &a, &[]).await;
    let ca = account.sign_in(&server, &a).await;
    let mut folder = Folder::new();
    let (asked, resent, gone) = (chunk(), chunk(), chunk());
    for o in [&asked, &resent, &gone] {
        assert_eq!(upload(&ca, &folder.id, o).await.status, 201);
    }
    let first = release(&ca, &folder.id, None).await.round;
    // New work starts before the second step arrives: one part is asked about, one sent again,
    // one is new.
    assert!(missing(&ca, &folder.id, &[&asked]).await.is_empty());
    let reply = upload(&ca, &folder.id, &resent).await;
    assert_eq!(reply.status, 200);
    assert!(!reply.json::<UploadResponse>().stored);
    let new = chunk();
    assert_eq!(upload(&ca, &folder.id, &new).await.status, 201);
    assert_eq!(release(&ca, &folder.id, Some(first)).await.objects, 1);
    assert!(!held(&server, &gone).await);
    // Its answer was lost and it comes again: nothing more goes.
    assert_eq!(release(&ca, &folder.id, Some(first)).await.objects, 0);
    // Rounds that are not the current one do nothing, neither older nor invented ones.
    let second = release(&ca, &folder.id, None).await.round;
    assert!(second > first);
    for round in [0, first, second + 1, u64::MAX] {
        assert_eq!(release(&ca, &folder.id, Some(round)).await.objects, 0);
    }
    let reply = folder
        .commit(&ca, &account, &mut a, &[&asked, &resent, &new], &[])
        .await;
    assert_eq!(reply.status, 200);
    server.stop().await.unwrap();
}

#[tokio::test]
async fn a_part_another_device_was_told_about_stays_for_its_commit() {
    let mut server = with_limits("leftover-shared", limits()).await;
    let (account, _a, ca, mut b, cb) = two_devices(&server).await;
    let mut folder = Folder::new();
    let (asked, resent, alone) = (chunk(), chunk(), chunk());
    for o in [&asked, &resent, &alone] {
        assert_eq!(upload(&ca, &folder.id, o).await.status, 201);
    }
    // Equal content has an equal ID: b skips these uploads, since the server holds them.
    assert!(missing(&cb, &folder.id, &[&asked]).await.is_empty());
    assert_eq!(upload(&cb, &folder.id, &resent).await.status, 200);
    assert_eq!(release_all(&ca, &folder.id).await, 1);
    assert!(!held(&server, &alone).await);
    // Asking again as the uploader does not make a shared part releasable.
    assert!(missing(&ca, &folder.id, &[&asked]).await.is_empty());
    assert_eq!(release_all(&ca, &folder.id).await, 0);
    let reply = folder
        .commit(&cb, &account, &mut b, &[&asked, &resent], &[])
        .await;
    assert_eq!(reply.status, 200);
    server.stop().await.unwrap();
}

/// Asking for objects and releasing them at the same time, over and over: whatever the asking
/// device was told is held can be committed afterwards.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_answer_and_a_release_at_the_same_time_never_contradict_each_other() {
    let mut server = with_limits("leftover-race", limits()).await;
    let (account, _a, ca, mut b, cb) = two_devices(&server).await;
    let mut folder = Folder::new();
    for turn in 0..25 {
        let objects: Vec<Obj> = (0..6).map(|_| chunk()).collect();
        let all: Vec<&Obj> = objects.iter().collect();
        for o in &objects {
            assert_eq!(upload(&ca, &folder.id, o).await.status, 201);
        }
        let round = release(&ca, &folder.id, None).await.round;
        let (_, gone, sent) = tokio::join!(
            release(&ca, &folder.id, Some(round)),
            missing(&cb, &folder.id, &all[..3]),
            async {
                let mut stored = Vec::new();
                for o in &objects[3..] {
                    let reply = upload(&cb, &folder.id, o).await;
                    stored.push(reply.json::<UploadResponse>().stored);
                }
                stored
            }
        );
        assert_eq!(sent.len(), 3);
        for o in objects[..3].iter().filter(|o| gone.contains(&o.id)) {
            assert_eq!(upload(&cb, &folder.id, o).await.status, 201, "turn {turn}");
        }
        let reply = folder.commit(&cb, &account, &mut b, &all, &[]).await;
        assert_eq!(reply.status, 200, "turn {turn}");
        for o in &objects {
            let reply = cb.get(&object_path(&folder.id, &o.id)).await;
            assert_eq!((reply.status, &reply.body), (200, &o.blob), "turn {turn}");
        }
    }
    server.stop().await.unwrap();
}

/// A commit and the release of the parts it names: either the commit lands and keeps them, or it
/// is told what is missing and nothing of it happened.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_release_beside_a_commit_leaves_it_whole_or_refused() {
    let mut server = with_limits("leftover-commit", limits()).await;
    let mut a = Device::new();
    let account = Account::create(&server, &a, &[]).await;
    let ca = account.sign_in(&server, &a).await;
    for turn in 0..25 {
        // The commit limit per minute is not what this is about.
        server.clock.advance_ms(60_000);
        let mut folder = Folder::new();
        let objects: Vec<Obj> = (0..4).map(|_| chunk()).collect();
        let all: Vec<&Obj> = objects.iter().collect();
        for o in &objects {
            assert_eq!(upload(&ca, &folder.id, o).await.status, 201);
        }
        let round = release(&ca, &folder.id, None).await.round;
        let id = folder.id;
        let (done, reply) = tokio::join!(
            release(&ca, &id, Some(round)),
            folder.commit(&ca, &account, &mut a, &all, &[])
        );
        if reply.status == 200 {
            assert_eq!(done.objects, 0, "turn {turn}");
            for o in &objects {
                let reply = ca.get(&object_path(&id, &o.id)).await;
                assert_eq!((reply.status, &reply.body), (200, &o.blob), "turn {turn}");
            }
        } else {
            assert_eq!(reply.code(), ErrorCode::MissingObjects, "turn {turn}");
            assert_eq!(done.objects, 4, "turn {turn}");
            // The device sends them again and commits.
            for o in &objects {
                assert_eq!(upload(&ca, &id, o).await.status, 201);
            }
            let reply = folder.commit(&ca, &account, &mut a, &all, &[]).await;
            assert_eq!(reply.status, 200, "turn {turn}");
        }
    }
    assert_eq!(pending(&server).await, (0, 0));
    server.stop().await.unwrap();
}

/// The worst moment: the commit found every object held, and the release comes before it takes the
/// write lock. It must not land on objects that are gone.
#[tokio::test]
async fn a_release_between_the_two_checks_of_a_commit_refuses_it_whole() {
    let (reached, go) = (Arc::new(Semaphore::new(0)), Arc::new(Semaphore::new(0)));
    let hook: Hook = {
        let (reached, go) = (reached.clone(), go.clone());
        Arc::new(move || {
            let (reached, go) = (reached.clone(), go.clone());
            Box::pin(async move {
                reached.add_permits(1);
                go.acquire().await.unwrap().forget();
            })
        })
    };
    let mut server = TestServer::with(
        "leftover-between",
        Options {
            limits: limits(),
            hooks: Hooks {
                commit_prepared: Some(hook),
                ..Hooks::default()
            },
            ..Options::default()
        },
    )
    .await;
    let mut a = Device::new();
    let account = Account::create(&server, &a, &[]).await;
    let ca = account.sign_in(&server, &a).await;
    let mut folder = Folder::new();
    let id = folder.id;
    let (x, y) = (chunk(), chunk());
    for o in [&x, &y] {
        assert_eq!(upload(&ca, &id, o).await.status, 201);
    }
    let added = [&x, &y];
    let (reply, released) =
        tokio::join!(folder.commit(&ca, &account, &mut a, &added, &[]), async {
            reached.acquire().await.unwrap().forget();
            let released = release_all(&ca, &id).await;
            go.add_permits(10);
            released
        });
    assert_eq!(released, 2);
    assert_eq!(
        (reply.status, reply.code()),
        (400, ErrorCode::MissingObjects)
    );
    for o in [&x, &y] {
        assert_eq!(upload(&ca, &id, o).await.status, 201);
    }
    let reply = folder.commit(&ca, &account, &mut a, &[&x, &y], &[]).await;
    assert_eq!(reply.status, 200);
    server.stop().await.unwrap();
}

#[tokio::test]
async fn uploads_from_before_the_update_and_of_old_apps_keep_the_old_rules() {
    let mut server = with_limits("leftover-old", limits()).await;
    let a = Device::new();
    let account = Account::create(&server, &a, &[]).await;
    let ca = account.sign_in(&server, &a).await;
    let folder = Folder::new().id;
    let (old, new) = (chunk(), chunk());
    assert_eq!(upload(&ca, &folder, &old).await.status, 201);
    // As the migration leaves a row that existed before it.
    sqlx::query("UPDATE objects SET shared = 1")
        .execute(&server.app.db)
        .await
        .unwrap();
    assert_eq!(upload(&ca, &folder, &new).await.status, 201);
    assert_eq!(release_all(&ca, &folder).await, 1);
    assert!(held(&server, &old).await);
    // An old app never calls: the collection takes its uploads as before.
    server.clock.advance_ms(IDLE_MS + 1);
    server.gc().await;
    assert!(!held(&server, &old).await);
    server.stop().await.unwrap();
}

/// A long upload in one folder lives on its device's progress, and the only recent uploads may be
/// the ones another folder releases: they must still count as progress.
#[tokio::test]
async fn a_release_in_one_folder_keeps_the_long_upload_in_another_alive() {
    const HOUR_MS: u64 = 3_600_000;
    let mut server = with_limits("leftover-progress", limits()).await;
    let (account, a, ca, _b, cb) = two_devices(&server).await;
    let (long, short) = (Folder::new().id, Folder::new().id);
    let (part, theirs) = (chunk(), chunk());
    assert_eq!(upload(&ca, &long, &part).await.status, 201);
    assert_eq!(upload(&cb, &long, &theirs).await.status, 201);
    server.clock.advance_ms(20 * HOUR_MS);
    let ca = account.sign_in(&server, &a).await;
    assert_eq!(upload(&ca, &short, &chunk()).await.status, 201);
    assert_eq!(release_all(&ca, &short).await, 1);
    server.clock.advance_ms(6 * HOUR_MS);
    server.gc().await;
    assert!(held(&server, &part).await, "its device was at work 6 h ago");
    assert!(!held(&server, &theirs).await, "that says nothing of others");
    server.clock.advance_ms(IDLE_MS);
    server.gc().await;
    assert!(!held(&server, &part).await, "the device paused");
    server.stop().await.unwrap();
}

/// A folder without a commit goes once it is a day old and empty. After a release it still holds
/// the only record of its device's progress, so it stays as long as that counts.
#[tokio::test]
async fn an_emptied_folder_stays_while_its_release_counts_as_progress() {
    const HOUR_MS: u64 = 3_600_000;
    let mut server = with_limits("leftover-emptied", limits()).await;
    let (account, a, ca, _b, _cb) = two_devices(&server).await;
    let (long, short) = (Folder::new().id, Folder::new().id);
    let part = chunk();
    assert_eq!(upload(&ca, &long, &part).await.status, 201);
    assert_eq!(upload(&ca, &short, &chunk()).await.status, 201);
    server.clock.advance_ms(20 * HOUR_MS);
    let ca = account.sign_in(&server, &a).await;
    assert_eq!(upload(&ca, &short, &chunk()).await.status, 201);
    assert_eq!(release_all(&ca, &short).await, 2);
    server.clock.advance_ms(6 * HOUR_MS);
    server.gc().await;
    assert!(held(&server, &part).await, "its device was at work 6 h ago");
    assert_eq!(folders(&server).await, 2);
    server.clock.advance_ms(IDLE_MS);
    server.gc().await;
    assert!(!held(&server, &part).await, "the device paused");
    server.gc().await;
    assert_eq!(folders(&server).await, 0, "both are empty and old");
    server.stop().await.unwrap();
}

async fn folders(server: &TestServer) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM folders")
        .fetch_one(&server.app.db)
        .await
        .unwrap()
}

/// What the released uploads leave on record is the past: after a clock that ran ahead for a while
/// it must not keep the device's uploads until that time comes.
#[tokio::test]
async fn a_release_from_a_clock_that_ran_ahead_is_no_progress() {
    const DAY_MS: i64 = 24 * 3_600_000;
    let mut server = with_limits("leftover-clock", limits()).await;
    let (_account, _a, ca, _b, cb) = two_devices(&server).await;
    let (long, short) = (Folder::new().id, Folder::new().id);
    let part = chunk();
    assert_eq!(upload(&ca, &long, &part).await.status, 201);
    assert_eq!(upload(&ca, &short, &chunk()).await.status, 201);
    // Without it the folder is empty and goes with its record.
    assert_eq!(upload(&cb, &short, &chunk()).await.status, 201);
    assert_eq!(release_all(&ca, &short).await, 1);
    sqlx::query("UPDATE upload_rounds SET active_ms = active_ms + ?")
        .bind(30 * DAY_MS)
        .execute(&server.app.db)
        .await
        .unwrap();
    server.clock.advance_ms(IDLE_MS + 1);
    server.gc().await;
    assert!(!held(&server, &part).await, "the device paused");
    server.stop().await.unwrap();
}

/// Such a time does not outlast the true ones that follow it either.
#[tokio::test]
async fn progress_counts_again_after_a_clock_that_ran_ahead() {
    const HOUR_MS: u64 = 3_600_000;
    let mut server = with_limits("leftover-clock-after", limits()).await;
    let (account, a, ca, _b, _cb) = two_devices(&server).await;
    let (long, short) = (Folder::new().id, Folder::new().id);
    let part = chunk();
    assert_eq!(upload(&ca, &long, &part).await.status, 201);
    assert_eq!(upload(&ca, &short, &chunk()).await.status, 201);
    assert_eq!(release_all(&ca, &short).await, 1);
    sqlx::query("UPDATE upload_rounds SET active_ms = active_ms + ?")
        .bind(30 * 24 * 3_600_000i64)
        .execute(&server.app.db)
        .await
        .unwrap();
    server.clock.advance_ms(20 * HOUR_MS);
    let ca = account.sign_in(&server, &a).await;
    assert_eq!(upload(&ca, &short, &chunk()).await.status, 201);
    assert_eq!(release_all(&ca, &short).await, 1);
    server.clock.advance_ms(6 * HOUR_MS);
    server.gc().await;
    assert!(held(&server, &part).await, "its device was at work 6 h ago");
    server.stop().await.unwrap();
}

/// A clock set back by minutes puts the record a little ahead; it still counts.
#[tokio::test]
async fn progress_counts_after_a_clock_was_set_back_a_little() {
    const MINUTE_MS: u64 = 60_000;
    let mut server = with_limits("leftover-clock-back", limits()).await;
    let (account, a, ca, _b, _cb) = two_devices(&server).await;
    let (long, short) = (Folder::new().id, Folder::new().id);
    let part = chunk();
    assert_eq!(upload(&ca, &long, &part).await.status, 201);
    // Long enough that the part itself is no sign of progress any more.
    server.clock.advance_ms(IDLE_MS + 60 * MINUTE_MS);
    let ca = account.sign_in(&server, &a).await;
    assert_eq!(upload(&ca, &short, &chunk()).await.status, 201);
    assert_eq!(release_all(&ca, &short).await, 1);
    server.clock.set_ms(server.clock.now() - 30 * MINUTE_MS);
    server.gc().await;
    assert!(held(&server, &part).await, "its device was just at work");
    server.stop().await.unwrap();
}

/// A long list is claimed in parts. What is released or arrives between two of them is not
/// answered as held: nothing keeps it for the device that asked.
#[tokio::test]
async fn a_release_between_two_parts_of_an_answer_is_reported() {
    let (reached, go) = (Arc::new(Semaphore::new(0)), Arc::new(Semaphore::new(0)));
    let hook: Hook = {
        let (reached, go) = (reached.clone(), go.clone());
        Arc::new(move || {
            let (reached, go) = (reached.clone(), go.clone());
            Box::pin(async move {
                reached.add_permits(1);
                go.acquire().await.unwrap().forget();
            })
        })
    };
    let mut server = TestServer::with(
        "leftover-parts",
        Options {
            limits: limits(),
            hooks: Hooks {
                claimed_part: Some(hook),
                ..Hooks::default()
            },
            ..Options::default()
        },
    )
    .await;
    let (_account, _a, ca, _b, cb) = two_devices(&server).await;
    let folder = Folder::new().id;
    let objects: Vec<Obj> = (0..300).map(|_| chunk()).collect();
    for o in &objects {
        assert_eq!(upload(&ca, &folder, o).await.status, 201);
    }
    let round = release(&ca, &folder, None).await.round;
    let late = chunk();
    let mut asked: Vec<&Obj> = vec![&late];
    asked.extend(&objects);
    let (missing, released) = tokio::join!(missing(&cb, &folder, &asked), async {
        reached.acquire().await.unwrap().forget();
        let released = release(&ca, &folder, Some(round)).await.objects;
        assert_eq!(upload(&ca, &folder, &late).await.status, 201);
        go.add_permits(10);
        released
    });
    assert_eq!(released, 300 - 256, "the first part is claimed");
    let mut expected = vec![late.id];
    expected.extend(objects[256..].iter().map(|o| o.id));
    assert_eq!(missing, expected);
    server.stop().await.unwrap();
}

#[tokio::test]
async fn an_unknown_or_retired_folder_has_nothing_to_release() {
    let mut server = with_limits("leftover-folders", limits()).await;
    let mut a = Device::new();
    let account = Account::create(&server, &a, &[]).await;
    let ca = account.sign_in(&server, &a).await;
    let nothing = ReleaseUploadsResponse::default();
    assert_eq!(release(&ca, &Folder::new().id, None).await, nothing);
    assert_eq!(release(&ca, &Folder::new().id, Some(1)).await.objects, 0);

    let mut folder = Folder::new();
    let (kept, part) = (chunk(), chunk());
    for o in [&kept, &part] {
        assert_eq!(upload(&ca, &folder.id, o).await.status, 201);
    }
    let reply = folder.commit(&ca, &account, &mut a, &[&kept], &[]).await;
    assert_eq!(reply.status, 200);
    let round = release(&ca, &folder.id, None).await.round;
    assert_eq!(ca.post(&retire_path(&folder.id), &()).await.status, 204);
    assert_eq!(release(&ca, &folder.id, None).await, nothing);
    assert_eq!(release(&ca, &folder.id, Some(round)).await.objects, 0);
    assert!(held(&server, &part).await);
    server.stop().await.unwrap();
}

#[tokio::test]
async fn a_removed_device_leaves_no_upload_rounds() {
    let mut server = with_limits("leftover-removed", limits()).await;
    let (mut account, a, ca, b, cb) = two_devices(&server).await;
    let folder = Folder::new().id;
    for client in [&ca, &cb] {
        assert_eq!(upload(client, &folder, &chunk()).await.status, 201);
        assert_eq!(release_all(client, &folder).await, 1);
    }
    assert_eq!(account.remove(&ca, &a, &[b.id]).await.status, 200);
    let left: Vec<Vec<u8>> = sqlx::query_scalar("SELECT device FROM upload_rounds")
        .fetch_all(&server.app.db)
        .await
        .unwrap();
    assert_eq!(left, [a.id.as_bytes().to_vec()]);
    server.stop().await.unwrap();
}
