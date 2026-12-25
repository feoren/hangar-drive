//! The storage report (`GET /account/usage`, ADR 0001, amendment 2026-12-03 "storage
//! overview"): live and retained bytes per folder and when retained bytes leave the retention
//! window, read only, for the session's own account, over a real socket with a manual clock.

mod common;

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use common::*;
use hangar_drive_protocol::api::*;
use hangar_drive_protocol::object::ObjectType;
use hangar_drive_server::app::{Hook, Hooks};
use hangar_drive_server::config::Limits;

/// A chunk of 4142 bytes on the wire.
fn chunk() -> Obj {
    Obj::new(ObjectType::Chunk, 4000)
}

fn dir() -> Obj {
    Obj::new(ObjectType::DirectoryNode, 64)
}

fn limits(min_commits: u32) -> Limits {
    let mut limits = Limits::for_quota(1_000_000);
    limits.min_commits = min_commits;
    limits.account_budget = 1 << 40;
    limits.device_budget = 1 << 40;
    limits
}

async fn report(client: &Client) -> AccountUsage {
    let reply = client.get(USAGE_PATH).await;
    assert_eq!(
        reply.status,
        200,
        "{}",
        String::from_utf8_lossy(&reply.body)
    );
    reply.json()
}

/// The end of the UTC day that holds `ms`.
fn day_end(ms: u64) -> u64 {
    ms.div_ceil(DAY_MS) * DAY_MS
}

#[tokio::test]
async fn a_replaced_file_is_retained_until_its_window_ends() {
    let mut server = TestServer::with(
        "usage-window",
        Options {
            limits: limits(1),
            ..Options::default()
        },
    )
    .await;
    let mut a = Device::new();
    let account = Account::create(&server, &a, &[]).await;
    let ca = account.sign_in(&server, &a).await;
    let mut folder = Folder::new();
    let (root, old) = (dir(), chunk());
    for o in [&root, &old] {
        assert_eq!(upload(&ca, &folder.id, o).await.status, 201);
    }
    let fresh = report(&ca).await;
    assert_eq!(
        (
            fresh.quota_bytes,
            fresh.live_bytes,
            fresh.retention_days,
            fresh.min_commits
        ),
        (1_000_000, 0, 30, 1)
    );
    assert!(
        fresh.folders.is_empty(),
        "uploads no commit declared are neither live nor retained: {fresh:?}"
    );
    let commit = folder
        .commit(&ca, &account, &mut a, &[&root, &old], &[])
        .await;
    assert_eq!(commit.status, 200);
    let first = report(&ca).await;
    let live = root.charge() + old.charge();
    assert_eq!(first.live_bytes, live);
    assert_eq!(
        first.folders,
        [FolderUsage {
            folder: folder.id,
            live_bytes: live,
            retained_bytes: 0,
            retired: false,
            frees: Vec::new(),
            kept_bytes: 0,
        }]
    );
    // A day later the file changes: the old chunk leaves the current tree.
    server.clock.advance_ms(DAY_MS + 1234);
    // Sessions last about an hour.
    let ca = account.sign_in(&server, &a).await;
    let replaced_at = server.clock.now();
    let new = chunk();
    assert_eq!(upload(&ca, &folder.id, &new).await.status, 201);
    let commit = folder.commit(&ca, &account, &mut a, &[&new], &[&old]).await;
    assert_eq!(commit.status, 200);
    let second = report(&ca).await;
    let usage = &second.folders[0];
    assert_eq!(usage.live_bytes, root.charge() + new.charge());
    assert_eq!(second.live_bytes, root.charge() + new.charge());
    assert_eq!(usage.retained_bytes, old.charge());
    assert_eq!(
        usage.frees,
        [FreeStep {
            by_ms: day_end(replaced_at + 30 * DAY_MS),
            bytes: old.charge(),
        }]
    );
    assert_eq!(usage.kept_bytes, 0);
    // Nothing goes early; after the window the collection removes it and the report agrees.
    server.clock.advance_ms(29 * DAY_MS);
    assert_eq!(server.gc().await.deleted_objects, 0);
    let ca = account.sign_in(&server, &a).await;
    assert_eq!(report(&ca).await.folders[0].retained_bytes, old.charge());
    server.clock.advance_ms(DAY_MS);
    assert_eq!(server.gc().await.deleted_objects, 1);
    let ca = account.sign_in(&server, &a).await;
    let after = report(&ca).await;
    assert_eq!(after.folders[0].retained_bytes, 0);
    assert!(after.folders[0].frees.is_empty());
    server.stop().await.unwrap();
}

