//! The network and power state that decides whether large transfers wait ("pause and
//! economical networks", ADR 0001 amendment 2026-11-29; ux-concept 9, item 6): files above
//! [`LARGE_TRANSFER_BYTES`] wait on a metered network, and on battery only while the energy
//! saver is on as well, never on battery alone (windows-metered-and-power).
//!
//! [`ConditionsMonitor::start`] reads the operating system on a thread of its own and publishes
//! every change to its [`ConditionsWatch`]es; the engine asks a watch, it never asks the
//! operating system itself. On Windows the monitor follows `NetworkInformation` and the power
//! setting notifications; on other platforms both stay [`NetworkCost::Unknown`] and
//! [`Power::Unknown`], which never hold anything back.

use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::state::lock;

#[cfg(windows)]
mod windows_source;

/// Files above this size wait while [`large_transfers`] says so (ux-concept 9, item 6); smaller
/// files keep syncing. The engine's threshold, so the shell and the engine never disagree.
pub const LARGE_TRANSFER_BYTES: u64 = hangar_drive_sync::ports::LARGE_TRANSFER_BYTES;

/// What the current network costs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetworkCost {
    /// No data limit (Windows: `NetworkCostType::Unrestricted`, not roaming, not over a limit).
    Unmetered,
    /// Paid by volume or capped: fixed or variable cost, roaming, or over the data limit.
    Metered,
    /// No connection to the internet. Not metered: nothing moves either way.
    Offline,
    /// Not known (not read yet, the platform does not say, or reading it failed).
    Unknown,
}

/// Where the computer's power comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Power {
    /// Mains power. The energy saver may be on here too; it holds nothing back.
    Mains,
    /// Battery (a UPS counts as battery), and whether the energy saver is on.
    Battery { saver: bool },
    /// Not known (not read yet, the platform does not say, or reading it failed).
    Unknown,
}

/// One reading of both.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Conditions {
    pub network: NetworkCost,
    pub power: Power,
}

impl Conditions {
    /// Before the first reading, and on platforms without a source.
    pub const UNKNOWN: Self = Self {
        network: NetworkCost::Unknown,
        power: Power::Unknown,
    };
}

/// Why large transfers wait.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitReason {
    /// The network is metered (`tray.metered`).
    MeteredNetwork,
    /// On battery with the energy saver on.
    EnergySaver,
}

/// Whether large transfers may run now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LargeTransfers {
    Proceed,
    Wait(WaitReason),
}

impl LargeTransfers {
    /// Whether a transfer of `size` bytes waits: only one above [`LARGE_TRANSFER_BYTES`], and
    /// only while large transfers wait.
    pub fn holds_back(self, size: u64) -> bool {
        matches!(self, Self::Wait(_)) && size > LARGE_TRANSFER_BYTES
    }
}

/// The rule of windows-metered-and-power: a metered network holds large transfers back; on
/// battery only the energy saver does, battery alone does not. An unknown or offline state
/// never holds anything back, so a platform without a source, or a reading that failed, never
/// stops the sync for good. The metered network is named first, since it is the reason the
/// status line shows (`tray.metered`).
pub fn large_transfers(conditions: Conditions) -> LargeTransfers {
    if conditions.network == NetworkCost::Metered {
        return LargeTransfers::Wait(WaitReason::MeteredNetwork);
    }
    if conditions.power == (Power::Battery { saver: true }) {
        return LargeTransfers::Wait(WaitReason::EnergySaver);
    }
    LargeTransfers::Proceed
}

/// A reading with its number: the number grows by one with every change, so a reader can tell
/// whether it missed one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Snapshot {
    pub version: u64,
    pub conditions: Conditions,
}

#[derive(Debug)]
struct Shared {
    latest: Mutex<Snapshot>,
    changed: Condvar,
}

/// The reading side, cheap to clone and to ask; it never waits for the operating system.
#[derive(Debug, Clone)]
pub struct ConditionsWatch {
    shared: Arc<Shared>,
}

impl ConditionsWatch {
    /// The latest reading.
    pub fn current(&self) -> Conditions {
        self.snapshot().conditions
    }

    /// The latest reading with its number.
    pub fn snapshot(&self) -> Snapshot {
        *lock(&self.shared.latest)
    }

    /// Whether large transfers may run now, by [`large_transfers`].
    pub fn large_transfers(&self) -> LargeTransfers {
        large_transfers(self.current())
    }

