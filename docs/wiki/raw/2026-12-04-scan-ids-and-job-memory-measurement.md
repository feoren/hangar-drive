# Item ID layout of a scan and the memory of a job's copies (own measurement)

- Date: 2026-12-04
- Machine: as in `2026-12-03-stepwise-planning-measurement.md` (AMD Ryzen 9 9900X, 24 logical
  CPUs, 61 GB RAM, NVMe SSD with NTFS, Windows 11 Pro 10.0.26300, Defender on); other builds
  and test suites ran at the same time.
- Build: release profile, Rust 1.100.0 per `rust-toolchain.toml`, Hangar Drive 0.2.3 with the
  change "large folders planned in steps" and the fixes of its security and acceptance reviews.
- Purpose: the security review asked for the lower 64 bits of a scan's new item IDs to be
  stretched from the seed instead of a counter (N3), and for the memory of a job's copies at
  1,000,000 items (N2).

## Item IDs and the pieces of the stored tree

`crates/hangar-drive-sync/tests/perf_paths.rs`, test
`measure_the_whole_tree_steps_of_a_large_first_sync` (`#[ignore]`), 184,000 files (185,840
items), real SQLite index on an idle part of the disk: the local tree stored in pieces of 4,096
with IDs below one prefix of 64 bits, the lower 64 bits as a counter, as SHA-256 of a label, a
seed and the counter, or as a counter of 32 bits followed by 32 bits of that digest.

```
HANGAR_DRIVE_PERF_ITEMS=184000 cargo test -p hangar-drive-sync --release --test perf_paths \
  measure_the_whole_tree_steps_of_a_large_first_sync -- --ignored --nocapture
```

First run (without the third layout):

```
storing it in pieces of 4096, IDs below a prefix counting up: median 8.0 ms, max 49.4 ms, sum 579 ms
storing it in pieces of 4096, IDs below a prefix hashed: median 273.7 ms, max 634.2 ms, sum 12275 ms
```

Second run:

```
storing it in pieces of 4096, IDs below a prefix counting up: median 10.2 ms, max 56.4 ms, sum 691 ms
storing it in pieces of 4096, IDs below a prefix hashed: median 269.0 ms, max 449.3 ms, sum 11293 ms
storing it in pieces of 4096, IDs below a prefix counting up, then hashed: median 10.8 ms, max 38.8 ms, sum 646 ms
```

Reading: with hashed lower bits each piece writes rows spread over the whole range the scan
stored so far, so a late piece rewrites most of its pages; with a counter in front a piece
writes a few pages at the end.

## Memory of a job's copies

`crates/hangar-drive-sync/tests/perf_memory.rs`, test `measure_the_memory_of_a_jobs_copies`
(`#[ignore]`): a counting global allocator, a tree of 1,000,000 files in 10,000 directories with
names of 24 characters, the bytes in use after a clone of the tree, a map of the file IDs and
the entries of a walk of every file (path of two parts and its stat).

```
cargo test -p hangar-drive-sync --release --test perf_memory -- --ignored --nocapture
```

```
1010000 items (1000000 files in 10000 directories)
a copy of the tree: 303 MiB (314 bytes an item)
its file IDs: 33 MiB; the entries of a walk of every file: 189 MiB
a job's copies: plan 909 MiB, identification 1130 MiB, new tree 1130 MiB
```

The last line is computed from the three above: a plan three trees; an identification three
trees, the file IDs and the walk; a new local tree three trees, the file IDs and the identified
items (taken as the size of the walk).