#[tokio::test]
async fn the_newest_heads_keep_their_bytes_without_a_date() {
    let mut server = TestServer::with(
        "usage-min-count",
        Options {
            limits: limits(10),
            ..Options::default()
        },
    )
    .await;
    let mut a = Device::new();
    let account = Account::create(&server, &a, &[]).await;
    let ca = account.sign_in(&server, &a).await;
    let mut folder = Folder::new();
    let (root, old, new) = (dir(), chunk(), chunk());
    for o in [&root, &old, &new] {
        assert_eq!(upload(&ca, &folder.id, o).await.status, 201);
    }
    let first = folder
        .commit(&ca, &account, &mut a, &[&root, &old], &[])
        .await;
    assert_eq!(first.status, 200);
    let second = folder.commit(&ca, &account, &mut a, &[&new], &[&old]).await;
    assert_eq!(second.status, 200);
    let usage = report(&ca).await;
    assert_eq!(usage.folders[0].retained_bytes, old.charge());
    assert_eq!(usage.folders[0].kept_bytes, old.charge());
    assert!(usage.folders[0].frees.is_empty());
    // Past the window the minimum count still holds the first head, and the report says so.
    server.clock.advance_ms(31 * DAY_MS);
    assert_eq!(server.gc().await.deleted_objects, 0);
    let ca = account.sign_in(&server, &a).await;
    assert_eq!(report(&ca).await.folders[0].kept_bytes, old.charge());
    server.stop().await.unwrap();
}

#[tokio::test]
async fn a_retired_folder_is_retained_whole_until_its_window_ends() {
    let mut server = TestServer::with(
        "usage-retired",
        Options {
            limits: limits(1),
            ..Options::default()
        },
    )
    .await;
    let mut a = Device::new();
    let account = Account::create(&server, &a, &[]).await;
    let ca = account.sign_in(&server, &a).await;
    let mut folder = Folder::new();
    let (root, file) = (dir(), chunk());
    for o in [&root, &file] {
        assert_eq!(upload(&ca, &folder.id, o).await.status, 201);
    }
    let commit = folder
        .commit(&ca, &account, &mut a, &[&root, &file], &[])
        .await;
    assert_eq!(commit.status, 200);
    server.clock.advance_ms(3 * DAY_MS);
    let ca = account.sign_in(&server, &a).await;
    let retired_at = server.clock.now();
    assert_eq!(
        ca.post(&retire_path(&folder.id), &serde_json::json!({}))
            .await
            .status,
        204
    );
    let usage = report(&ca).await;
    assert_eq!(usage.live_bytes, 0);
    let size = root.charge() + file.charge();
    assert_eq!(
        usage.folders,
        [FolderUsage {
            folder: folder.id,
            live_bytes: 0,
            retained_bytes: size,
            retired: true,
            frees: vec![FreeStep {
                by_ms: day_end(retired_at + 30 * DAY_MS),
                bytes: size,
            }],
            kept_bytes: 0,
        }]
    );
    server.stop().await.unwrap();
}

#[tokio::test]
async fn a_pinned_tree_is_kept_without_a_date() {
    let mut limits = limits(1);
    limits.anomaly_min_objects = 2;
    limits.anomaly_percent = 50;
    let mut server = TestServer::with(
        "usage-pin",
        Options {
            limits,
            ..Options::default()
        },
    )
    .await;
    let mut a = Device::new();
    let account = Account::create(&server, &a, &[]).await;
    let ca = account.sign_in(&server, &a).await;
    let mut folder = Folder::new();
    let (x1, x2) = (chunk(), chunk());
    for o in [&x1, &x2] {
        assert_eq!(upload(&ca, &folder.id, o).await.status, 201);
    }
    assert_eq!(
        folder
            .commit(&ca, &account, &mut a, &[&x1, &x2], &[])
            .await
            .status,
        200
    );
    // A burst drops every file at once and pins the tree before it.
    assert_eq!(
        folder
            .commit(&ca, &account, &mut a, &[], &[&x1, &x2])
            .await
            .status,
        200
    );
    let usage = report(&ca).await;
    let pinned = &usage.folders[0];
    assert_eq!(pinned.retained_bytes, x1.charge() + x2.charge());
    assert_eq!(pinned.kept_bytes, x1.charge() + x2.charge());
    assert!(pinned.frees.is_empty());
    server.stop().await.unwrap();
}

