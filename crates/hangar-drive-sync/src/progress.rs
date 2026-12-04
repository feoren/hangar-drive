//! Live progress of a running round.
//!
//! The engine sends a snapshot after every pass, about once per second while it works. Within a
//! pass a round reports the bytes it moved (an object the server confirmed, a chunk written to
//! the disk) through a [`Progress`], and the engine turns them into throttled snapshots
//! ([`LIVE_EVERY`]) whose bytes left go down meanwhile, so the window moves smoothly during a
//! long upload or the download of a large file without a storm of events.
//!
//! A round also reports a change of a folder's local work ([`FolderPhase`]) that the snapshot
//! after the pass would come too late for: the first walk of a large folder lists its
//! directories for minutes before anything is hashed. Those reports are throttled on their own
//! ([`PHASE_EVERY`]). The counters of a preparation that spans rounds live in [`Preparation`].

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use crate::api::{BackendEvent, FolderPhase, Snapshot};

/// The least time between two live snapshots: at most five per second.
pub const LIVE_EVERY: Duration = Duration::from_millis(200);

/// The least time between two live snapshots for a changed phase: at most two per second, the
/// rate the window's rows can follow without flicker.
pub const PHASE_EVERY: Duration = Duration::from_millis(500);

/// What a round reports to.
trait Sink: Send + Sync {
    fn moved(&self, bytes: u64);
    fn phase(&self, folder: &str, phase: FolderPhase);
}

/// Where a round reports the bytes it moved and its phase. The default reports nowhere.
#[derive(Clone, Default)]
pub struct Progress(Option<Arc<dyn Sink>>);

impl std::fmt::Debug for Progress {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Progress").field(&self.0.is_some()).finish()
    }
}

impl Progress {
    /// `bytes` more of the transfer are done.
    pub fn moved(&self, bytes: u64) {
        if let Some(sink) = &self.0 {
            sink.moved(bytes);
        }
    }

    /// The folder `folder` (its hex ID) is now in `phase`.
    pub fn phase(&self, folder: &str, phase: FolderPhase) {
        if let Some(sink) = &self.0 {
            sink.phase(folder, phase);
        }
    }
}

/// The counters of a preparation: the files a scan hashes over several rounds, counted as the
/// scan reads them. The total is what is done plus what the latest scan still has to hash, so it
/// follows files that appear or go while the preparation runs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Preparation {
    files_done: u64,
    files_total: u64,
    bytes_done: u64,
    bytes_total: u64,
}

impl Preparation {
    /// A scan has `files` files of `bytes` bytes left to hash.
    pub fn plan(&mut self, files: u64, bytes: u64) {
        self.files_total = self.files_done.saturating_add(files);
        self.bytes_total = self.bytes_done.saturating_add(bytes);
    }

    /// A file of `bytes` bytes is hashed (or could not be read, which ends its part too).
    pub fn hashed(&mut self, bytes: u64) {
        self.files_done = self.files_done.saturating_add(1).min(self.files_total);
        self.bytes_done = self.bytes_done.saturating_add(bytes).min(self.bytes_total);
    }

    /// The phase to show, with `partial` bytes already read of large files hashed in parts.
    pub fn phase(&self, partial: u64) -> FolderPhase {
        FolderPhase::Preparing {
            files_done: self.files_done,
            files_total: self.files_total,
            bytes_done: self
                .bytes_done
                .saturating_add(partial)
                .min(self.bytes_total),
            bytes_total: self.bytes_total,
        }
    }
}

/// The engine's side: the snapshot the pass started from and what moved since.
#[derive(Default)]
struct LiveState {
    base: Option<Snapshot>,
    moved: u64,
    /// Phases reported during the pass, by folder ID.
    phases: BTreeMap<String, FolderPhase>,
    last: Option<Instant>,
    last_phase: Option<Instant>,
    events: Option<std::sync::mpsc::Sender<BackendEvent>>,
}

