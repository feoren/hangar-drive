# Command latency with the plan made in steps (own measurement)

- Date: 2026-12-03
- Machine: AMD Ryzen 9 9900X (12 cores, 24 logical CPUs), 61 GB RAM, NVMe SSD with NTFS,
  Windows 11 Pro 10.0.26300, Windows Defender real-time protection on. Other programs ran at
  the same time, among them other builds and test suites (CPU load 40 to 83 % before the runs).
- Build: release profile, Rust 1.100.0 per `rust-toolchain.toml`, Hangar Drive 0.2.3. "Before"
  is commit `2334bfa`; "after" is the change "large folders planned in steps" on top of it.
- Server, harness and data set as in `2026-12-01-command-latency-measurement.md`: the real sync
  server in the test process on `localhost` at 12,000 uploads a minute,
  `crates/hangar-drive-sync/tests/throughput_bench.rs` test `command_latency` (`#[ignore]`), a
  command that does nothing every second, 184,000 files of 1 to 4 KiB (449 MiB) in 1,840
  directories. The run ends when every file is hashed.
- Section times: a temporary build with timers around the parts of a pass, printed when a part
  took 20 ms or more, `HANGAR_DRIVE_TRACE=1`. Not part of the code.

## Commands

```
HANGAR_DRIVE_BENCH_KEEP=1 HANGAR_DRIVE_BENCH_SMALL=184000 HANGAR_DRIVE_BENCH_SMALL_MAX_KIB=4 \
  HANGAR_DRIVE_BENCH_LARGE=0 HANGAR_DRIVE_BENCH_LIMIT_S=600 \
  cargo test -p hangar-drive-sync --release --test throughput_bench command_latency -- --ignored --nocapture --test-threads 1
HANGAR_DRIVE_PERF_ITEMS=184000 cargo test -p hangar-drive-sync --release --test perf_paths \
  measure_the_whole_tree_steps_of_a_large_first_sync -- --ignored --nocapture
```

## Before (2334bfa)

```
bench: ran 75.1 s: walk until 8.2 s, hashing until 75.1 s; 51 commands
bench: wait     all: n    51, p50     16 ms, p90    734 ms, p99   8110 ms, max   8110 ms; over 100 ms 12, over 250 ms 11, over 1 s 5
bench: wait    walk: n     8, p50      2 ms, p90      2 ms, p99    237 ms, max    237 ms; over 100 ms 1, over 250 ms 0, over 1 s 0
bench: wait prepare: n    43, p50     20 ms, p90   1002 ms, p99   8110 ms, max   8110 ms; over 100 ms 11, over 250 ms 11, over 1 s 5
bench:      8110 ms at   67.0 s (prepare)
bench:      6049 ms at   47.1 s (prepare)
bench:      3252 ms at   24.6 s (prepare)
bench:      1364 ms at   61.9 s (prepare)
bench:      1002 ms at   38.5 s (prepare)
```

The 2026-12-01 measurement of the same code path ("after" there) had its longest wait at 7,298 ms,
also the plan and encoding of about 140,000 items.

## The whole-tree steps alone (184,000 files, real SQLite index)

```
185840 items, chunk lists stored in 4735 ms
clone of the local tree: 33 ms
plan of the first sync: 638 ms
encoding, every object sealed: 2430 ms (185841 sealed)
remembering them: 27537 ms
encoding, every object known: 2716 ms (0 sealed)
a chunk list lookup per content: 450 ms (184000)
```

A copy of a tree of 185,840 items takes 33 ms (the planning thread works on copies); the plan
of the first sync 0.64 s; the encoding 2.4 to 2.7 s, most of it the two index reads per file (a
chunk list lookup per content alone is 0.45 s).

## Section times on the way (builds between before and after)

Plan on its thread and encoding in steps only (first after-build, a command every second):
`max 1292 ms, p50 20 ms, p90 710 ms, 15 of 57 commands over 100 ms`. What still held a
command, per pass:

