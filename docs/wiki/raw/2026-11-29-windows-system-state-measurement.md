# Measurement: network cost, power state and shell extensions on Windows 11

- Date: 2026-11-29
- Platform: Windows 11 Pro, build 26300, desktop without a battery
- Process: Windows PowerShell 5.1 (a desktop process without package identity), in-memory queries only

## Network cost (WinRT)

`[Windows.Networking.Connectivity.NetworkInformation]::GetInternetConnectionProfile().GetConnectionCost()`

    NetworkCostType               : Unrestricted
    Roaming                       : False
    OverDataLimit                 : False
    ApproachingDataLimit          : False
    BackgroundDataUsageRestricted : False

## Power (WinRT and WinForms)

`[Windows.System.Power.PowerManager]`

    EnergySaverStatus  : Disabled
    PowerSupplyStatus  : Adequate
    BatteryStatus      : NotPresent

`[System.Windows.Forms.SystemInformation]::PowerStatus`: `PowerLineStatus=Online`, `BatteryChargeStatus=NoSystemBattery`.

## Shell extensions registered on this machine

- `HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\ShellIconOverlayIdentifiers`:
  `EnhancedStorageShell`, `Offline Files`. Nothing under HKCU.
- `HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\SyncRootManager`: one entry of Windows
  CrossDevice (user SID removed).

## SDK finding

Windows SDK 10.0.26100, `winnt.h` line 17765: `GUID_ENERGY_SAVER_STATUS` is defined as
`{550E8400-E29B-41D4-A716-446655440000}`, the well-known example UUID of RFC 4122.
`windows-sys` 0.61.2 has no constant for it.
