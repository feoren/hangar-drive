//! Upload rows committed together (ADR 0001, amendment 2026-12-02 "uploads committed
//! together").
//!
//! Each upload used to commit its row in a write transaction of its own: one SQLite commit, so
//! one WAL flush with `synchronous = FULL`, per stored object, one after the other through the
//! one write path. Now an upload whose file is in place queues its row; the upload that finds no
//! batch running leads one: it writes every row queued at that moment in one write transaction,
//! each in a savepoint of its own, commits once and hands each upload its own outcome. Rows
//! that queue during that commit form the next batch. Nothing waits for a timer: an upload alone
//! is committed at once, as before, and batches form only while a commit is under way.
//!
//! **Durability.** An upload learns its outcome only after the commit of its batch returned, so
//! a confirmed row is exactly as durable as before. The objects of all rows are in place
//! and durable before their rows join a batch (`objects::store`).
//!
//! **Isolation.** A row refused on its merits (quota, budget, disk reserve, retired folder,
//! raced removal) rolls back its savepoint only: what it wrote (a new folder, the budget
//! charge) goes, the other rows stay. A failed statement ends the batch with nothing
//! committed, because SQLite may have rolled the whole transaction back with it (`SQLITE_FULL`,
//! `SQLITE_IOERR`, `SQLITE_NOMEM`): every row is refused with `internal` and its file removed,
//! except a row held before the batch. So does a savepoint that cannot be set, rolled back or
//! released, and a write transaction that does not begin. A transaction found lost only when
//! the batch's own savepoint is released (a row error swallowed somewhere) may have let later
//! rows commit on their own: its stored rows get `internal` and keep their files, as after a
//! failed commit. A refusal on its merits is told by its error code: every failed statement
//! becomes `internal`, any other code ends only its own row. A failed commit leaves the outcome
//! on disk unknown: every row that would have been stored gets `internal` and keeps its file;
//! without a row, the orphan sweep removes it once it is an hour old (the sweep runs an hour
//! after the start, then daily).
//!
//! The leader runs inside the task of its own upload (`objects::store`), which a dropped
//! connection does not cancel. Should it end without answering (a panic), the waiting uploads
//! learn of it and treat the outcome as unknown, keeping their files. A row whose upload task
//! is gone is skipped: its stripe lock went with the task.

use std::sync::{Mutex, MutexGuard, PoisonError};

use sqlx::SqliteConnection;
use tokio::sync::oneshot;

use super::{record_in, NewRow, Recorded, Refusal, RowError, RowOutcome};
use crate::app::App;
use crate::db::begin_write;
use crate::error::ApiError;

/// Rows one batch takes at most. Bounds how long one batch holds the write lock (a row is a
/// handful of indexed statements, well under a millisecond on an SSD), so other writers, such
/// as a commit call, wait no longer behind it than behind a few single uploads before.
pub const MAX_BATCH: usize = 64;

/// A row waiting for its batch, and where its outcome goes.
struct Waiting {
    row: NewRow,
    answer: oneshot::Sender<RowOutcome>,
}

/// The queue of upload rows and the right to lead the next batch ([`App::upload_batches`]).
#[derive(Default)]
pub struct UploadBatches {
    queue: Mutex<Vec<Waiting>>,
    /// Held by the upload that runs a batch; whoever takes it next leads the next one.
    leader: tokio::sync::Mutex<()>,
}

impl UploadBatches {
    /// Rows waiting for a batch now (tests wait for uploads to queue up).
    pub fn queued(&self) -> usize {
        self.queue().len()
    }

    fn queue(&self) -> MutexGuard<'_, Vec<Waiting>> {
        // Only push and drain run under this lock, and neither leaves the vector half changed
        // when a thread panics, so a poisoned lock holds a usable queue.
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Queues `row` and returns its outcome once the batch holding it ended. Leads a batch
    /// whenever none runs and this row is still unanswered.
    pub(super) async fn submit(&self, app: &App, row: NewRow) -> RowOutcome {
        let (answer, mut outcome) = oneshot::channel();
        self.queue().push(Waiting { row, answer });
        loop {
            let lead = tokio::select! {
                biased;
                done = &mut outcome => return done.unwrap_or_else(|_| lost()),
                lead = self.leader.lock() => lead,
            };
            // The batch that just ended may have held this row.
            match outcome.try_recv() {
                Ok(done) => return done,
                Err(oneshot::error::TryRecvError::Closed) => return lost(),
                Err(oneshot::error::TryRecvError::Empty) => {}
            }
            let rows: Vec<Waiting> = {
                let mut queue = self.queue();
                let take = queue.len().min(MAX_BATCH);
                queue.drain(..take).collect()
            };
            if rows.is_empty() {
                // Not reachable: no batch runs and this row is unanswered, so it is queued.
                return lost();
            }
            commit_batch(app, rows).await;
            drop(lead);
        }
    }
}

