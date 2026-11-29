---
title: "Measurement: network cost, power state and shell extensions on Windows 11"
type: source
tags: [windows, metered, power, explorer, measurement]
sources: []
raw: raw/2026-11-29-windows-system-state-measurement.md
url:
retrieved: 2026-11-29
created: 2026-11-29
updated: 2026-11-29
---

# Measurement: network cost, power state and shell extensions on Windows 11

Own measurement on Windows 11 build 26300 in a process without package identity.

## Key points

- `NetworkInformation.GetConnectionCost()` answers in an unpackaged desktop process.
- `Windows.System.Power.PowerManager` answers there too (energy saver, power supply, battery).
- The machine has only the two system icon overlays and one sync root (Windows CrossDevice).
- The SDK defines `GUID_ENERGY_SAVER_STATUS` with the RFC 4122 example UUID; `windows-sys`
  0.61.2 lacks the constant.

## Significance for Hangar Drive

Backs the choice of APIs in [[windows-metered-and-power]]. Still open: a real switch to a metered
network and a laptop with battery and energy saver on Windows 11 24H2.
