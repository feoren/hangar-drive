//! Objects (ADR 0001, sections 3 and 5): `objects/missing`, the idempotent upload with header,
//! size, quota, budget and disk reserve checks, and the download. Every object is addressed by
//! the session's account, the folder and its ID.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;

use hangar_drive_crypto::object::{blob_len, blob_len_fits, object_header};
use hangar_drive_protocol::api::Notice;
use hangar_drive_protocol::api::{
    ErrorCode, MissingObjectsRequest, MissingObjectsResponse, UploadResponse,
};
use hangar_drive_protocol::ids::{AccountId, DeviceId, FolderId, ObjectId};
use hangar_drive_protocol::object::{ObjectType, MAX_OBJECT_PLAINTEXT_LEN};

use crate::app::{App, AppState, OwnedUploadSlot, RowFault};
use crate::db::{i64_of, u64_of};
use crate::error::{ApiError, ApiResult, RETRY_SOON_S};
use crate::service::commits::push_hex;
use crate::service::folders;
use crate::service::notices::{self, WARN_DISK};
use crate::service::sessions::Session;
use crate::service::usage::{self, BudgetHit, Bytes};
use crate::store::ObjectKey;

use leftovers::Holding;

pub mod batch;
pub mod leftovers;

/// The largest blob any object type may have: a file manifest or directory node with the
/// largest plaintext (about 34 MiB).
pub fn max_blob_len() -> usize {
    blob_len(MAX_OBJECT_PLAINTEXT_LEN).unwrap_or(usize::MAX)
}

/// `POST /folders/{folder}/objects/missing`.
pub async fn missing(
    app: &App,
    session: &Session,
    folder: FolderId,
    request: MissingObjectsRequest,
) -> ApiResult<MissingObjectsResponse> {
    request
        .validate()
        .map_err(|_| ApiError::new(ErrorCode::BadRequest))?;
    let mut conn = app.db.acquire().await?;
    let Some(row) = folders::find(&mut conn, session.account_pk, &folder).await? else {
        return Ok(MissingObjectsResponse {
            missing: request.ids,
        });
    };
    if row.retired_ms.is_some() {
        return Err(ErrorCode::FolderRetired.into());
    }
    drop(conn);
    // One statement for the whole list (at most `MAX_MISSING_QUERY` IDs) instead of one per ID; the
    // answer keeps the request's order. What is not missing is claimed, so no early release takes
    // it away again (`leftovers`).
    let missing = leftovers::missing_or_claim(app, row.pk, &session.device, &request.ids).await?;
    Ok(MissingObjectsResponse { missing })
}

/// The stored size of each of `keys` that has a row: which objects of the intake log a start
/// writes again (`store::FsStore::start_intake`).
pub async fn stored_sizes(
    db: &crate::db::Db,
    keys: &[ObjectKey],
) -> Result<HashMap<ObjectKey, u64>, sqlx::Error> {
    Ok(stored(db, keys).await?.0)
}

/// [`stored_sizes`] and the lowest row number among these objects.
pub async fn stored(
    db: &crate::db::Db,
    keys: &[ObjectKey],
) -> Result<(HashMap<ObjectKey, u64>, Option<i64>), sqlx::Error> {
    let mut oldest: Option<i64> = None;
    let mut folders: HashMap<(AccountId, FolderId), Vec<ObjectId>> = HashMap::new();
    for key in keys {
        folders
            .entry((key.account, key.folder))
            .or_default()
            .push(key.id);
    }
    let mut sizes = HashMap::new();
    let mut conn = db.acquire().await?;
    for ((account, folder), ids) in folders {
        // The IDs travel as a JSON array, as in `missing`; CROSS JOIN keeps them the outer loop,
        // so each is one lookup in the unique index (folder_pk, object_id).
        for ids in ids.chunks(4096) {
            let mut json = String::from("[");
            for (i, id) in ids.iter().enumerate() {
                json.push_str(if i > 0 { ",\"" } else { "\"" });
                push_hex(&mut json, id.as_bytes());
                json.push('"');
            }
            json.push(']');
            let rows: Vec<(Vec<u8>, i64, i64)> = sqlx::query_as(
                "SELECT o.object_id, o.size, o.pk FROM json_each(?) j CROSS JOIN objects o \
                 WHERE o.object_id = unhex(j.value) AND o.folder_pk = \
                   (SELECT f.pk FROM folders f JOIN accounts a ON a.pk = f.account_pk \
                    WHERE a.id = ? AND f.id = ?)",
            )
            .bind(json.as_str())
            .bind(account.as_bytes().as_slice())
            .bind(folder.as_bytes().as_slice())
            .fetch_all(&mut *conn)
            .await?;
            oldest = oldest.into_iter().chain(rows.iter().map(|r| r.2)).min();
            sizes.extend(rows.into_iter().filter_map(|(id, size, _)| {
                let id = ObjectId::from_slice(&id)?;
                Some((
                    ObjectKey {
                        account,
                        folder,
                        id,
                    },
                    u64_of(size),
                ))
            }));
        }
    }
    Ok((sizes, oldest))
}

