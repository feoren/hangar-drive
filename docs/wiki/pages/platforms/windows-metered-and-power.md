---
title: "Windows: detecting metered networks, battery and energy saver"
type: platform
tags: [windows, metered, power, battery, transfers]
sources: ["[[windows-system-state-measurement]]"]
created: 2026-11-29
updated: 2026-11-29
---

# Windows: detecting metered networks, battery and energy saver

For "pause and economical networks" (ADR 0001, amendment 2026-11-29; UX open question on metered
networks). Hangar Drive is an unpackaged Win32 app; the minimum is Windows 10 1809 (17763).

## Metered network

| Way | Read | Change events | Minimum | Notes |
| --- | --- | --- | --- | --- |
| WinRT `NetworkInformation` | `GetInternetConnectionProfile().GetConnectionCost()` | `NetworkStatusChanged` | 10240 | works without package identity ([[windows-system-state-measurement]]); profile objects are not live, so query again in the handler and debounce |
| Win32 hint | `GetNetworkConnectivityHint` | `NotifyNetworkConnectivityHintChange` (`InitialNotification`), ended with `CancelMibChangeNotify2` | **19041** | only `windows-sys`; on 1809 only through `GetProcAddress`, because a static import the DLL lacks stops the program from starting (general loader behaviour, not measured here) |
| COM NLM | `INetworkCostManager::GetCost` | `INetworkCostManagerEvents::CostChanged` | 8 | needs a COM class of its own (`#[implement]`), most effort |

Microsoft's list of WinRT APIs not supported in desktop apps names no Connectivity API
(learn.microsoft.com, "WinRT APIs not supported in desktop apps", 2026-07-22).

**Choice:** WinRT `GetConnectionCost()` plus `NetworkStatusChanged` on a backend thread of its own
(not the WebView2 STA thread). Metered means `NetworkCostType` Fixed or Variable, or `Roaming`, or
`OverDataLimit`. No profile means offline, not metered. Features: `windows` with
`Networking_Connectivity` and `Foundation`.

> [!question] Unverified
> A real switch to a metered Wi-Fi and the arrival of the event in Rust are not measured yet.

## Battery and energy saver

- Read: `GetSystemPowerStatus`: `ACLineStatus` (0 battery, 1 mains, 255 unknown) and
  `SystemStatusFlag` (1 = energy saver on). Microsoft names it the documented way for the
  Windows 11 24H2 energy saver too.
- Events without a window: `PowerSettingRegisterNotification` (powrprof, Windows 7+) with
  `DEVICE_NOTIFY_CALLBACK`; the callback fires right after registering, with the current value.
  GUIDs: `GUID_ACDC_POWER_SOURCE` (0 mains, 1 battery, 2 UPS), `GUID_POWER_SAVING_STATUS` (the
  old battery saver), `GUID_ENERGY_SAVER_STATUS` (24H2; OFF, STANDARD, HIGH_SAVINGS; missing in
  `windows-sys` 0.61.2, see [[windows-system-state-measurement]]). Sleep and wake:
  `PowerRegisterSuspendResumeNotification`.
- WinRT alternative: `Windows.System.Power.PowerManager` with its `*Changed` events, also
  unpackaged ([[windows-system-state-measurement]]).
- The energy saver can be on at mains power too.

**Choice:** `PowerSettingRegisterNotification` with a callback for the three GUIDs, all from
`windows-sys` (`Win32_System_Power`, `Win32_System_SystemServices`, `Win32_UI_WindowsAndMessaging`,
`Win32_Foundation`); a failed registration of the energy saver GUID on older systems is tolerated.
The callback runs on a foreign thread and only posts a message to the engine. Large transfers
wait only on "battery and energy saver on", not on battery alone (a conclusion, not a
measurement).

> [!question] Unverified
> `SystemStatusFlag` and `GUID_ENERGY_SAVER_STATUS` on a 24H2 laptop with a battery.

## macOS and Linux (for later)

- macOS: `NWPathMonitor` (`isExpensive`, `isConstrained`), `ProcessInfo.isLowPowerModeEnabled`
  with `NSProcessInfoPowerStateDidChange`; the power source through IOKit [UNVERIFIED].
- Linux: NetworkManager `Metered` over D-Bus or GIO `GNetworkMonitor:network-metered`; UPower
  `OnBattery`, power-profiles-daemon `power-saver` [UNVERIFIED].

## Sources

- learn.microsoft.com: `NetworkInformation`, `NotifyNetworkConnectivityHintChange`,
  `INetworkCostManager::GetCost`, `SYSTEM_POWER_STATUS`, "Power Setting GUIDs",
  `PowerSettingRegisterNotification`, `PowerRegisterSuspendResumeNotification`, "Energy Saver"
  (hardware guide, 2024-06)
- windows-rs sources: `windows` 0.62.2 `Networking/Connectivity`; `windows-sys` 0.61.2
  `Win32/System/Power` and `Win32/NetworkManagement/IpHelper`
