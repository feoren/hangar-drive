//! Finding an account by its recovery device (ADR 0001, amendment 2026-12-15 "recovery with the
//! server address and the code"): whoever lost every device and the sheet's link still has the
//! printed code, which the recovery device's ID is derived from.
//!
//! The table `recovery_devices` mirrors the device logs: [`note_entries`] adds the recovery
//! devices an accepted entry lists, in the entry's transaction, and [`backfill`] reads the logs
//! that older servers accepted. A row also holds the tag of the device's sheet, which the device
//! that issued the code stores ([`put_tag`]) and the recovering app checks with the code.
//!
//! **The same device ID in two accounts:** the ID is public in its account's log, so another
//! account can list a copy of it. Both get a row and neither append fails, but [`find`] asks for
//! the device's signing key as well: the log admits a key only with a proof of possession over
//! its own account, which takes the code. So a copied ID is never an answer to the owner,
//! whichever account came first.
//!
//! No log line names a device or an account.

use hangar_drive_crypto::devicelog::{entry_hash, EntryKind, LogDevice, LogEntry};
use hangar_drive_protocol::api::{ErrorCode, RecoveryFindRequest, RecoveryFound, RecoveryTagPut};
use hangar_drive_protocol::ids::{AccountId, DeviceId, RecoveryTag};
use sqlx::SqliteConnection;

use crate::app::{account_by_pk, App};
use crate::db::{begin_write, Db};
use crate::error::{ApiError, ApiResult};
use crate::service::sessions::Session;

/// Set in `server_meta` once [`backfill`] has read the logs.
const FILLED_KEY: &str = "recovery_devices_filled";

/// The devices `entry` lists, if it lists any.
fn listed(entry: &LogEntry) -> &[LogDevice] {
    match &entry.kind {
        EntryKind::Create { devices } => devices,
        EntryKind::AddDevice(device) => std::slice::from_ref(device),
        EntryKind::RemoveDevice(_) | EntryKind::Rotate { .. } => &[],
    }
}

/// Adds a row for every recovery device the admitted log entries of an account list. Call it in
/// the transaction that stores them.
pub async fn note_entries<'a>(
    conn: &mut SqliteConnection,
    account_pk: i64,
    entries: impl IntoIterator<Item = &'a [u8]>,
) -> ApiResult<()> {
    for entry in entries {
        let entry = LogEntry::decode(entry)
            .map_err(|e| ApiError::internal(&format!("admitted log entry does not decode: {e}")))?;
        note(conn, account_pk, &entry).await?;
    }
    Ok(())
}

/// The rows of one entry; returns how many are new.
async fn note(
    conn: &mut SqliteConnection,
    account_pk: i64,
    entry: &LogEntry,
) -> Result<u64, sqlx::Error> {
    let mut added = 0;
    for device in listed(entry).iter().filter(|d| d.recovery) {
        added += sqlx::query(
            "INSERT INTO recovery_devices (device, sign_key, account_pk) VALUES (?, ?, ?) \
             ON CONFLICT (device, sign_key, account_pk) DO NOTHING",
        )
        .bind(device.id.as_bytes().as_slice())
        .bind(device.keys.sign.as_bytes().as_slice())
        .bind(account_pk)
        .execute(&mut *conn)
        .await?
        .rows_affected();
    }
    Ok(added)
}

/// Adds the recovery devices of accounts from before the table and returns how many rows it added.
/// Runs at the server's start before it answers anyone; one transaction with its marker, so it
/// happens once per database and an interrupted start repeats it whole.
///
/// The entries were verified when they were stored; one that no longer decodes is skipped with a
/// warning, since the accounts beside it must not lose the lookup (its own account fails at every
/// sign-in anyway).
pub async fn backfill(db: &Db) -> Result<u64, sqlx::Error> {
    let mut tx = begin_write(db).await?;
    let filled: Option<i64> = sqlx::query_scalar("SELECT 1 FROM server_meta WHERE key = ?")
        .bind(FILLED_KEY)
        .fetch_optional(&mut *tx)
        .await?;
    if filled.is_some() {
        return Ok(0);
    }
    let accounts: Vec<i64> = sqlx::query_scalar("SELECT pk FROM accounts ORDER BY pk")
        .fetch_all(&mut *tx)
        .await?;
    let (mut added, mut damaged) = (0u64, 0u64);
    for account_pk in accounts {
        let entries: Vec<Vec<u8>> =
            sqlx::query_scalar("SELECT entry FROM log_entries WHERE account_pk = ? ORDER BY idx")
                .bind(account_pk)
                .fetch_all(&mut *tx)
                .await?;
        for entry in &entries {
            match LogEntry::decode(entry) {
                Ok(entry) => added += note(&mut tx, account_pk, &entry).await?,
                Err(_) => damaged += 1,
            }
        }
    }
    sqlx::query("INSERT OR REPLACE INTO server_meta (key, value) VALUES (?, ?)")
        .bind(FILLED_KEY)
        .bind([1u8].as_slice())
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    if damaged > 0 {
        tracing::warn!(
            entries = damaged,
            "stored device log entries do not decode; their recovery devices cannot be found"
        );
    }
    Ok(added)
}

