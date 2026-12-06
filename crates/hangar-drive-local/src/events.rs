//! The event buffer of `/v1/events` (ADR 0003, section 3): a long poll with an opaque cursor.
//!
//! - The engine reports changes through [`EventSink`]: [`EventSink::status_changed`] when an
//!   answer of `/v1/status` may have changed, [`EventSink::items_changed`] with the paths whose
//!   `items/status` answer may have changed. Events carry no content and no state.
//! - [`EventLog`] keeps the last [`BUFFER_LEN`] changes in memory, one per status change and one
//!   per path, numbered from 0 in a run. A cursor is `c-<epoch>-<n>`: the run's random epoch (16
//!   hex digits) and the number of the next change the caller has not seen.
//! - A poll answers at once if changes after the cursor exist, else when one arrives, the wait
//!   ends or the log closes (the server stops). The answer folds them: `status` once if any, then
//!   one `items` event with each path once, in the order they first changed.
//! - `reset` instead: on the first call (`null` cursor), for a cursor of another run or one this
//!   log never gave out (Drive restarted), for one older than the buffer (more than
//!   [`BUFFER_LEN`] changes since), and when more than [`MAX_ANSWER_PATHS`] paths changed. Every
//!   `reset` but the first call's also carries `status`, since a change it stands for may have
//!   been one of the status (Hangar Note reads the status only on a `status` event).

use std::collections::{HashSet, VecDeque};
use std::io;
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::lock;
use crate::wire::{Event, RelPath};

/// The changes the log keeps.
pub const BUFFER_LEN: usize = 1024;
/// The most paths one answer names; more are a `reset`.
pub const MAX_ANSWER_PATHS: usize = 256;

/// Where the sync engine reports changes. Cheap and never blocking: a call only appends to a
/// buffer in memory and wakes the waiting polls.
pub trait EventSink: Send + Sync {
    /// Something in the answer of `/v1/status` may have changed.
    fn status_changed(&self);
    /// The `items/status` answers of these paths may have changed.
    fn items_changed(&self, paths: &[RelPath]);
    /// Any `items/status` answer may have changed and the engine cannot name which (a sync round
    /// finished, the connection or the pause changed): Hangar Note asks for everything it shows
    /// (`reset`, with `status`).
    fn everything_changed(&self);
}

enum Change {
    Status,
    /// Every item may have changed.
    All,
    Item(RelPath),
}

struct Log {
    epoch: String,
    /// The number of the next change; the buffer holds `next - changes.len()` to `next - 1`.
    next: u64,
    changes: VecDeque<Change>,
    closed: bool,
}

impl Log {
    fn cursor(&self) -> String {
        format!("c-{}-{}", self.epoch, self.next)
    }

    fn first(&self) -> u64 {
        // `changes` never holds more than BUFFER_LEN entries, and `next` counts every one.
        self.next.saturating_sub(self.changes.len() as u64)
    }

    fn push(&mut self, change: Change) {
        if self.changes.len() == BUFFER_LEN {
            self.changes.pop_front();
        }
        self.changes.push_back(change);
        self.next = self.next.saturating_add(1);
    }

    fn position(&self, cursor: Option<&str>) -> Position {
        let Some(cursor) = cursor else {
            return Position::Reset { lost: false };
        };
        let parsed = cursor
            .strip_prefix("c-")
            .and_then(|rest| rest.split_once('-'))
            .filter(|(epoch, _)| *epoch == self.epoch)
            .and_then(|(_, n)| {
                // One spelling only: decimal digits without a sign or leading zeros.
                let canonical = !n.is_empty()
                    && n.bytes().all(|b| b.is_ascii_digit())
                    && (n == "0" || !n.starts_with('0'));
                canonical.then(|| n.parse::<u64>().ok()).flatten()
            });
        match parsed {
            Some(n) if n <= self.next && n >= self.first() => Position::At(n),
            _ => Position::Reset { lost: true },
        }
    }

    /// The folded events from change `n` on.
    fn since(&self, n: u64) -> Vec<Event> {
        let skip = usize::try_from(n - self.first()).unwrap_or(usize::MAX);
        let mut status = false;
        let mut seen: HashSet<&str> = HashSet::new();
        let mut paths = Vec::new();
        for change in self.changes.iter().skip(skip) {
            match change {
                Change::All => return vec![Event::Reset, Event::Status],
                Change::Status => status = true,
                Change::Item(path) => {
                    if seen.insert(path.as_str()) {
                        if paths.len() == MAX_ANSWER_PATHS {
                            return vec![Event::Reset, Event::Status];
                        }
                        paths.push(path.clone());
                    }
                }
            }
        }
        let mut events = Vec::with_capacity(2);
        if status {
            events.push(Event::Status);
        }
        if !paths.is_empty() {
            events.push(Event::Items { paths });
        }
        events
    }
}

enum Position {
    /// The caller starts over; `lost`: changes it should have seen may be gone.
    Reset { lost: bool },
    /// The caller has seen everything before change `n`.
    At(u64),
}