    /// Waits until the reading's number differs from `seen`, at most `timeout`, and returns the
    /// latest reading either way (the caller compares the number).
    pub fn wait_for_change(&self, seen: u64, timeout: Duration) -> Snapshot {
        let deadline = Instant::now() + timeout;
        let mut latest = lock(&self.shared.latest);
        while latest.version == seen {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            latest = self
                .shared
                .changed
                .wait_timeout(latest, left)
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .0;
        }
        *latest
    }
}

/// The engine asks the watch before each large transfer ([`large_transfers`]); it never waits
/// for the operating system.
impl hangar_drive_sync::ports::TransferConditions for ConditionsWatch {
    fn hold_large(&self) -> Option<hangar_drive_sync::ports::HoldReason> {
        use hangar_drive_sync::ports::HoldReason;
        match self.large_transfers() {
            LargeTransfers::Proceed => None,
            LargeTransfers::Wait(WaitReason::MeteredNetwork) => Some(HoldReason::MeteredNetwork),
            LargeTransfers::Wait(WaitReason::EnergySaver) => Some(HoldReason::EnergySaver),
        }
    }
}

/// The writing side, held by the platform thread only.
#[derive(Debug)]
#[cfg_attr(not(windows), allow(dead_code))]
struct Publisher {
    shared: Arc<Shared>,
}

#[cfg_attr(not(windows), allow(dead_code))]
impl Publisher {
    fn new() -> (Self, ConditionsWatch) {
        let shared = Arc::new(Shared {
            latest: Mutex::new(Snapshot {
                version: 0,
                conditions: Conditions::UNKNOWN,
            }),
            changed: Condvar::new(),
        });
        let watch = ConditionsWatch {
            shared: Arc::clone(&shared),
        };
        (Self { shared }, watch)
    }

    /// Stores `conditions` and wakes the waiting readers, only when it differs from the last
    /// reading. Returns whether it did.
    fn publish(&self, conditions: Conditions) -> bool {
        let mut latest = lock(&self.shared.latest);
        if latest.conditions == conditions {
            return false;
        }
        *latest = Snapshot {
            version: latest.version + 1,
            conditions,
        };
        drop(latest);
        self.shared.changed.notify_all();
        true
    }
}

/// Follows the operating system's network and power state on a thread of its own as long as it
/// lives; dropping it ends the thread and unregisters every notification.
#[derive(Debug)]
pub struct ConditionsMonitor {
    watch: ConditionsWatch,
    // Held for its Drop: it ends the platform thread.
    #[cfg(windows)]
    _source: windows_source::Source,
}

impl ConditionsMonitor {
    /// Starts the monitor. The first reading arrives shortly after; until then, and on
    /// platforms without a source, the watch reads [`Conditions::UNKNOWN`].
    pub fn start() -> Self {
        let (publisher, watch) = Publisher::new();
        #[cfg(windows)]
        {
            Self {
                watch,
                _source: windows_source::Source::start(publisher),
            }
        }
        #[cfg(not(windows))]
        {
            drop(publisher);
            Self { watch }
        }
    }

    /// A reader for the engine.
    pub fn watch(&self) -> ConditionsWatch {
        self.watch.clone()
    }
}

/// Reads the state once, right now, on the calling thread; for a check, not for the engine
/// (which asks a [`ConditionsWatch`]).
pub fn read_now() -> Conditions {
    #[cfg(windows)]
    {
        windows_source::read_now()
    }
    #[cfg(not(windows))]
    {
        Conditions::UNKNOWN
    }
}

