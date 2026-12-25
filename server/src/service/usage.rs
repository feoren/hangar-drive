//! Quota, upload budgets, the pin restore allowance and the disk reserve (ADR 0001, section 5,
//! "Quota and retained storage").
//!
//! - **Live bytes** are the padded sizes of the objects in the current heads of the account's
//!   folders that are not retired, kept as counters per folder and account and changed in the
//!   same transaction as every head. Chunks and file manifests (data) and directory nodes are
//!   counted apart, because directory nodes may use the headroom.
//! - **Upload check:** a data object must keep live data plus the uploading device's own
//!   uncommitted data within Q, and every object must keep all live bytes plus the device's own
//!   uncommitted bytes within Q + H. Counting only data against Q mirrors the commit check, and
//!   deletes (new directory nodes only) still succeed at a full quota while the headroom is
//!   free. Only the device's own uploads count (security review MEDIUM 3): otherwise one
//!   compromised device could upload a quota of garbage it never commits and lock every honest
//!   device out for 24 hours. What all devices together leave uncommitted is bounded by the
//!   account budget, since every upload pays it, and the commit check still holds live bytes to
//!   the quota. Removing a device deletes its uncommitted uploads at once
//!   ([`crate::service::objects::drop_uploads_of`]).
//! - **Commit check:** refused only if it raises data above Q or all live bytes above Q + H.
//! - **The charge:** an object counts its padded size, but at least [`MIN_OBJECT_CHARGE`] bytes,
//!   since on the disk it takes a block and an inode however small it is (ADR 0001, amendment
//!   2026-12-25). All of the above and below count the charge. It is a property of the object's
//!   row (`objects.charged`, migration `0009_object_charge.sql`), read for every charge and every
//!   release, so both are always the same; rows from before that migration count their size.
//! - **Budgets:** bytes made live per rolling 24 hours, per device and per account: uploads at
//!   upload, retained objects a commit revives at the commit. The device budget defaults to half
//!   the account budget ([`crate::config::Limits::for_quota`]), so one device never uses up the
//!   budget of the others.
//! - **Pin restore allowance:** revived objects in the tree of an admitted pin cost no budget up
//!   to P = Q + H per account in any rolling window W.
//! - **Running counters** (finding M4): uncommitted uploads are a counter per account, changed
//!   with every upload and declaration, and one per device in `device_pending`, kept by triggers
//!   on `objects` (migration `0004_device_uploads.sql`); budgets and the allowance are kept per minute, so no
//!   request sums over every upload of a day. A minute counts while it started within the
//!   window, so a byte leaves a rolling window at most a minute early.
//! - **The report** (`GET /account/usage`, ADR 0001, amendment 2026-12-03 "storage overview"):
//!   per folder its live bytes, its retained bytes and when they leave the retention window, by
//!   the rules of `service::retention`, read only. Retained bytes that one of the folder's
//!   newest heads up to the minimum count holds, or an anomaly pin, have no date ([`report`]).

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use hangar_drive_protocol::api::{
    AccountUsage, FolderUsage, FreeStep, FREE_STEP_MS, MAX_FREE_STEPS,
};
use hangar_drive_protocol::ids::{DeviceId, FolderId};
use hangar_drive_protocol::object::ObjectType;

use crate::app::{App, AppState, OwnedReportSlot};
use crate::config::Limits;
use crate::db::{i64_of, u64_of};
use crate::error::{ApiError, ApiResult, RETRY_SOON_S};
use crate::service::sessions::Session;

pub const BUDGET_WINDOW_MS: u64 = 86_400_000;
/// The least an object uploaded from now on counts for: one block of the usual file systems.
/// Stored with each row, so a later change of this number leaves stored objects as charged.
pub const MIN_OBJECT_CHARGE: u64 = 4096;

/// What an upload of `size` bytes counts for; the row's `charged` column gives the same.
pub fn charge_of(size: u64) -> u64 {
    size.max(MIN_OBJECT_CHARGE)
}

/// Width of one budget and allowance counter.
pub const MINUTE_MS: u64 = 60_000;

fn minute_of(ms: u64) -> u64 {
    ms - ms % MINUTE_MS
}

/// Data (chunks and manifests) and directory node bytes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Bytes {
    pub data: u64,
    pub dir: u64,
}

impl Bytes {
    pub fn all(&self) -> u64 {
        self.data.saturating_add(self.dir)
    }

    pub fn of(kind: ObjectType, size: u64) -> Self {
        if kind == ObjectType::DirectoryNode {
            Self { data: 0, dir: size }
        } else {
            Self { data: size, dir: 0 }
        }
    }

