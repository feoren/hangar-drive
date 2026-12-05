---
title: Command latency with the plan made in steps (measurement)
type: source
tags: [sync-engine, performance, responsiveness, measurement, windows, sqlite]
sources: ["[[command-latency-measurement]]", "[[stepwise-planning-remeasurement]]", "[[scan-ids-and-job-memory-measurement]]"]
raw: raw/2026-12-03-stepwise-planning-measurement.md
url:
retrieved: 2026-12-03
created: 2026-12-03
updated: 2026-12-04
---

# Command latency with the plan made in steps (measurement)

Own measurement with the harness and data set of [[command-latency-measurement]] (Windows 11 Pro
10.0.26300, 24 logical CPUs, NVMe, NTFS, Defender on, release build, Rust 1.100.0, Hangar Drive
0.2.3): a command that does nothing every second while the engine prepares a new folder of
184,000 files against the real server on `localhost`. Other builds and programs ran on the
machine at the same time, so the totals vary between runs.

## Key points

- **Before** (commit `2334bfa`): median wait 16 ms, p90 734 ms, longest 8,110 ms; 5 of 51
  commands over 1 s, all of them while the whole tree was planned and encoded after a scan.
- **First step** (plan on a thread, encoding and first upload part in steps), two runs: median
  26 and 28 ms, p90 610 and 962 ms, longest 1,138 and 1,929 ms; 2 of 60 and 8 of 82 commands
  over 1 s. Left over 250 ms: the identification of a fresh scan's items (0.5 to 1.3 s) and the
  end of the scan (0.1 to 0.3 s building the tree, plus its save in one transaction).
- **Second step** (identification and new tree on threads, the tree's new items stored in
  pieces, a scan's new item IDs next to each other, upload index entries per round): median
  26 ms, p90 68 ms, longest 225 ms, none of 363 commands over 250 ms, 16 over 100 ms; under a
  CPU load of 74 % from other programs (preparation 377 s instead of 87 s).
- **Second step, measured again** by the acceptance review (2026-12-04, release build, the machine
  under parallel load, [[stepwise-planning-remeasurement]]): median 31 ms, p90 95 ms, p99 235 ms,
  longest 386 ms; 1 of 220 commands over 250 ms, 21 over 100 ms, none over 1 s. The longest wait of
  the second step is thus 225 and 386 ms in two runs.
- **The steps alone** at 184,000 files with the real index: a copy of a tree 33 ms, the plan of
  the first sync 0.64 s, the encoding 2.4 to 2.7 s. The index entries of 185,841 uploaded
  objects: 27.5 s one row at a time, 2.9 to 3.1 s in one transaction, 28 to 33 ms for 200 (a
  round's share). All contents marked committed in one transaction: 175 to 198 ms. The local
  tree stored in one transaction 191 ms, in pieces of 4,096 about 4 ms each on an idle disk.
- **Pieces need neighboring keys**: with item IDs at random a piece of 4,096 new items took
  300 to 470 ms while uploads ran (512 items: median 137 ms), since every row lands on another
  page of the index; with a scan's new IDs next to each other 52 to 89 ms where printed.
- **The lower half of the IDs** (2026-12-04, [[scan-ids-and-job-memory-measurement]], idle disk,
  184,000 files, pieces of 4,096 below one prefix): a counter 8.0 and 10.2 ms a piece (median), all
  64 lower bits hashed 273.7 and 269.0 ms (longest 634 and 449 ms), a counter of 32 bits followed by
  32 hashed bits 10.8 ms. The last is the layout taken.
- **Memory of a job's copies** at 1,000,000 files ([[scan-ids-and-job-memory-measurement]]): a copy
  of the tree 303 MiB (314 bytes an item), the file IDs 33 MiB, the walk of every file 189 MiB; a
  plan's thread about 0.9 GiB, an identification's or a new tree's about 1.1 GiB.
- **Not covered**: while a first sync of 40,000 files uploads, commands waited a median of
  244 ms and up to 8.7 s, and the upload did not finish in 1,500 s (measured before the second
  step; the cause is not measured yet).

## Significance for Hangar Drive

Backs the amendment "large folders planned in steps" in [[0001-foundation|ADR 0001]] and its second
step: during the preparation of a large folder the longest wait falls from 8.1 s to 225 and 386 ms
in two runs, with the median at 26 and 31 ms. The amendment's goal (no command waits much longer
than about 100 ms) is met for all but 16 of 363 and 21 of 220 commands. Waits of 100 to 386 ms
remain from the copies of the trees when a scan ends and from taking the new tree (both grow with
the folder and with the machine's load). The upload phase of a first sync is the next place to look.