/// Logs a change of the state: only the two values, nothing about the network or the device.
#[cfg_attr(not(windows), allow(dead_code))]
fn log_change(conditions: Conditions) {
    eprintln!(
        "hangar-drive: conditions changed: network {:?}, power {:?}",
        conditions.network, conditions.power
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with(network: NetworkCost, power: Power) -> Conditions {
        Conditions { network, power }
    }

    #[test]
    fn a_metered_network_holds_large_transfers_back() {
        for power in [
            Power::Mains,
            Power::Battery { saver: false },
            Power::Battery { saver: true },
            Power::Unknown,
        ] {
            assert_eq!(
                large_transfers(with(NetworkCost::Metered, power)),
                LargeTransfers::Wait(WaitReason::MeteredNetwork),
                "{power:?}"
            );
        }
    }

    #[test]
    fn only_battery_with_the_energy_saver_holds_large_transfers_back() {
        assert_eq!(
            large_transfers(with(NetworkCost::Unmetered, Power::Battery { saver: true })),
            LargeTransfers::Wait(WaitReason::EnergySaver)
        );
        assert_eq!(
            large_transfers(with(
                NetworkCost::Unmetered,
                Power::Battery { saver: false }
            )),
            LargeTransfers::Proceed,
            "battery alone does not"
        );
        assert_eq!(
            large_transfers(with(NetworkCost::Unmetered, Power::Mains)),
            LargeTransfers::Proceed
        );
    }

    #[test]
    fn an_unknown_or_offline_state_holds_nothing_back() {
        for network in [
            NetworkCost::Unmetered,
            NetworkCost::Offline,
            NetworkCost::Unknown,
        ] {
            for power in [
                Power::Mains,
                Power::Battery { saver: false },
                Power::Unknown,
            ] {
                assert_eq!(
                    large_transfers(with(network, power)),
                    LargeTransfers::Proceed,
                    "{network:?} {power:?}"
                );
            }
        }
        assert_eq!(
            large_transfers(Conditions::UNKNOWN),
            LargeTransfers::Proceed
        );
    }

    #[test]
    fn the_energy_saver_waits_behind_the_metered_network_as_the_reason() {
        assert_eq!(
            large_transfers(with(NetworkCost::Metered, Power::Battery { saver: true })),
            LargeTransfers::Wait(WaitReason::MeteredNetwork)
        );
    }

    #[test]
    fn only_files_above_the_threshold_wait() {
        let wait = LargeTransfers::Wait(WaitReason::MeteredNetwork);
        assert!(!wait.holds_back(0));
        assert!(!wait.holds_back(LARGE_TRANSFER_BYTES));
        assert!(wait.holds_back(LARGE_TRANSFER_BYTES + 1));
        assert!(!LargeTransfers::Proceed.holds_back(u64::MAX));
    }

    #[test]
    fn the_watch_sees_changes_only() {
        let (publisher, watch) = Publisher::new();
        assert_eq!(
            watch.snapshot(),
            Snapshot {
                version: 0,
                conditions: Conditions::UNKNOWN
            }
        );
        assert!(!publisher.publish(Conditions::UNKNOWN), "no change");
        let metered = with(NetworkCost::Metered, Power::Mains);
        assert!(publisher.publish(metered));
        assert!(!publisher.publish(metered));
        assert_eq!(
            watch.snapshot(),
            Snapshot {
                version: 1,
                conditions: metered
            }
        );
        assert_eq!(
            watch.large_transfers(),
            LargeTransfers::Wait(WaitReason::MeteredNetwork)
        );
    }

    #[test]
    fn the_watch_tells_the_engine_why_large_transfers_wait() {
        use hangar_drive_sync::ports::{HoldReason, TransferConditions};
        let (publisher, watch) = Publisher::new();
        assert_eq!(watch.hold_large(), None, "unknown holds nothing");
        publisher.publish(with(NetworkCost::Metered, Power::Mains));
        assert_eq!(watch.hold_large(), Some(HoldReason::MeteredNetwork));
        publisher.publish(with(NetworkCost::Unmetered, Power::Battery { saver: true }));
        assert_eq!(watch.hold_large(), Some(HoldReason::EnergySaver));
        publisher.publish(with(
            NetworkCost::Unmetered,
            Power::Battery { saver: false },
        ));
        assert_eq!(watch.hold_large(), None, "battery alone holds nothing");
        assert_eq!(
            LARGE_TRANSFER_BYTES,
            hangar_drive_sync::ports::LARGE_TRANSFER_BYTES,
            "one threshold for the shell and the engine"
        );
    }

    #[test]
    fn a_waiting_reader_wakes_on_a_change_and_returns_after_the_timeout_without_one() {
        let (publisher, watch) = Publisher::new();
        let quiet = watch.wait_for_change(0, Duration::from_millis(20));
        assert_eq!(quiet.version, 0);

        let reader = watch.clone();
        let waiting =
            std::thread::spawn(move || reader.wait_for_change(0, Duration::from_secs(10)));
        let unmetered = with(NetworkCost::Unmetered, Power::Mains);
        assert!(publisher.publish(unmetered));
        let woken = waiting.join().unwrap();
        assert_eq!(woken.version, 1);
        assert_eq!(woken.conditions, unmetered);
        // Already past the number seen: no wait at all.
        assert_eq!(watch.wait_for_change(0, Duration::from_secs(10)).version, 1);
    }
}