#[tokio::test]
async fn the_report_shows_only_the_own_account_and_never_to_a_recovery_session() {
    let mut server = TestServer::with(
        "usage-scope",
        Options {
            limits: limits(1),
            ..Options::default()
        },
    )
    .await;
    let mut a = Device::new();
    let r = Device::with_recovery(true);
    let account = Account::create(&server, &a, &[&r]).await;
    let ca = account.sign_in(&server, &a).await;
    let mut folder = Folder::new();
    let root = dir();
    assert_eq!(upload(&ca, &folder.id, &root).await.status, 201);
    assert_eq!(
        folder
            .commit(&ca, &account, &mut a, &[&root], &[])
            .await
            .status,
        200
    );
    assert_eq!(report(&ca).await.folders.len(), 1);
    let b = Device::new();
    let other = Account::create(&server, &b, &[]).await;
    let cb = other.sign_in(&server, &b).await;
    let theirs = report(&cb).await;
    assert!(theirs.folders.is_empty(), "{theirs:?}");
    assert_eq!(theirs.live_bytes, 0);
    let cr = account.sign_in(&server, &r).await;
    assert_eq!(cr.get(USAGE_PATH).await.code(), ErrorCode::Forbidden);
    let anonymous = Client::new(server.addr);
    assert_eq!(anonymous.get(USAGE_PATH).await.status, 401);
    server.stop().await.unwrap();
}

#[tokio::test]
async fn an_account_makes_one_report_at_a_time() {
    // Security review M1: each report reads every retained object of the account, so a second
    // report of the same account is refused while the first runs; other accounts are served.
    let arrived = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Semaphore::new(0));
    let first = Arc::new(AtomicBool::new(true));
    let hook: Hook = {
        let (arrived, release, first) = (arrived.clone(), release.clone(), first.clone());
        Arc::new(move || {
            let (arrived, release) = (arrived.clone(), release.clone());
            // Only the first report is held; every later one passes.
            let hold = first.swap(false, Ordering::SeqCst);
            Box::pin(async move {
                if hold {
                    arrived.notify_one();
                    let _ = release.acquire().await;
                }
            })
        })
    };
    let mut server = TestServer::with(
        "usage-one-at-a-time",
        Options {
            limits: limits(1),
            hooks: Hooks {
                usage_report: Some(hook),
                ..Hooks::default()
            },
            ..Options::default()
        },
    )
    .await;
    let a = Device::new();
    let account = Account::create(&server, &a, &[]).await;
    let ca = account.sign_in(&server, &a).await;
    let pending = {
        let ca = ca.clone();
        tokio::spawn(async move { ca.get(USAGE_PATH).await })
    };
    tokio::time::timeout(Duration::from_secs(20), arrived.notified())
        .await
        .expect("the first report reached the gate");

    let second = ca.get(USAGE_PATH).await;
    assert_eq!(second.code(), ErrorCode::RateLimited);
    assert_eq!(second.header("retry-after").as_deref(), Some("2"));

    let b = Device::new();
    let other = Account::create(&server, &b, &[]).await;
    let cb = other.sign_in(&server, &b).await;
    report(&cb).await;

    release.add_permits(1);
    let reply = pending.await.unwrap();
    assert_eq!(reply.status, 200);
    // The slot is free again once the first report is done.
    report(&ca).await;
    server.stop().await.unwrap();
}

/// Notifies when dropped: tells the test when a held report went away.
struct OnDrop(Arc<tokio::sync::Notify>);

impl Drop for OnDrop {
    fn drop(&mut self) {
        self.0.notify_one();
    }
}

