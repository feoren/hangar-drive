//! Early release of a device's uploads that no commit named (ADR 0001, amendment 2026-12-25
//! "leftover uploads go early").
//!
//! An object without a commit (`declared = 0`) normally stays until its device paused for a day
//! or it is `HANGAR_DRIVE_PENDING_UPLOAD_DAYS` old, and takes the device's share of the quota all
//! that time. A device whose folder is in sync needs none of them, so it says so with
//! `POST /folders/{folder}/uploads/release`, in two steps:
//!
//! 1. without a round: the server raises the device's **round** in this folder and returns it;
//! 2. with that round: the server deletes the device's own objects without a commit that were
//!    last confirmed in an earlier round.
//!
//! **Invariant: an object the server confirmed to some device as held is not deleted under it.**
//! "Held" is what an upload, `objects/missing` and a repeated upload answer, and it makes a device
//! count on the object without sending it (again). So every such answer first claims the object
//! ([`claim`], [`claim_listed`], [`claim_in`]):
//!
//! - confirmed to its uploader: the row moves to the uploader's current round. A release still
//!   under way, delayed or repeated names an older round, or finds a newer one and does nothing;
//! - confirmed to another device: the row becomes `shared` and is never released early.
//!
//! A claim and a release are both write transactions, so one of them comes first: a claim after
//! the release finds no row, and the device uploads the object. A commit checks under the write
//! lock that every object it names is held and declares it in the same transaction; released
//! before that it answers `missing_objects`, and declared objects are never released.
//!
//! A release also leaves the device's progress on record (`upload_rounds.active_ms`): the garbage
//! collection keeps an upload that takes longer than a day while its device stored something
//! lately, and the released rows may be the only sign of that for its uploads in other folders.
//!
//! Rows from before migration `0010_upload_rounds.sql` count as shared, since nobody recorded to
//! whom they were confirmed. A device that never calls (an older app) keeps the old rules.

use hangar_drive_protocol::api::{ReleaseUploadsRequest, ReleaseUploadsResponse};
use hangar_drive_protocol::ids::{DeviceId, FolderId, ObjectId};

use crate::app::{App, AppState};
use crate::db::{begin_write, i64_of, u64_of, Db};
use crate::error::{ApiError, ApiResult};
use crate::service::commits::push_hex;
use crate::service::sessions::Session;
use crate::service::usage::{self, Bytes};
use crate::service::{folders, retention};
use crate::store::ObjectKey;

/// Rows one write transaction deletes, so a release of very many leftovers lets the uploads and
/// commits of others in between.
const RELEASE_STEP: i64 = 4096;

/// Rows one write transaction claims ([`missing_or_claim`]).
const CLAIM_STEP: usize = 256;

/// Whether the row `o` must be claimed before it is confirmed to the device `?2` in the folder
/// `?1` (module docs).
macro_rules! unclaimed {
    () => {
        "(o.declared = 0 AND o.shared = 0 AND (o.uploader IS NOT ?2 OR o.upload_round < COALESCE( \
           (SELECT u.round FROM upload_rounds u WHERE u.folder_pk = ?1 AND u.device = ?2), 0)))"
    };
}

/// Step 1: what the device `?2` could release in the folder `?1`.
const OPEN_SQL: &str = "SELECT COUNT(*), COALESCE(SUM(charged), 0) FROM objects \
     WHERE folder_pk = ?1 AND declared = 0 AND shared = 0 AND uploader = ?2";

/// Step 2: at most `?4` of them from before the round `?3`.
const RELEASE_SQL: &str = "DELETE FROM objects WHERE pk IN (SELECT pk FROM objects \
       WHERE folder_pk = ?1 AND declared = 0 AND shared = 0 AND uploader = ?2 \
       AND upload_round < ?3 LIMIT ?4) \
     RETURNING object_id, kind, charged, uploaded_ms";