    pub fn add(&mut self, other: Bytes) {
        self.data = self.data.saturating_add(other.data);
        self.dir = self.dir.saturating_add(other.dir);
    }
}

/// The object type of a stored `kind` byte; unknown bytes never pass the upload check.
pub fn kind_of(byte: i64) -> ObjectType {
    u8::try_from(byte)
        .ok()
        .and_then(|b| ObjectType::from_byte(b).ok())
        .unwrap_or(ObjectType::Chunk)
}

pub async fn live(conn: &mut sqlx::SqliteConnection, account_pk: i64) -> ApiResult<Bytes> {
    let (data, dir): (i64, i64) =
        sqlx::query_as("SELECT live_data_bytes, live_dir_bytes FROM accounts WHERE pk = ?")
            .bind(account_pk)
            .fetch_one(&mut *conn)
            .await?;
    Ok(Bytes {
        data: u64_of(data),
        dir: u64_of(dir),
    })
}

/// Uploads no commit has declared yet (a running counter).
pub async fn pending(conn: &mut sqlx::SqliteConnection, account_pk: i64) -> ApiResult<Bytes> {
    let (data, dir): (i64, i64) =
        sqlx::query_as("SELECT pending_data_bytes, pending_dir_bytes FROM accounts WHERE pk = ?")
            .bind(account_pk)
            .fetch_one(&mut *conn)
            .await?;
    Ok(Bytes {
        data: u64_of(data),
        dir: u64_of(dir),
    })
}

/// Uncommitted uploads of one device of the account (a running counter kept by triggers).
pub async fn device_pending(
    conn: &mut sqlx::SqliteConnection,
    account_pk: i64,
    device: &DeviceId,
) -> ApiResult<Bytes> {
    let row: Option<(i64, i64)> = sqlx::query_as(
        "SELECT data_bytes, dir_bytes FROM device_pending WHERE account_pk = ? AND device = ?",
    )
    .bind(account_pk)
    .bind(device.as_bytes().as_slice())
    .fetch_optional(&mut *conn)
    .await?;
    Ok(row.map_or_else(Bytes::default, |(data, dir)| Bytes {
        data: u64_of(data),
        dir: u64_of(dir),
    }))
}