impl LiveState {
    /// The base with what the pass reported so far, sent to the window; false when there is
    /// nowhere to send it.
    fn send(&self) -> bool {
        let (Some(base), Some(events)) = (&self.base, &self.events) else {
            return false;
        };
        let mut snapshot = base.clone();
        snapshot.sync.bytes_left = snapshot.sync.bytes_left.saturating_sub(self.moved);
        for folder in &mut snapshot.folders {
            if let Some(phase) = self.phases.get(&folder.id) {
                folder.phase = *phase;
            }
        }
        events
            .send(BackendEvent::Snapshot {
                snapshot: Box::new(snapshot),
            })
            .is_ok()
    }
}

/// Turns the bytes a pass moved into throttled snapshots for the window.
#[derive(Clone, Default)]
pub struct Live(Arc<Mutex<LiveState>>);

impl std::fmt::Debug for Live {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Live").finish_non_exhaustive()
    }
}

impl Sink for Live {
    fn moved(&self, bytes: u64) {
        self.moved_at(bytes, Instant::now());
    }

    fn phase(&self, folder: &str, phase: FolderPhase) {
        self.phase_at(folder, phase, Instant::now());
    }
}

impl Live {
    fn lock(&self) -> std::sync::MutexGuard<'_, LiveState> {
        // Plain values; one written by a thread that panicked is still whole.
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Live snapshots go to `events` from now on.
    pub fn send_to(&self, events: std::sync::mpsc::Sender<BackendEvent>) {
        self.lock().events = Some(events);
    }

    /// A pass starts from `base`, the snapshot the window shows.
    pub fn start(&self, base: Option<Snapshot>) {
        let mut state = self.lock();
        state.base = base;
        state.moved = 0;
        state.phases.clear();
    }

    /// The [`Progress`] the rounds report to.
    pub fn progress(&self) -> Progress {
        Progress(Some(Arc::new(self.clone())))
    }

    fn moved_at(&self, bytes: u64, now: Instant) {
        let mut state = self.lock();
        state.moved = state.moved.saturating_add(bytes);
        if state
            .last
            .is_some_and(|at| now.saturating_duration_since(at) < LIVE_EVERY)
        {
            return;
        }
        if state.send() {
            state.last = Some(now);
        }
    }