```
identification of a fresh scan's items:   512 to 1132 ms
building the local tree at the scan's end: 130 to 523 ms
first upload part of the publish:          433 to 1489 ms (ask which objects the server lacks
                                           110 to 540 ms, queue in read order 240 to 760 ms)
copies of the three trees for the plan:    23 ms
an encoding step without a waiting command: up to about 980 ms (the round's budget; a command
                                           stops it after 50 ms)
```

A second run of that build: identification 1143 to 1325 ms (sort and file IDs 169 to 201 ms,
candidates 398 to 474 ms, claims 236 to 275 ms, hash jobs 118 to 193 ms), building the tree 407
to 933 ms, of which the new tree alone 341 to 732 ms, ask 538 to 1145 ms and queue 798 to
1276 ms.

With the upload's job and its last ask made in steps and the local tree built as its changes
(a run under heavy load from other builds, 378 s for the preparation): building the tree 88 to
311 ms, of which the new tree 84 to 300 ms; no ask or queue over 20 ms; the identification 704
to 3629 ms (load).

## After (the change, two runs)

```
bench: ran 68.7 s: walk until 9.0 s, hashing until 68.7 s; 60 commands
bench: wait     all: n    60, p50     26 ms, p90    610 ms, p99   1056 ms, max   1138 ms; over 100 ms 13, over 250 ms 11, over 1 s 2
bench: wait    walk: n     9, p50      1 ms, p90      2 ms, p99      4 ms, max      4 ms; over 100 ms 0, over 250 ms 0, over 1 s 0
bench: wait prepare: n    51, p50     28 ms, p90    638 ms, p99   1138 ms, max   1138 ms; over 100 ms 13, over 250 ms 11, over 1 s 2
bench:      1138 ms at   44.1 s (prepare)
bench:      1056 ms at   61.5 s (prepare)
bench:       772 ms at   30.5 s (prepare)
bench:       739 ms at   49.3 s (prepare)
bench:       723 ms at   20.2 s (prepare)
```

```
bench: ran 98.5 s: walk until 9.4 s, hashing until 98.5 s; 82 commands
bench: wait     all: n    82, p50     28 ms, p90    962 ms, p99   1305 ms, max   1929 ms; over 100 ms 17, over 250 ms 14, over 1 s 8
bench: wait    walk: n     9, p50      2 ms, p90      2 ms, p99    362 ms, max    362 ms; over 100 ms 1, over 250 ms 1, over 1 s 0
bench: wait prepare: n    73, p50     31 ms, p90   1194 ms, p99   1305 ms, max   1929 ms; over 100 ms 16, over 250 ms 13, over 1 s 8
bench:      1929 ms at   83.3 s (prepare)
bench:      1305 ms at   74.5 s (prepare)
bench:      1292 ms at   26.7 s (prepare)
bench:      1249 ms at   94.7 s (prepare)
bench:      1230 ms at   42.4 s (prepare)
```

The waits over 250 ms after the change fall on the identification of a fresh scan's items and
the end of the scan, which the trace runs show as the only parts left over 250 ms; the plan, its
encoding and the first upload part no longer appear among them.

## Second step: identification, end of the scan, index entries of uploads

The same day, on top of the first step: the identification of a scan's items and the new local
tree on threads of their own, the new items of the tree stored in pieces before it is taken,
item IDs of a scan's new items with a common prefix and a counter, the index entries of uploaded
objects written per round and per batch. Other programs ran at the same time: CPU load 74 % from
other processes during the runs, which made the preparation take 368 to 377 s instead of 87 s.

### The steps alone (184,000 files, real SQLite index, `perf_paths`)

```
remembering them in one write: 3149 ms        (before, one row at a time: 27537 ms)
remembering 200 of them: 27.7 ms
marking 184000 contents committed in one write: 175 ms
storing the local tree in one transaction: 191 ms
storing it in pieces of 4096: 46 pieces, median 3.8 ms, max 4.2 ms, sum 148 ms
storing it in pieces of 1024: 182 pieces, median 0.7 ms, max 1.1 ms, sum 148 ms
```

