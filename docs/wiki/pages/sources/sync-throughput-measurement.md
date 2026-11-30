---
title: Sync throughput of a first sync (measurement)
type: source
tags: [sync-engine, performance, hashing, uploads, measurement, windows]
sources: []
raw: raw/2026-11-30-sync-throughput-measurement.md
url:
retrieved: 2026-11-30
created: 2026-11-30
updated: 2026-11-30
---

# Sync throughput of a first sync (measurement)

Own measurement on Windows 11 Pro 10.0.26300 (Ryzen 9 9900X, 24 logical CPUs, NVMe, NTFS,
Defender on), release build, Hangar Drive 0.2.3, against the real sync server in the test
process on `localhost` (no network, no proxy, no TLS). Harness:
`crates/hangar-drive-sync/tests/throughput_bench.rs`. Backs the amendment "sync throughput and
several engines" in [[0001-foundation]].

## Key points

- **Per small file the overhead cost, not the hash.** Hashing 20,000 small files: about 1,000
  files/s on one worker, 2,700 on four, 3,400 to 3,700 on eight or more. Opening the file once
  for stat, read and stat (`FileSystem::open_read`) instead of locating it three times by path
  raised this by 15 to 18 % at one to four workers. The follow-up found the larger part: every
  file of a few KiB cleared a whole 4 MiB buffer first. Reading only what is left of the file
  gives 6,894 files/s on one worker, 13,499 on four, 16,128 on eight and 17,732 on sixteen.
  Large files reach about 6.8 GiB/s at four workers (4.5 before the follow-up); sealing about
  2 GiB/s at twelve.

> [!warning] Contradiction
> The first record (`raw/2026-11-30-sync-throughput-measurement.md`) puts the cost per small file
> down to the opens of the directory chain. The follow-up
> ([[sync-throughput-follow-up-measurement]]) shows the opens were 15 to 18 % of
> it and clearing the 4 MiB buffer most of the rest. The follow-up holds.
- **Waiting files no longer force a new walk.** The passes of a cut first scan listed every
  directory holding a file that waited for its hash; at 20,000 files the preparation took 30 to
  63 s that way and 14 to 17 s with the walk's stats carried over; 5.6 to 6.7 s after the
  follow-up's buffer fix.
- **Large folders: a fixed cost per pass.** At 184,000 files every pass spent 1 to 1.5 s on the
  walk from the index and the identification of all items before hashing for a quarter of the
  budget: about 180 files/s, the run stopped after 684 s at 120,608 files. Granting hashing at
  least three times the walk (`Budget::hash_until`, at most 5 s) finished the same preparation
  in 208 s (885 files/s), with passes of 8 to 17 s.
- **The server stores about 370 objects a second here.** Each upload is a flush of the staged
  file and a SQLite commit with `synchronous = FULL` through one write path; 4 or 8 client
  workers made no difference (131.5 s against 133.6 s for the 20k first sync). Without the
  flushes about 650 a second.
- **The rate limit decides on a real server.** At the default of 1,200 uploads a minute per
  account a first sync of small files runs at 10 files a second; the 20k first sync took
  195 s at the highest setting (12,000) against 131.5 s without a limit, and its total depends
  on how the fixed one-minute windows fall.
- **Four folders instead of one** (one engine thread, shared passes): 120.8 s against 131.5 s
  before this change, 142.4 s against 134.4 and 136.1 s after it; either way within the spread
  of the runs.
- **The whole first sync stays at the server's pace** after this change (134 to 136 s without a
  limit, hashing done after 16 to 17 s instead of 22 to 36 s): the uploads decide it.
- **Planning grows with the tree.** At 184,000 files the planning and publishing of a pass grew
  to 4 to 8 s, uninterruptible; this, not hashing or the walk, bounds the passes of a very large
  folder now.

## Significance for Hangar Drive

The client-side changes help the preparation of large folders most (about five times faster
at 184,000 files). For the whole first sync the server is the limit: its upload rate limit
first, then the flush per stored object on its disk. More client engines or workers do not move
either; see the amendment for what would.

The harness reproduces the `bench:` lines of the record. The per-pass lines and totals of the
184,000-file runs, the timing per round and the configurations A to D of the 20,000-file
preparation came from temporary instrumentation and switches that are not in the code; a
repeat with the harness alone gives the overall figures, not that breakdown.

> [!question] Unverified
> No measurement over a real network, a reverse proxy or a NAS disk; the numbers on such a
> server will be lower, and the share of the rate limit and the disk can only be estimated
> from this run.