/// Adds (`sign` 1) or removes (`sign` -1) uncommitted bytes.
pub async fn shift_pending(
    conn: &mut sqlx::SqliteConnection,
    account_pk: i64,
    bytes: Bytes,
    sign: i64,
) -> ApiResult<()> {
    sqlx::query(
        "UPDATE accounts SET pending_data_bytes = MAX(0, pending_data_bytes + ?), \
         pending_dir_bytes = MAX(0, pending_dir_bytes + ?) WHERE pk = ?",
    )
    .bind(sign.saturating_mul(i64_of(bytes.data)))
    .bind(sign.saturating_mul(i64_of(bytes.dir)))
    .bind(account_pk)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Sets the counters of uncommitted bytes, per account and per device, from the objects
/// themselves. The garbage collection, the purges and a device removal call it after they
/// delete objects, so the counters never drift for long.
pub async fn recount_pending(conn: &mut sqlx::SqliteConnection, account_pk: i64) -> ApiResult<()> {
    sqlx::query("DELETE FROM device_pending WHERE account_pk = ?")
        .bind(account_pk)
        .execute(&mut *conn)
        .await?;
    sqlx::query(
        "INSERT INTO device_pending (account_pk, device, data_bytes, dir_bytes) \
         SELECT f.account_pk, o.uploader, \
                COALESCE(SUM(CASE WHEN o.kind <> 3 THEN o.charged ELSE 0 END), 0), \
                COALESCE(SUM(CASE WHEN o.kind = 3 THEN o.charged ELSE 0 END), 0) \
         FROM objects o JOIN folders f ON f.pk = o.folder_pk \
         WHERE f.account_pk = ? AND o.declared = 0 AND o.uploader IS NOT NULL \
         GROUP BY f.account_pk, o.uploader",
    )
    .bind(account_pk)
    .execute(&mut *conn)
    .await?;
    sqlx::query(
        "UPDATE accounts SET \
           pending_data_bytes = (SELECT COALESCE(SUM(o.charged), 0) FROM objects o JOIN folders f ON f.pk = o.folder_pk \
                                 WHERE f.account_pk = accounts.pk AND o.declared = 0 AND o.kind <> 3), \
           pending_dir_bytes = (SELECT COALESCE(SUM(o.charged), 0) FROM objects o JOIN folders f ON f.pk = o.folder_pk \
                                WHERE f.account_pk = accounts.pk AND o.declared = 0 AND o.kind = 3) \
         WHERE pk = ?",
    )
    .bind(account_pk)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// The upload check (module docs); `pending` is the uploading device's own uncommitted bytes.
pub fn upload_fits(limits: &Limits, live: Bytes, pending: Bytes, new: Bytes) -> bool {
    let all = live
        .all()
        .saturating_add(pending.all())
        .saturating_add(new.all());
    if all > limits.pin_cap() {
        return false;
    }
    new.data == 0
        || live
            .data
            .saturating_add(pending.data)
            .saturating_add(new.data)
            <= limits.quota
}

/// The commit check (module docs).
pub fn commit_fits(limits: &Limits, before: Bytes, after: Bytes) -> bool {
    let data_ok = after.data <= before.data || after.data <= limits.quota;
    let all_ok = after.all() <= before.all() || after.all() <= limits.pin_cap();
    data_ok && all_ok
}

/// Which budget an upload or revival would exceed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BudgetHit {
    Device,
    Account,
}

/// Bytes the device and the account made live in the rolling 24 hours.
pub async fn budget_used(
    conn: &mut sqlx::SqliteConnection,
    account_pk: i64,
    device: &DeviceId,
    now_ms: u64,
) -> ApiResult<(u64, u64)> {
    let since = i64_of(now_ms.saturating_sub(BUDGET_WINDOW_MS));
    let (device_used, account_used): (i64, i64) = sqlx::query_as(
        "SELECT COALESCE(SUM(CASE WHEN device = ? THEN bytes ELSE 0 END), 0), COALESCE(SUM(bytes), 0) \
         FROM budget_minutes WHERE account_pk = ? AND minute_ms > ?",
    )
    .bind(device.as_bytes().as_slice())
    .bind(account_pk)
    .bind(since)
    .fetch_one(&mut *conn)
    .await?;
    Ok((u64_of(device_used), u64_of(account_used)))
}

/// Checks and records `bytes` made live by `device`. On a hit nothing is recorded; the caller
/// rolls back and raises the notice in a transaction of its own.
pub async fn charge_budget(
    conn: &mut sqlx::SqliteConnection,
    limits: &Limits,
    account_pk: i64,
    device: &DeviceId,
    bytes: u64,
    now_ms: u64,
) -> ApiResult<Result<(), BudgetHit>> {
    if bytes == 0 {
        return Ok(Ok(()));
    }
    let (device_used, account_used) = budget_used(conn, account_pk, device, now_ms).await?;
    if device_used.saturating_add(bytes) > limits.device_budget {
        return Ok(Err(BudgetHit::Device));
    }
    if account_used.saturating_add(bytes) > limits.account_budget {
        return Ok(Err(BudgetHit::Account));
    }
    sqlx::query(
        "INSERT INTO budget_minutes (account_pk, device, minute_ms, bytes) VALUES (?, ?, ?, ?) \
         ON CONFLICT (account_pk, minute_ms, device) DO UPDATE SET bytes = bytes + excluded.bytes",
    )
    .bind(account_pk)
    .bind(device.as_bytes().as_slice())
    .bind(i64_of(minute_of(now_ms)))
    .bind(i64_of(bytes))
    .execute(&mut *conn)
    .await?;
    Ok(Ok(()))
}

/// What of `bytes` (revived from an admitted pin's tree) the allowance still covers; records it.
pub async fn take_allowance(
    conn: &mut sqlx::SqliteConnection,
    limits: &Limits,
    account_pk: i64,
    bytes: u64,
    now_ms: u64,
) -> ApiResult<u64> {
    if bytes == 0 {
        return Ok(0);
    }
    let since = i64_of(now_ms.saturating_sub(limits.retention_ms));
    let used: i64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(bytes), 0) FROM allowance_minutes WHERE account_pk = ? AND minute_ms > ?",
    )
    .bind(account_pk)
    .bind(since)
    .fetch_one(&mut *conn)
    .await?;
    let free = limits.pin_cap().saturating_sub(u64_of(used));
    let covered = free.min(bytes);
    if covered > 0 {
        sqlx::query(
            "INSERT INTO allowance_minutes (account_pk, minute_ms, bytes) VALUES (?, ?, ?) \
             ON CONFLICT (account_pk, minute_ms) DO UPDATE SET bytes = bytes + excluded.bytes",
        )
        .bind(account_pk)
        .bind(i64_of(minute_of(now_ms)))
        .bind(i64_of(covered))
        .execute(&mut *conn)
        .await?;
    }
    Ok(covered)
}

/// Whether the disk is below its reserve. `None` from the platform counts as enough space.
/// Bytes that uploads in flight announced but have not written yet count as used (finding M5).
pub fn below_disk_reserve(app: &App) -> bool {
    !disk_has_room(app, 0)
}

