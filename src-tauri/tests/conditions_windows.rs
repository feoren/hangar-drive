//! Reads the real network and power state of this machine through the Windows APIs. What the
//! machine reports depends on where it stands (mains or battery, metered or not), so the tests
//! do not assert one state: they assert that the monitor publishes a first reading, that it
//! agrees with a direct reading, that the rule follows from it, and that the monitor stops.
#![cfg(windows)]

use std::time::{Duration, Instant};

use hangar_drive_lib::conditions::{large_transfers, read_now, ConditionsMonitor};

#[test]
fn a_direct_reading_is_stable() {
    // Two readings a moment apart describe the same machine; a reader that mixed up fields or
    // returned garbage would not match itself.
    assert_eq!(read_now(), read_now());
}

#[test]
fn the_monitor_publishes_the_first_reading_and_stops_cleanly() {
    let monitor = ConditionsMonitor::start();
    let watch = monitor.watch();
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut snapshot = watch.snapshot();
    while snapshot.version == 0 && Instant::now() < deadline {
        snapshot = watch.wait_for_change(0, deadline.saturating_duration_since(Instant::now()));
    }
    // Version 0 is the unknown state before any reading; a machine that reports nothing at
    // all keeps it, and a direct reading then reports nothing either.
    assert_eq!(snapshot.conditions, read_now());
    assert_eq!(watch.large_transfers(), large_transfers(watch.current()));
    // Dropping the monitor ends its thread and unregisters every notification; it must
    // return, not hang.
    drop(monitor);
    let last = watch.current();
    assert_eq!(last, read_now());
}