    fn phase_at(&self, folder: &str, phase: FolderPhase, now: Instant) {
        let mut state = self.lock();
        // A folder the window does not show yet has no row to update, and a phase the window
        // shows already needs no event.
        let Some(in_base) = state
            .base
            .as_ref()
            .and_then(|b| b.folders.iter().find(|f| f.id == folder))
            .map(|f| f.phase)
        else {
            return;
        };
        if state.phases.get(folder).copied().unwrap_or(in_base) == phase {
            return;
        }
        state.phases.insert(folder.to_owned(), phase);
        if state
            .last_phase
            .is_some_and(|at| now.saturating_duration_since(at) < PHASE_EVERY)
        {
            return;
        }
        if state.send() {
            state.last_phase = Some(now);
            state.last = Some(now);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_preparation_counts_what_is_hashed_against_what_is_left() {
        let mut p = Preparation::default();
        p.plan(4, 400);
        p.hashed(100);
        p.hashed(50);
        assert_eq!(
            p.phase(0),
            FolderPhase::Preparing {
                files_done: 2,
                files_total: 4,
                bytes_done: 150,
                bytes_total: 400,
            }
        );
        // The next scan finds two files left (250 bytes) and one new file of 30 bytes.
        p.plan(3, 280);
        assert_eq!(
            p.phase(0),
            FolderPhase::Preparing {
                files_done: 2,
                files_total: 5,
                bytes_done: 150,
                bytes_total: 430,
            }
        );
    }

    #[test]
    fn parts_of_large_files_count_and_nothing_goes_beyond_the_total() {
        let mut p = Preparation::default();
        p.plan(1, 1_000);
        assert_eq!(
            p.phase(400),
            FolderPhase::Preparing {
                files_done: 0,
                files_total: 1,
                bytes_done: 400,
                bytes_total: 1_000,
            }
        );
        // The file grew while it was read: done never passes the total.
        p.hashed(1_200);
        p.hashed(1);
        assert_eq!(
            p.phase(5_000),
            FolderPhase::Preparing {
                files_done: 1,
                files_total: 1,
                bytes_done: 1_000,
                bytes_total: 1_000,
            }
        );
    }

    fn base(phase: FolderPhase) -> Snapshot {
        use crate::api::*;
        Snapshot {
            setup: SetupState::Done,
            sync: SyncSummary {
                connection: Connection::Online,
                pause: None,
                pending_files: 0,
                bytes_left: 0,
                last_sync: None,
                last_file: None,
                waiting_metered: 0,
                waiting_reason: None,
                waiting_budget: 0,
            },
            folders: vec![Folder {
                id: "f1".into(),
                name: "Docs".into(),
                path: "C:\\Docs".into(),
                status: FolderStatus::UpToDate,
                phase,
                freeze_days: None,
                not_synced_count: 0,
                held_count: 0,
                bytes: None,
                file_count: None,
                excluded_count: 0,
                old_git_bytes: 0,
            }],
            activity: Vec::new(),
            warnings: Vec::new(),
            notices: Vec::new(),
            storage: None,
            account: None,
            remote_folders: Vec::new(),
            deleted_folders: Vec::new(),
            env: Environment { camera: false },
        }
    }

    fn phases(events: &std::sync::mpsc::Receiver<BackendEvent>) -> Vec<FolderPhase> {
        events
            .try_iter()
            .filter_map(|e| match e {
                BackendEvent::Snapshot { snapshot } => Some(snapshot.folders[0].phase),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_phase_change_is_sent_at_once_and_then_at_most_twice_a_second() {
        let live = Live::default();
        let (tx, rx) = std::sync::mpsc::channel();
        live.send_to(tx);
        live.start(Some(base(FolderPhase::Idle)));
        let t0 = Instant::now();
        live.phase_at("f1", FolderPhase::Scanning, t0);
        assert_eq!(phases(&rx), vec![FolderPhase::Scanning]);
        // The same phase again is no news.
        live.phase_at("f1", FolderPhase::Scanning, t0 + PHASE_EVERY);
        assert!(phases(&rx).is_empty());
        let mut p = Preparation::default();
        p.plan(2, 20);
        live.phase_at("f1", p.phase(0), t0 + Duration::from_millis(100));
        assert!(phases(&rx).is_empty(), "throttled");
        p.hashed(10);
        live.phase_at("f1", p.phase(0), t0 + PHASE_EVERY);
        assert_eq!(phases(&rx), vec![p.phase(0)]);
        // Moved bytes carry the reported phase along.
        live.moved_at(5, t0 + PHASE_EVERY + LIVE_EVERY);
        assert_eq!(phases(&rx), vec![p.phase(0)]);
    }

    #[test]
    fn a_new_pass_forgets_the_phases_of_the_last_one() {
        let live = Live::default();
        let (tx, rx) = std::sync::mpsc::channel();
        live.send_to(tx);
        live.start(Some(base(FolderPhase::Idle)));
        let t0 = Instant::now();
        live.phase_at("f1", FolderPhase::Scanning, t0);
        live.start(Some(base(FolderPhase::Idle)));
        live.moved_at(1, t0 + Duration::from_secs(1));
        assert_eq!(phases(&rx), vec![FolderPhase::Scanning, FolderPhase::Idle]);
        // A folder the window does not show yet is no reason for an event.
        live.phase_at("other", FolderPhase::Scanning, t0 + Duration::from_secs(2));
        assert!(phases(&rx).is_empty());
    }
}