A second run gave 2896 ms, 33.2 ms and 198 ms for the first three lines.

### A first sync of 40,000 files to the end of the limit (before the second step)

```
HANGAR_DRIVE_TRACE=1 HANGAR_DRIVE_BENCH_LATENCY_FULL=1 HANGAR_DRIVE_BENCH_KEEP=1 \
  HANGAR_DRIVE_BENCH_SMALL=40000 HANGAR_DRIVE_BENCH_SMALL_MAX_KIB=4 HANGAR_DRIVE_BENCH_LARGE=0 \
  HANGAR_DRIVE_BENCH_LIMIT_S=1500 cargo test -p hangar-drive-sync --release --test throughput_bench \
  command_latency -- --ignored --nocapture --test-threads 1
```

```
trace: identify 296 to 563 ms; build_tree 103 ms; scan_end 131 to 144 ms; save_after_scan 160 to 195 ms
trace: remember_uploaded 570 ms, 626 ms (the two staged commits in the limit)
bench: stopped at the limit of 1500 s
bench: ran 1501.5 s: walk until 3.0 s, hashing until 19.4 s; 1083 commands
bench: wait     all: n  1083, p50    242 ms, p90    902 ms, p99   1485 ms, max   8706 ms; over 100 ms 820, over 250 ms 525, over 1 s 64
bench: wait prepare: n    15, p50     16 ms, p90    403 ms, p99    461 ms, max    461 ms; over 100 ms 3, over 250 ms 3, over 1 s 0
bench: wait  upload: n  1065, p50    244 ms, p90    909 ms, p99   1485 ms, max   8706 ms; over 100 ms 817, over 250 ms 522, over 1 s 64
```

The upload of 40,000 files did not finish in 1,500 s, and commands waited a median of 244 ms
while it ran. Not part of this step; what holds them there is not measured yet.

### Pieces of the stored tree under load (184,000 files, preparation)

Trace of one piece each (`store_ahead`, printed from 20 ms on):

```
pieces of 4096, item IDs at random:          300 to 470 ms a piece
pieces of 512, item IDs at random:           median 137 ms, max 830 ms (321 pieces)
pieces of 4096, a scan's IDs next to each other: 52 to 89 ms where printed (7 of the pieces)
```

A piece of IDs at random touches a page of the index per row; with the scan's new IDs next to
each other a piece writes a few pages at the end of the folder's rows.

### After the second step (184,000 files, preparation, a command a second)

```
bench: ran 376.7 s: walk until 12.1 s, hashing until 376.7 s; 363 commands
bench: wait     all: n   363, p50     26 ms, p90     68 ms, p99    205 ms, max    225 ms; over 100 ms 16, over 250 ms 0, over 1 s 0
bench: wait    walk: n    12, p50      2 ms, p90      9 ms, p99     51 ms, max     51 ms; over 100 ms 0, over 250 ms 0, over 1 s 0
bench: wait prepare: n   351, p50     28 ms, p90     69 ms, p99    212 ms, max    225 ms; over 100 ms 16, over 250 ms 0, over 1 s 0
bench:       225 ms at  122.1 s (prepare)
bench:       225 ms at  358.7 s (prepare)
bench:       224 ms at   53.0 s (prepare)
bench:       212 ms at  176.0 s (prepare)
bench:       205 ms at  123.3 s (prepare)
```

Section times of that run (longest of each, printed from 20 ms on): the start of the new tree
with its copies of the trees 373 ms (43 scan ends; a command that came while the round hashed
goes before it), taking the new tree 109 ms, a piece of the stored tree 89 ms, the start of the
identification 62 ms. The wait for a thread is in slices of 5 ms and holds no command. An
earlier run of the second step without the yield before the new tree and with IDs at random,
on a machine with less load (87 s): max 465 ms, p50 23 ms, 3 of 83 commands over 250 ms.
