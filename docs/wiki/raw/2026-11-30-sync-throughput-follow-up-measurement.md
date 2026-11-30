# Sync throughput, follow-up after the review (own measurement)

- Date: 2026-11-30, later the same day as `2026-11-30-sync-throughput-measurement.md`.
- Machine, build and harness as there: Ryzen 9 9900X (24 logical CPUs), NVMe with NTFS,
  Windows 11 Pro 10.0.26300, Defender on, release build, Rust 1.100.0, Hangar Drive 0.2.3,
  `crates/hangar-drive-sync/tests/throughput_bench.rs`, data set "20k" (20,000 files of 1 to
  64 KiB plus four of 512 MiB).
- Code: the throughput change plus the review's follow-up: a hash reads at most what is left of
  the file instead of clearing a whole 4 MiB buffer per chunk (`chunker::read_chunk_with`),
  compares the change stamp before and after, and opens a file again by its path every 64 MiB
  (`REOPEN_CHUNKS`).

## Commands

```
HANGAR_DRIVE_BENCH_KEEP=1 HANGAR_DRIVE_BENCH_THREADS=1,4,8,16 cargo test -p hangar-drive-sync --release --test throughput_bench walk_hash -- --ignored --nocapture --test-threads 1
HANGAR_DRIVE_BENCH_KEEP=1 HANGAR_DRIVE_BENCH_STOP_AFTER_HASH=1 HANGAR_DRIVE_BENCH_UPLOADS_PER_MINUTE=1000000 cargo test -p hangar-drive-sync --release --test throughput_bench first_sync -- --ignored --nocapture --test-threads 1
```

## Output

```
bench: data set s20000-l4x512 written in 17.3 s
bench: walk 1: 20004 files in 0.293 s (68246 files/s)
bench: walk 2: 20004 files in 0.295 s (67755 files/s)
bench: hash small width  1: 20000 files, 2.901 s, 6894 files/s, 219 MiB/s
bench: hash large width  1: 4 files, 1.084 s, 4 files/s, 1890 MiB/s
bench: hash small width  4: 20000 files, 1.482 s, 13499 files/s, 428 MiB/s
bench: hash large width  4: 4 files, 0.301 s, 13 files/s, 6807 MiB/s
bench: hash small width  8: 20000 files, 1.240 s, 16128 files/s, 512 MiB/s
bench: hash large width  8: 4 files, 0.299 s, 13 files/s, 6853 MiB/s
bench: hash small width 16: 20000 files, 1.128 s, 17732 files/s, 563 MiB/s
bench: hash large width 16: 4 files, 0.311 s, 13 files/s, 6575 MiB/s

preparation alone, two runs:
bench: preparation done in 5.6 s (2 passes): walk until 3.6 s; 3596 files/s, 482.3 MiB/s hashed
bench: preparation done in 6.7 s (3 passes): walk until 3.6 s; 2970 files/s, 398.3 MiB/s hashed
```

## Reading

Small files hash 5.7 times faster on one worker (1,207 to 6,894 files/s) and 4.3 to 4.8 times
on four to sixteen. The earlier record put the cost per small file down to the opens of the
directory chain; that was wrong: most of it was clearing a 4 MiB buffer (`Vec::resize`) for
every file of a few KiB. Opening once still saved 15 to 18 % before this, which is what the
opens cost. Large files gain too (4,575 to 6,807 MiB/s at four workers), as each chunk is no
longer cleared before it is read. The preparation of the 20k set drops from 14 to 17 s to 5.6 to
6.7 s. The reopen every 64 MiB and the stamp check cost nothing measurable here. The whole first
sync was not run again: it is bound by the server's pace, as before.