/// One answer of `/v1/events`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PollAnswer {
    /// The cursor for the next call.
    pub cursor: String,
    /// The events; empty when the wait ended without a change or the log closed.
    pub events: Vec<Event>,
}

/// The buffer of one server run. Filled through [`EventSink`], read by the `events` route.
pub struct EventLog {
    log: Mutex<Log>,
    arrived: Condvar,
}

impl std::fmt::Debug for EventLog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let log = lock(&self.log);
        f.debug_struct("EventLog")
            .field("next", &log.next)
            .field("held", &log.changes.len())
            .field("closed", &log.closed)
            .finish_non_exhaustive()
    }
}

impl EventLog {
    /// An empty log with a fresh random epoch.
    pub fn new() -> io::Result<Self> {
        Ok(Self {
            log: Mutex::new(Log {
                epoch: crate::proof::random_hex8()?,
                next: 0,
                changes: VecDeque::new(),
                closed: false,
            }),
            arrived: Condvar::new(),
        })
    }

    /// Ends every wait at once, and every later one: the server stops.
    pub fn close(&self) {
        lock(&self.log).closed = true;
        self.arrived.notify_all();
    }

    /// The events after `cursor`, waiting up to `wait` for one if there are none.
    pub fn poll(&self, cursor: Option<&str>, wait: Duration) -> PollAnswer {
        let until = Instant::now() + wait;
        let mut log = lock(&self.log);
        loop {
            if log.closed {
                return PollAnswer {
                    cursor: log.cursor(),
                    events: Vec::new(),
                };
            }
            match log.position(cursor) {
                Position::Reset { lost } => {
                    let mut events = vec![Event::Reset];
                    if lost {
                        events.push(Event::Status);
                    }
                    return PollAnswer {
                        cursor: log.cursor(),
                        events,
                    };
                }
                Position::At(n) if n < log.next => {
                    return PollAnswer {
                        cursor: log.cursor(),
                        events: log.since(n),
                    };
                }
                Position::At(_) => {}
            }
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return PollAnswer {
                    cursor: log.cursor(),
                    events: Vec::new(),
                };
            }
            log = self
                .arrived
                .wait_timeout(log, left)
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .0;
        }
    }

    fn record(&self, changes: impl IntoIterator<Item = Change>) {
        let mut log = lock(&self.log);
        if log.closed {
            return;
        }
        for change in changes {
            log.push(change);
        }
        drop(log);
        self.arrived.notify_all();
    }
}

impl EventSink for EventLog {
    fn status_changed(&self) {
        self.record([Change::Status]);
    }

    fn everything_changed(&self) {
        self.record([Change::All]);
    }