/// The batch holding a row ended without answering it: whether it committed is unknown.
fn lost() -> RowOutcome {
    RowOutcome::Unknown(ApiError::internal(
        &"an upload batch ended without an answer",
    ))
}

/// Savepoint around all rows of a batch: releasing it right before the commit fails if SQLite
/// rolled the transaction back on its own, since that takes every savepoint with it.
const BATCH_SAVEPOINT: &str = "SAVEPOINT upload_batch";
const BATCH_RELEASE: &str = "RELEASE upload_batch";
/// Savepoint of one row. Plain SQL rather than `Connection::begin`: sqlx 0.9 counts its own
/// transaction depth, and once SQLite rolled the transaction back by itself, its next `begin`
/// is a plain `BEGIN` whose "release" is a `COMMIT`, and the final commit at depth 0 reports
/// success without any SQL. Plain savepoint statements fail instead (`no such savepoint`).
const ROW_SAVEPOINT: &str = "SAVEPOINT upload_row";
const ROW_RELEASE: &str = "RELEASE upload_row";
const ROW_ROLLBACK: &str = "ROLLBACK TO upload_row";

async fn exec(conn: &mut SqliteConnection, sql: &'static str) -> Result<(), ApiError> {
    sqlx::query(sql).execute(&mut *conn).await?;
    Ok(())
}

/// Writes `rows` in one write transaction, a savepoint each, commits once and answers each.
async fn commit_batch(app: &App, rows: Vec<Waiting>) {
    let mut tx = match begin_write(&app.db).await {
        Ok(tx) => tx,
        Err(error) => return abandon(Vec::new(), rows, &ApiError::from(error)),
    };
    if let Err(error) = exec(&mut tx, BATCH_SAVEPOINT).await {
        return abandon(Vec::new(), rows, &error);
    }
    let mut done: Vec<(oneshot::Sender<RowOutcome>, RowOutcome)> = Vec::with_capacity(rows.len());
    let mut rows = rows.into_iter();
    while let Some(waiting) = rows.next() {
        // Nobody waits for this row: its upload task is gone, and with it its stripe lock, so
        // the garbage collection may already have removed its file. A row committed now could
        // lack its file. Store tasks are never cancelled (`objects::store`), so this is a
        // leader's panic or a runtime shutting down; the file stays for the orphan sweep.
        if waiting.answer.is_closed() {
            continue;
        }
        match in_savepoint(app, &mut tx, &waiting.row).await {
            Ok(outcome) => done.push((waiting.answer, outcome)),
            Err(error) => {
                // A statement failed, and SQLite may have rolled the transaction back with it.
                // Dropping the transaction rolls back whatever is left, so nothing of this
                // batch is committed and the files of its new rows may go.
                drop(tx);
                let rest: Vec<Waiting> = std::iter::once(waiting).chain(rows).collect();
                return abandon(done, rest, &error);
            }
        }
    }
    // Still the batch's transaction? A row error swallowed somewhere would otherwise let a lost
    // transaction pass as a commit of nothing. Rows written after such a loss ran outside the
    // transaction (a savepoint outside one begins a transaction, and its release commits it),
    // so they may be on disk: their outcome is unknown and their files stay.
    if let Err(error) = exec(&mut tx, BATCH_RELEASE).await {
        drop(tx);
        for (answer, outcome) in done {
            let _ = answer.send(after_lost_transaction(outcome, &error));
        }
        return;
    }
    let stored = done
        .iter()
        .filter(|(_, outcome)| matches!(outcome, RowOutcome::Stored))
        .count();
    let committed = match &app.hooks.upload_batch {
        Some(hook) if !hook(stored).await => Err(ApiError::internal(
            &"an upload batch failed to commit (test hook)",
        )),
        _ => tx.commit().await.map_err(ApiError::from),
    };
    if committed.is_ok() && stored > 0 {
        tracing::debug!(rows = done.len(), stored, "upload batch committed");
    }
    for (answer, outcome) in done {
        let outcome = match (&committed, outcome) {
            // A row that existed before the batch, or one that was refused, does not depend on
            // this commit.
            (Err(error), RowOutcome::Stored) => RowOutcome::Unknown(error.clone()),
            (_, outcome) => outcome,
        };
        let _ = answer.send(outcome);
    }
}