#[tokio::test]
async fn a_report_whose_client_went_away_keeps_its_slot_until_its_reads_end() {
    // Security re-check N1: SQLite finishes a statement under way and keeps its connection even
    // when the request is dropped, so the slots must stay taken until the reads end, or an
    // account that cuts its reports off takes connections from everyone.
    let arrived = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Semaphore::new(0));
    let dropped = Arc::new(tokio::sync::Notify::new());
    let first = Arc::new(AtomicBool::new(true));
    let hook: Hook = {
        let (arrived, release, dropped, first) = (
            arrived.clone(),
            release.clone(),
            dropped.clone(),
            first.clone(),
        );
        Arc::new(move || {
            let (arrived, release, dropped) = (arrived.clone(), release.clone(), dropped.clone());
            let hold = first.swap(false, Ordering::SeqCst);
            Box::pin(async move {
                if hold {
                    let _gone = OnDrop(dropped);
                    arrived.notify_one();
                    let _ = release.acquire().await;
                }
            })
        })
    };
    let mut server = TestServer::with(
        "usage-detached",
        Options {
            limits: limits(1),
            hooks: Hooks {
                usage_report: Some(hook),
                ..Hooks::default()
            },
            ..Options::default()
        },
    )
    .await;
    let a = Device::new();
    let account = Account::create(&server, &a, &[]).await;
    let ca = account.sign_in(&server, &a).await;
    let pending = {
        let ca = ca.clone();
        tokio::spawn(async move { ca.get(USAGE_PATH).await })
    };
    tokio::time::timeout(Duration::from_secs(20), arrived.notified())
        .await
        .expect("the first report reached the gate");

    // The client goes away. A report tied to the request would be dropped now.
    pending.abort();
    let _ = pending.await;
    let gone = tokio::time::timeout(Duration::from_secs(1), dropped.notified()).await;
    assert!(
        gone.is_err(),
        "the held report must not end with its client"
    );
    let second = ca.get(USAGE_PATH).await;
    assert_eq!(second.code(), ErrorCode::RateLimited);

    // Once its reads end, the account is served again.
    release.add_permits(1);
    let mut served = false;
    for _ in 0..8 {
        let reply = ca.get(USAGE_PATH).await;
        if reply.status == 200 {
            served = true;
            break;
        }
        assert_eq!(reply.code(), ErrorCode::RateLimited);
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(served, "the slot is free once the detached report is done");
    server.stop().await.unwrap();
}

#[tokio::test]
async fn the_server_makes_two_reports_at_once_and_a_third_waits_for_its_turn() {
    // Security review M1: besides one report per account, the whole server makes two at once. A
    // third waits for one of them and is refused once its wait is over, so a crowd of accounts
    // cannot take every pooled connection for reports.
    let arrived = Arc::new(tokio::sync::Semaphore::new(0));
    let release = Arc::new(tokio::sync::Semaphore::new(0));
    let reached = Arc::new(AtomicUsize::new(0));
    let hook: Hook = {
        let (arrived, release, reached) = (arrived.clone(), release.clone(), reached.clone());
        Arc::new(move || {
            let (arrived, release) = (arrived.clone(), release.clone());
            // Only the first two reports are held; every later one passes.
            let hold = reached.fetch_add(1, Ordering::SeqCst) < 2;
            Box::pin(async move {
                if hold {
                    arrived.add_permits(1);
                    let _ = release.acquire().await;
                }
            })
        })
    };
    let mut server = TestServer::with(
        "usage-server-wide",
        Options {
            limits: limits(1),
            hooks: Hooks {
                usage_report: Some(hook),
                ..Hooks::default()
            },
            ..Options::default()
        },
    )
    .await;
    let mut clients = Vec::new();
    for _ in 0..3 {
        let device = Device::new();
        let account = Account::create(&server, &device, &[]).await;
        clients.push(account.sign_in(&server, &device).await);
    }
    let held: Vec<_> = clients[..2]
        .iter()
        .map(|client| {
            let client = client.clone();
            tokio::spawn(async move { client.get(USAGE_PATH).await })
        })
        .collect();
    let both = tokio::time::timeout(Duration::from_secs(20), arrived.acquire_many(2))
        .await
        .expect("both reports reached the gate");
    both.unwrap().forget();

    // A third account waits for a free slot; with none it is refused after the wait, and its
    // `Retry-After` is the default of a refusal without a window that ends.
    let started = std::time::Instant::now();
    let third = clients[2].get(USAGE_PATH).await;
    assert_eq!(third.code(), ErrorCode::RateLimited);
    assert!(
        started.elapsed() >= Duration::from_secs(9),
        "refused after its wait, not at once: {:?}",
        started.elapsed()
    );
    assert_eq!(third.header("retry-after").as_deref(), Some("60"));
    assert_eq!(reached.load(Ordering::SeqCst), 2, "the third never read");

    // A report that waits is served once one of the two ends.
    let waiting = {
        let client = clients[2].clone();
        tokio::spawn(async move { client.get(USAGE_PATH).await })
    };
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!waiting.is_finished(), "the third waits while two run");
    release.add_permits(1);
    let reply = tokio::time::timeout(Duration::from_secs(20), waiting)
        .await
        .expect("served after a slot came free")
        .unwrap();
    assert_eq!(reply.status, 200);
    release.add_permits(1);
    for report in held {
        assert_eq!(report.await.unwrap().status, 200);
    }
    server.stop().await.unwrap();
}
