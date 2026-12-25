//! Upload rows committed together (ADR 0001, amendment 2026-12-02 "uploads committed
//! together"): no upload is answered before the commit of its batch, uploads waiting during a
//! commit share the next one, a row that fails or is refused takes nothing of the others with
//! it, a failed commit answers every upload with an error and keeps the files, and the quota,
//! the budgets and the upload rate hold inside a batch as they did for single commits.

mod common;

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::*;
use hangar_drive_protocol::api::*;
use hangar_drive_protocol::ids::*;
use hangar_drive_protocol::object::ObjectType;
use hangar_drive_server::app::{BatchHook, Hooks, ObjectLocks, RowFault, RowHook};
use hangar_drive_server::config::Limits;
use hangar_drive_server::service::folders::MAX_FOLDERS_PER_ACCOUNT;
use tokio::task::JoinHandle;

/// Stops every batch right before its commit until a permit lets it through, and records how
/// many rows each batch stores. The batch numbered `fail` (from 1) fails its commit.
#[derive(Clone)]
struct BatchGate {
    sizes: Arc<Mutex<Vec<usize>>>,
    release: Arc<tokio::sync::Semaphore>,
    fail: Option<usize>,
}

impl BatchGate {
    fn new(fail: Option<usize>) -> Self {
        Self {
            sizes: Arc::default(),
            release: Arc::new(tokio::sync::Semaphore::new(0)),
            fail,
        }
    }

    fn hook(&self) -> BatchHook {
        let gate = self.clone();
        Arc::new(move |stored| {
            let call = {
                let mut sizes = gate.sizes.lock().unwrap();
                sizes.push(stored);
                sizes.len()
            };
            let (release, fail) = (gate.release.clone(), gate.fail);
            Box::pin(async move {
                if let Ok(permit) = release.acquire().await {
                    permit.forget();
                }
                fail != Some(call)
            })
        })
    }

    fn pass(&self, batches: usize) {
        self.release.add_permits(batches);
    }

    fn sizes(&self) -> Vec<usize> {
        self.sizes.lock().unwrap().clone()
    }

