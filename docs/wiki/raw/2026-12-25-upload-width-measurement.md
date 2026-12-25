# More small uploads at once: app before and after (own measurement)

- Date: 2026-12-25.
- Machine: AMD Ryzen 9 9900X (24 threads), NVMe SSD, Windows 11 Pro 10.0.26300, WSL2 Ubuntu
  26.04.1, source copies in the WSL file system. Not a native Linux host and not a NAS.
- Build: release profile (command waits: debug), Hangar Drive 0.4.0 in development. "Before" is
  commit `4f68c21`; "after" is the same plus 16 uploads at once for small objects, 4 for large
  ones, and 32 uploads per account on the server (ADR 0001, amendment 2026-12-25). Client and
  server run in one test process.
- Slow disk stand-in: as in `2026-12-24-intake-log-measurement.md` (dm-delay, 40 ms per flush,
  ext4 or btrfs). Only the server's data lies on it (`HANGAR_DRIVE_BENCH_SERVER_DIR`); the client
  stays on the fast disk. A probe (10 times write 4 KiB and fsync) gave 39.8 to 49.3 ms.

## Commands

```
HANGAR_DRIVE_BENCH_SMALL=600 HANGAR_DRIVE_BENCH_LARGE=0 HANGAR_DRIVE_BENCH_UPLOADS_PER_MINUTE=12000 \
  cargo test --release -p hangar-drive-sync --test throughput_bench first_sync -- --ignored --nocapture
HANGAR_DRIVE_BENCH_SMALL=0 HANGAR_DRIVE_BENCH_LARGE=1 HANGAR_DRIVE_BENCH_LARGE_MIB=512 ...
HANGAR_DRIVE_BENCH_SMALL=4500 HANGAR_DRIVE_BENCH_SMALL_MAX_KIB=16 HANGAR_DRIVE_BENCH_UPLOADS_PER_MINUTE=3000 ...
HANGAR_DRIVE_BENCH_WIDTHS=4,8,16,32 HANGAR_DRIVE_BENCH_OBJECTS=1500 \
  cargo test --release -p hangar-drive-server --test upload_bench uploads_per -- --ignored --nocapture
cargo test -p hangar-drive-sync --test engine_budget a_command_is_taken -- --nocapture
```

## First sync, seconds

| Disk of the server | Data set | Before | After | Runs |
| --- | --- | --- | --- | --- |
| btrfs, 40 ms | 600 small files (19 MiB) | 72.3 | 23.6 | one each, machine idle |
| btrfs, 40 ms | 600 small files, machine busy (load 14 to 19) | 90.2 | 31.2 | one each |
| ext4, 40 ms | 600 small files | 40.8 | 14.1 | one each |
| ext4, 40 ms | 4500 files of up to 16 KiB, 3000 uploads a minute | 396.5 | 182.1 | one each |
| btrfs, 40 ms | one file of 512 MiB | 14.7 | 15.6 | one each, machine idle |
| btrfs, 40 ms | one file of 512 MiB, machine busy (load 10 to 19) | 19.0, 17.9, 16.9 | 20.1, 17.4, 16.3 | three each, alternating |

New app against a server that allows 8 uploads per account (as servers up to 0.3.4; btrfs, 600
small files, machine idle): 75.8 s, beside 72.3 s for the old app.

## Server alone, objects of 4398 bytes a second (p50 / p99 latency in ms), one run each

| Width | ext4, 40 ms | btrfs, 40 ms |
| --- | --- | --- |
| 4 | 30 (126.9 / 247.4) | 16 (240.9 / 400.1) |
| 8 | not measured | 31 (240.8 / 485.9) |
| 16 | 96 (143.4 / 335.7) | 53 (248.0 / 628.1) |
| 32 | 140 (164.6 / 559.5) | 91 (247.8 / 823.7) |

## Command waits during hanging uploads

Test `a_command_is_taken_at_once_while_uploads_hang_on_a_slow_server` (every upload worker waits
for a server that takes 1 s per object; the time until a pause is taken).

- Windows 11, "after", four runs: 37.3, 39.5, 48.1, 48.7 ms. One run beside other test binaries
  failed on the test's bound; it was not repeated under the same load.
- Linux (WSL2), before and after alternating, six runs each, ms, machine otherwise quiet towards
  the end (load 1 to 6): before 38.0, 36.7, 33.7, 41.2, 42.2, 41.9; after 42.0, 53.7, 43.5, 43.9,
  39.2, 52.4. All twelve passed; the test took 28 s before and 13 s after.
- Windows 11, "after", six more runs, alone: 57.3, 55.6, 65.4, 54.5, 50.8, 62.7 ms.
- Longest wait of a later command during the upload (printed by a temporary line added to the copies
  only), Linux, three runs each, ms: before 54, 91, 60; after 113, 130, 106. The test's bound is
  500 ms.
- Two full runs of the tests of the sync and server crates on Windows beside other builds failed
  on that bound: a pause taken after 718 ms (log of the run kept outside the repository), and a
  later command that waited 580 ms (seen in the run's output, the log was not kept). Three later
  runs of the whole `engine_budget` binary passed (59 tests each).

## Command waits under load (the review's comparison)

Old and new alternating, both bound to the same 4 cores, beside busy loops, four runs each; time
until the pause was taken, ms:

| Build, busy processes | Before | After |
| --- | --- | --- |
| debug, 0 | 38, 41, 40, 38 | 35, 43, 52, 32 |
| debug, 12 | 74, 86, 39, 79 | 148, 101, 186, 430 |
| debug, 32 | 135, 477, 73, 187 | 218, 1126 (failed), 185, 465 |
| release, 12 | 31, 59, 238, 48 | 142, 123, 48, 28 |
| release, 32 | 69, 37, 45, 91 | 58, 72, 62, 72 |

One of the four old debug runs under 32 busy processes failed as well (a later command waited
625 ms).

## The pause on one core (cause)

`taskset -c 0`, debug, WSL2, the binaries alternating, ms. "Free sealer" hands an object to a
sealing thread only once one is free; it was tried and not kept.

| Before | After | After, free sealer (not kept) |
| --- | --- | --- |
| 51, 54, 9, 12, 27, 23 | 226, 137, 220, 93, 93, 110 | 76, 57, 59, 60, 57, 59 |

With a width of 4 (an earlier set of runs): 50, 51, 36, 36, 56 ms.

`a_budget_cut_with_parallel_workers_goes_on_where_it_stopped` (`tests/parallel_uploads.rs`), 25
runs each: as released here all pass on Linux (all cores and one); with "free sealer" all 25 fail
on all cores and 4 on one, on Windows 4 fail; with a queue of 4 before the sealers 8 and 22 fail.
The failing check is "intermediate commits".

## Server memory per upload in flight

`cargo test -p hangar-drive-server --test upload_memory -- --ignored --nocapture` (Windows 11,
debug, heap only, counting allocator, the client in the same process sending from one buffer),
32 uploads of one account stopped 1 KiB before their end.

| Size of each | Read buffer of hyper's default | Read buffer of 64 KiB |
| --- | --- | --- |
| 4 MiB | 37.0 MiB, 1.16 each | 25.6 MiB, 0.80 each |
| 250 KiB | 22.7 MiB, 0.71 each | 12.2 MiB, 0.38 each |

The server alone took uploads of 4 MiB up to about 8% slower with the smaller read buffer in the
quiet runs; the runs spread widely, with outliers on both sides. The review measured 546 to 572 MiB/s
with it and 487 to 504 MiB/s without (few runs, release build), so it did not confirm a slowdown.
