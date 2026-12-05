---
title: Item ID layout of a scan and the memory of a job's copies (measurement)
type: source
tags: [sync-engine, performance, memory, measurement, windows, sqlite]
sources: ["[[stepwise-planning-measurement]]"]
raw: raw/2026-12-04-scan-ids-and-job-memory-measurement.md
url:
retrieved: 2026-12-04
created: 2026-12-04
updated: 2026-12-04
---

# Item ID layout of a scan and the memory of a job's copies (measurement)

Own measurement for the fixes of the security review of the change "large folders planned in
steps" (Windows 11 Pro 10.0.26300, 24 logical CPUs, NVMe, NTFS, Defender on, release build,
Rust 1.100.0, Hangar Drive 0.2.3; other builds ran at the same time).

## Key points

- **Pieces of the stored tree by ID layout** (184,000 files, real SQLite index, idle part of the
  disk, pieces of 4,096 below one prefix of 64 bits;
  `measure_the_whole_tree_steps_of_a_large_first_sync` in
  `crates/hangar-drive-sync/tests/perf_paths.rs`):
  - lower 64 bits a counter: median 8.0 and 10.2 ms a piece, longest 49.4 and 56.4 ms;
  - lower 64 bits SHA-256 of a label, the seed and the counter: median 273.7 and 269.0 ms,
    longest 634.2 and 449.3 ms;
  - a counter of 32 bits, then 32 bits of that digest (one run): median 10.8 ms, longest
    38.8 ms.
- With hashed lower bits a late piece rewrites most pages of the rows stored so far; with a
  counter in front it writes a few pages at the end.
- **Memory of a job's copies** at 1,000,000 files in 10,000 directories, names of 24 characters
  (`crates/hangar-drive-sync/tests/perf_memory.rs`, counting allocator): a copy of the tree
  303 MiB (314 bytes an item), its file IDs 33 MiB, the walk of every file 189 MiB. Computed
  from these: a plan's copies about 909 MiB, an identification's or a new tree's about
  1,130 MiB.

## Significance for Hangar Drive

Backs two fixes in the amendment "large folders planned in steps" of
[[0001-foundation|ADR 0001]]: the layout of a scan's new item IDs (prefix, counter of 32 bits,
32 stretched bits), which keeps the pieces of the stored tree at about 10 ms, and the lanes that
keep at most one job of a kind at work per folder, since each holds about 0.9 to 1.1 GiB of
copies at the largest folder.