    fn items_changed(&self, paths: &[RelPath]) {
        if paths.is_empty() {
            return;
        }
        self.record(paths.iter().cloned().map(Change::Item));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn path(text: &str) -> RelPath {
        RelPath::new(text).unwrap()
    }

    fn items(paths: &[&str]) -> Event {
        Event::Items {
            paths: paths.iter().map(|p| path(p)).collect(),
        }
    }

    #[test]
    fn a_change_of_everything_is_a_reset_with_the_status() {
        let log = EventLog::new().unwrap();
        let first = log.poll(None, Duration::ZERO);
        log.items_changed(&[path("general/a.md")]);
        log.everything_changed();
        let answer = log.poll(Some(&first.cursor), Duration::ZERO);
        assert_eq!(answer.events, vec![Event::Reset, Event::Status]);
    }

    #[test]
    fn the_first_call_resets_and_later_ones_get_what_changed() {
        let log = EventLog::new().unwrap();
        let first = log.poll(None, Duration::ZERO);
        assert_eq!(first.events, vec![Event::Reset]);
        assert!(crate::wire::is_cursor(&first.cursor));
        let quiet = log.poll(Some(&first.cursor), Duration::ZERO);
        assert!(quiet.events.is_empty());
        assert_eq!(quiet.cursor, first.cursor);

        log.items_changed(&[path("general/A.md"), path("general/B.md")]);
        log.status_changed();
        log.items_changed(&[path("general/A.md")]);
        let next = log.poll(Some(&first.cursor), Duration::ZERO);
        assert_eq!(
            next.events,
            vec![Event::Status, items(&["general/A.md", "general/B.md"])]
        );
        assert_ne!(next.cursor, first.cursor);
        assert!(log
            .poll(Some(&next.cursor), Duration::ZERO)
            .events
            .is_empty());
        // An older cursor still inside the buffer sees the same again.
        assert_eq!(log.poll(Some(&first.cursor), Duration::ZERO), next);
    }

    #[test]
    fn unknown_foreign_and_malformed_cursors_reset_with_the_status() {
        let log = EventLog::new().unwrap();
        log.status_changed();
        let current = log.poll(None, Duration::ZERO).cursor;
        let other = EventLog::new().unwrap();
        let foreign = other.poll(None, Duration::ZERO).cursor;
        let epoch = &current[2..18];
        for cursor in [
            foreign.as_str(),
            &format!("c-{epoch}-2"),
            &format!("c-{epoch}-01"),
            &format!("c-{epoch}-+1"),
            &format!("c-{epoch}-"),
            &format!("c-{epoch}"),
            "c-118f2a-42",
            "x",
        ] {
            assert_eq!(
                log.poll(Some(cursor), Duration::ZERO).events,
                vec![Event::Reset, Event::Status],
                "{cursor}"
            );
        }
        assert!(log
            .poll(Some(&format!("c-{epoch}-1")), Duration::ZERO)
            .events
            .is_empty());
        assert_eq!(
            log.poll(Some(&format!("c-{epoch}-0")), Duration::ZERO)
                .events,
            vec![Event::Status]
        );
    }

    #[test]
    fn a_cursor_older_than_the_buffer_resets() {
        let log = EventLog::new().unwrap();
        let start = log.poll(None, Duration::ZERO).cursor;
        log.items_changed(&[path("general/A.md")]);
        let after_one = log.poll(Some(&start), Duration::ZERO).cursor;
        let many: Vec<RelPath> = (0..BUFFER_LEN - 1)
            .map(|i| path(&format!("general/{}.md", i % 10)))
            .collect();
        log.items_changed(&many);
        // Exactly BUFFER_LEN changes since `start`: all still there.
        let all = log.poll(Some(&start), Duration::ZERO);
        assert_eq!(all.events.len(), 1);
        // One more pushes the first out: `start` is too old, `after_one` is not.
        log.status_changed();
        assert_eq!(
            log.poll(Some(&start), Duration::ZERO).events,
            vec![Event::Reset, Event::Status]
        );
        let kept = log.poll(Some(&after_one), Duration::ZERO).events;
        assert_eq!(kept[0], Event::Status);
        assert!(matches!(&kept[1], Event::Items { paths } if paths.len() == 10));
    }

    #[test]
    fn more_paths_than_one_answer_names_reset() {
        let log = EventLog::new().unwrap();
        let start = log.poll(None, Duration::ZERO).cursor;
        let exactly: Vec<RelPath> = (0..MAX_ANSWER_PATHS)
            .map(|i| path(&format!("general/{i}.md")))
            .collect();
        log.items_changed(&exactly);
        // The same paths again do not count twice.
        log.items_changed(&exactly);
        let answer = log.poll(Some(&start), Duration::ZERO);
        assert!(
            matches!(&answer.events[..], [Event::Items { paths }] if paths.len() == MAX_ANSWER_PATHS)
        );
        log.items_changed(&[path("general/one-more.md")]);
        assert_eq!(
            log.poll(Some(&start), Duration::ZERO).events,
            vec![Event::Reset, Event::Status]
        );
        assert_eq!(
            log.poll(Some(&answer.cursor), Duration::ZERO).events,
            vec![items(&["general/one-more.md"])]
        );
    }

    #[test]
    fn a_waiting_poll_wakes_on_a_change_and_on_close() {
        let log = Arc::new(EventLog::new().unwrap());
        let cursor = log.poll(None, Duration::ZERO).cursor;
        let waiter = {
            let log = Arc::clone(&log);
            let cursor = cursor.clone();
            std::thread::spawn(move || {
                let started = Instant::now();
                (
                    log.poll(Some(&cursor), Duration::from_secs(20)),
                    started.elapsed(),
                )
            })
        };
        std::thread::sleep(Duration::from_millis(100));
        log.items_changed(&[path("general/A.md")]);
        let (answer, took) = waiter.join().unwrap();
        assert_eq!(answer.events, vec![items(&["general/A.md"])]);
        assert!(took < Duration::from_secs(5), "{took:?}");

        let waiter = {
            let log = Arc::clone(&log);
            let cursor = answer.cursor.clone();
            std::thread::spawn(move || {
                let started = Instant::now();
                (
                    log.poll(Some(&cursor), Duration::from_secs(20)),
                    started.elapsed(),
                )
            })
        };
        std::thread::sleep(Duration::from_millis(100));
        log.close();
        let (closed, took) = waiter.join().unwrap();
        assert!(closed.events.is_empty());
        assert!(took < Duration::from_secs(5), "{took:?}");
        // Closed: nothing is recorded any more, and every poll answers at once.
        log.status_changed();
        assert!(log
            .poll(Some(&closed.cursor), Duration::from_secs(20))
            .events
            .is_empty());
    }

    #[test]
    fn a_wait_without_a_change_ends_on_time() {
        let log = EventLog::new().unwrap();
        let cursor = log.poll(None, Duration::ZERO).cursor;
        let started = Instant::now();
        let answer = log.poll(Some(&cursor), Duration::from_millis(200));
        let took = started.elapsed();
        assert!(answer.events.is_empty());
        assert_eq!(answer.cursor, cursor);
        assert!(took >= Duration::from_millis(200), "{took:?}");
        assert!(took < Duration::from_secs(5), "{took:?}");
    }
}