/// Claims the objects of the JSON array `?3` for the device `?2` in the folder `?1`. The rows are
/// looked up by their IDs in a query of their own: asked for all at once, SQLite prefers to read
/// every upload without a commit in the folder, here under the write lock.
const CLAIM_SQL: &str = concat!(
    "UPDATE objects AS o SET \
       shared = (o.uploader IS NOT ?2), \
       upload_round = CASE WHEN o.uploader IS ?2 THEN COALESCE((SELECT u.round \
         FROM upload_rounds u WHERE u.folder_pk = ?1 AND u.device = ?2), 0) \
         ELSE o.upload_round END \
     WHERE o.pk IN (SELECT n.pk FROM json_each(?3) j CROSS JOIN objects n \
       ON n.folder_pk = ?1 AND n.object_id = unhex(j.value)) AND ",
    unclaimed!()
);

/// What the database says about an object a device asks about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Holding {
    No,
    Yes,
    /// Held, but not to be confirmed before [`claim`].
    Unclaimed,
}

/// Whether the folder holds the object, read-only.
pub(super) async fn holding(
    conn: &mut sqlx::SqliteConnection,
    folder_pk: i64,
    device: &DeviceId,
    id: &ObjectId,
) -> ApiResult<Holding> {
    let unclaimed: Option<bool> = sqlx::query_scalar(concat!(
        "SELECT ",
        unclaimed!(),
        " FROM objects o WHERE o.folder_pk = ?1 AND o.object_id = ?3"
    ))
    .bind(folder_pk)
    .bind(device.as_bytes().as_slice())
    .bind(id.as_bytes().as_slice())
    .fetch_optional(&mut *conn)
    .await?;
    Ok(match unclaimed {
        None => Holding::No,
        Some(false) => Holding::Yes,
        Some(true) => Holding::Unclaimed,
    })
}

/// Claims an object for `device`, in the caller's write transaction. False: it is gone.
pub(super) async fn claim_in(
    conn: &mut sqlx::SqliteConnection,
    folder_pk: i64,
    device: &DeviceId,
    id: &ObjectId,
) -> Result<bool, sqlx::Error> {
    claim_rows(conn, folder_pk, device, &id_array([id].into_iter())).await?;
    let held: Option<i64> =
        sqlx::query_scalar("SELECT 1 FROM objects WHERE folder_pk = ? AND object_id = ?")
            .bind(folder_pk)
            .bind(id.as_bytes().as_slice())
            .fetch_optional(&mut *conn)
            .await?;
    Ok(held.is_some())
}

/// [`claim_in`] in a transaction of its own. The caller holds no other connection.
pub(super) async fn claim(
    db: &Db,
    folder_pk: i64,
    device: &DeviceId,
    id: &ObjectId,
) -> ApiResult<bool> {
    let mut tx = begin_write(db).await?;
    let held = claim_in(&mut tx, folder_pk, device, id).await?;
    tx.commit().await?;
    Ok(held)
}

/// The positions in `ids` of objects the folder lacks, after claiming the others for `device`.
/// Without a row to claim, as nearly always, this only reads.
///
/// The rows are claimed [`CLAIM_STEP`] at a time, each part in a transaction of its own: a full
/// request of 4096 IDs held the write lock so long that the uploads of all accounts waited
/// (security re-check M3). The answer comes from one look at all IDs after the last part, never
/// from what the parts saw, since between two of them a release may delete rows and other devices
/// may upload some. A row that is there but not claimed (any more) is reported as missing, too:
/// nothing would keep it for this device, and sending it again claims it.
pub(super) async fn missing_or_claim(
    app: &App,
    folder_pk: i64,
    device: &DeviceId,
    ids: &[ObjectId],
) -> ApiResult<Vec<ObjectId>> {
    let json = id_array(ids.iter());
    let listed = |positions: Vec<(i64, bool)>| -> Vec<(ObjectId, bool)> {
        let id = |key| usize::try_from(key).ok().and_then(|i| ids.get(i).copied());
        let rows = positions.into_iter();
        rows.filter_map(|(key, absent)| Some((id(key)?, absent)))
            .collect()
    };
    let open = listed(look_up(&app.db, folder_pk, device, &json).await?);
    let unclaimed: Vec<ObjectId> = open
        .iter()
        .filter(|(_, no)| !no)
        .map(|(id, _)| *id)
        .collect();
    if unclaimed.is_empty() {
        return Ok(open.into_iter().map(|(id, _)| id).collect());
    }
    for part in unclaimed.chunks(CLAIM_STEP) {
        let mut tx = begin_write(&app.db).await?;
        claim_rows(&mut tx, folder_pk, device, &id_array(part.iter())).await?;
        tx.commit().await?;
        if let Some(hook) = &app.hooks.claimed_part {
            hook().await;
        }
    }
    let open = listed(look_up(&app.db, folder_pk, device, &json).await?);
    Ok(open.into_iter().map(|(id, _)| id).collect())
}