/// Rows below the oldest one the log names that are checked too: uploads worked on at the same
/// time reach the log and the database in different orders.
const RECENT_SLACK: i64 = 4096;

/// The objects stored last and their sizes, for the check of their files after a stop
/// (`store::FsStore::start_intake`): those about as young as `oldest`, the lowest row number
/// of the objects in the log ([`stored`]), or without any of them [`RECENT_SLACK`] per segment,
/// and at most `max`. The row number tells the age also when numbers are used again: SQLite gives
/// a new row the highest one plus one, so among the rows that exist it always follows the order
/// of insertion.
///
/// An object being removed is never among them, since its row goes before its file.
pub async fn recent_sizes(
    db: &crate::db::Db,
    oldest: Option<i64>,
    segments: usize,
    max: usize,
) -> Result<Vec<(ObjectKey, u64)>, sqlx::Error> {
    let max = i64::try_from(max).unwrap_or(i64::MAX);
    let mut conn = db.acquire().await?;
    let (from, limit) = match oldest {
        Some(pk) => (pk.saturating_sub(RECENT_SLACK), max),
        None => {
            let segments = i64::try_from(segments).unwrap_or(i64::MAX);
            (0, segments.saturating_mul(RECENT_SLACK).min(max))
        }
    };
    type Row = (Vec<u8>, Vec<u8>, Vec<u8>, i64);
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT a.id, f.id, o.object_id, o.size FROM \
           (SELECT folder_pk, object_id, size FROM objects WHERE pk >= ? \
            ORDER BY pk DESC LIMIT ?) o \
         JOIN folders f ON f.pk = o.folder_pk JOIN accounts a ON a.pk = f.account_pk",
    )
    .bind(from)
    .bind(limit)
    .fetch_all(&mut *conn)
    .await?;
    let rows = rows.into_iter().filter_map(|(account, folder, id, size)| {
        let key = ObjectKey {
            account: AccountId::from_slice(&account)?,
            folder: FolderId::from_slice(&folder)?,
            id: ObjectId::from_slice(&id)?,
        };
        Some((key, u64_of(size)))
    });
    Ok(rows.collect())
}

/// What the upload handler must know before it reads the body.
pub enum Precheck {
    /// Already stored: answer `stored: false` without reading the body.
    Held,
    /// Read the body.
    Receive,
}

/// The checks that need no body: the folder is not retired, whether the object is already
/// held, and that the disk stays above its reserve with what uploads in flight still write
/// (finding M5). The caller claims this upload's expected bytes in [`App::staging`] first, so
/// they are part of that sum and two uploads cannot both pass on the same free space.
pub async fn precheck(
    app: &App,
    session: &Session,
    folder: &FolderId,
    id: &ObjectId,
) -> ApiResult<Precheck> {
    let mut conn = app.db.acquire().await?;
    if let Some(row) = folders::find(&mut conn, session.account_pk, folder).await? {
        if row.retired_ms.is_some() {
            return Err(ErrorCode::FolderRetired.into());
        }
        match leftovers::holding(&mut conn, row.pk, &session.device, id).await? {
            Holding::No => {}
            Holding::Yes => return Ok(Precheck::Held),
            Holding::Unclaimed => {
                drop(conn);
                if leftovers::claim(&app.db, row.pk, &session.device, id).await? {
                    return Ok(Precheck::Held);
                }
                // Released in between. The upload checks everything else again in `observe`.
                return Ok(Precheck::Receive);
            }
        }
    }
    drop(conn);
    if !usage::disk_has_room(app, 0) {
        return Err(disk_reserve_hit(app, session).await);
    }
    Ok(Precheck::Receive)
}

