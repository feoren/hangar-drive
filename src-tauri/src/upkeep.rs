//! A thread of the shell beside the engine: it follows the [`ConditionsWatch`] and nudges the
//! engine when large transfers may start or must wait from now on, so held files start without
//! waiting for the next tick (ADR 0001, amendment 2026-11-29, "held large transfers"), and it
//! logs a rise of [`hangar_drive_sync::localfs::permissions_not_kept`] without a path.

use std::time::Duration;

use hangar_drive_sync::engine::EngineHandle;

use crate::conditions::{large_transfers, ConditionsWatch, LargeTransfers, Snapshot};

/// The longest wait for a change of the conditions; the counter of permissions not kept is read
/// at least this often.
const CHECK_EVERY: Duration = Duration::from_secs(60);

/// What one wake of the thread does.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Step {
    /// Large transfers changed between going and waiting: the engine runs a pass now.
    pub nudge: bool,
    /// Replaces that did not keep their permissions since the last wake, and the total.
    pub not_kept: Option<(u64, u64)>,
}

/// What the thread saw last.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Follower {
    version: u64,
    transfers: LargeTransfers,
    not_kept: u64,
}

impl Follower {
    /// Starts from `snapshot` and the counter as it is now: neither is news.
    pub fn new(snapshot: Snapshot, not_kept: u64) -> Self {
        Self {
            version: snapshot.version,
            transfers: large_transfers(snapshot.conditions),
            not_kept,
        }
    }

    /// The reading number the next wait starts from.
    pub fn version(&self) -> u64 {
        self.version
    }

    /// Folds a wake in. A change of the conditions that leaves large transfers as they were (a
    /// switch between two unmetered networks) nudges nothing.
    pub fn step(&mut self, snapshot: Snapshot, not_kept: u64) -> Step {
        let transfers = large_transfers(snapshot.conditions);
        let nudge = transfers != self.transfers;
        self.version = snapshot.version;
        self.transfers = transfers;
        let rise = not_kept.saturating_sub(self.not_kept);
        self.not_kept = self.not_kept.max(not_kept);
        Step {
            nudge,
            not_kept: (rise > 0).then_some((rise, not_kept)),
        }
    }
}

/// Starts the thread for the life of the process. It holds no lock while it calls the engine,
/// and it ends at the first nudge the engine no longer takes; otherwise with the process.
pub fn spawn(watch: ConditionsWatch, engine: EngineHandle) {
    let spawned = std::thread::Builder::new()
        .name("hangar-drive-upkeep".into())
        .spawn(move || {
            let mut follower = Follower::new(
                watch.snapshot(),
                hangar_drive_sync::localfs::permissions_not_kept(),
            );
            loop {
                let snapshot = watch.wait_for_change(follower.version(), CHECK_EVERY);
                let step =
                    follower.step(snapshot, hangar_drive_sync::localfs::permissions_not_kept());
                if let Some((rise, total)) = step.not_kept {
                    eprintln!(
                        "hangar-drive: {rise} replaced file(s) did not keep the permissions set \
                         here ({total} since the start)"
                    );
                }
                // Every command is followed by one pass of the control loop.
                if step.nudge && engine.call(|_| ()).is_err() {
                    break;
                }
            }
        });
    if let Err(error) = spawned {
        eprintln!("hangar-drive: upkeep thread not started: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conditions::{Conditions, NetworkCost, Power};

    fn at(version: u64, network: NetworkCost, power: Power) -> Snapshot {
        Snapshot {
            version,
            conditions: Conditions { network, power },
        }
    }

    #[test]
    fn the_engine_is_nudged_when_large_transfers_change_either_way() {
        let mut follower = Follower::new(at(0, NetworkCost::Unknown, Power::Unknown), 0);
        let metered = follower.step(at(1, NetworkCost::Metered, Power::Mains), 0);
        assert!(metered.nudge, "they wait from now on");
        assert_eq!(follower.version(), 1);
        let unmetered = follower.step(at(2, NetworkCost::Unmetered, Power::Mains), 0);
        assert!(unmetered.nudge, "held files start now");
        let other = follower.step(
            at(3, NetworkCost::Unmetered, Power::Battery { saver: false }),
            0,
        );
        assert!(!other.nudge, "still going: nothing to do");
        let timeout = follower.step(
            at(3, NetworkCost::Unmetered, Power::Battery { saver: false }),
            0,
        );
        assert_eq!(timeout, Step::default(), "a quiet wake does nothing");
        let saver = follower.step(
            at(4, NetworkCost::Unmetered, Power::Battery { saver: true }),
            0,
        );
        assert!(saver.nudge);
    }

    #[test]
    fn a_rise_of_permissions_not_kept_is_logged_once() {
        let quiet = at(0, NetworkCost::Unknown, Power::Unknown);
        let mut follower = Follower::new(quiet, 2);
        assert_eq!(follower.step(quiet, 2).not_kept, None, "known at the start");
        assert_eq!(follower.step(quiet, 5).not_kept, Some((3, 5)));
        assert_eq!(follower.step(quiet, 5).not_kept, None, "only once");
        assert_eq!(follower.step(quiet, 4).not_kept, None, "never backwards");
        assert_eq!(follower.step(quiet, 6).not_kept, Some((1, 6)));
    }
}
