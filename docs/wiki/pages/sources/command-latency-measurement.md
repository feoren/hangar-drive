---
title: Command latency while a large folder is prepared (measurement)
type: source
tags: [sync-engine, performance, responsiveness, measurement, windows]
sources: ["[[sync-throughput-measurement]]", "[[sync-throughput-follow-up-measurement]]"]
raw: raw/2026-12-01-command-latency-measurement.md
url:
retrieved: 2026-12-01
created: 2026-12-01
updated: 2026-12-01
---

# Command latency while a large folder is prepared (measurement)

Own measurement on the machine of [[sync-throughput-measurement]] (Windows 11 Pro 10.0.26300,
24 logical CPUs, NVMe, NTFS, Defender on, release build, Rust 1.100.0, Hangar Drive 0.2.3). The
engine thread runs as the app starts it and prepares a new folder of 184,000 files of 1 to 4 KiB
(the owner's file count) against the real server on `localhost`; the test thread sends a command
that does nothing every second (or every 200 ms) and records how long it waits for the engine
thread. Harness: `crates/hangar-drive-sync/tests/throughput_bench.rs`, test `command_latency`.

## Key points

- **Before** (commit `530274c`, a command a second): median wait 1.2 s, p90 2.0 s, p99 2.4 s,
  longest 5.6 s (the first walk, 7 s in one piece). 268 of 269 commands waited more than
  100 ms. Every command ended the hashing of its pass, and the next pass walked and identified
  all 184,000 items again (about 1.5 s) before it hashed anything: after 600 s only 70,000 files
  were hashed.
- **After** (the scan goes on across passes, the round ends after its scan when a command waits):
  median 19 ms, p90 0.8 s, longest 7.3 s, 6 of 58 commands over 1 s; every file hashed after
  86 s. An earlier build of the change with a command every 200 ms: median 3 ms, p99 88 ms,
  longest 1.4 s, every file hashed after 47 s.
- **What still holds a command:** the whole-tree work after a scan, in one piece: building the
  local tree, the plan (about 0.3 s), the encoding of the merged tree (0.9 to 1.6 s) and the first
  ask and queue of a new upload (0.4 to 1.0 s), 3 to 7 s together at 140,000 to 180,000 items.
  Also the identification of a fresh scan's items (0.4 to 0.5 s) with its hash jobs (0.2 to
  0.4 s).
- Not measured: the uploads of a whole first sync after the preparation.

## Significance for Hangar Drive

Backs the amendment "the window never waits for the engine" in
[[0001-foundation|ADR 0001]]: the walk and the hashing of a large folder no longer hold the
window, and a person who clicks no longer slows the preparation down. The remaining waits come
from planning and encoding the whole tree, which only incremental planning (ADR 0001, amendment
"sync throughput and several engines", step 3) removes.