/// The IDs as a JSON array of hex strings: one parameter for the whole list.
fn id_array<'a>(ids: impl ExactSizeIterator<Item = &'a ObjectId>) -> String {
    let mut json = String::with_capacity(ids.len() * (ObjectId::LEN * 2 + 3) + 2);
    json.push('[');
    for (i, id) in ids.enumerate() {
        if i > 0 {
            json.push(',');
        }
        json.push('"');
        push_hex(&mut json, id.as_bytes());
        json.push('"');
    }
    json.push(']');
    json
}

/// The positions of the IDs that are not held for `device`, in order: without a row (true), or
/// with one it has not claimed. Its connection goes back to the pool before anyone waits for the
/// write lock: readers need it.
async fn look_up(
    db: &Db,
    folder_pk: i64,
    device: &DeviceId,
    json: &str,
) -> ApiResult<Vec<(i64, bool)>> {
    Ok(sqlx::query_as(concat!(
        "SELECT j.key, o.pk IS NULL FROM json_each(?3) j \
         LEFT JOIN objects o ON o.folder_pk = ?1 AND o.object_id = unhex(j.value) \
         WHERE o.pk IS NULL OR ",
        unclaimed!(),
        " ORDER BY j.key"
    ))
    .bind(folder_pk)
    .bind(device.as_bytes().as_slice())
    .bind(json)
    .fetch_all(db)
    .await?)
}

