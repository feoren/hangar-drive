# Command waits while a first upload commits in stages

- Date: 2026-12-25
- Machine: Windows 11 Pro 10.0.26300, 24 logical CPUs, NTFS; other builds ran at the same
  time (load not recorded).
- Build: release profile, Hangar Drive 0.3.5 development state.
- Harness: `crates/hangar-drive-sync/tests/throughput_bench.rs` test `command_latency`
  (`#[ignore]`), the real sync server in the test process on `localhost`, 40,000 files of 1 to
  4 KiB, a command that does nothing 300 ms after the last answer.
- Settings: `HANGAR_DRIVE_BENCH_SMALL=40000 HANGAR_DRIVE_BENCH_LARGE=0
  HANGAR_DRIVE_BENCH_SMALL_MAX_KIB=4 HANGAR_DRIVE_BENCH_LATENCY_FULL=1
  HANGAR_DRIVE_BENCH_PROBE_MS=300`, stopped by `HANGAR_DRIVE_BENCH_LIMIT_S` (420 s before, 360 s
  after).
- The builds carried temporary timing spans that print every step still running while a
  command waits (removed again).

## Before (commit 4f68c21)

```
bench: stopped at the limit of 420 s
bench: ran 420.1 s: walk until 3.7 s, hashing until 69.7 s; 802 commands
bench: wait     all: n   802, p50     65 ms, p90    560 ms, p99   1977 ms, max   4417 ms; over 100 ms 320, over 250 ms 194, over 1 s 28
bench: wait    walk: n    12, p50      2 ms, p90      5 ms, p99      9 ms, max      9 ms; over 100 ms 0, over 250 ms 0, over 1 s 0
bench: wait prepare: n   194, p50     27 ms, p90     76 ms, p99    254 ms, max    499 ms; over 100 ms 9, over 250 ms 3, over 1 s 0
bench: wait  upload: n   596, p50    106 ms, p90    668 ms, p99   2414 ms, max   4417 ms; over 100 ms 311, over 250 ms 191, over 1 s 28
```

Of the waits above 500 ms the timing spans put most in `codec::encode` inside
`FolderSync::publish_stage` (up to 2.9 s in one piece), then `stage_ready` (once 1.3 s).

## After the kept stage alone

```
bench: stopped at the limit of 360 s
bench: ran 360.0 s: walk until 4.9 s, hashing until 53.9 s; 962 commands
bench: wait     all: n   962, p50     40 ms, p90    117 ms, p99    700 ms, max   2305 ms; over 100 ms 119, over 250 ms 49, over 1 s 7
bench: wait    walk: n    16, p50      4 ms, p90     10 ms, p99     18 ms, max     18 ms; over 100 ms 0, over 250 ms 0, over 1 s 0
bench: wait prepare: n   143, p50     17 ms, p90     94 ms, p99    519 ms, max    614 ms; over 100 ms 13, over 250 ms 5, over 1 s 0
bench: wait  upload: n   803, p50     42 ms, p90    128 ms, p99    835 ms, max   2305 ms; over 100 ms 106, over 250 ms 44, over 1 s 7
```

Longest remaining piece: `codec::reachable` of the committed head (up to 1.5 s).

## After the kept stage and the kept reachable set

```
bench: stopped at the limit of 360 s
bench: ran 360.3 s: walk until 4.3 s, hashing until 51.1 s; 1044 commands
bench: wait     all: n  1044, p50     39 ms, p90     74 ms, p99    150 ms, max    454 ms; over 100 ms 43, over 250 ms 5, over 1 s 0
bench: wait    walk: n    14, p50      3 ms, p90      8 ms, p99     26 ms, max     26 ms; over 100 ms 0, over 250 ms 0, over 1 s 0
bench: wait prepare: n   143, p50     18 ms, p90     70 ms, p99    131 ms, max    160 ms; over 100 ms 6, over 250 ms 0, over 1 s 0
bench: wait  upload: n   887, p50     40 ms, p90     74 ms, p99    150 ms, max    454 ms; over 100 ms 37, over 250 ms 5, over 1 s 0
```

Longest step while a command waited: 415 ms within one round. One run each, not repeated.
