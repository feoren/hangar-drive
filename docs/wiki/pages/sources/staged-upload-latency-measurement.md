---
title: Command waits while a first upload commits in stages (measurement)
type: source
tags: [sync-engine, performance, responsiveness, measurement, windows]
sources: []
raw: raw/2026-12-25-staged-upload-latency-measurement.md
url:
retrieved: 2026-12-25
created: 2026-12-25
updated: 2026-12-25
---

# Command waits while a first upload commits in stages (measurement)

Own measurement on Windows 11, release build, 40,000 files of 1 to 4 KiB against the real
server on `localhost`, a command every 300 ms, other builds running at the same time.

## Key points

- Before: median wait 65 ms, p90 560 ms, p99 2.0 s, longest 4.4 s, 28 of 802 commands over
  1 s, all during the upload. The intermediate commit was encoded again in every pass it did
  not finish in, up to 2.9 s in one piece.
- With the stage and its encoding kept across passes: p90 117 ms, longest 2.3 s, 7 of 962
  over 1 s; what was left came from reading the committed head's objects back (1.5 s).
- With the reachable set kept as well: median 39 ms, p90 74 ms, p99 150 ms, longest 454 ms,
  none of 1044 over 1 s.
- One run per state, so the spread between runs under load is not known.

## Significance for Hangar Drive

Backs the amendment "an intermediate commit goes on across passes" in [[0001-foundation]].