/// `POST /recovery/find`: the account of a recovery device, also of a removed one.
pub async fn find(app: &App, request: &RecoveryFindRequest) -> ApiResult<RecoveryFound> {
    /// Account ID, first log entry, tag.
    type Row = (Vec<u8>, Vec<u8>, Option<Vec<u8>>);
    // More than one row only where the code's holder listed it in two accounts; one fixed answer.
    let row: Option<Row> = sqlx::query_as(
        "SELECT a.id, e.entry, r.tag FROM recovery_devices r \
         JOIN accounts a ON a.pk = r.account_pk \
         JOIN log_entries e ON e.account_pk = r.account_pk AND e.idx = 1 \
         WHERE r.device = ? AND r.sign_key = ? ORDER BY r.pk LIMIT 1",
    )
    .bind(request.device.as_bytes().as_slice())
    .bind(request.key.as_bytes().as_slice())
    .fetch_optional(&app.db)
    .await?;
    let (account, first_entry, tag) = row.ok_or(ErrorCode::NotFound)?;
    Ok(RecoveryFound {
        server: app.server_id,
        account: AccountId::from_slice(&account)
            .ok_or_else(|| ApiError::internal(&"stored account ID has the wrong length"))?,
        genesis: entry_hash(1, None, &first_entry),
        tag: tag.as_deref().and_then(RecoveryTag::from_slice),
    })
}

/// `PUT /account/recovery-tag`: stores the tag of a current recovery device of the session's own
/// account, and only from the device that issued the log entry listing it. No one without the
/// code can check a tag, so a wrong one from another paired device would take a valid code out of
/// use for good (security review M2). The issuer made the code, which is the trust it needs.
///
/// Written once: the tag of a code never changes, so another one is a fault, not an update.
pub async fn put_tag(app: &App, session: &Session, request: &RecoveryTagPut) -> ApiResult<()> {
    let mut conn = app.db.acquire().await?;
    let account = account_by_pk(&mut conn, session.account_pk)
        .await?
        .ok_or(ErrorCode::NotFound)?;
    let state = app
        .states
        .get(&mut conn, account.pk, account.id, account.log_length)
        .await?;
    let recovery = state
        .device(&request.device)
        .filter(|d| d.recovery && d.is_current())
        .ok_or(ErrorCode::NotFound)?;
    let entry: Vec<u8> =
        sqlx::query_scalar("SELECT entry FROM log_entries WHERE account_pk = ? AND idx = ?")
            .bind(account.pk)
            .bind(i64::try_from(recovery.added_at).map_err(|e| ApiError::internal(&e))?)
            .fetch_one(&mut *conn)
            .await?;
    let entry = LogEntry::decode(&entry)
        .map_err(|e| ApiError::internal(&format!("stored log entry does not decode: {e}")))?;
    if entry.issuer != session.device {
        return Err(ErrorCode::Forbidden.into());
    }
    // Read first: a repeat takes no write lock.
    let mut stored = stored_tag(&mut conn, account.pk, &request.device).await?;
    drop(conn);
    if stored.is_none() {
        let mut tx = begin_write(&app.db).await?;
        sqlx::query(
            "INSERT INTO recovery_devices (device, sign_key, account_pk, tag) VALUES (?, ?, ?, ?) \
             ON CONFLICT (device, sign_key, account_pk) DO UPDATE SET tag = excluded.tag WHERE tag IS NULL",
        )
        .bind(request.device.as_bytes().as_slice())
        .bind(recovery.keys.sign.as_bytes().as_slice())
        .bind(account.pk)
        .bind(request.tag.as_bytes().as_slice())
        .execute(&mut *tx)
        .await?;
        stored = stored_tag(&mut tx, account.pk, &request.device).await?;
        tx.commit().await?;
    }
    if stored.as_deref() != Some(request.tag.as_bytes().as_slice()) {
        return Err(ErrorCode::AlreadyExists.into());
    }
    Ok(())
}

async fn stored_tag(
    conn: &mut SqliteConnection,
    account_pk: i64,
    device: &DeviceId,
) -> Result<Option<Vec<u8>>, sqlx::Error> {
    let tag: Option<Option<Vec<u8>>> =
        sqlx::query_scalar("SELECT tag FROM recovery_devices WHERE device = ? AND account_pk = ?")
            .bind(device.as_bytes().as_slice())
            .bind(account_pk)
            .fetch_optional(&mut *conn)
            .await?;
    Ok(tag.flatten())
}
