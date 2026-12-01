# Command latency while a large folder is prepared (own measurement)

- Date: 2026-12-01
- Machine: AMD Ryzen 9 9900X (12 cores, 24 logical CPUs), 61 GB RAM, NVMe SSD with NTFS,
  Windows 11 Pro 10.0.26300, Windows Defender real-time protection on. Other programs ran at
  the same time.
- Build: release profile, Rust 1.100.0 per `rust-toolchain.toml`, Hangar Drive 0.2.3. "Before"
  is commit `530274c`; "after" is the change "the window never waits for the engine" on top of
  it.
- Server: the real sync server in the test process on `localhost` at 12,000 uploads a minute
  (the highest its configuration accepts), as in `2026-11-30-sync-throughput-measurement.md`.
- Harness: `crates/hangar-drive-sync/tests/throughput_bench.rs`, test `command_latency`
  (`#[ignore]`). The engine runs on its own thread exactly as the app starts it
  (`Engine::spawn`, 5 s pause between idle passes, live progress) and syncs a new folder. The
  test thread sends a command that does nothing (`handle.call(|_| Instant::now())`) a fixed time
  after the last answer and records how long it waited until the engine thread started it. The
  run ends when every file is hashed, or at the limit with what it measured so far.
- Data set "184k": 184,000 files of 1 to 4 KiB (449 MiB) in 1,840 directories of 100 files,
  `root/p<N>/src/d<M>/`: the file count of the owner's large folder, without its size.
- Section times: a temporary build with timers around the parts of a pass (walk, identification,
  hashing, building the tree, plan, encoding, upload), printed when a part took 40 ms or more,
  `HANGAR_DRIVE_TRACE=1`. Not part of the code.

## Commands

```
HANGAR_DRIVE_BENCH_KEEP=1 HANGAR_DRIVE_BENCH_SMALL=184000 HANGAR_DRIVE_BENCH_SMALL_MAX_KIB=4 \
  HANGAR_DRIVE_BENCH_LARGE=0 HANGAR_DRIVE_BENCH_LIMIT_S=600 \
  cargo test -p hangar-drive-sync --release --test throughput_bench command_latency -- --ignored --nocapture --test-threads 1
# the same with HANGAR_DRIVE_BENCH_PROBE_MS=200 (default 1000) for a command every 200 ms
```

## Before (530274c, a command every second)

```
bench: stopped at the limit of 600 s
bench: ran 601.7 s: walk until 7.6 s, hashing until NaN s; 269 commands
bench: wait     all: n   269, p50   1200 ms, p90   1985 ms, p99   2362 ms, max   5624 ms; over 100 ms 268, over 250 ms 268, over 1 s 183
bench: wait    walk: n     2, p50   5624 ms, p90   5624 ms, p99   5624 ms, max   5624 ms; over 100 ms 1, over 250 ms 1, over 1 s 1
bench: wait prepare: n   267, p50   1200 ms, p90   1959 ms, p99   2337 ms, max   2499 ms; over 100 ms 267, over 250 ms 267, over 1 s 182
progress: 7,808 files hashed after 62.6 s, 69,984 after 591.5 s
```

Section times of the same code (an earlier run with the same settings, at about 80,000 files
hashed):

```
first walk (one pass):                 6982 ms
per pass, before anything is hashed:   walk from the index 130 to 160, sort and file IDs 85 to 145,
                                       identification 385 to 505, hash jobs 206 to 394 ms
hashing (ended by the waiting command): 70 to 210 ms
building the local tree:               120 to 250 ms
scan and save of the pass:             1473 to 2054 ms
plan:                                  170 to 190 ms
encoding the merged tree:              1050 to 1100 ms
first upload part of a new plan:       760 to 820 ms (stale contents, ask, queue)
whole pass:                            3536 to 3726 ms
```

