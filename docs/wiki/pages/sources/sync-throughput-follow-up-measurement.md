---
title: Sync throughput, follow-up after the review (measurement)
type: source
tags: [sync-engine, performance, hashing, measurement, windows]
sources: ["[[sync-throughput-measurement]]"]
raw: raw/2026-11-30-sync-throughput-follow-up-measurement.md
url:
retrieved: 2026-11-30
created: 2026-11-30
updated: 2026-11-30
---

# Sync throughput, follow-up after the review (measurement)

Own measurement, same machine, build and harness as [[sync-throughput-measurement]] (Windows 11
Pro 10.0.26300, 24 logical CPUs, NVMe, NTFS, Defender on, release build, Hangar Drive 0.2.3,
`crates/hangar-drive-sync/tests/throughput_bench.rs`, data set of 20,000 small files plus four
of 512 MiB). Code: the throughput change plus the review's follow-up (a hash reads at most what
is left of the file, compares the change stamp before and after, and opens the file again by
its path every 64 MiB). Backs the amendment "sync throughput and several engines" in
[[0001-foundation]].

## Key points

- **The buffer, not the opens, was most of the cost per small file.** Every file of a few KiB
  cleared a whole 4 MiB buffer before it was read. Reading only what is left of the file gives
  6,894 files/s on one worker (1,207 before), 13,499 on four, 16,128 on eight and 17,732 on
  sixteen: 4.3 to 5.7 times the first record's figures.
- **Large files gain too:** 6,807 MiB/s at four workers instead of 4,575, as no chunk is cleared
  before it is read; beyond four workers nothing more.
- **Preparation of the 20,000-file set:** 5.6 and 6.7 s in two runs, instead of 14 to 17 s.
- **The added checks cost nothing measurable:** the stamp comparison for every file and the
  reopen every 64 MiB.
- The whole first sync was not run again; it is bound by the server's pace
  ([[sync-throughput-measurement]]).

> [!warning] Contradiction
> [[sync-throughput-measurement]] (first record) puts the cost per small file down to the opens
> of the directory chain. This follow-up shows the opens were the 15 to 18 % the single open
> saved, and clearing the 4 MiB buffer most of the rest. This follow-up holds.

## Significance for Hangar Drive

Hashing is no longer what bounds the preparation of a folder of small files on a fast disk; the
walk, the planning of large trees and the server's pace are. Eight hashing workers stay the cap
(`chunker::MAX_HASH_THREADS`): sixteen gave about a tenth more.

> [!question] Unverified
> One machine, warm page cache, two runs of the preparation. A slow disk or a network share
> was not measured.
