//! The Windows source of [`super::Conditions`] (windows-metered-and-power): the network cost
//! from WinRT `NetworkInformation` (works without package identity), the power source and the
//! energy saver from `PowerSettingRegisterNotification` with a callback, no window needed.
//!
//! Everything runs on one thread of its own, never on the WebView2 thread. The callbacks run on
//! threads of the system and only send a message to it; the thread reads, folds and publishes.
//! `NetworkInformation` uses the multithreaded apartment `windows-core` joins on first use.

use std::ffi::c_void;
use std::mem::{offset_of, size_of};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use ::windows::Networking::Connectivity::{
    ConnectionCost, NetworkCostType, NetworkInformation, NetworkStatusChangedEventHandler,
};
use windows_sys::core::GUID;
use windows_sys::Win32::Foundation::ERROR_SUCCESS;
use windows_sys::Win32::System::Power::{
    GetSystemPowerStatus, PowerSettingRegisterNotification, PowerSettingUnregisterNotification,
    DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS, POWERBROADCAST_SETTING, SYSTEM_POWER_STATUS,
};
use windows_sys::Win32::System::SystemServices::{
    GUID_ACDC_POWER_SOURCE, GUID_POWER_SAVING_STATUS,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{DEVICE_NOTIFY_CALLBACK, PBT_POWERSETTINGCHANGE};

use super::{log_change, Conditions, NetworkCost, Power, Publisher};

/// The energy saver of Windows 11 24H2 (OFF 0, STANDARD 1, HIGH_SAVINGS 2). `windows-sys`
/// 0.61.2 lacks it; the value is the SDK's (10.0.26100, `winnt.h`), which happens to be the
/// example UUID of RFC 4122 (windows-system-state-measurement).
const GUID_ENERGY_SAVER_STATUS: GUID = GUID::from_u128(0x550e8400_e29b_41d4_a716_446655440000);

/// `NetworkStatusChanged` fires several times for one switch, and the profile it describes is
/// not live: the thread reads the profile again once this long after the first event.
const NETWORK_SETTLE: Duration = Duration::from_secs(1);
/// Without change events (the registration failed) the network cost is read this often.
const NETWORK_POLL: Duration = Duration::from_secs(60);
/// Without the power source or battery saver notifications `GetSystemPowerStatus` is read this
/// often.
const POWER_POLL: Duration = Duration::from_secs(60);

/// Which readings run on a timer, because their change events could not be registered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PollPlan {
    network: Option<Duration>,
    power: Option<Duration>,
}

fn poll_plan(network_events: bool, power_events: bool) -> PollPlan {
    PollPlan {
        network: (!network_events).then_some(NETWORK_POLL),
        power: (!power_events).then_some(POWER_POLL),
    }
}

/// The readings due at one wake of the loop.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Due {
    network: bool,
    power: bool,
}

/// When the loop wakes next: the settle after a network event and the polls of [`PollPlan`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Deadlines {
    settle: Option<Instant>,
    network: Option<Instant>,
    power: Option<Instant>,
}

impl Deadlines {
    fn start(plan: PollPlan, now: Instant) -> Self {
        Self {
            settle: None,
            network: plan.network.map(|every| now + every),
            power: plan.power.map(|every| now + every),
        }
    }

    /// A network event at `now`. The first event of a burst sets the time; later ones of the
    /// same burst wait with it, so a flapping network cannot postpone the reading forever.
    fn settle_after(&mut self, now: Instant) {
        self.settle.get_or_insert(now + NETWORK_SETTLE);
    }

    fn next(&self) -> Option<Instant> {
        [self.settle, self.network, self.power]
            .into_iter()
            .flatten()
            .min()
    }

    /// The readings due at `now`; their deadlines move on by the plan.
    fn due(&mut self, plan: PollPlan, now: Instant) -> Due {
        let passed = |at: Option<Instant>| at.is_some_and(|at| at <= now);
        let due = Due {
            network: passed(self.settle) || passed(self.network),
            power: passed(self.power),
        };
        if due.network {
            self.settle = None;
            self.network = plan.network.map(|every| now + every);
        }
        if due.power {
            self.power = plan.power.map(|every| now + every);
        }
        due
    }
}

