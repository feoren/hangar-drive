---
title: Command latency with the plan made in steps, measured again (measurement)
type: source
tags: [sync-engine, performance, responsiveness, measurement, windows]
sources: ["[[stepwise-planning-measurement]]"]
raw: raw/2026-12-04-stepwise-planning-remeasurement.md
url:
retrieved: 2026-12-04
created: 2026-12-04
updated: 2026-12-04
---

# Command latency with the plan made in steps, measured again (measurement)

A second run of the measurement in [[stepwise-planning-measurement]] by the acceptance review
of the change "large folders planned in steps": same machine, harness and data set (184,000
files of 1 to 4 KiB, a command that does nothing every second, release build), with other
builds running in parallel. The build was the second step of the change before the fixes of
the security and acceptance reviews.

## Key points

- Median wait 31 ms, p90 95 ms, p99 235 ms, longest 386 ms; 1 of 220 commands over 250 ms,
  21 over 100 ms, none over 1 s; preparation 230 s.
- The two longest waits (386 and 248 ms) came within 1.5 s of each other during the
  preparation. Which part of a pass held them was not recorded.
- Median and p90 are close to the first run of the second step (26 and 68 ms there); its
  longest wait was 225 ms.

## Significance for Hangar Drive

The longest wait of the second step is 225 and 386 ms in two runs, not a fixed bound: the
amendment "large folders planned in steps" in [[0001-foundation|ADR 0001]] cites both. The gain
against 8,110 ms before the change holds in both runs.