async fn claim_rows(
    conn: &mut sqlx::SqliteConnection,
    folder_pk: i64,
    device: &DeviceId,
    json: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(CLAIM_SQL)
        .bind(folder_pk)
        .bind(device.as_bytes().as_slice())
        .bind(json)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// The device's current round in the folder; 0 before its first release.
pub(super) async fn round_of(
    conn: &mut sqlx::SqliteConnection,
    folder_pk: i64,
    device: &DeviceId,
) -> Result<i64, sqlx::Error> {
    let round: Option<i64> =
        sqlx::query_scalar("SELECT round FROM upload_rounds WHERE folder_pk = ? AND device = ?")
            .bind(folder_pk)
            .bind(device.as_bytes().as_slice())
            .fetch_optional(&mut *conn)
            .await?;
    Ok(round.unwrap_or(0))
}

/// `POST /folders/{folder}/uploads/release` (module docs). Only the session's own uploads in this
/// folder of its account are ever looked at. An unknown or retired folder has none: a retired one
/// goes as a whole or comes back as it was.
pub async fn release(
    app: &AppState,
    session: &Session,
    folder: FolderId,
    request: ReleaseUploadsRequest,
) -> ApiResult<ReleaseUploadsResponse> {
    match request.round {
        None => next_round(app, session, &folder).await,
        Some(round) => {
            // In a task of its own: a connection that drops must not leave the files of rows
            // already deleted to the daily sweep.
            let (app, session) = (app.clone(), session.clone());
            tokio::spawn(async move { release_before(&app, &session, folder, round).await })
                .await
                .map_err(|e| ApiError::internal(&e))?
        }
    }
}

/// Step 1: raises the round if the device has something to release, and says how much.
async fn next_round(
    app: &AppState,
    session: &Session,
    folder: &FolderId,
) -> ApiResult<ReleaseUploadsResponse> {
    let mut conn = app.db.acquire().await?;
    let row = match folders::find(&mut conn, session.account_pk, folder).await? {
        Some(row) if row.retired_ms.is_none() => row,
        _ => return Ok(ReleaseUploadsResponse::default()),
    };
    let (objects, bytes): (i64, i64) = sqlx::query_as(OPEN_SQL)
        .bind(row.pk)
        .bind(session.device.as_bytes().as_slice())
        .fetch_one(&mut *conn)
        .await?;
    if objects == 0 {
        let round = round_of(&mut conn, row.pk, &session.device).await?;
        return Ok(ReleaseUploadsResponse {
            round: u64_of(round),
            ..ReleaseUploadsResponse::default()
        });
    }
    drop(conn);
    let mut tx = begin_write(&app.db).await?;
    // The folder may be gone or retired by now; then there is nothing to release.
    let still = folders::find(&mut tx, session.account_pk, folder).await?;
    if !still.is_some_and(|f| f.pk == row.pk && f.retired_ms.is_none()) {
        return Ok(ReleaseUploadsResponse::default());
    }
    let round: i64 = sqlx::query_scalar(
        "INSERT INTO upload_rounds (folder_pk, device, round) VALUES (?, ?, 1) \
         ON CONFLICT (folder_pk, device) DO UPDATE SET round = round + 1 RETURNING round",
    )
    .bind(row.pk)
    .bind(session.device.as_bytes().as_slice())
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(ReleaseUploadsResponse {
        round: u64_of(round),
        objects: u64_of(objects),
        bytes: u64_of(bytes),
    })
}

/// Step 2: deletes what was last confirmed before `round`, in steps. The budget stays paid: a
/// device could otherwise upload garbage without end within one day's budget.
async fn release_before(
    app: &AppState,
    session: &Session,
    folder: FolderId,
    round: u64,
) -> ApiResult<ReleaseUploadsResponse> {
    let mut released = ReleaseUploadsResponse {
        round,
        ..ReleaseUploadsResponse::default()
    };
    let mut keys = Vec::new();
    loop {
        let step = release_step(app, session, folder, round, &mut released, &mut keys).await;
        match step {
            Ok(true) => {}
            Ok(false) => break,
            // What earlier steps committed is deleted: its files go all the same.
            Err(error) => {
                remove_files(app, keys);
                return Err(error);
            }
        }
    }
    if released.objects > 0 {
        tracing::info!(
            objects = released.objects,
            bytes = released.bytes,
            "released a device's uploads without a commit"
        );
    }
    remove_files(app, keys);
    Ok(released)
}

/// One write transaction of [`release_before`]. True if there may be more.
async fn release_step(
    app: &AppState,
    session: &Session,
    folder: FolderId,
    round: u64,
    released: &mut ReleaseUploadsResponse,
    keys: &mut Vec<ObjectKey>,
) -> ApiResult<bool> {
    let mut tx = begin_write(&app.db).await?;
    let row = match folders::find(&mut tx, session.account_pk, &folder).await? {
        Some(row) if row.retired_ms.is_none() => row,
        _ => return Ok(false),
    };
    // Only the current round: a repeated or late call must not touch what a newer step 1 judged
    // differently, and after a restored backup the number may mean another round.
    if round == 0 || u64_of(round_of(&mut tx, row.pk, &session.device).await?) != round {
        return Ok(false);
    }
    let rows: Vec<(Vec<u8>, i64, i64, i64)> = sqlx::query_as(RELEASE_SQL)
        .bind(row.pk)
        .bind(session.device.as_bytes().as_slice())
        .bind(i64_of(round))
        .bind(RELEASE_STEP)
        .fetch_all(&mut *tx)
        .await?;
    let mut freed = Bytes::default();
    for (_, kind, charged, _) in &rows {
        freed.add(Bytes::of(usage::kind_of(*kind), u64_of(*charged)));
    }
    // The device's counters follow by the triggers on `objects`.
    usage::shift_pending(&mut tx, session.account_pk, freed, -1).await?;
    if let Some(newest) = rows.iter().map(|(_, _, _, uploaded_ms)| *uploaded_ms).max() {
        // Never ahead of now: a time from a clock that was wrong would outlast every true one
        // under `MAX`, and the garbage collection does not count it.
        sqlx::query(
            "UPDATE upload_rounds SET active_ms = CASE WHEN active_ms > ?4 THEN MIN(?1, ?4) \
               ELSE MAX(active_ms, MIN(?1, ?4)) END WHERE folder_pk = ?2 AND device = ?3",
        )
        .bind(newest)
        .bind(row.pk)
        .bind(session.device.as_bytes().as_slice())
        .bind(i64_of(app.now_ms()))
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    released.objects += rows.len() as u64;
    released.bytes = released.bytes.saturating_add(freed.all());
    let more = i64::try_from(rows.len()).is_ok_and(|n| n >= RELEASE_STEP);
    keys.extend(rows.iter().filter_map(|(id, _, _, _)| {
        Some(ObjectKey {
            account: session.account,
            folder,
            id: ObjectId::from_slice(id)?,
        })
    }));
    Ok(more)
}

/// In the background, as after a device removal: the rows are gone, and files a shutdown leaves
/// behind go with the orphan sweep.
fn remove_files(app: &AppState, keys: Vec<ObjectKey>) {
    if keys.is_empty() {
        return;
    }
    let app = app.clone();
    tokio::spawn(async move { retention::remove_object_files(&app, keys).await });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The query plan's lines.
    async fn plan(db: &Db, sql: &str) -> Vec<String> {
        let explain = sqlx::AssertSqlSafe(format!("EXPLAIN QUERY PLAN {sql}"));
        let rows: Vec<(i64, i64, i64, String)> =
            sqlx::query_as(explain).fetch_all(db).await.unwrap();
        rows.into_iter().map(|(_, _, _, detail)| detail).collect()
    }

    /// The steps that read `objects`, under any of its aliases.
    fn reads_objects(plan: &[String]) -> Vec<&str> {
        let of_objects = |l: &&str| ["objects", "o", "n"].contains(&l.split(' ').nth(1).unwrap());
        let steps = plan.iter().map(String::as_str);
        steps
            .filter(|l| l.starts_with("SEARCH") || l.starts_with("SCAN"))
            .filter(of_objects)
            .collect()
    }

    /// A row the claim may meet: folder, uploader, round, shared, declared.
    type Row = (i64, Option<Vec<u8>>, i64, bool, bool);

    #[tokio::test]
    async fn a_claim_changes_exactly_the_rows_it_must() {
        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/.tmp/server-unit/leftover-claims");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = crate::db::connect(&dir.join("meta.db")).await.unwrap();
        let mut conn = db.acquire().await.unwrap();
        // The claim is about these two tables only; folders and accounts stay out of it.
        sqlx::query("PRAGMA foreign_keys = OFF")
            .execute(&mut *conn)
            .await
            .unwrap();
        let (me, other) = (DeviceId::from_bytes([1; 16]), DeviceId::from_bytes([2; 16]));
        const ROUND: i64 = 2;
        for (folder, device, round) in [(1, &me, ROUND), (1, &other, 7), (2, &me, 9)] {
            sqlx::query("INSERT INTO upload_rounds (folder_pk, device, round) VALUES (?, ?, ?)")
                .bind(folder)
                .bind(device.as_bytes().as_slice())
                .bind(round)
                .execute(&mut *conn)
                .await
                .unwrap();
        }
        // Every combination, once asked about and once not.
        let mut rows: Vec<(ObjectId, bool, Row)> = Vec::new();
        for case in 0..2 * 2 * 3 * 3 * 2 * 2u16 {
            let (asked, rest) = (case % 2 == 0, case / 2);
            let (folder, rest) = (i64::from(rest % 2) + 1, rest / 2);
            let uploader = [Some(&me), Some(&other), None][usize::from(rest % 3)];
            let (round, rest) = (i64::from(rest / 3 % 3), rest / 9);
            let uploader = uploader.map(|d| d.as_bytes().to_vec());
            let mut id = [0; ObjectId::LEN];
            id[..2].copy_from_slice(&case.to_be_bytes());
            let row = (folder, uploader, round, rest % 2 == 1, rest / 2 == 1);
            rows.push((ObjectId::from_bytes(id), asked, row));
        }
        for (id, _, (folder, uploader, round, shared, declared)) in &rows {
            sqlx::query(
                "INSERT INTO objects (folder_pk, object_id, kind, size, uploaded_ms, uploader, \
                   upload_round, shared, declared) VALUES (?, ?, 1, 9, 1, ?, ?, ?, ?)",
            )
            .bind(folder)
            .bind(id.as_bytes().as_slice())
            .bind(uploader)
            .bind(round)
            .bind(shared)
            .bind(declared)
            .execute(&mut *conn)
            .await
            .unwrap();
        }
        // Unknown and repeated IDs among them.
        let mut ids: Vec<ObjectId> = vec![ObjectId::from_bytes([0xff; ObjectId::LEN])];
        ids.extend(rows.iter().filter(|(_, asked, _)| *asked).map(|r| r.0));
        ids.extend_from_within(..);
        claim_rows(&mut conn, 1, &me, &id_array(ids.iter()))
            .await
            .unwrap();

        let mut changed = 0;
        for (id, asked, before) in rows {
            let after: Row = sqlx::query_as(
                "SELECT folder_pk, uploader, upload_round, shared, declared FROM objects \
                 WHERE object_id = ?",
            )
            .bind(id.as_bytes().as_slice())
            .fetch_one(&mut *conn)
            .await
            .unwrap();
            let (folder, uploader, round, shared, declared) = before.clone();
            let mine = uploader.as_deref() == Some(me.as_bytes().as_slice());
            let expected = if !asked || folder != 1 || shared || declared {
                before
            } else if mine {
                (folder, uploader, ROUND, false, false)
            } else {
                (folder, uploader, round, true, false)
            };
            changed += usize::from(expected != (folder, after.1.clone(), round, shared, declared));
            assert_eq!(after, expected, "{id}, asked: {asked}");
        }
        assert_eq!(changed, 2 + 3 + 3, "own older rounds, other device, none");
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM objects")
            .fetch_one(&mut *conn)
            .await
            .unwrap();
        assert_eq!(count, 144, "none made or lost");
        drop(conn);
        db.close().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn releases_and_claims_read_only_the_rows_they_are_about() {
        // Security review M1: these run under the write lock, and reading every upload without a
        // commit in a folder there held up the uploads of all accounts.
        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/.tmp/server-unit/leftover-plans");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = crate::db::connect(&dir.join("meta.db")).await.unwrap();

        let by_key = "SEARCH objects USING INTEGER PRIMARY KEY (rowid=?)";
        assert_eq!(
            reads_objects(&plan(&db, RELEASE_SQL).await),
            [
                by_key,
                "SEARCH objects USING COVERING INDEX objects_leftover \
                 (folder_pk=? AND uploader=? AND upload_round<?)"
            ]
        );
        assert_eq!(
            reads_objects(&plan(&db, OPEN_SQL).await),
            ["SEARCH objects USING INDEX objects_leftover (folder_pk=? AND uploader=?)"]
        );
        assert_eq!(
            reads_objects(&plan(&db, CLAIM_SQL).await),
            [
                "SEARCH o USING INTEGER PRIMARY KEY (rowid=?)",
                "SEARCH n USING COVERING INDEX sqlite_autoindex_objects_1 \
                 (folder_pk=? AND object_id=?)"
            ]
        );
        db.close().await;
        let _ = std::fs::remove_dir_all(&dir);
    }
}