/// A message to the thread.
#[derive(Debug)]
enum Signal {
    NetworkChanged,
    Power(PowerReport),
    Stop,
}

/// One value of a power setting notification, copied out of the callback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PowerReport {
    /// `GUID_ACDC_POWER_SOURCE`: 0 mains, 1 battery, 2 UPS.
    Source(u32),
    /// `GUID_POWER_SAVING_STATUS`, the battery saver before 24H2.
    BatterySaver(bool),
    /// `GUID_ENERGY_SAVER_STATUS`, the energy saver of 24H2.
    EnergySaver(bool),
}

impl PowerReport {
    fn of(setting: &GUID, value: u32) -> Option<Self> {
        if same_guid(setting, &GUID_ACDC_POWER_SOURCE) {
            Some(Self::Source(value))
        } else if same_guid(setting, &GUID_POWER_SAVING_STATUS) {
            Some(Self::BatterySaver(value != 0))
        } else if same_guid(setting, &GUID_ENERGY_SAVER_STATUS) {
            // STANDARD and HIGH_SAVINGS both mean the energy saver is on.
            Some(Self::EnergySaver(value != 0))
        } else {
            None
        }
    }
}

/// `windows-sys` GUIDs have no `PartialEq`.
fn same_guid(a: &GUID, b: &GUID) -> bool {
    a.data1 == b.data1 && a.data2 == b.data2 && a.data3 == b.data3 && a.data4 == b.data4
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Supply {
    Mains,
    Battery,
}

/// The power state folded from the first `GetSystemPowerStatus` and the notifications after it.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct PowerState {
    supply: Option<Supply>,
    battery_saver: bool,
    energy_saver: bool,
}

impl PowerState {
    fn from_status(status: Option<SYSTEM_POWER_STATUS>) -> Self {
        let Some(status) = status else {
            return Self::default();
        };
        Self {
            supply: match status.ACLineStatus {
                0 => Some(Supply::Battery),
                1 => Some(Supply::Mains),
                _ => None,
            },
            // 1 = the battery saver (before 24H2) or the energy saver (24H2) is on.
            battery_saver: status.SystemStatusFlag == 1,
            energy_saver: false,
        }
    }

    /// A polled status over the folded state: the supply and the saver flag come from it, the
    /// 24H2 energy saver keeps what its own notification said; a failed reading changes nothing.
    fn refresh(&mut self, status: Option<SYSTEM_POWER_STATUS>) {
        if status.is_none() {
            return;
        }
        let polled = Self::from_status(status);
        self.supply = polled.supply;
        self.battery_saver = polled.battery_saver;
    }

    fn apply(&mut self, report: PowerReport) {
        match report {
            PowerReport::Source(0) => self.supply = Some(Supply::Mains),
            // A UPS runs on stored energy just as a battery does.
            PowerReport::Source(1 | 2) => self.supply = Some(Supply::Battery),
            PowerReport::Source(_) => self.supply = None,
            PowerReport::BatterySaver(on) => self.battery_saver = on,
            PowerReport::EnergySaver(on) => self.energy_saver = on,
        }
    }

    fn power(self) -> Power {
        match self.supply {
            Some(Supply::Mains) => Power::Mains,
            Some(Supply::Battery) => Power::Battery {
                saver: self.battery_saver || self.energy_saver,
            },
            None => Power::Unknown,
        }
    }
}

/// The rule of windows-metered-and-power: fixed or variable cost, roaming or over the data
/// limit is metered.
fn network_cost(kind: NetworkCostType, roaming: bool, over_data_limit: bool) -> NetworkCost {
    if roaming || over_data_limit {
        return NetworkCost::Metered;
    }
    match kind {
        NetworkCostType::Unrestricted => NetworkCost::Unmetered,
        NetworkCostType::Fixed | NetworkCostType::Variable => NetworkCost::Metered,
        _ => NetworkCost::Unknown,
    }
}

fn cost_of(cost: &ConnectionCost) -> NetworkCost {
    match (cost.NetworkCostType(), cost.Roaming(), cost.OverDataLimit()) {
        (Ok(kind), Ok(roaming), Ok(over)) => network_cost(kind, roaming, over),
        _ => NetworkCost::Unknown,
    }
}