async fn disk_reserve_hit(app: &App, session: &Session) -> ApiError {
    // Once a minute at most (token review): each refused upload logging a line flooded the log
    // exactly when the disk had the least room for it.
    if app.disk_warning.due(app.now_ms()) {
        if usage::entries_short(app) {
            tracing::warn!(
                "operator warning: the file system is almost out of file entries (inodes); \
                 uploads are refused"
            );
        } else {
            tracing::warn!(
                "operator warning: the disk is below its free reserve; uploads are refused"
            );
        }
    }
    match notices::raise(app, session.account_pk, WARN_DISK, Notice::DiskReserve).await {
        Ok(()) => ApiError::new(ErrorCode::DiskReserve),
        Err(error) => error,
    }
}

/// A received body in the store's staging area. Removed on drop unless installed.
pub struct Staged {
    pub path: PathBuf,
    pub len: usize,
    pub head: Vec<u8>,
    installed: bool,
}

impl Staged {
    pub fn new(path: PathBuf, len: usize, head: Vec<u8>) -> Self {
        Self {
            path,
            len,
            head,
            installed: false,
        }
    }
}

impl Drop for Staged {
    fn drop(&mut self) {
        if !self.installed {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// What [`observe`] saw before the file went in place.
#[derive(Debug, Clone, Copy)]
struct Seen {
    /// The folder if it existed.
    folder: Option<SeenFolder>,
    /// The account's count of folder removals (`usage::folder_removals`), read first.
    removals: Option<i64>,
}

/// The folder as [`observe`] saw it.
#[derive(Debug, Clone, Copy)]
struct SeenFolder {
    pk: i64,
    created_ms: i64,
    /// It had a head: only an operator purge removes such a folder without a tombstone left.
    committed: bool,
}

/// A folder row as [`folder_identity`] reads it.
#[derive(Debug, Clone, Copy, sqlx::FromRow)]
struct FolderIdentity {
    pk: i64,
    created_ms: i64,
    retired_ms: Option<i64>,
    committed: bool,
}

/// What [`observe`] found under the stripe lock, before the file goes in place.
enum Observed {
    /// The object has a row: its file must not be touched.
    Held,
    /// It has a row in the folder with this key, but it must be claimed before the device is told
    /// so (`leftovers`).
    Unclaimed(i64),
    /// Put the file in place.
    Install(Seen),
}

/// An upload's row as step (3) of [`store`] writes it, in a batch ([`batch`]).
#[derive(Debug, Clone, Copy)]
struct NewRow {
    account_pk: i64,
    device: DeviceId,
    folder: FolderId,
    id: ObjectId,
    kind: ObjectType,
    size: u64,
    seen: Seen,
}

/// What [`record_in`] did inside the row's savepoint.
#[derive(Debug)]
enum Recorded {
    Stored,
    /// A row appeared after [`observe`]. Only an upload of the same object inserts object rows,
    /// and it holds the same stripe, so this does not happen; should it, the file is the row's
    /// now and stays.
    Held,
    /// Refused by a budget; the caller raises its notice after the batch.
    Budget(BudgetHit),
    /// Refused by the disk reserve; the caller raises its notice after the batch.
    DiskReserve,
}

/// Why [`record_in`] wrote no row.
#[derive(Debug)]
enum RowError {
    /// Refused on its merits (quota, folder limit, retired folder, raced removal, folder being
    /// removed): the batch rolls back this row's savepoint and goes on.
    Refused(ApiError),
    /// A statement failed. SQLite may have rolled the whole transaction back with it (it may on
    /// `SQLITE_FULL`, `SQLITE_IOERR` or `SQLITE_NOMEM`), so the batch ends with nothing
    /// committed. Every `internal` error a helper returns lands here.
    Failed(ApiError),
}

impl From<ApiError> for RowError {
    fn from(error: ApiError) -> Self {
        // Every failed statement becomes `internal` (`From<sqlx::Error> for ApiError`). Any other
        // code a helper returns is a refusal on its merits without a failed statement, such as
        // the folder limit or a folder being removed in `folders::find_or_create`: it must not
        // end the batch, which holds rows of other accounts.
        if error.code == ErrorCode::Internal {
            Self::Failed(error)
        } else {
            Self::Refused(error)
        }
    }
}

impl From<sqlx::Error> for RowError {
    fn from(error: sqlx::Error) -> Self {
        Self::Failed(error.into())
    }
}

/// What became of an upload's row once its batch ended ([`batch::UploadBatches::submit`]).
#[derive(Debug)]
enum RowOutcome {
    /// Committed with the batch: durable.
    Stored,
    /// The object already had a row (see [`Recorded::Held`]).
    Held,
    /// No row was written (a refusal, a failed statement or a batch that never committed):
    /// the file goes.
    Refused(Refusal),
    /// The batch's commit failed, or its leader ended without an answer: whether the row
    /// reached the disk is unknown, so the file stays. Without a row, the orphan sweep removes
    /// it once it is an hour old; that sweep runs an hour after the start and then once a day
    /// (`retention::sweep_due`), so the file may stay about a day. A retried upload of the
    /// object puts the same bytes in place again.
    Unknown(ApiError),
}

/// Why a row was not written.
#[derive(Debug)]
enum Refusal {
    Error(ApiError),
    Budget(BudgetHit),
    DiskReserve,
}

/// Stores a received object (module docs).
///
/// **Order** (throughput review 2026-11-28): under the object's stripe lock, (1) read-only
/// checks: the account's count of folder removals, the folder is not retired or being removed,
/// the object has no row (mandatory: the file of an object with a row is never replaced) and
/// the quota has room; (2) the object goes in place and is made durable
/// (`store::ObjectStore::install`: small objects through one flush of the intake log they
/// share, large ones with the flush of their file and directory), outside the database's write
/// lock, which before was held across it and so queued every upload of the server behind one
/// disk flush; (3) the row goes into the next
/// batch ([`batch`]): one write transaction for every upload waiting at that moment, each row in
/// a savepoint that repeats every check (removals, retired, held, quota, budget, disk reserve)
/// and inserts it, then one commit and one WAL flush for all. The upload is answered only after
/// that commit. A refusal in (3) removes the file again, still under the stripe lock.
///
/// **Invariant: a committed row always has its file.** The object is durable before the row
/// joins a batch, in its file or in the intake log, from which the next start writes the file
/// again. The garbage collection and the orphan sweep remove a single file only under
/// the same stripe lock and only without a row, so they wait for this upload to commit or give
/// up. A batch whose commit fails leaves the files of its rows in place (its outcome on disk
/// is unknown); the orphan sweep removes those without a row.
///
/// A folder's directory is removed whole without stripe locks (garbage collection, `purge
/// folder`) and may take this upload's file with it. Every transaction that deletes folders of
/// the account raises `accounts.folder_removals` and leaves a tombstone that goes only after the
/// directory is gone (`purge account` deletes the account row, which (3) notices the same way).
/// So: a removal committed after (1) read the count changes it, and (3) refuses
/// ([`removal_raced`]); a removal committed before that read either still has its tombstone,
/// which (1) and the folder creation in (3) refuse, or has removed its directory already, before
/// this file went in place. This holds for a folder that existed in (1) and for one that another
/// upload made after (1).
///
/// **Cancellation:** the steps run in a task of their own that owns the stripe guard and the
/// account's upload slot, so a request whose connection drops cannot release the stripe while a
/// file is being put in place or removed, nor free its slot while the task still works (no more
/// than `HANGAR_DRIVE_UPLOADS_PER_ACCOUNT` uploads of one account in this step). The batch
/// relies on this: a row whose upload task is gone has lost its stripe lock, so the batch skips
/// it ([`batch`]). A crash between (2) and the commit leaves a file without a row, which the
/// orphan sweep removes once it is an hour old (it runs an hour after the start, then daily).
pub async fn store(
    app: &AppState,
    session: &Session,
    folder: FolderId,
    id: ObjectId,
    staged: Staged,
    slot: OwnedUploadSlot,
) -> ApiResult<UploadResponse> {
    let (_, kind) = object_header(&staged.head).ok_or(ErrorCode::BadRequest)?;
    if !blob_len_fits(kind, staged.len) {
        let too_long = blob_len(kind.max_plaintext_len()).is_some_and(|max| staged.len > max);
        return Err(if too_long {
            ErrorCode::TooLarge
        } else {
            ErrorCode::BadRequest
        }
        .into());
    }
    let size = u64::try_from(staged.len).map_err(|_| ApiError::new(ErrorCode::TooLarge))?;
    let (app, session) = (app.clone(), session.clone());
    tokio::spawn(async move {
        // The account's upload slot is held until the task ends (follow-up review).
        let _slot = slot;
        store_locked(&app, &session, folder, id, kind, size, staged).await
    })
    .await
    .map_err(|e| ApiError::internal(&e))?
}

/// [`store`] from the stripe lock on, inside its own task.
async fn store_locked(
    app: &App,
    session: &Session,
    folder: FolderId,
    id: ObjectId,
    kind: ObjectType,
    size: u64,
    mut staged: Staged,
) -> ApiResult<UploadResponse> {
    let key = ObjectKey {
        account: session.account,
        folder,
        id,
    };
    let lock_key = [folder.as_bytes().as_slice(), id.as_bytes().as_slice()].concat();
    let _guard = app.object_locks.lock(&lock_key).await;

    let charge = Bytes::of(kind, usage::charge_of(size));
    let seen = loop {
        match observe(app, session, &folder, &id, charge).await? {
            Observed::Held => return Ok(UploadResponse { stored: false }),
            Observed::Unclaimed(folder_pk) => {
                if leftovers::claim(&app.db, folder_pk, &session.device, &id).await? {
                    return Ok(UploadResponse { stored: false });
                }
                // Released in between; no new row appears while this holds the stripe.
            }
            Observed::Install(seen) => break seen,
        }
    };
    if usage::below_disk_reserve(app) {
        return Err(disk_reserve_hit(app, session).await);
    }

    let store = app.store.clone();
    let path = staged.path.clone();
    let installed = tokio::task::spawn_blocking(move || store.install(&path, &key))
        .await
        .map_err(|e| ApiError::internal(&e))
        .and_then(|r| r.map_err(ApiError::from));
    if let Err(error) = installed {
        // The rename may have happened before the directory flush failed.
        remove_unrecorded(app, key).await;
        return Err(error);
    }
    staged.installed = true;
    if let Some(hook) = &app.hooks.upload_installed {
        hook().await;
    }

    let row = NewRow {
        account_pk: session.account_pk,
        device: session.device,
        folder,
        id,
        kind,
        size,
        seen,
    };
    // The answer comes only after the batch holding this row committed (or did not).
    match app.upload_batches.submit(app, row).await {
        RowOutcome::Stored => Ok(UploadResponse { stored: true }),
        RowOutcome::Held => Ok(UploadResponse { stored: false }),
        RowOutcome::Unknown(error) => Err(error),
        RowOutcome::Refused(refusal) => {
            remove_unrecorded(app, key).await;
            Err(match refusal {
                Refusal::Error(error) => error,
                Refusal::Budget(hit) => {
                    notices::budget_hit(app, session.account_pk, &session.device, hit).await?;
                    ErrorCode::BudgetExceeded.into()
                }
                Refusal::DiskReserve => disk_reserve_hit(app, session).await,
            })
        }
    }
}

/// Removes the file of an upload that got no row, while the caller still holds the object's
/// stripe lock, so no row can appear for it meanwhile. A failure only logs: the orphan sweep
/// removes the file later.
async fn remove_unrecorded(app: &App, key: ObjectKey) {
    let store = app.store.clone();
    match tokio::task::spawn_blocking(move || store.delete(&key)).await {
        Ok(Ok(())) => {}
        Ok(Err(e)) => tracing::error!(error = %e, "removing a refused upload failed"),
        Err(e) => tracing::error!(error = %e, "removing a refused upload failed"),
    }
}

/// The folder's tombstone: its directory is still being removed.
async fn tombstoned(
    conn: &mut sqlx::SqliteConnection,
    account_pk: i64,
    folder: &FolderId,
) -> ApiResult<bool> {
    let hit: Option<i64> = sqlx::query_scalar(
        "SELECT 1 FROM folder_tombstones WHERE account_pk = ? AND folder_id = ?",
    )
    .bind(account_pk)
    .bind(folder.as_bytes().as_slice())
    .fetch_optional(&mut *conn)
    .await?;
    Ok(hit.is_some())
}

/// In (3) of [`store`], after the account's folder removals changed since (1): whether this
/// upload must stop, and how (follow-up review LOW 2). `None`: the folder (1) saw is still the
/// same row, so its directory was not removed, and the upload goes on.
///
/// - the folder is being removed (tombstone), or another row has its ID now, or (1) saw no
///   folder (it may have been made and removed since): `rate_limited` for a few seconds, the
///   device tries again;
/// - the folder (1) saw had a head and is gone with its directory (an operator purge):
///   `folder_retired`, so the device stops instead of making the deleted folder again;
/// - the folder (1) saw never had a head and is gone: the garbage collection also deletes such
///   a folder a day after it was made when it holds no objects (a device that uploaded without
///   committing and slept), so it is not a purge: `rate_limited` for a few seconds, and the
///   device's retry makes the folder again;
/// - the account is gone: `rate_limited`, the next call finds no session.
async fn removal_raced(
    conn: &mut sqlx::SqliteConnection,
    account_pk: i64,
    folder: &FolderId,
    seen: Seen,
    removals_now: Option<i64>,
) -> ApiResult<Option<ApiError>> {
    let soon = || Some(ApiError::rate_limited(Some(RETRY_SOON_S)));
    if removals_now.is_none() || tombstoned(conn, account_pk, folder).await? {
        return Ok(soon());
    }
    let now = folder_identity(conn, account_pk, folder).await?;
    Ok(match (seen.folder, now) {
        (Some(before), Some(now)) if (before.pk, before.created_ms) == (now.pk, now.created_ms) => {
            None
        }
        (Some(before), None) if before.committed => Some(ErrorCode::FolderRetired.into()),
        _ => soon(),
    })
}

/// The folder's key, creation time, retirement and whether it has a head, if it exists.
async fn folder_identity(
    conn: &mut sqlx::SqliteConnection,
    account_pk: i64,
    folder: &FolderId,
) -> ApiResult<Option<FolderIdentity>> {
    Ok(sqlx::query_as(
        "SELECT pk, created_ms, retired_ms, head_pk IS NOT NULL AS committed          FROM folders WHERE account_pk = ? AND id = ?",
    )
    .bind(account_pk)
    .bind(folder.as_bytes().as_slice())
    .fetch_optional(&mut *conn)
    .await?)
}

/// Step (1) of [`store`]: read-only, outside any write transaction. Only the held check is
/// authoritative (no other call inserts object rows while the stripe is held); the others
/// spare a refused upload the disk flush and are repeated in [`record_in`].
async fn observe(
    app: &App,
    session: &Session,
    folder: &FolderId,
    id: &ObjectId,
    new: Bytes,
) -> ApiResult<Observed> {
    let mut conn = app.db.acquire().await?;
    // First, before any look at the folder (see `store`).
    let removals = usage::folder_removals(&mut conn, session.account_pk).await?;
    let seen = match folder_identity(&mut conn, session.account_pk, folder).await? {
        Some(row) if row.retired_ms.is_some() => return Err(ErrorCode::FolderRetired.into()),
        Some(row) => {
            match leftovers::holding(&mut conn, row.pk, &session.device, id).await? {
                Holding::No => {}
                Holding::Yes => return Ok(Observed::Held),
                Holding::Unclaimed => return Ok(Observed::Unclaimed(row.pk)),
            }
            Some(SeenFolder {
                pk: row.pk,
                created_ms: row.created_ms,
                committed: row.committed,
            })
        }
        None => {
            // The folder was deleted and its directory is still being removed (overall review
            // N2): a file put there now could be removed with it.
            if tombstoned(&mut conn, session.account_pk, folder).await? {
                return Err(ApiError::rate_limited(Some(RETRY_SOON_S)));
            }
            None
        }
    };
    let live = usage::live(&mut conn, session.account_pk).await?;
    let pending = usage::device_pending(&mut conn, session.account_pk, &session.device).await?;
    if !usage::upload_fits(&app.limits, live, pending, new) {
        return Err(ErrorCode::QuotaExceeded.into());
    }
    Ok(Observed::Install(Seen {
        folder: seen,
        removals,
    }))
}

/// Step (3) of [`store`] for one row, inside its savepoint of a batch ([`batch`]): every check
/// again and the row. `conn` is in the batch's write transaction, so the checks see the rows of
/// the batch before this one (quota, budget). On a refusal (`Recorded::Budget`,
/// `Recorded::DiskReserve`, [`RowError::Refused`]) the batch rolls the savepoint back, so a
/// refusal after a write (the folder made, the budget charged) leaves nothing behind; on
/// [`RowError::Failed`] it ends with nothing committed.
async fn record_in(
    app: &App,
    conn: &mut sqlx::SqliteConnection,
    new: &NewRow,
) -> Result<Recorded, RowError> {
    let now = app.now_ms();
    let (account_pk, folder, id) = (new.account_pk, &new.folder, &new.id);
    // A folder removal since step (1) may have taken this upload's file with its directory.
    let removals = usage::folder_removals(conn, account_pk).await?;
    if removals != new.seen.removals {
        if let Some(refusal) = removal_raced(conn, account_pk, folder, new.seen, removals).await? {
            return Err(RowError::Refused(refusal));
        }
    }
    let row = folders::find_or_create(conn, account_pk, folder, now).await?;
    if row.retired_ms.is_some() {
        return Err(RowError::Refused(ErrorCode::FolderRetired.into()));
    }
    if leftovers::holding(conn, row.pk, &new.device, id).await? != Holding::No {
        leftovers::claim_in(conn, row.pk, &new.device, id).await?;
        return Ok(Recorded::Held);
    }
    let charge = usage::charge_of(new.size);
    let bytes = Bytes::of(new.kind, charge);
    let live = usage::live(conn, account_pk).await?;
    let pending = usage::device_pending(conn, account_pk, &new.device).await?;
    if !usage::upload_fits(&app.limits, live, pending, bytes) {
        return Err(RowError::Refused(ErrorCode::QuotaExceeded.into()));
    }
    if let Err(hit) =
        usage::charge_budget(conn, &app.limits, account_pk, &new.device, charge, now).await?
    {
        return Ok(Recorded::Budget(hit));
    }
    // Again with the body on disk: other uploads may have filled the disk while this one was
    // received (finding M5). The file itself is already part of the used space.
    if usage::below_disk_reserve(app) {
        return Ok(Recorded::DiskReserve);
    }
    let round = leftovers::round_of(conn, row.pk, &new.device).await?;
    sqlx::query(
        "INSERT INTO objects (folder_pk, object_id, kind, size, min_charge, uploaded_ms, uploader, \
                              upload_round, shared) VALUES (?, ?, ?, ?, ?, ?, ?, ?, 0)",
    )
    .bind(row.pk)
    .bind(id.as_bytes().as_slice())
    .bind(i64::from(new.kind.to_byte()))
    .bind(i64_of(new.size))
    .bind(i64_of(usage::MIN_OBJECT_CHARGE))
    .bind(i64_of(now))
    .bind(new.device.as_bytes().as_slice())
    .bind(round)
    .execute(&mut *conn)
    .await?;
    usage::shift_pending(conn, account_pk, bytes, 1).await?;
    if let Some(hook) = &app.hooks.upload_row {
        match hook(id) {
            RowFault::Pass => {}
            RowFault::Refuse => {
                return Err(RowError::Refused(ApiError::internal(
                    &"an upload row was refused (test hook)",
                )))
            }
            RowFault::Fail => {
                return Err(RowError::Failed(ApiError::internal(
                    &"an upload row failed (test hook)",
                )))
            }
            RowFault::LoseTransaction => {
                sqlx::query("ROLLBACK").execute(&mut *conn).await?;
                return Err(RowError::Failed(ApiError::internal(
                    &"an upload row lost its transaction (test hook)",
                )));
            }
        }
    }
    Ok(Recorded::Stored)
}

/// Deletes the uncommitted uploads of a removed device, in the transaction that removes it
/// (security review MEDIUM 3), and gives back the budget they paid. Returns the keys whose files
/// the caller removes after the commit ([`crate::service::retention::remove_object_files`]); a
/// crash before that leaves files without rows, which the orphan sweep removes.
///
/// No reference or side reference can name an uncommitted object (a commit declares every object
/// it references), so the rows go without touching any tree. An honest device that skipped its
/// own upload of the same object because the server held it gets `missing objects` at its commit
/// and uploads it again, as after the 24 hour deletion.
///
/// **Budget:** each deleted byte is taken off the device's minute in which it was paid, so the
/// account budget the removed device used for garbage is free again at once. Only bytes of
/// deleted objects are given back: what the device made live stays paid, so removing devices
/// never lets anything stay stored beyond the budgets.
pub async fn drop_uploads_of(
    conn: &mut sqlx::SqliteConnection,
    account_pk: i64,
    account: AccountId,
    device: &DeviceId,
    now_ms: u64,
) -> ApiResult<Vec<ObjectKey>> {
    let rows: Vec<(Vec<u8>, Vec<u8>, i64, i64)> = sqlx::query_as(
        "SELECT f.id, o.object_id, o.charged, o.uploaded_ms FROM objects o JOIN folders f ON f.pk = o.folder_pk \
         WHERE f.account_pk = ? AND o.declared = 0 AND o.uploader = ?",
    )
    .bind(account_pk)
    .bind(device.as_bytes().as_slice())
    .fetch_all(&mut *conn)
    .await?;
    // Its upload rounds go with it (`leftovers`): the device never signs in again.
    sqlx::query(
        "DELETE FROM upload_rounds WHERE device = ? \
         AND folder_pk IN (SELECT pk FROM folders WHERE account_pk = ?)",
    )
    .bind(device.as_bytes().as_slice())
    .bind(account_pk)
    .execute(&mut *conn)
    .await?;
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let since = now_ms.saturating_sub(usage::BUDGET_WINDOW_MS);
    let mut paid: BTreeMap<u64, u64> = BTreeMap::new();
    let mut keys = Vec::with_capacity(rows.len());
    for (folder, id, charged, uploaded_ms) in rows {
        let uploaded_ms = u64_of(uploaded_ms);
        if uploaded_ms > since {
            let minute = uploaded_ms - uploaded_ms % usage::MINUTE_MS;
            let entry = paid.entry(minute).or_default();
            *entry = entry.saturating_add(u64_of(charged));
        }
        if let (Some(folder), Some(id)) = (FolderId::from_slice(&folder), ObjectId::from_slice(&id))
        {
            keys.push(ObjectKey {
                account,
                folder,
                id,
            });
        }
    }
    sqlx::query(
        "DELETE FROM objects WHERE declared = 0 AND uploader = ? \
         AND folder_pk IN (SELECT pk FROM folders WHERE account_pk = ?)",
    )
    .bind(device.as_bytes().as_slice())
    .bind(account_pk)
    .execute(&mut *conn)
    .await?;
    for (minute, bytes) in paid {
        sqlx::query(
            "UPDATE budget_minutes SET bytes = MAX(0, bytes - ?) \
             WHERE account_pk = ? AND device = ? AND minute_ms = ?",
        )
        .bind(i64_of(bytes))
        .bind(account_pk)
        .bind(device.as_bytes().as_slice())
        .bind(i64_of(minute))
        .execute(&mut *conn)
        .await?;
    }
    usage::recount_pending(conn, account_pk).await?;
    Ok(keys)
}

/// `GET /folders/{folder}/objects/{id}`: the open file and its length.
pub async fn open(
    app: &App,
    session: &Session,
    folder: FolderId,
    id: ObjectId,
) -> ApiResult<(std::fs::File, u64)> {
    let mut conn = app.db.acquire().await?;
    let row = folders::find(&mut conn, session.account_pk, &folder)
        .await?
        .ok_or(ErrorCode::NotFound)?;
    let size: Option<i64> =
        sqlx::query_scalar("SELECT size FROM objects WHERE folder_pk = ? AND object_id = ?")
            .bind(row.pk)
            .bind(id.as_bytes().as_slice())
            .fetch_optional(&mut *conn)
            .await?;
    let size = size.ok_or(ErrorCode::NotFound)?;
    drop(conn);
    let key = ObjectKey {
        account: session.account,
        folder,
        id,
    };
    let store = app.store.clone();
    let file = tokio::task::spawn_blocking(move || store.open(&key))
        .await
        .map_err(|e| ApiError::internal(&e))?
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                // Deleted by the garbage collection between the row read and the open.
                ApiError::new(ErrorCode::NotFound)
            } else {
                ApiError::internal(&e)
            }
        })?;
    Ok((file, u64_of(size)))
}

/// The kind of a stored object byte, for callers outside this module.
pub fn object_kind(byte: i64) -> ObjectType {
    usage::kind_of(byte)
}