/// Ends a batch that commits nothing: answers the rows already written (`done`) and those not
/// yet reached (`rest`) with `error`.
fn abandon(
    done: Vec<(oneshot::Sender<RowOutcome>, RowOutcome)>,
    rest: Vec<Waiting>,
    error: &ApiError,
) {
    for (answer, outcome) in done {
        let _ = answer.send(abandoned(outcome, error));
    }
    for waiting in rest {
        let _ = waiting
            .answer
            .send(RowOutcome::Refused(Refusal::Error(error.clone())));
    }
}

/// What a row written in a batch that commits nothing gets: a row held before the batch does
/// not depend on it and stays held (its file is the row's and must stay); every other row is
/// refused with the batch's error, so its file goes.
fn abandoned(outcome: RowOutcome, error: &ApiError) -> RowOutcome {
    match outcome {
        RowOutcome::Held => RowOutcome::Held,
        _ => RowOutcome::Refused(Refusal::Error(error.clone())),
    }
}

/// What a row written in a batch whose transaction was found lost before its commit gets: a
/// stored row may be on disk, so its outcome is unknown and its file stays; a held row stays
/// held; a refused row rolled back its own savepoint and stays refused.
fn after_lost_transaction(outcome: RowOutcome, error: &ApiError) -> RowOutcome {
    match outcome {
        RowOutcome::Stored => RowOutcome::Unknown(error.clone()),
        outcome => outcome,
    }
}

/// One row in a savepoint of the batch's transaction: released if the row is stored or was
/// held, rolled back and released if it was refused on its merits. `Err` when a statement of
/// the row or of its savepoint failed: the batch must end.
async fn in_savepoint(
    app: &App,
    conn: &mut SqliteConnection,
    row: &NewRow,
) -> Result<RowOutcome, ApiError> {
    exec(conn, ROW_SAVEPOINT).await?;
    let outcome = match record_in(app, conn, row).await {
        Ok(Recorded::Stored) => RowOutcome::Stored,
        Ok(Recorded::Held) => RowOutcome::Held,
        Ok(Recorded::Budget(hit)) => RowOutcome::Refused(Refusal::Budget(hit)),
        Ok(Recorded::DiskReserve) => RowOutcome::Refused(Refusal::DiskReserve),
        Err(RowError::Refused(error)) => RowOutcome::Refused(Refusal::Error(error)),
        Err(RowError::Failed(error)) => return Err(error),
    };
    if !matches!(outcome, RowOutcome::Stored | RowOutcome::Held) {
        exec(conn, ROW_ROLLBACK).await?;
    }
    exec(conn, ROW_RELEASE).await?;
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;
    use hangar_drive_protocol::api::ErrorCode;

    fn refused_with(outcome: &RowOutcome) -> Option<ErrorCode> {
        match outcome {
            RowOutcome::Refused(Refusal::Error(error)) => Some(error.code),
            _ => None,
        }
    }

    #[test]
    fn an_abandoned_batch_keeps_held_rows_and_refuses_the_others() {
        let error = ApiError::new(ErrorCode::Internal);
        assert!(matches!(
            abandoned(RowOutcome::Held, &error),
            RowOutcome::Held
        ));
        for outcome in [
            RowOutcome::Stored,
            RowOutcome::Refused(Refusal::DiskReserve),
            RowOutcome::Refused(Refusal::Error(ErrorCode::QuotaExceeded.into())),
        ] {
            assert_eq!(
                refused_with(&abandoned(outcome, &error)),
                Some(ErrorCode::Internal)
            );
        }
    }

    #[test]
    fn a_lost_transaction_leaves_stored_rows_unknown_and_keeps_the_others() {
        let error = ApiError::new(ErrorCode::Internal);
        assert!(matches!(
            after_lost_transaction(RowOutcome::Stored, &error),
            RowOutcome::Unknown(_)
        ));
        assert!(matches!(
            after_lost_transaction(RowOutcome::Held, &error),
            RowOutcome::Held
        ));
        let quota = RowOutcome::Refused(Refusal::Error(ErrorCode::QuotaExceeded.into()));
        assert_eq!(
            refused_with(&after_lost_transaction(quota, &error)),
            Some(ErrorCode::QuotaExceeded)
        );
        assert!(matches!(
            after_lost_transaction(RowOutcome::Refused(Refusal::DiskReserve), &error),
            RowOutcome::Refused(Refusal::DiskReserve)
        ));
    }
}