/// Reads the internet profile again; profile objects do not follow later changes.
fn read_network() -> NetworkCost {
    match NetworkInformation::GetInternetConnectionProfile() {
        Ok(profile) => match profile.GetConnectionCost() {
            Ok(cost) => cost_of(&cost),
            Err(_) => NetworkCost::Unknown,
        },
        // No profile comes back as an empty result (code S_OK): no internet connection.
        Err(error) if error.code().is_ok() => NetworkCost::Offline,
        Err(_) => NetworkCost::Unknown,
    }
}

fn read_power_status() -> Option<SYSTEM_POWER_STATUS> {
    let mut status = SYSTEM_POWER_STATUS::default();
    // SAFETY: `status` is a valid, writable SYSTEM_POWER_STATUS for the call.
    let ok = unsafe { GetSystemPowerStatus(&mut status) };
    (ok != 0).then_some(status)
}

pub(super) fn read_now() -> Conditions {
    Conditions {
        network: read_network(),
        power: PowerState::from_status(read_power_status()).power(),
    }
}

/// The thread; dropping it stops the thread, which unregisters every notification first.
#[derive(Debug)]
pub(super) struct Source {
    signals: Sender<Signal>,
    thread: Option<JoinHandle<()>>,
}

impl Source {
    pub(super) fn start(publisher: Publisher) -> Self {
        let (signals, receiver) = mpsc::channel();
        let sender = signals.clone();
        let spawned = std::thread::Builder::new()
            .name("hangar-drive-conditions".into())
            .spawn(move || run(&publisher, sender, &receiver));
        let thread = match spawned {
            Ok(thread) => Some(thread),
            Err(error) => {
                eprintln!("hangar-drive: conditions thread not started: {error}");
                None
            }
        };
        Self { signals, thread }
    }
}

impl Drop for Source {
    fn drop(&mut self) {
        // A thread that already ended dropped its receiver; there is nothing left to stop.
        let _ = self.signals.send(Signal::Stop);
        if let Some(thread) = self.thread.take() {
            if thread.join().is_err() {
                eprintln!("hangar-drive: conditions thread ended with a panic");
            }
        }
    }
}