A waiting command ended the hashing of every pass within its first batch, and the next pass
walked and identified all 184,000 items again (about 1.5 s) before it hashed anything: with a
command every second the preparation hashed 30 to 250 files a second instead of about 3,000. With
a command every 100 ms (a first run, stopped by hand) a pass hashed one batch of 32 files per
2 s.

## After (a command every second)

The change as committed (a scan stops for a command once it worked 50 ms in the round):

```
bench: ran 85.6 s: walk until 8.7 s, hashing until 85.6 s; 58 commands
bench: wait     all: n    58, p50     19 ms, p90    814 ms, p99   7167 ms, max   7298 ms; over 100 ms 13, over 250 ms 12, over 1 s 6
bench: wait    walk: n     8, p50      1 ms, p90      2 ms, p99    710 ms, max    710 ms; over 100 ms 1, over 250 ms 1, over 1 s 0
bench: wait prepare: n    50, p50     20 ms, p90   1115 ms, p99   7298 ms, max   7298 ms; over 100 ms 12, over 250 ms 11, over 1 s 6
bench:      7298 ms at   53.9 s (prepare)
bench:      7167 ms at   78.4 s (prepare)
bench:      4158 ms at   29.2 s (prepare)
bench:      1320 ms at   69.2 s (prepare)
```

An earlier build of the change, which stopped for a command at once:

```
bench: ran 76.5 s: walk until 7.0 s, hashing until 76.5 s; 53 commands
bench: wait     all: n    53, p50     24 ms, p90    889 ms, p99   5814 ms, max   6163 ms; over 100 ms 15, over 250 ms 11, over 1 s 4
progress: 94,400 files hashed after 30.2 s, 162,336 after 60.8 s
```

A run of the committed build while other test suites used every CPU of the machine (load 99 %)
prepared for 292.9 s (walk until 11.4 s) with p50 37 ms, p90 935 ms and a longest wait of
7,790 ms; it shows how the whole-tree work stretches under load, not a difference of the code.

A run of the same build with the section timers (74.5 s, max 5663 ms, p50 19 ms) showed where the
long waits come from:

```
walk, hashing:                         passes of about 1.0 s, a command waits for the next directory, entry or batch
end of a scan (identification of a fresh scan, building the tree, save): 1.0 to 1.8 s
plan:                                  330 ms
encoding the merged tree:              854 to 1555 ms
first upload part of a new plan:       405 to 1010 ms
pass with plan and publish:            3022 to 4816 ms, growing with the tree
```

## After (a command every 200 ms, the earlier build)

```
bench: ran 47.4 s: walk until 6.2 s, hashing until 47.4 s; 213 commands
bench: wait     all: n   213, p50      3 ms, p90     46 ms, p99     88 ms, max   1410 ms; over 100 ms 2, over 250 ms 2, over 1 s 1
bench: wait    walk: n    28, p50      1 ms, p90      1 ms, p99    568 ms, max    568 ms; over 100 ms 1, over 250 ms 1, over 1 s 0
bench: wait prepare: n   185, p50      3 ms, p90     46 ms, p99     88 ms, max   1410 ms; over 100 ms 2, over 250 ms 2, over 1 s 1
```

## Reading

- The walk and the hashing no longer hold a command: it waits for the next directory, entry or
  hash batch (1 to 3 ms in the walk at a command a second).
- A command no longer costs the preparation its progress: the scan it stops goes on in the next
  pass, so the 184,000 files were hashed in 47 to 86 s with commands coming, where before 70,000
  took 600 s.
- What still holds a command is the whole-tree work after a scan: building the tree, the plan,
  the encoding of the merged tree and the first ask of a new upload. At 140,000 to 180,000 items
  that is 3 to 7 s in one piece; a command that comes before it starts is taken first (the round
  ends after the scan), one that comes during it waits. With commands every 200 ms nearly every
  scan ends before the plan, and the longest wait was 1.4 s.
- The whole first sync (the uploads after the preparation) was not measured here.