/// Whether `extra` more bytes keep the disk above its reserve, counting the bytes uploads in
/// flight still write, and enough file entries are free ([`entries_short`]).
pub fn disk_has_room(app: &App, extra: u64) -> bool {
    let bytes = app.disk.available().is_none_or(|free| {
        free.saturating_sub(app.staging.outstanding())
            .saturating_sub(extra)
            >= app.limits.disk_reserve
    });
    bytes && !entries_short(app)
}

/// Whether the file system is below its reserve of file entries (inodes). Without them the
/// database cannot make its files either, however many bytes are free. An operator who switched
/// the disk reserve off (0) has switched this off as well.
pub fn entries_short(app: &App) -> bool {
    app.limits.disk_reserve > 0 && app.disk.entries().is_some_and(|e| e.below_reserve())
}

/// Moves a folder's live bytes into or out of the account's (retire, bring back, purge).
pub async fn shift_account_live(
    conn: &mut sqlx::SqliteConnection,
    account_pk: i64,
    data: i64,
    dir: i64,
) -> ApiResult<()> {
    sqlx::query(
        "UPDATE accounts SET live_data_bytes = MAX(0, live_data_bytes + ?), live_dir_bytes = MAX(0, live_dir_bytes + ?) WHERE pk = ?",
    )
    .bind(data)
    .bind(dir)
    .bind(account_pk)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Raises the account's count of folder removals (migration 0006), in the transaction that
/// deletes folders of the account. An upload in flight compares it before and after putting its
/// file in place (`service::objects::store`).
pub async fn count_folder_removal(
    conn: &mut sqlx::SqliteConnection,
    account_pk: i64,
) -> ApiResult<()> {
    sqlx::query("UPDATE accounts SET folder_removals = folder_removals + 1 WHERE pk = ?")
        .bind(account_pk)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// The account's count of folder removals; `None` once the account is gone.
pub async fn folder_removals(
    conn: &mut sqlx::SqliteConnection,
    account_pk: i64,
) -> ApiResult<Option<i64>> {
    Ok(
        sqlx::query_scalar("SELECT folder_removals FROM accounts WHERE pk = ?")
            .bind(account_pk)
            .fetch_optional(&mut *conn)
            .await?,
    )
}

/// What holds a group of a folder's retained bytes, for [`free_steps`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hold {
    /// Until the retention window ends at this time; `None` when it has ended already and the
    /// next garbage collection removes them.
    Window(Option<u64>),
    /// Without a date: the minimum count or an anomaly pin.
    Kept,
}

/// The end of the UTC day that holds `ms`, or `ms` itself when it is such an end.
fn day_end(ms: u64) -> u64 {
    ms.div_ceil(FREE_STEP_MS).saturating_mul(FREE_STEP_MS)
}

/// A folder's free steps and kept bytes from its groups of retained bytes: one step per day,
/// earliest first; bytes whose window has ended count to the current day. Beyond
/// [`MAX_FREE_STEPS`] steps the rest is merged into the last, so the reply stays bounded
/// whatever retention the operator sets.
pub fn free_steps(groups: &[(Hold, u64)], now_ms: u64) -> (Vec<FreeStep>, u64) {
    let mut days: BTreeMap<u64, u64> = BTreeMap::new();
    let mut kept = 0u64;
    for (hold, bytes) in groups {
        match hold {
            Hold::Kept => kept = kept.saturating_add(*bytes),
            Hold::Window(end) => {
                let day = day_end(end.unwrap_or(now_ms).max(now_ms));
                let slot = days.entry(day).or_default();
                *slot = slot.saturating_add(*bytes);
            }
        }
    }
    let mut steps: Vec<FreeStep> = days
        .into_iter()
        .filter(|(_, bytes)| *bytes > 0)
        .map(|(by_ms, bytes)| FreeStep { by_ms, bytes })
        .collect();
    if steps.len() > MAX_FREE_STEPS {
        let tail = steps.split_off(MAX_FREE_STEPS - 1);
        let bytes = tail
            .iter()
            .fold(0u64, |sum, step| sum.saturating_add(step.bytes));
        let by_ms = tail.last().map_or(0, |step| step.by_ms);
        steps.push(FreeStep { by_ms, bytes });
    }
    (steps, kept)
}

/// One group of a folder's retained objects with what can hold them (module docs).
struct Group {
    folder_pk: i64,
    /// The highest sequence of a head that dropped them; `None` for objects that only a side
    /// commit added.
    last_drop: Option<u64>,
    /// The latest time a side commit that added them was superseded.
    side_ms: Option<u64>,
    /// An admitted anomaly pin holds them.
    pinned: bool,
    bytes: u64,
}

/// What holds one group of a folder whose newest head has sequence `seq`: a pin, or one of the
/// newest `min` heads (the minimum count keeps them for as long as they stay that new), else
/// the latest window of a head or side commit that held them.
fn hold_of(
    group: &Group,
    seq: u64,
    min: u64,
    window: u64,
    superseded: &BTreeMap<(i64, u64), u64>,
) -> Hold {
    if group.pinned {
        return Hold::Kept;
    }
    // The last head that held them is the one before the head that dropped them.
    let holder = group.last_drop.map(|drop| drop.saturating_sub(1));
    if holder.is_some_and(|h| h > 0 && h.saturating_add(min) > seq) {
        return Hold::Kept;
    }
    let head_end = holder
        .and_then(|h| superseded.get(&(group.folder_pk, h)))
        .map(|at| at.saturating_add(window));
    let side_end = group.side_ms.map(|at| at.saturating_add(window));
    Hold::Window(head_end.max(side_end))
}

/// Whether an admitted pin of the object's folder holds the object `o`, as SQL over `o.pk`
/// and `o.folder_pk`; a macro, so the queries stay literal strings.
macro_rules! pinned_sql {
    () => {
        "EXISTS (SELECT 1 FROM pins p JOIN refs r ON r.object_pk = o.pk \
         WHERE p.folder_pk = o.folder_pk AND p.lapsed_ms IS NULL \
           AND r.added_seq <= p.seq AND (r.dropped_seq IS NULL OR r.dropped_seq > p.seq))"
    };
}

/// Storage reports the whole server makes at once ([`App::reports`]).
pub const REPORTS_AT_ONCE: usize = 2;
/// How long a report waits for one of the server's slots before it is refused.
const REPORT_WAIT: Duration = Duration::from_secs(10);

/// One row per folder of the account: its key, ID, newest sequence, when it was retired and
/// its live bytes.
type FolderRow = (i64, Vec<u8>, i64, Option<i64>, i64);

/// A retired folder's retained bytes: whether an anomaly pin holds them, and how many.
type RetiredGroup = (bool, u64);

/// `rows` by the folder each belongs to, so a folder's share is found once and not by a scan
/// over every row of the account per folder (security review M1).
fn by_folder<T>(rows: impl IntoIterator<Item = (i64, T)>) -> BTreeMap<i64, Vec<T>> {
    let mut out: BTreeMap<i64, Vec<T>> = BTreeMap::new();
    for (folder_pk, row) in rows {
        out.entry(folder_pk).or_default().push(row);
    }
    out
}

/// `GET /account/usage`: the session's own account as the server counts it, read only (module
/// docs). The account comes from the session alone, and the reply names folders by ID only.
///
/// Each report reads every retained object of the account (security review M1), so an account
/// makes one at a time, a second is refused at once, and the server makes at most
/// [`REPORTS_AT_ONCE`]; a report that waits longer than [`REPORT_WAIT`] for its turn is
/// refused. The connection goes back to the pool before the folders are tallied, and the tally
/// runs on a blocking thread, since an account with a long history has many groups. Reports are
/// not cached: the rate limit and these slots bound the work, and a cached report would show a
/// folder the person just removed or filled as it was.
///
/// The reads run in a task of their own that holds both slots (security re-check N1): a client
/// that goes away drops the request, but SQLite finishes the statement under way and keeps its
/// pooled connection until then, so slots tied to the request would be free while the work goes
/// on, and an account that cuts its reports off could take several connections from everyone.
pub async fn report(app: &AppState, session: &Session) -> ApiResult<AccountUsage> {
    let account_pk = session.account_pk;
    let Some(own) = OwnedReportSlot::take(app, account_pk) else {
        return Err(ApiError::rate_limited(Some(RETRY_SOON_S)));
    };
    let permit = tokio::time::timeout(REPORT_WAIT, app.reports.clone().acquire_owned())
        .await
        .map_err(|_| ApiError::rate_limited(None))?
        .map_err(|e| ApiError::internal(&e))?;
    let app = Arc::clone(app);
    tokio::spawn(async move {
        let _own = own;
        let _permit = permit;
        if let Some(hook) = &app.hooks.usage_report {
            hook().await;
        }
        make_report(&app, account_pk).await
    })
    .await
    .map_err(|e| ApiError::internal(&e))?
}

/// The report of the account (see [`report`]), made while its slots are held.
async fn make_report(app: &App, account_pk: i64) -> ApiResult<AccountUsage> {
    let now = app.now_ms();
    let limits = app.limits;
    let mut conn = app.db.acquire().await?;
    let live_all = live(&mut conn, account_pk).await?;
    let folders: Vec<FolderRow> = sqlx::query_as(
        "SELECT pk, id, seq, retired_ms, live_data_bytes + live_dir_bytes FROM folders \
         WHERE account_pk = ?",
    )
    .bind(account_pk)
    .fetch_all(&mut *conn)
    .await?;
    // When each head was superseded: its window ends W later.
    let heads: Vec<(i64, i64, i64)> = sqlx::query_as(
        "SELECT c.folder_pk, c.seq, c.superseded_ms FROM commits c \
         JOIN folders f ON f.pk = c.folder_pk \
         WHERE f.account_pk = ? AND c.role = 'head' AND c.superseded_ms IS NOT NULL",
    )
    .bind(account_pk)
    .fetch_all(&mut *conn)
    .await?;
    let superseded: BTreeMap<(i64, u64), u64> = heads
        .into_iter()
        .map(|(folder, seq, at)| ((folder, u64_of(seq)), u64_of(at)))
        .collect();
    // Declared objects of folders that are not retired and that no current tree holds, grouped
    // by what can hold them, so the reply costs one row per head and not one per object.
    // Uploads no commit declared yet are not retained data.
    type GroupRow = (i64, Option<i64>, Option<i64>, i64, i64);
    let rows: Vec<GroupRow> = sqlx::query_as(concat!(
        "SELECT d.folder_pk, d.last_drop, d.side_ms, d.pinned, SUM(d.size) FROM ( \
           SELECT o.folder_pk AS folder_pk, o.charged AS size, \
             (SELECT MAX(r.dropped_seq) FROM refs r WHERE r.object_pk = o.pk) AS last_drop, \
             (SELECT MAX(c.superseded_ms) FROM side_refs s JOIN commits c ON c.pk = s.commit_pk \
                WHERE s.object_pk = o.pk) AS side_ms, ",
        pinned_sql!(),
        " AS pinned \
           FROM objects o JOIN folders f ON f.pk = o.folder_pk \
           WHERE f.account_pk = ? AND f.retired_ms IS NULL AND o.declared = 1 \
             AND NOT EXISTS (SELECT 1 FROM refs r WHERE r.object_pk = o.pk AND r.dropped_seq IS NULL) \
         ) d GROUP BY d.folder_pk, d.last_drop, d.side_ms, d.pinned"
    ))
    .bind(account_pk)
    .fetch_all(&mut *conn)
    .await?;
    let groups = by_folder(rows.into_iter().map(
        |(folder_pk, last_drop, side_ms, pinned, bytes)| {
            let group = Group {
                folder_pk,
                last_drop: last_drop.map(u64_of),
                side_ms: side_ms.map(u64_of),
                pinned: pinned != 0,
                bytes: u64_of(bytes),
            };
            (folder_pk, group)
        },
    ));
    // A retired folder's whole tree is retained until the window after its retirement ends.
    let retired_rows: Vec<(i64, i64, i64)> = sqlx::query_as(concat!(
        "SELECT d.folder_pk, d.pinned, SUM(d.size) FROM ( \
           SELECT o.folder_pk AS folder_pk, o.charged AS size, ",
        pinned_sql!(),
        " AS pinned \
           FROM objects o JOIN folders f ON f.pk = o.folder_pk \
           WHERE f.account_pk = ? AND f.retired_ms IS NOT NULL AND o.declared = 1 \
         ) d GROUP BY d.folder_pk, d.pinned"
    ))
    .bind(account_pk)
    .fetch_all(&mut *conn)
    .await?;
    drop(conn);
    let retired = by_folder(
        retired_rows
            .into_iter()
            .map(|(folder_pk, pinned, bytes)| (folder_pk, (pinned != 0, u64_of(bytes)))),
    );
    let tables = Tables {
        folders,
        superseded,
        groups,
        retired,
    };
    let window = limits.retention_ms;
    let min = u64::from(limits.min_commits);
    let out = tokio::task::spawn_blocking(move || folder_usages(tables, window, min, now))
        .await
        .map_err(|e| ApiError::internal(&e))?;
    Ok(AccountUsage {
        quota_bytes: limits.quota,
        live_bytes: live_all.all(),
        retention_days: u32::try_from(window / FREE_STEP_MS).unwrap_or(u32::MAX),
        min_commits: limits.min_commits,
        folders: out,
    })
}

/// What [`report`] read, with the groups of retained bytes by folder.
struct Tables {
    folders: Vec<FolderRow>,
    /// When each head was superseded, by folder and sequence.
    superseded: BTreeMap<(i64, u64), u64>,
    /// Retained groups of folders that are not retired.
    groups: BTreeMap<i64, Vec<Group>>,
    /// Retained bytes of retired folders.
    retired: BTreeMap<i64, Vec<RetiredGroup>>,
}

/// Each folder's live and retained bytes and when they come free, for a retention window of
/// `window` ms and a minimum count of `min` heads; folders that hold nothing are left out.
fn folder_usages(tables: Tables, window: u64, min: u64, now: u64) -> Vec<FolderUsage> {
    let Tables {
        folders,
        superseded,
        groups,
        retired,
    } = tables;
    let mut out = Vec::new();
    for (folder_pk, id, seq, retired_ms, live_bytes) in folders {
        let Some(folder) = FolderId::from_slice(&id) else {
            continue;
        };
        let held: Vec<(Hold, u64)> = match retired_ms {
            Some(at) => retired
                .get(&folder_pk)
                .into_iter()
                .flatten()
                .map(|(pinned, bytes)| {
                    let hold = if *pinned {
                        Hold::Kept
                    } else {
                        Hold::Window(Some(u64_of(at).saturating_add(window)))
                    };
                    (hold, *bytes)
                })
                .collect(),
            None => groups
                .get(&folder_pk)
                .into_iter()
                .flatten()
                .map(|g| (hold_of(g, u64_of(seq), min, window, &superseded), g.bytes))
                .collect(),
        };
        let retained = held
            .iter()
            .fold(0u64, |sum, (_, bytes)| sum.saturating_add(*bytes));
        let live_bytes = if retired_ms.is_some() {
            0
        } else {
            u64_of(live_bytes)
        };
        if live_bytes == 0 && retained == 0 {
            continue;
        }
        let (frees, kept_bytes) = free_steps(&held, now);
        out.push(FolderUsage {
            folder,
            live_bytes,
            retained_bytes: retained,
            retired: retired_ms.is_some(),
            frees,
            kept_bytes,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn limits() -> Limits {
        let mut l = Limits::for_quota(1000);
        l.headroom = 100;
        l
    }

    fn data(n: u64) -> Bytes {
        Bytes { data: n, dir: 0 }
    }

    fn dir(n: u64) -> Bytes {
        Bytes { data: 0, dir: n }
    }

    #[test]
    fn uploads_of_data_stop_at_the_quota_and_directory_nodes_use_the_headroom() {
        let l = limits();
        assert!(upload_fits(&l, data(900), data(50), data(50)));
        assert!(!upload_fits(&l, data(900), data(50), data(51)));
        assert!(upload_fits(&l, data(1000), dir(50), dir(50)));
        assert!(!upload_fits(&l, data(1000), dir(50), dir(51)));
        // Directory bytes do not take room from data below the quota, but the total is capped.
        assert!(upload_fits(
            &l,
            Bytes { data: 900, dir: 90 },
            Bytes::default(),
            data(100)
        ));
        assert!(!upload_fits(
            &l,
            Bytes {
                data: 900,
                dir: 101
            },
            Bytes::default(),
            data(100)
        ));
    }

    #[test]
    fn commits_that_do_not_raise_live_bytes_always_pass() {
        let l = limits();
        let full = Bytes {
            data: 1200,
            dir: 50,
        };
        assert!(commit_fits(
            &l,
            full,
            Bytes {
                data: 1100,
                dir: 60
            }
        ));
        assert!(!commit_fits(&l, data(900), data(1001)));
        assert!(commit_fits(&l, data(900), data(1000)));
        assert!(!commit_fits(
            &l,
            Bytes {
                data: 1000,
                dir: 90
            },
            Bytes {
                data: 1000,
                dir: 101
            }
        ));
        assert!(commit_fits(
            &l,
            Bytes {
                data: 1000,
                dir: 90
            },
            Bytes {
                data: 1000,
                dir: 100
            }
        ));
    }

    #[test]
    fn free_steps_are_one_per_day_and_ended_windows_count_to_today() {
        let day = FREE_STEP_MS;
        let now = 10 * day + 5;
        let (steps, kept) = free_steps(
            &[
                (Hold::Window(Some(12 * day + 1)), 30),
                (Hold::Window(Some(12 * day + 9)), 20),
                (Hold::Window(Some(3 * day)), 7),
                (Hold::Window(None), 3),
                (Hold::Kept, 40),
                (Hold::Window(Some(20 * day)), 0),
            ],
            now,
        );
        assert_eq!(
            steps,
            [
                FreeStep {
                    by_ms: 11 * day,
                    bytes: 10
                },
                FreeStep {
                    by_ms: 13 * day,
                    bytes: 50
                },
            ]
        );
        assert_eq!(kept, 40);
    }

    #[test]
    fn free_steps_stay_bounded_and_keep_every_byte() {
        let day = FREE_STEP_MS;
        let last = MAX_FREE_STEPS as u64 + 50;
        let groups: Vec<(Hold, u64)> = (1..=last)
            .map(|d| (Hold::Window(Some(d * day)), 1))
            .collect();
        let (steps, _) = free_steps(&groups, 0);
        assert_eq!(steps.len(), MAX_FREE_STEPS);
        assert_eq!(steps.iter().map(|s| s.bytes).sum::<u64>(), last);
        assert_eq!(steps.last().map(|s| s.by_ms), Some(last * day));
        assert!(steps.windows(2).all(|w| w[0].by_ms < w[1].by_ms));
    }

    #[test]
    fn rows_are_grouped_by_their_folder_in_their_order() {
        let grouped = by_folder([(2, "b1"), (1, "a1"), (2, "b2"), (3, "c1"), (1, "a2")]);
        assert_eq!(
            grouped.into_iter().collect::<Vec<_>>(),
            [
                (1, vec!["a1", "a2"]),
                (2, vec!["b1", "b2"]),
                (3, vec!["c1"]),
            ]
        );
        assert!(by_folder::<u8>([]).is_empty());
    }

    #[test]
    fn each_folder_counts_only_its_own_groups() {
        let day = FREE_STEP_MS;
        let window = 30 * day;
        let now = 100 * day;
        let id = |n: u8| FolderId::from_bytes([n; 16]);
        let group = |folder_pk, bytes| Group {
            folder_pk,
            last_drop: None,
            side_ms: Some(now),
            pinned: false,
            bytes,
        };
        let tables = Tables {
            folders: vec![
                (1, id(1).as_bytes().to_vec(), 5, None, 1_000),
                (2, id(2).as_bytes().to_vec(), 5, None, 2_000),
                (3, id(3).as_bytes().to_vec(), 5, Some(i64_of(now)), 3_000),
                // Holds nothing: left out.
                (4, id(4).as_bytes().to_vec(), 5, None, 0),
            ],
            superseded: BTreeMap::new(),
            groups: by_folder([(1, group(1, 10)), (2, group(2, 20)), (1, group(1, 5))]),
            retired: by_folder([(3, (false, 70)), (3, (true, 8))]),
        };
        let out = folder_usages(tables, window, 10, now);
        let summary: Vec<(FolderId, u64, u64, u64, bool)> = out
            .iter()
            .map(|f| {
                (
                    f.folder,
                    f.live_bytes,
                    f.retained_bytes,
                    f.kept_bytes,
                    f.retired,
                )
            })
            .collect();
        assert_eq!(
            summary,
            [
                (id(1), 1_000, 15, 0, false),
                (id(2), 2_000, 20, 0, false),
                // A retired folder's live bytes are no longer live; its pinned share is kept.
                (id(3), 0, 78, 8, true),
            ]
        );
        assert_eq!(
            out[2].frees,
            [FreeStep {
                by_ms: day_end(now + window),
                bytes: 70
            }]
        );
    }

    #[test]
    fn the_newest_heads_and_pins_keep_bytes_without_a_date() {
        let window = 30 * FREE_STEP_MS;
        let superseded: BTreeMap<(i64, u64), u64> =
            [((1, 4), 1_000), ((1, 8), 2_000)].into_iter().collect();
        let group = |last_drop, side_ms, pinned| Group {
            folder_pk: 1,
            last_drop,
            side_ms,
            pinned,
            bytes: 1,
        };
        // Dropped by head 5: head 4 held them last, superseded at 1000.
        assert_eq!(
            hold_of(&group(Some(5), None, false), 20, 10, window, &superseded),
            Hold::Window(Some(1_000 + window))
        );
        // Head 8 is one of the 10 newest of 12: the minimum count keeps it.
        assert_eq!(
            hold_of(&group(Some(9), None, false), 12, 10, window, &superseded),
            Hold::Kept
        );
        assert_eq!(
            hold_of(&group(Some(5), None, true), 20, 10, window, &superseded),
            Hold::Kept
        );
        // A later side commit holds them longer.
        assert_eq!(
            hold_of(
                &group(Some(5), Some(5_000), false),
                20,
                10,
                window,
                &superseded
            ),
            Hold::Window(Some(5_000 + window))
        );
        // Only a side commit added them.
        assert_eq!(
            hold_of(&group(None, Some(7), false), 20, 10, window, &superseded),
            Hold::Window(Some(7 + window))
        );
        // A holder whose window is gone: the next collection removes them.
        assert_eq!(
            hold_of(&group(Some(3), None, false), 20, 10, window, &superseded),
            Hold::Window(None)
        );
    }
}
