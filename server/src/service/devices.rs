//! Last seen per device (ADR 0001, amendment 2026-11-29 "last seen per device"): the start of the
//! UTC hour of each device's last admitted call with a session, for the device list ("last seen
//! ... ago", the hint about a device not seen for long). Only the display reads it.
//!
//! **No write per call:** the session check reads the stored hour in the query it makes anyway
//! (`sessions::authenticate` joins `device_seen`), and only a call in a later hour than the
//! stored one starts a write ([`note_call`]). That write runs beside the call, in the writer
//! queue like every other write, so the call never waits for it; while it is under way, further
//! calls of the same device start none ([`SeenWrites`]). The statement itself changes the row
//! only to a later hour, so two servers or a race at the turn of the hour still write one value.
//!
//! **Removed devices:** the removal deletes the row in its transaction (`devicelog::append`).
//! A write already under way inserts only while the call's session still exists, and the
//! removal deletes the sessions in that same transaction, so no row comes back for a removed
//! device. The list keeps only devices the verified log lists as current in any case.
//!
//! **Data:** the rounded time and nothing else; no address, no user agent.

use std::collections::HashSet;
use std::sync::Mutex;

use hangar_drive_protocol::api::{DeviceSeen, DevicesSeen, ErrorCode, LAST_SEEN_PRECISION_MS};
use hangar_drive_protocol::ids::DeviceId;
use sqlx::SqliteConnection;

use crate::app::{account_by_pk, App, AppState};
use crate::db::{begin_write, i64_of, u64_of};
use crate::error::ApiResult;
use crate::service::sessions::Session;

/// The start of the hour of `ms`: what the server stores and shows.
pub const fn hour_of(ms: u64) -> u64 {
    ms - ms % LAST_SEEN_PRECISION_MS
}

/// The hour to store for a call at `now_ms` of a device whose stored hour is `stored`, or `None`
/// when the stored one is that hour already (or later, after the clock went back).
pub fn due(stored: Option<u64>, now_ms: u64) -> Option<u64> {
    let hour = hour_of(now_ms);
    match stored {
        Some(stored) if stored >= hour => None,
        _ => Some(hour),
    }
}

/// The devices whose last seen write is under way in this process.
#[derive(Default)]
pub struct SeenWrites(Mutex<HashSet<(i64, DeviceId)>>);

impl SeenWrites {
    /// Claims the write of a device; false while one is under way.
    fn claim(&self, key: (i64, DeviceId)) -> bool {
        self.0
            .lock()
            .map(|mut set| set.insert(key))
            .unwrap_or(false)
    }

    fn release(&self, key: &(i64, DeviceId)) {
        if let Ok(mut set) = self.0.lock() {
            set.remove(key);
        }
    }
}

/// Notes an admitted call of `session`: when its device was last seen in an earlier hour, stores
/// this hour in the background. Returns at once.
pub fn note_call(app: &AppState, session: &Session) {
    let Some(hour) = due(session.last_seen_ms, app.now_ms()) else {
        return;
    };
    let key = (session.account_pk, session.device);
    if !app.seen_writes.claim(key) {
        return;
    }
    let app = app.clone();
    let token_hash = session.token_hash;
    tokio::spawn(async move {
        if let Err(error) = record_seen(&app, key.0, &key.1, &token_hash, hour).await {
            // Only the display misses an hour; the next call tries again.
            tracing::warn!(code = ?error.code, "last seen time not stored");
        }
        app.seen_writes.release(&key);
    });
}

/// Stores `hour` as the device's last seen time if the session of `token_hash` still exists and
/// the stored time is earlier. Returns whether a row was written.
pub async fn record_seen(
    app: &App,
    account_pk: i64,
    device: &DeviceId,
    token_hash: &[u8; 32],
    hour: u64,
) -> ApiResult<bool> {
    let mut tx = begin_write(&app.db).await?;
    // The WHERE of the SELECT also keeps SQLite's parser from reading ON CONFLICT as a join.
    let written = sqlx::query(
        "INSERT INTO device_seen (account_pk, device, seen_ms) \
         SELECT ?1, ?2, ?3 WHERE EXISTS \
         (SELECT 1 FROM sessions WHERE token_hash = ?4 AND account_pk = ?1 AND device = ?2) \
         ON CONFLICT (account_pk, device) DO UPDATE SET seen_ms = excluded.seen_ms \
         WHERE seen_ms < excluded.seen_ms",
    )
    .bind(account_pk)
    .bind(device.as_bytes().as_slice())
    .bind(i64_of(hour))
    .bind(token_hash.as_slice())
    .execute(&mut *tx)
    .await?
    .rows_affected();
    tx.commit().await?;
    Ok(written == 1)
}

/// Deletes a removed device's last seen time, in the removal's transaction.
pub async fn forget(
    conn: &mut SqliteConnection,
    account_pk: i64,
    device: &DeviceId,
) -> ApiResult<()> {
    sqlx::query("DELETE FROM device_seen WHERE account_pk = ? AND device = ?")
        .bind(account_pk)
        .bind(device.as_bytes().as_slice())
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// `GET /account/devices`: the last seen times of the session's own account, only for devices
/// the verified log lists as current. The account comes from the session alone.
pub async fn list(app: &App, session: &Session) -> ApiResult<DevicesSeen> {
    let mut conn = app.db.acquire().await?;
    let account = account_by_pk(&mut conn, session.account_pk)
        .await?
        .ok_or(ErrorCode::NotFound)?;
    let rows: Vec<(Vec<u8>, i64)> =
        sqlx::query_as("SELECT device, seen_ms FROM device_seen WHERE account_pk = ?")
            .bind(session.account_pk)
            .fetch_all(&mut *conn)
            .await?;
    let state = app
        .states
        .get(&mut conn, account.pk, account.id, account.log_length)
        .await?;
    let devices = rows
        .into_iter()
        .filter_map(|(device, seen)| {
            let device = DeviceId::from_slice(&device)?;
            state
                .device(&device)
                .is_some_and(|d| d.is_current())
                .then(|| DeviceSeen {
                    device,
                    // Stored rounded; rounded again so a row written by hand cannot say more.
                    last_seen_ms: hour_of(u64_of(seen)),
                })
        })
        .collect();
    Ok(DevicesSeen { devices })
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOUR: u64 = LAST_SEEN_PRECISION_MS;

    #[test]
    fn times_round_down_to_the_hour() {
        assert_eq!(hour_of(0), 0);
        assert_eq!(hour_of(HOUR - 1), 0);
        assert_eq!(hour_of(HOUR), HOUR);
        assert_eq!(hour_of(5 * HOUR + 1_234_567), 5 * HOUR);
    }

    #[test]
    fn a_write_is_due_only_in_a_later_hour() {
        assert_eq!(due(None, 5 * HOUR + 1), Some(5 * HOUR));
        assert_eq!(due(Some(5 * HOUR), 5 * HOUR + HOUR - 1), None);
        assert_eq!(due(Some(5 * HOUR), 6 * HOUR), Some(6 * HOUR));
        assert_eq!(due(Some(4 * HOUR), 5 * HOUR + 10), Some(5 * HOUR));
        // A clock that went back writes nothing older.
        assert_eq!(due(Some(7 * HOUR), 5 * HOUR), None);
    }

    #[test]
    fn a_device_has_one_write_under_way_at_a_time() {
        let writes = SeenWrites::default();
        let key = (1, DeviceId::from_bytes([1; 16]));
        assert!(writes.claim(key));
        assert!(!writes.claim(key));
        assert!(writes.claim((2, key.1)), "per account and device");
        writes.release(&key);
        assert!(writes.claim(key));
    }
}