    async fn wait_for_batches(&self, n: usize) {
        for _ in 0..500 {
            if self.sizes.lock().unwrap().len() >= n {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("{n} batches did not reach their commit");
    }
}

async fn gated(name: &str, gate: &BatchGate, row: Option<RowHook>, limits: Limits) -> TestServer {
    TestServer::with(
        name,
        Options {
            limits,
            hooks: Hooks {
                upload_batch: Some(gate.hook()),
                upload_row: row,
                ..Hooks::default()
            },
            ..Options::default()
        },
    )
    .await
}

fn limits() -> Limits {
    Options::default().limits
}

async fn signed_in(server: &TestServer) -> (Account, Client) {
    let a = Device::new();
    let account = Account::create(server, &a, &[]).await;
    let client = account.sign_in(server, &a).await;
    (account, client)
}

/// Chunks of `len` plaintext bytes in the given folders, each on a stripe lock of its own: an
/// upload whose stripe another upload holds waits for that one's whole batch, which a test that
/// holds a batch at its commit would wait for forever.
fn on_own_stripes(items: &[(FolderId, usize)]) -> Vec<(FolderId, Obj)> {
    let locks = ObjectLocks::default();
    let mut taken = HashSet::new();
    items
        .iter()
        .map(|&(folder, len)| loop {
            let obj = Obj::new(ObjectType::Chunk, len);
            let key = [folder.as_bytes().as_slice(), obj.id.as_bytes().as_slice()].concat();
            if taken.insert(locks.stripe_of(&key)) {
                break (folder, obj);
            }
        })
        .collect()
}

fn spawn_upload(client: &Client, folder: FolderId, obj: Obj) -> JoinHandle<Reply> {
    let client = client.clone();
    tokio::spawn(async move { upload(&client, &folder, &obj).await })
}

/// The object's file in the test server's data folder (layout of `store::FsStore`).
fn file_of(name: &str, account: &Account, folder: &FolderId, id: &ObjectId) -> PathBuf {
    let id = id.to_hex();
    data_dir_of(name)
        .join("objects")
        .join(account.id.to_hex())
        .join(folder.to_hex())
        .join(&id[0..2])
        .join(&id[2..4])
        .join(id)
}

async fn rows_of(server: &TestServer, id: &ObjectId) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM objects WHERE object_id = ?")
        .bind(id.as_bytes().as_slice())
        .fetch_one(&server.app.db)
        .await
        .unwrap()
}

async fn budget_charged(server: &TestServer) -> i64 {
    sqlx::query_scalar("SELECT COALESCE(SUM(bytes), 0) FROM budget_minutes")
        .fetch_one(&server.app.db)
        .await
        .unwrap()
}

async fn pending_data(server: &TestServer, account: &Account) -> i64 {
    sqlx::query_scalar("SELECT pending_data_bytes FROM accounts WHERE id = ?")
        .bind(account.id.as_bytes().as_slice())
        .fetch_one(&server.app.db)
        .await
        .unwrap()
}

/// Starts the first upload and holds its batch at the commit, then starts the others one after
/// the other, each once the one before queued, so the next batch holds them in this order.
async fn first_then_queued(
    server: &TestServer,
    gate: &BatchGate,
    client: &Client,
    uploads: Vec<(FolderId, Obj)>,
) -> (JoinHandle<Reply>, Vec<JoinHandle<Reply>>) {
    let clients = vec![client.clone(); uploads.len()];
    first_then_queued_from(server, gate, clients.iter().zip(uploads).collect()).await
}

/// [`first_then_queued`] with a client of its own for each upload.
async fn first_then_queued_from(
    server: &TestServer,
    gate: &BatchGate,
    mut uploads: Vec<(&Client, (FolderId, Obj))>,
) -> (JoinHandle<Reply>, Vec<JoinHandle<Reply>>) {
    let rest = uploads.split_off(1);
    let (client, (folder, obj)) = uploads.pop().unwrap();
    let first = spawn_upload(client, folder, obj);
    gate.wait_for_batches(1).await;
    let mut started = Vec::with_capacity(rest.len());
    for (client, (folder, obj)) in rest {
        started.push(spawn_upload(client, folder, obj));
        wait_queued(server, started.len()).await;
    }
    (first, started)
}

async fn wait_queued(server: &TestServer, n: usize) {
    for _ in 0..500 {
        if server.app.upload_batches.queued() >= n {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!(
        "{n} uploads did not queue for a batch: {} did",
        server.app.upload_batches.queued()
    );
}

/// Polls until the object has a row (an upload whose client left gets no answer to wait for).
async fn wait_for_row(server: &TestServer, id: &ObjectId) {
    for _ in 0..500 {
        if rows_of(server, id).await == 1 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the object never got its row");
}

#[tokio::test]
async fn no_upload_is_answered_before_its_batch_commits() {
    let name = "batch-durable";
    let gate = BatchGate::new(None);
    let mut server = gated(name, &gate, None, limits()).await;
    let (account, client) = signed_in(&server).await;
    let folder = FolderId::from_bytes(random());
    let uploads = on_own_stripes(&[(folder, 1000); 4]);
    let ids: Vec<ObjectId> = uploads.iter().map(|(_, o)| o.id).collect();
    let (first, others) = first_then_queued(&server, &gate, &client, uploads).await;

    // The first batch wrote its row but has not committed: no answer, nothing visible to
    // another connection.
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!first.is_finished(), "answered before the commit");
    assert_eq!(rows_of(&server, &ids[0]).await, 0);
    assert!(file_of(name, &account, &folder, &ids[0]).is_file());

    gate.pass(1);
    assert_eq!(first.await.unwrap().status, 201);
    assert_eq!(rows_of(&server, &ids[0]).await, 1);

    // The three that waited during that commit share the next one, and wait for it too.
    gate.wait_for_batches(2).await;
    assert_eq!(
        gate.sizes(),
        vec![1, 3],
        "one commit for the uploads that waited"
    );
    tokio::time::sleep(Duration::from_millis(100)).await;
    for (task, id) in others.iter().zip(&ids[1..]) {
        assert!(!task.is_finished(), "answered before the commit");
        assert_eq!(rows_of(&server, id).await, 0);
    }
    gate.pass(1);
    for (task, id) in others.into_iter().zip(&ids[1..]) {
        assert_eq!(task.await.unwrap().status, 201);
        assert_eq!(rows_of(&server, id).await, 1);
        assert!(file_of(name, &account, &folder, id).is_file());
    }
    server.stop().await.unwrap();
}

#[tokio::test]
async fn a_refused_row_takes_nothing_of_the_others_with_it() {
    let name = "batch-row-refused";
    let gate = BatchGate::new(None);
    let folder = FolderId::from_bytes(random());
    // A folder the server does not know yet: the row that makes it is the refused one, and
    // its savepoint takes the folder back; the next row makes it again.
    let new_folder = FolderId::from_bytes(random());
    let uploads = on_own_stripes(&[
        (folder, 1000),
        (new_folder, 2000),
        (new_folder, 3000),
        (new_folder, 3000),
    ]);
    let ids: Vec<ObjectId> = uploads.iter().map(|(_, o)| o.id).collect();
    let bad = ids[1];
    let stored_bytes: u64 = [0, 2, 3].iter().map(|&i| uploads[i].1.charge()).sum();
    let row: RowHook = Arc::new(move |id| fault_for(id, &bad, RowFault::Refuse));
    let mut server = gated(name, &gate, Some(row), limits()).await;
    let (account, client) = signed_in(&server).await;

    let (first, mut rest) = first_then_queued(&server, &gate, &client, uploads).await;
    gate.pass(2);
    assert_eq!(first.await.unwrap().status, 201);
    let good = rest.split_off(1);
    let reply = rest.pop().unwrap().await.unwrap();
    assert_eq!((reply.status, reply.code()), (500, ErrorCode::Internal));
    for (task, id) in good.into_iter().zip(&ids[2..]) {
        assert_eq!(task.await.unwrap().status, 201);
        assert_eq!(rows_of(&server, id).await, 1);
        assert!(file_of(name, &account, &new_folder, id).is_file());
    }
    assert_eq!(gate.sizes(), vec![1, 2], "the refused row is not committed");
    assert_eq!(rows_of(&server, &bad).await, 0);
    assert!(
        !file_of(name, &account, &new_folder, &bad).exists(),
        "the refused row's file is removed"
    );
    let folders: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM folders WHERE id = ?")
        .bind(new_folder.as_bytes().as_slice())
        .fetch_one(&server.app.db)
        .await
        .unwrap();
    assert_eq!(folders, 1);
    assert_eq!(
        budget_charged(&server).await,
        stored_bytes as i64,
        "the refused row's budget charge is rolled back"
    );
    assert_eq!(pending_data(&server, &account).await, stored_bytes as i64);
    server.stop().await.unwrap();
}

fn fault_for(id: &ObjectId, bad: &ObjectId, fault: RowFault) -> RowFault {
    if id == bad {
        fault
    } else {
        RowFault::Pass
    }
}

/// Holds the first batch at its commit, queues three uploads behind it in this order and lets
/// the middle one fail with `fault` after its insert: the whole second batch ends with nothing
/// stored, no upload is confirmed without its row, and the server goes on storing.
async fn a_row_fault_ends_its_batch(name: &str, fault: RowFault) {
    let gate = BatchGate::new(None);
    let folder = FolderId::from_bytes(random());
    let mut uploads = on_own_stripes(&[(folder, 1000); 5]);
    let later = uploads.pop().unwrap().1;
    let ids: Vec<ObjectId> = uploads.iter().map(|(_, o)| o.id).collect();
    let first_size = uploads[0].1.charge() as i64;
    let bad = ids[2];
    let row: RowHook = Arc::new(move |id| fault_for(id, &bad, fault));
    let mut server = gated(name, &gate, Some(row), limits()).await;
    let (account, client) = signed_in(&server).await;

    let (first, rest) = first_then_queued(&server, &gate, &client, uploads).await;
    gate.pass(3);
    assert_eq!(first.await.unwrap().status, 201);
    for (task, id) in rest.into_iter().zip(&ids[1..]) {
        let reply = task.await.unwrap();
        let rows = rows_of(&server, id).await;
        assert!(
            reply.status != 201 || rows == 1,
            "confirmed without its row"
        );
        assert_eq!(reply.status, 500, "every row of the batch fails with it");
        assert_eq!(reply.code(), ErrorCode::Internal);
        assert_eq!(rows, 0);
        assert!(
            !file_of(name, &account, &folder, id).exists(),
            "nothing of the batch was committed, so its files go"
        );
    }
    assert_eq!(
        gate.sizes(),
        vec![1],
        "the second batch never reaches its commit"
    );
    assert_eq!(budget_charged(&server).await, first_size);

    // The batch's connection went back to the pool in a usable state.
    assert_eq!(upload(&client, &folder, &later).await.status, 201);
    assert_eq!(rows_of(&server, &later.id).await, 1);
    assert_eq!(
        pending_data(&server, &account).await,
        first_size + later.charge() as i64
    );
    server.stop().await.unwrap();
}

#[tokio::test]
async fn a_row_whose_transaction_sqlite_rolled_back_ends_the_batch_with_nothing_stored() {
    a_row_fault_ends_its_batch("batch-row-loses-tx", RowFault::LoseTransaction).await;
}

#[tokio::test]
async fn a_failed_statement_ends_the_batch_with_nothing_stored() {
    a_row_fault_ends_its_batch("batch-row-fails", RowFault::Fail).await;
}

#[tokio::test]
async fn a_leader_whose_client_left_still_commits_its_batch() {
    let name = "batch-leader-left";
    let gate = BatchGate::new(None);
    let mut server = gated(name, &gate, None, limits()).await;
    let (account, client) = signed_in(&server).await;
    let folder = FolderId::from_bytes(random());
    let uploads = on_own_stripes(&[(folder, 1000); 3]);
    let ids: Vec<ObjectId> = uploads.iter().map(|(_, o)| o.id).collect();
    let (first, others) = first_then_queued(&server, &gate, &client, uploads).await;

    // The leader's client goes while its batch waits before the commit.
    first.abort();
    assert!(first.await.unwrap_err().is_cancelled());
    gate.pass(2);
    for (task, id) in others.into_iter().zip(&ids[1..]) {
        assert_eq!(task.await.unwrap().status, 201);
        assert_eq!(rows_of(&server, id).await, 1);
    }
    wait_for_row(&server, &ids[0]).await;
    assert!(file_of(name, &account, &folder, &ids[0]).is_file());
    assert_eq!(gate.sizes(), vec![1, 2]);
    server.stop().await.unwrap();
}

#[tokio::test]
async fn a_leader_that_panics_leaves_its_batch_unknown_and_blocks_nothing() {
    let name = "batch-leader-panics";
    let gate = BatchGate::new(None);
    let folder = FolderId::from_bytes(random());
    let uploads = on_own_stripes(&[(folder, 1000); 4]);
    let ids: Vec<ObjectId> = uploads.iter().map(|(_, o)| o.id).collect();
    let retry = Obj {
        id: uploads[1].1.id,
        blob: uploads[1].1.blob.clone(),
    };
    let bad = ids[2];
    let row: RowHook = Arc::new(move |id| {
        if *id == bad {
            panic!("test hook: the batch's leader panics");
        }
        RowFault::Pass
    });
    let mut server = gated(name, &gate, Some(row), limits()).await;
    let (account, client) = signed_in(&server).await;

    let (first, others) = first_then_queued(&server, &gate, &client, uploads).await;
    gate.pass(3);
    assert_eq!(first.await.unwrap().status, 201);
    for (task, id) in others.into_iter().zip(&ids[1..]) {
        let reply = task.await.unwrap();
        assert_eq!((reply.status, reply.code()), (500, ErrorCode::Internal));
        assert_eq!(rows_of(&server, id).await, 0);
        // Nobody knows how far the leader got: every file stays for the orphan sweep.
        assert!(file_of(name, &account, &folder, id).is_file());
    }
    assert_eq!(gate.sizes(), vec![1]);

    // Neither the leader lock nor a stripe is left held: the device's retry is stored.
    assert_eq!(upload(&client, &folder, &retry).await.status, 201);
    assert_eq!(rows_of(&server, &retry.id).await, 1);
    server.stop().await.unwrap();
}

#[tokio::test]
async fn a_refusal_for_one_account_keeps_the_row_of_another_in_the_same_batch() {
    let name = "batch-two-accounts";
    let gate = BatchGate::new(None);
    let (folder_a, folder_b) = (
        FolderId::from_bytes(random()),
        FolderId::from_bytes(random()),
    );
    let uploads = on_own_stripes(&[(folder_a, 4000), (folder_a, 4000), (folder_b, 4000)]);
    let ids: Vec<ObjectId> = uploads.iter().map(|(_, o)| o.id).collect();
    let size = uploads[0].1.size();
    // Room for one object and a half per account: the second object of account A fits before
    // its file goes in place (the first is not committed yet), but not in its batch.
    let mut limits = Limits::for_quota(size + size / 2);
    limits.headroom = 1 << 20;
    limits.device_budget = 1 << 30;
    limits.account_budget = 1 << 30;
    let mut server = gated(name, &gate, None, limits).await;
    let (account_a, client_a) = signed_in(&server).await;
    let (account_b, client_b) = signed_in(&server).await;

    let clients = [&client_a, &client_a, &client_b];
    let (first, rest) =
        first_then_queued_from(&server, &gate, clients.into_iter().zip(uploads).collect()).await;
    gate.pass(2);
    assert_eq!(first.await.unwrap().status, 201);
    let mut rest = rest.into_iter();
    let refused = rest.next().unwrap().await.unwrap();
    assert_eq!(refused.code(), ErrorCode::QuotaExceeded);
    assert_eq!(rows_of(&server, &ids[1]).await, 0);
    assert!(!file_of(name, &account_a, &folder_a, &ids[1]).exists());
    let stored = rest.next().unwrap().await.unwrap();
    assert_eq!(stored.status, 201);
    assert_eq!(rows_of(&server, &ids[2]).await, 1);
    assert!(file_of(name, &account_b, &folder_b, &ids[2]).is_file());
    assert_eq!(
        gate.sizes(),
        vec![1, 1],
        "the batch commits account B's row"
    );
    assert_eq!(pending_data(&server, &account_a).await, size as i64);
    assert_eq!(pending_data(&server, &account_b).await, size as i64);
    server.stop().await.unwrap();
}

#[tokio::test]
async fn an_account_at_its_folder_limit_is_refused_without_ending_the_batch_of_another() {
    let name = "batch-folder-limit";
    let gate = BatchGate::new(None);
    let (folder_a, folder_b) = (
        FolderId::from_bytes(random()),
        FolderId::from_bytes(random()),
    );
    let uploads = on_own_stripes(&[(folder_b, 1000), (folder_a, 1000), (folder_b, 1000)]);
    let ids: Vec<ObjectId> = uploads.iter().map(|(_, o)| o.id).collect();
    let mut server = gated(name, &gate, None, limits()).await;
    let (account_a, client_a) = signed_in(&server).await;
    let (account_b, client_b) = signed_in(&server).await;
    // Account A already has as many folders as it may: its upload into a new folder is refused
    // only in the batch, where the folder would be made (`folders::find_or_create`).
    let pk_a: i64 = sqlx::query_scalar("SELECT pk FROM accounts WHERE id = ?")
        .bind(account_a.id.as_bytes().as_slice())
        .fetch_one(&server.app.db)
        .await
        .unwrap();
    let mut tx = server.app.db.begin().await.unwrap();
    for _ in 0..MAX_FOLDERS_PER_ACCOUNT {
        let id = FolderId::from_bytes(random());
        sqlx::query("INSERT INTO folders (account_pk, id, created_ms) VALUES (?, ?, 0)")
            .bind(pk_a)
            .bind(id.as_bytes().as_slice())
            .execute(&mut *tx)
            .await
            .unwrap();
    }
    tx.commit().await.unwrap();

    let clients = [&client_b, &client_a, &client_b];
    let (first, rest) =
        first_then_queued_from(&server, &gate, clients.into_iter().zip(uploads).collect()).await;
    gate.pass(2);
    assert_eq!(first.await.unwrap().status, 201);
    let mut rest = rest.into_iter();
    let refused = rest.next().unwrap().await.unwrap();
    assert_eq!(
        refused.code(),
        ErrorCode::QuotaExceeded,
        "the device learns why, instead of retrying an internal error"
    );
    assert_eq!(rows_of(&server, &ids[1]).await, 0);
    assert!(!file_of(name, &account_a, &folder_a, &ids[1]).exists());
    let folders_a: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM folders WHERE account_pk = ?")
        .bind(pk_a)
        .fetch_one(&server.app.db)
        .await
        .unwrap();
    assert_eq!(folders_a, MAX_FOLDERS_PER_ACCOUNT);
    let stored = rest.next().unwrap().await.unwrap();
    assert_eq!(
        stored.status, 201,
        "the other account's row is not taken along"
    );
    assert_eq!(rows_of(&server, &ids[2]).await, 1);
    assert!(file_of(name, &account_b, &folder_b, &ids[2]).is_file());
    assert_eq!(gate.sizes(), vec![1, 1]);
    server.stop().await.unwrap();
}

#[tokio::test]
async fn a_failed_commit_answers_every_upload_with_an_error_and_keeps_the_files() {
    let name = "batch-commit-fails";
    let gate = BatchGate::new(Some(2));
    let mut server = gated(name, &gate, None, limits()).await;
    let (account, client) = signed_in(&server).await;
    let folder = FolderId::from_bytes(random());
    let uploads = on_own_stripes(&[(folder, 1000); 4]);
    let ids: Vec<ObjectId> = uploads.iter().map(|(_, o)| o.id).collect();
    let first_size = uploads[0].1.charge() as i64;
    let again = Obj {
        id: uploads[1].1.id,
        blob: uploads[1].1.blob.clone(),
    };
    let (first, others) = first_then_queued(&server, &gate, &client, uploads).await;
    // The first batch, the failing one, and the retry's.
    gate.pass(3);
    assert_eq!(first.await.unwrap().status, 201);
    for (task, id) in others.into_iter().zip(&ids[1..]) {
        let reply = task.await.unwrap();
        assert_eq!((reply.status, reply.code()), (500, ErrorCode::Internal));
        assert_eq!(rows_of(&server, id).await, 0);
        // Whether a failed commit reached the disk is unknown: the file stays for the orphan
        // sweep, which removes it only without a row.
        assert!(file_of(name, &account, &folder, id).is_file());
    }
    assert_eq!(budget_charged(&server).await, first_size);
    // The device's retry stores the object over the file left behind.
    assert_eq!(upload(&client, &folder, &again).await.status, 201);
    assert_eq!(rows_of(&server, &again.id).await, 1);
    assert_eq!(
        std::fs::read(file_of(name, &account, &folder, &again.id)).unwrap(),
        again.blob
    );
    server.stop().await.unwrap();
}

#[tokio::test]
async fn the_quota_holds_inside_a_batch() {
    let name = "batch-quota";
    let gate = BatchGate::new(None);
    let folder = FolderId::from_bytes(random());
    let uploads = on_own_stripes(&[(folder, 4000); 4]);
    let ids: Vec<ObjectId> = uploads.iter().map(|(_, o)| o.id).collect();
    let size = uploads[0].1.size();
    // Room for two objects and a half: each of the three in the batch fits on its own (the
    // check before its file goes in place sees only the first), one of them together.
    let mut limits = Limits::for_quota(2 * size + size / 2);
    limits.headroom = 1 << 20;
    limits.device_budget = 1 << 30;
    limits.account_budget = 1 << 30;
    let mut server = gated(name, &gate, None, limits).await;
    let (account, client) = signed_in(&server).await;
    let (first, rest) = first_then_queued(&server, &gate, &client, uploads).await;
    gate.pass(2);
    assert_eq!(first.await.unwrap().status, 201);
    let mut stored = 0;
    for (task, id) in rest.into_iter().zip(&ids[1..]) {
        let reply = task.await.unwrap();
        if reply.status == 201 {
            stored += 1;
            assert!(file_of(name, &account, &folder, id).is_file());
        } else {
            assert_eq!(reply.code(), ErrorCode::QuotaExceeded);
            assert!(!file_of(name, &account, &folder, id).exists());
            assert_eq!(rows_of(&server, id).await, 0);
        }
    }
    assert_eq!(stored, 1, "one more object fits");
    assert_eq!(gate.sizes(), vec![1, 1]);
    assert_eq!(pending_data(&server, &account).await, (2 * size) as i64);
    server.stop().await.unwrap();
}

#[tokio::test]
async fn the_device_budget_holds_inside_a_batch_and_raises_its_notice() {
    let name = "batch-budget";
    let gate = BatchGate::new(None);
    let folder = FolderId::from_bytes(random());
    let uploads = on_own_stripes(&[(folder, 4000); 4]);
    let ids: Vec<ObjectId> = uploads.iter().map(|(_, o)| o.id).collect();
    let size = uploads[0].1.size();
    let mut limits = limits();
    limits.device_budget = 2 * size + size / 2;
    let mut server = gated(name, &gate, None, limits).await;
    let (account, client) = signed_in(&server).await;
    let (first, rest) = first_then_queued(&server, &gate, &client, uploads).await;
    gate.pass(2);
    assert_eq!(first.await.unwrap().status, 201);
    let mut refused = 0;
    for (task, id) in rest.into_iter().zip(&ids[1..]) {
        let reply = task.await.unwrap();
        if reply.status != 201 {
            refused += 1;
            assert_eq!(reply.code(), ErrorCode::BudgetExceeded);
            assert!(!file_of(name, &account, &folder, id).exists());
        }
    }
    assert_eq!(refused, 2);
    assert_eq!(budget_charged(&server).await, (2 * size) as i64);
    let warned: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM device_warnings")
        .fetch_one(&server.app.db)
        .await
        .unwrap();
    assert_eq!(warned, 1, "the budget notice is raised after the batch");
    server.stop().await.unwrap();
}

#[tokio::test]
async fn the_upload_rate_holds_for_uploads_committed_together() {
    let mut server = TestServer::with(
        "batch-rate",
        Options {
            uploads_per_minute: Some(60),
            ..Options::default()
        },
    )
    .await;
    let (_, client) = signed_in(&server).await;
    let folder = FolderId::from_bytes(random());
    let (mut stored, mut limited) = (0, 0);
    // Waves of eight at once, the uploads an account may have in flight.
    for _ in 0..8 {
        let wave: Vec<JoinHandle<Reply>> = (0..8)
            .map(|_| spawn_upload(&client, folder, Obj::new(ObjectType::Chunk, 10)))
            .collect();
        for task in wave {
            let reply = task.await.unwrap();
            match reply.status {
                201 => stored += 1,
                429 => {
                    assert_eq!(reply.code(), ErrorCode::RateLimited);
                    assert_eq!(reply.header("retry-after").as_deref(), Some("60"));
                    limited += 1;
                }
                status => panic!("unexpected {status}"),
            }
        }
    }
    assert_eq!((stored, limited), (60, 4));
    let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM objects")
        .fetch_one(&server.app.db)
        .await
        .unwrap();
    assert_eq!(rows, 60);
    server.stop().await.unwrap();
}
