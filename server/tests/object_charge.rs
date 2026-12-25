//! What an object counts for (ADR 0001, amendment 2026-12-25): at least one block of the disk,
//! the same amount at every charge and every release, and nothing changes for objects from before
//! the update. The disk reserve covers file entries (inodes) as well.

mod common;

use common::*;
use hangar_drive_protocol::api::*;
use hangar_drive_protocol::ids::ObjectId;
use hangar_drive_protocol::object::ObjectType;
use hangar_drive_server::config::Limits;
use hangar_drive_server::service::usage;

const DAY_MS: u64 = 86_400_000;
const BLOCK: i64 = 4096;

fn tiny() -> Obj {
    Obj::new(ObjectType::Chunk, 16)
}

fn dir() -> Obj {
    Obj::new(ObjectType::DirectoryNode, 64)
}

/// The root of a first commit. `Folder::commit` takes the lowest ID for it; were that a file, a
/// commit that drops the file would bring a new directory node.
fn root_dir() -> Obj {
    Obj {
        id: ObjectId::from_bytes([0; 32]),
        ..dir()
    }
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

/// Data and directory bytes that wait for a commit: the account's counters, then the devices'.
async fn pending(server: &TestServer) -> ((i64, i64), (i64, i64)) {
    let account =
        sqlx::query_as("SELECT SUM(pending_data_bytes), SUM(pending_dir_bytes) FROM accounts")
            .fetch_one(&server.app.db)
            .await
            .unwrap();
    let devices = sqlx::query_as(
        "SELECT COALESCE(SUM(data_bytes), 0), COALESCE(SUM(dir_bytes), 0) FROM device_pending",
    )
    .fetch_one(&server.app.db)
    .await
    .unwrap();
    (account, devices)
}

async fn live(server: &TestServer) -> (i64, i64) {
    sqlx::query_as("SELECT SUM(live_data_bytes), SUM(live_dir_bytes) FROM accounts")
        .fetch_one(&server.app.db)
        .await
        .unwrap()
}

async fn budget(server: &TestServer) -> i64 {
    sqlx::query_scalar("SELECT COALESCE(SUM(bytes), 0) FROM budget_minutes")
        .fetch_one(&server.app.db)
        .await
        .unwrap()
}

/// Turns every stored object into one from before the update, charged its size, with the
/// counters as that server kept them.
async fn as_before_the_update(server: &TestServer) {
    sqlx::query("UPDATE objects SET min_charge = 0")
        .execute(&server.app.db)
        .await
        .unwrap();
    let mut conn = server.app.db.acquire().await.unwrap();
    for pk in sqlx::query_scalar::<_, i64>("SELECT pk FROM accounts")
        .fetch_all(&server.app.db)
        .await
        .unwrap()
    {
        usage::recount_pending(&mut conn, pk).await.unwrap();
    }
}

#[tokio::test]
async fn a_tiny_object_counts_one_block_from_upload_to_collection() {
    let mut server = with_limits("charge-life", limits()).await;
    let mut a = Device::new();
    let account = Account::create(&server, &a, &[]).await;
    let ca = account.sign_in(&server, &a).await;
    let mut folder = Folder::new();
    let (root, file, big) = (root_dir(), tiny(), Obj::new(ObjectType::Chunk, 9000));
    for o in [&root, &file, &big] {
        assert_eq!(upload(&ca, &folder.id, o).await.status, 201);
    }
    let big_size = big.size() as i64;
    assert!(big_size > BLOCK);
    let waiting = (BLOCK + big_size, BLOCK);
    assert_eq!(pending(&server).await, (waiting, waiting));
    assert_eq!(budget(&server).await, 2 * BLOCK + big_size);
    // Asking again for a stored object charges nothing twice.
    assert_eq!(upload(&ca, &folder.id, &file).await.status, 200);
    assert_eq!(pending(&server).await, (waiting, waiting));

    let reply = folder
        .commit(&ca, &account, &mut a, &[&root, &file, &big], &[])
        .await;
    assert_eq!(reply.status, 200);
    assert_eq!(pending(&server).await, ((0, 0), (0, 0)));
    assert_eq!(live(&server).await, waiting);

    // The file leaves the tree: its whole charge moves from live to retained, and goes with it.
    let reply = folder.commit(&ca, &account, &mut a, &[], &[&file]).await;
    assert_eq!(reply.status, 200);
    assert_eq!(live(&server).await, (big_size, BLOCK));
    let report: AccountUsage = ca.get(USAGE_PATH).await.json();
    assert_eq!(report.live_bytes, (big_size + BLOCK) as u64);
    assert_eq!(report.folders[0].retained_bytes, BLOCK as u64);
    server.clock.advance_ms(31 * DAY_MS);
    assert_eq!(server.gc().await.deleted_objects, 1);
    let ca = account.sign_in(&server, &a).await;
    let report: AccountUsage = ca.get(USAGE_PATH).await.json();
    assert_eq!(report.folders[0].retained_bytes, 0);
    assert_eq!(live(&server).await, (big_size, BLOCK));
    server.stop().await.unwrap();
}

#[tokio::test]
async fn the_quota_and_the_budget_refuse_tiny_objects_by_their_charge() {
    let mut quota = Limits::for_quota(3 * BLOCK as u64 + 100);
    quota.device_budget = 1 << 40;
    quota.account_budget = 1 << 40;
    let mut budgeted = limits();
    budgeted.device_budget = 3 * BLOCK as u64 + 100;
    for (name, limits, code) in [
        ("charge-quota", quota, ErrorCode::QuotaExceeded),
        ("charge-budget", budgeted, ErrorCode::BudgetExceeded),
    ] {
        let mut server = with_limits(name, limits).await;
        let a = Device::new();
        let account = Account::create(&server, &a, &[]).await;
        let ca = account.sign_in(&server, &a).await;
        let folder = Folder::new();
        for _ in 0..3 {
            assert_eq!(upload(&ca, &folder.id, &tiny()).await.status, 201);
        }
        let reply = upload(&ca, &folder.id, &tiny()).await;
        assert_eq!((reply.status, reply.code()), (507, code), "{name}");
        server.stop().await.unwrap();
    }
}

#[tokio::test]
async fn removing_a_device_gives_back_exactly_what_its_uploads_were_charged() {
    let mut server = with_limits("charge-device", limits()).await;
    let (a, b) = (Device::new(), Device::new());
    let mut account = Account::create(&server, &a, &[]).await;
    let ca = account.sign_in(&server, &a).await;
    assert_eq!(account.add(&ca, &a, &b).await.status, 200);
    let cb = account.sign_in(&server, &b).await;
    let folder = Folder::new();
    assert_eq!(upload(&ca, &folder.id, &tiny()).await.status, 201);
    for o in [tiny(), tiny(), dir(), Obj::new(ObjectType::Chunk, 9000)] {
        assert_eq!(upload(&cb, &folder.id, &o).await.status, 201);
    }
    assert_eq!(account.remove(&ca, &a, &[b.id]).await.status, 200);
    assert_eq!(pending(&server).await, ((BLOCK, 0), (BLOCK, 0)));
    assert_eq!(budget(&server).await, BLOCK, "only a's upload stays paid");
    server.stop().await.unwrap();
}

/// Old objects and their counters go on as they were: an account at its limit is not locked out
/// by the update, and what an old object gives back is what it was charged then.
#[tokio::test]
async fn objects_from_before_the_update_keep_counting_their_size() {
    let mut server = with_limits("charge-old", limits()).await;
    let mut a = Device::new();
    let account = Account::create(&server, &a, &[]).await;
    let ca = account.sign_in(&server, &a).await;
    let mut folder = Folder::new();
    let (root, old, gone) = (root_dir(), tiny(), tiny());
    for o in [&root, &old, &gone] {
        assert_eq!(upload(&ca, &folder.id, o).await.status, 201);
    }
    as_before_the_update(&server).await;
    let (data, tree) = ((old.size() + gone.size()) as i64, root.size() as i64);
    assert_eq!(pending(&server).await, ((data, tree), (data, tree)));
    // A new upload beside them counts its block.
    let new = tiny();
    assert_eq!(upload(&ca, &folder.id, &new).await.status, 201);
    assert_eq!(pending(&server).await.0, (data + BLOCK, tree));

    let reply = folder
        .commit(&ca, &account, &mut a, &[&root, &old, &new], &[])
        .await;
    assert_eq!(reply.status, 200);
    let gone_size = gone.size() as i64;
    assert_eq!(pending(&server).await, ((gone_size, 0), (gone_size, 0)));
    assert_eq!(live(&server).await, (old.size() as i64 + BLOCK, tree));
    let reply = folder.commit(&ca, &account, &mut a, &[], &[&old]).await;
    assert_eq!(reply.status, 200);
    assert_eq!(live(&server).await, (BLOCK, tree));
    server.clock.advance_ms(31 * DAY_MS);
    server.gc().await;
    assert_eq!(pending(&server).await, ((0, 0), (0, 0)));
    assert_eq!(live(&server).await, (BLOCK, tree));
    server.stop().await.unwrap();
}

#[tokio::test]
async fn the_migration_leaves_a_filled_database_as_it_was() {
    let dir = data_dir("charge-migration");
    let migrations = dir.join("migrations");
    std::fs::create_dir_all(&migrations).unwrap();
    let source = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("migrations");
    for entry in std::fs::read_dir(&source).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if name.as_str() < "0009" {
            std::fs::copy(&path, migrations.join(&name)).unwrap();
        }
    }
    let file = dir.join("meta.db");
    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(&file)
        .create_if_missing(true)
        .foreign_keys(true);
    let old = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .unwrap();
    sqlx::migrate::Migrator::new(migrations.as_path())
        .await
        .unwrap()
        .run(&old)
        .await
        .unwrap();
    for sql in [
        "INSERT INTO accounts (pk, id, created_ms) VALUES (1, x'01010101010101010101010101010101', 0)",
        "INSERT INTO folders (pk, account_pk, id, created_ms) VALUES (1, 1, x'02020202020202020202020202020202', 0)",
        "INSERT INTO objects (folder_pk, object_id, kind, size, uploaded_ms, uploader) \
         VALUES (1, x'0a', 1, 300, 0, x'03'), (1, x'0b', 3, 200, 0, x'03'), (1, x'0c', 1, 9000, 0, x'03')",
    ] {
        sqlx::raw_sql(sql).execute(&old).await.unwrap();
    }
    let counters = "SELECT data_bytes, dir_bytes FROM device_pending";
    let before: (i64, i64) = sqlx::query_as(counters).fetch_one(&old).await.unwrap();
    assert_eq!(before, (9300, 200));
    old.close().await;

    let db = hangar_drive_server::db::connect(&file).await.unwrap();
    let after: (i64, i64) = sqlx::query_as(counters).fetch_one(&db).await.unwrap();
    assert_eq!(after, before, "the update changes no counter");
    let charged: Vec<i64> = sqlx::query_scalar("SELECT charged FROM objects ORDER BY object_id")
        .fetch_all(&db)
        .await
        .unwrap();
    assert_eq!(charged, [300, 200, 9000]);
    // The replaced triggers give back what the old ones charged: by a commit and by a deletion.
    sqlx::query("UPDATE objects SET declared = 1 WHERE object_id = x'0a'")
        .execute(&db)
        .await
        .unwrap();
    sqlx::query("DELETE FROM objects WHERE object_id IN (x'0b', x'0c')")
        .execute(&db)
        .await
        .unwrap();
    let left: (i64, i64) = sqlx::query_as(counters).fetch_one(&db).await.unwrap();
    assert_eq!(left, (0, 0));
    db.close().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn uploads_stop_before_the_file_entries_run_out() {
    let mut server = TestServer::start("charge-entries").await;
    let mut a = Device::new();
    let account = Account::create(&server, &a, &[]).await;
    let ca = account.sign_in(&server, &a).await;
    let mut folder = Folder::new();
    let (first, second) = (tiny(), tiny());
    assert_eq!(upload(&ca, &folder.id, &first).await.status, 201);

    server.disk.set_entries(1_000_000, 9_999);
    let reply = upload(&ca, &folder.id, &second).await;
    assert_eq!((reply.status, reply.code()), (507, ErrorCode::DiskReserve));
    // A commit of what is there still passes, as with a full disk.
    let reply = folder.commit(&ca, &account, &mut a, &[&first], &[]).await;
    assert_eq!(reply.status, 200);

    server.disk.set_entries(1_000_000, 10_000);
    assert_eq!(upload(&ca, &folder.id, &second).await.status, 201);
    // btrfs reports 0 of 0, which says nothing about its room.
    server.disk.set_entries(0, 0);
    assert_eq!(upload(&ca, &folder.id, &tiny()).await.status, 201);
    server.stop().await.unwrap();
}

#[tokio::test]
async fn no_disk_reserve_means_no_reserve_of_file_entries() {
    let mut limits = limits();
    limits.disk_reserve = 0;
    let mut server = with_limits("charge-entries-off", limits).await;
    let a = Device::new();
    let account = Account::create(&server, &a, &[]).await;
    let ca = account.sign_in(&server, &a).await;
    server.disk.set_entries(1_000_000, 1);
    assert_eq!(upload(&ca, &Folder::new().id, &tiny()).await.status, 201);
    server.stop().await.unwrap();
}