fn run(publisher: &Publisher, sender: Sender<Signal>, signals: &Receiver<Signal>) {
    // The handler comes first, so a switch between it and the first reading still arrives as an
    // event; the other way round it would go unseen until the next one.
    let network_events = NetworkRegistration::register(sender.clone());
    let mut network = read_network();
    let mut power = PowerState::from_status(read_power_status());
    report(publisher, network, power);

    // Each registration's callback fires right away with the current value; the channel keeps
    // those reports until the loop folds them over the first reading.
    let power_events = PowerRegistration::register(sender);
    let plan = poll_plan(network_events.is_some(), power_events.complete);
    if plan.power.is_some() {
        eprintln!("hangar-drive: power changes not followed, polling instead");
    }

    let mut deadlines = Deadlines::start(plan, Instant::now());
    loop {
        let received = match deadlines.next() {
            Some(at) => signals.recv_timeout(at.saturating_duration_since(Instant::now())),
            None => signals.recv().map_err(|_| RecvTimeoutError::Disconnected),
        };
        match received {
            Ok(Signal::NetworkChanged) => deadlines.settle_after(Instant::now()),
            Ok(Signal::Power(change)) => {
                power.apply(change);
                report(publisher, network, power);
            }
            Err(RecvTimeoutError::Timeout) => {
                let due = deadlines.due(plan, Instant::now());
                if due.network {
                    network = read_network();
                }
                if due.power {
                    power.refresh(read_power_status());
                }
                report(publisher, network, power);
            }
            Ok(Signal::Stop) | Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    drop(network_events);
    drop(power_events);
}

fn report(publisher: &Publisher, network: NetworkCost, power: PowerState) {
    let conditions = Conditions {
        network,
        power: power.power(),
    };
    if publisher.publish(conditions) {
        log_change(conditions);
    }
}

/// The `NetworkStatusChanged` handler, removed on drop.
struct NetworkRegistration {
    token: i64,
}

impl NetworkRegistration {
    fn register(sender: Sender<Signal>) -> Option<Self> {
        let handler = NetworkStatusChangedEventHandler::new(move |_| {
            // The thread may have ended already; then nobody needs the news.
            let _ = sender.send(Signal::NetworkChanged);
            Ok(())
        });
        match NetworkInformation::NetworkStatusChanged(&handler) {
            Ok(token) => Some(Self { token }),
            Err(error) => {
                eprintln!("hangar-drive: network changes not followed, polling instead: {error}");
                None
            }
        }
    }
}

impl Drop for NetworkRegistration {
    fn drop(&mut self) {
        if let Err(error) = NetworkInformation::RemoveNetworkStatusChanged(self.token) {
            eprintln!("hangar-drive: network change handler not removed: {error}");
        }
    }
}

/// The power setting notifications, unregistered on drop.
struct PowerRegistration {
    handles: Vec<*mut c_void>,
    /// The power source and the battery saver are both followed; otherwise they are polled.
    complete: bool,
}

impl PowerRegistration {
    fn register(sender: Sender<Signal>) -> Self {
        // Whether a callback can still be running after `PowerSettingUnregisterNotification`
        // returns is not documented, nor whether the system copies the subscribe parameters.
        // So both live for the rest of the process: two small allocations per monitor, plus the
        // channel the leaked sender keeps open (its receiver ends with the thread, so nothing
        // queues there afterwards), and the app starts one monitor.
        let context: &'static Sender<Signal> = Box::leak(Box::new(sender));
        let parameters: &'static DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS =
            Box::leak(Box::new(DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS {
                Callback: Some(power_callback),
                Context: std::ptr::from_ref(context).cast_mut().cast(),
            }));
        let settings = [
            ("power source", GUID_ACDC_POWER_SOURCE, true),
            ("battery saver", GUID_POWER_SAVING_STATUS, true),
            // Only Windows 11 24H2 and later know it; elsewhere the battery saver stands in.
            ("energy saver", GUID_ENERGY_SAVER_STATUS, false),
        ];
        let mut handles = Vec::with_capacity(settings.len());
        let mut complete = true;
        for (name, setting, expected) in settings {
            let mut handle: *mut c_void = std::ptr::null_mut();
            // SAFETY: `setting` and `handle` are valid for the call; with DEVICE_NOTIFY_CALLBACK
            // the recipient is a DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS, here one that is never
            // freed, whose callback and context stay valid for the rest of the process.
            let status = unsafe {
                PowerSettingRegisterNotification(
                    &setting,
                    DEVICE_NOTIFY_CALLBACK,
                    std::ptr::from_ref(parameters).cast_mut().cast(),
                    &mut handle,
                )
            };
            if status == ERROR_SUCCESS {
                handles.push(handle);
            } else if expected {
                eprintln!("hangar-drive: {name} changes not followed: error {status}");
                complete = false;
            }
        }
        Self { handles, complete }
    }
}

impl Drop for PowerRegistration {
    fn drop(&mut self) {
        for handle in self.handles.drain(..) {
            // SAFETY: `handle` came from a successful PowerSettingRegisterNotification and is
            // unregistered exactly once.
            let status = unsafe { PowerSettingUnregisterNotification(handle as isize) };
            if status != ERROR_SUCCESS {
                eprintln!("hangar-drive: power notification not unregistered: error {status}");
            }
        }
    }
}

/// Runs on a thread of the system: copies the value out and sends it on, nothing else.
unsafe extern "system" fn power_callback(
    context: *const c_void,
    kind: u32,
    setting: *const c_void,
) -> u32 {
    if kind != PBT_POWERSETTINGCHANGE || context.is_null() || setting.is_null() {
        return ERROR_SUCCESS;
    }
    // SAFETY: `context` is the `Sender` PowerRegistration::register leaked, valid for the rest
    // of the process; `Sender` is `Sync`, so a shared reference from this thread is sound.
    let sender = unsafe { &*context.cast::<Sender<Signal>>() };
    // SAFETY: for PBT_POWERSETTINGCHANGE the system passes a POWERBROADCAST_SETTING that is
    // valid for the duration of the call.
    if let Some(report) = unsafe { read_setting(setting.cast()) } {
        let _ = sender.send(Signal::Power(report));
    }
    ERROR_SUCCESS
}

/// # Safety
///
/// `setting` points to a POWERBROADCAST_SETTING followed by `DataLength` bytes of data.
unsafe fn read_setting(setting: *const POWERBROADCAST_SETTING) -> Option<PowerReport> {
    // SAFETY: the caller guarantees a readable header.
    let (guid, length) = unsafe { ((*setting).PowerSetting, (*setting).DataLength) };
    if (length as usize) < size_of::<u32>() {
        return None;
    }
    // SAFETY: `DataLength` bytes follow at `Data` (checked above to be at least four); the
    // struct declares only one, so the bytes are read through the whole allocation's pointer,
    // unaligned to be safe.
    let value = unsafe {
        setting
            .cast::<u8>()
            .add(offset_of!(POWERBROADCAST_SETTING, Data))
            .cast::<u32>()
            .read_unaligned()
    };
    PowerReport::of(&guid, value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cost_types_map_to_the_rule() {
        assert_eq!(
            network_cost(NetworkCostType::Unrestricted, false, false),
            NetworkCost::Unmetered
        );
        assert_eq!(
            network_cost(NetworkCostType::Fixed, false, false),
            NetworkCost::Metered
        );
        assert_eq!(
            network_cost(NetworkCostType::Variable, false, false),
            NetworkCost::Metered
        );
        assert_eq!(
            network_cost(NetworkCostType::Unknown, false, false),
            NetworkCost::Unknown
        );
        assert_eq!(
            network_cost(NetworkCostType::Unrestricted, true, false),
            NetworkCost::Metered,
            "roaming"
        );
        assert_eq!(
            network_cost(NetworkCostType::Unrestricted, false, true),
            NetworkCost::Metered,
            "over the data limit"
        );
    }

    #[test]
    fn notifications_are_told_apart_by_their_guid() {
        assert_eq!(
            PowerReport::of(&GUID_ACDC_POWER_SOURCE, 1),
            Some(PowerReport::Source(1))
        );
        assert_eq!(
            PowerReport::of(&GUID_POWER_SAVING_STATUS, 1),
            Some(PowerReport::BatterySaver(true))
        );
        assert_eq!(
            PowerReport::of(&GUID_ENERGY_SAVER_STATUS, 2),
            Some(PowerReport::EnergySaver(true)),
            "high savings"
        );
        assert_eq!(
            PowerReport::of(&GUID_ENERGY_SAVER_STATUS, 0),
            Some(PowerReport::EnergySaver(false))
        );
        assert_eq!(PowerReport::of(&GUID::from_u128(1), 1), None);
    }

    #[test]
    fn a_setting_is_read_out_of_its_broadcast() {
        // The header of a POWERBROADCAST_SETTING followed by four data bytes, as the system
        // passes it: the same layout, with the data as a whole `u32`.
        #[repr(C)]
        struct Broadcast {
            setting: GUID,
            length: u32,
            data: u32,
        }
        assert_eq!(
            offset_of!(Broadcast, data),
            offset_of!(POWERBROADCAST_SETTING, Data)
        );
        let mut broadcast = Broadcast {
            setting: GUID_ACDC_POWER_SOURCE,
            length: 4,
            data: 2,
        };
        let pointer = std::ptr::from_ref(&broadcast).cast::<POWERBROADCAST_SETTING>();
        // SAFETY: the header is followed by four initialized data bytes.
        assert_eq!(
            unsafe { read_setting(pointer) },
            Some(PowerReport::Source(2))
        );
        broadcast.length = 1;
        let pointer = std::ptr::from_ref(&broadcast).cast::<POWERBROADCAST_SETTING>();
        // SAFETY: as above; too short a value is refused before it is read.
        assert_eq!(unsafe { read_setting(pointer) }, None);
    }

    #[test]
    fn only_a_state_without_change_events_is_polled() {
        assert_eq!(
            poll_plan(true, true),
            PollPlan {
                network: None,
                power: None
            }
        );
        assert_eq!(
            poll_plan(false, true),
            PollPlan {
                network: Some(NETWORK_POLL),
                power: None
            }
        );
        assert_eq!(
            poll_plan(true, false),
            PollPlan {
                network: None,
                power: Some(POWER_POLL)
            }
        );
        assert_eq!(POWER_POLL, Duration::from_secs(60));
    }

    #[test]
    fn the_deadlines_name_the_reading_that_is_due() {
        let start = Instant::now();
        let at = |secs| start + Duration::from_secs(secs);
        let plan = poll_plan(false, false);
        let mut deadlines = Deadlines::start(plan, start);
        assert_eq!(deadlines.next(), Some(at(60)));
        assert_eq!(deadlines.due(plan, at(30)), Due::default(), "nothing yet");

        // A network event settles first and is read alone; the power poll keeps its time.
        deadlines.settle_after(at(30));
        assert_eq!(deadlines.next(), Some(at(31)));
        assert_eq!(
            deadlines.due(plan, at(31)),
            Due {
                network: true,
                power: false
            }
        );
        assert_eq!(deadlines.next(), Some(at(60)), "the power poll");
        assert_eq!(
            deadlines.due(plan, at(60)),
            Due {
                network: false,
                power: true
            }
        );
        assert_eq!(deadlines.next(), Some(at(91)), "the network poll again");

        // With every event registered only a settle wakes the loop.
        let quiet = poll_plan(true, true);
        let mut deadlines = Deadlines::start(quiet, start);
        assert_eq!(deadlines.next(), None);
        deadlines.settle_after(at(5));
        deadlines.settle_after(at(5) + Duration::from_millis(500));
        assert_eq!(
            deadlines.next(),
            Some(at(6)),
            "a burst keeps its first time"
        );
        assert!(deadlines.due(quiet, at(6)).network);
        assert_eq!(deadlines.next(), None);
    }

    #[test]
    fn a_polled_status_keeps_the_energy_saver_of_its_notification() {
        let mut state = PowerState::default();
        state.apply(PowerReport::EnergySaver(true));
        let on_battery = SYSTEM_POWER_STATUS {
            ACLineStatus: 0,
            ..SYSTEM_POWER_STATUS::default()
        };
        state.refresh(Some(on_battery));
        assert_eq!(state.power(), Power::Battery { saver: true });
        let on_mains = SYSTEM_POWER_STATUS {
            ACLineStatus: 1,
            SystemStatusFlag: 1,
            ..SYSTEM_POWER_STATUS::default()
        };
        state.refresh(Some(on_mains));
        assert_eq!(state.power(), Power::Mains);
        state.refresh(None);
        assert_eq!(
            state.power(),
            Power::Mains,
            "a failed reading keeps the last state"
        );
    }

    #[test]
    fn power_folds_the_first_status_and_the_notifications() {
        let desktop = SYSTEM_POWER_STATUS {
            ACLineStatus: 1,
            BatteryFlag: 128,
            ..SYSTEM_POWER_STATUS::default()
        };
        let mut state = PowerState::from_status(Some(desktop));
        assert_eq!(state.power(), Power::Mains);

        state.apply(PowerReport::Source(1));
        assert_eq!(state.power(), Power::Battery { saver: false });
        state.apply(PowerReport::EnergySaver(true));
        assert_eq!(state.power(), Power::Battery { saver: true });
        state.apply(PowerReport::EnergySaver(false));
        state.apply(PowerReport::BatterySaver(true));
        assert_eq!(state.power(), Power::Battery { saver: true });
        state.apply(PowerReport::Source(2));
        assert_eq!(
            state.power(),
            Power::Battery { saver: true },
            "a UPS counts as battery"
        );
        state.apply(PowerReport::Source(0));
        assert_eq!(
            state.power(),
            Power::Mains,
            "the saver on mains holds nothing"
        );
        state.apply(PowerReport::Source(7));
        assert_eq!(state.power(), Power::Unknown);

        let on_battery_saving = SYSTEM_POWER_STATUS {
            ACLineStatus: 0,
            SystemStatusFlag: 1,
            ..SYSTEM_POWER_STATUS::default()
        };
        assert_eq!(
            PowerState::from_status(Some(on_battery_saving)).power(),
            Power::Battery { saver: true }
        );
        let unknown_line = SYSTEM_POWER_STATUS {
            ACLineStatus: 255,
            ..SYSTEM_POWER_STATUS::default()
        };
        assert_eq!(
            PowerState::from_status(Some(unknown_line)).power(),
            Power::Unknown
        );
        assert_eq!(PowerState::from_status(None).power(), Power::Unknown);
    }
}
