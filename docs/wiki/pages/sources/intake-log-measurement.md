---
title: Small uploads share a log (measurement)
type: source
tags: [server, uploads, flush, group-commit, performance, measurement, nas, windows, linux]
sources: ["[[upload-group-commit-measurement]]"]
raw: raw/2026-12-24-intake-log-measurement.md
url:
retrieved: 2026-12-24
created: 2026-12-24
updated: 2026-12-24
---

# Small uploads share a log (measurement)

Own measurement of the sync server's upload path before and after the intake log (amendment
"small uploads share a log" in [[0001-foundation]]). Windows 11 on NVMe, WSL2 on the same machine,
and a stand-in for a slow NAS: a loop device behind dm-delay that takes 40 ms for each flush, with
ext4 and btrfs. Harness: `server/tests/upload_bench.rs`, objects of 4398 bytes.

## Key points

- **The stand-in fits the owner's NAS:** before, 5 to 12 objects a second at every width.
- **40 ms per flush, 4 uploads at once (what the app sends):** ext4 31 a second instead of 11,
  btrfs 16 instead of 9. One at a time: 12 instead of 5 to 6, that is two flushes.
- **The security review's fixes cost nothing:** measured again on ext4 at width 4 with 32 a second,
  p50 123.6 ms and p99 239.8 ms (before them 31, 123.5 and 224.0; one run each).
- **More at once now helps:** at 16, ext4 stores 91 and btrfs 58 a second, before 12 and 11.
  Latency hardly grows with the width, so the number of uploads in flight sets the rate.
- **Filling the log with zeros ahead matters on ext4:** 31 instead of 17 at width 4, 58 instead
  of 32 at width 8. On btrfs, which writes every block anew, it changes nothing.
- **Settling later is free on btrfs, not on ext4.** The assumption "after 45 s the kernel has
  written the data, so the flushes are cheap" holds on btrfs (4000 objects in 0.1 s instead of
  18.1 s). ext4 took 40.1 s either way, about one 40 ms flush per file on four threads.
- **Uploads do not suffer from it:** over 12,000 objects at width 8 the rate stays level.
- **A start** writes 4000 objects again in under a second on Linux, in 8 s on Windows.
- **Fast disks:** Windows is unchanged at widths 1 and 4 within the spread and faster at 8 (589 to
  676 against 279 to 512); WSL2 is faster at every width.

## Significance for Hangar Drive

On a slow disk the disk is no longer the only limit. The upload rate limit
(`HANGAR_DRIVE_UPLOADS_PER_MINUTE`, default then 1200 a minute, that is 20 objects a second) lay
below what ext4 reaches at width 4; the default is 3000 since the same day. On btrfs the app's 4 uploads at once decide.

> [!question] Unverified
> The NAS itself, spinning disks and a real network. dm-delay runs flushes side by side and has no
> seek time; a RAID of spinning disks may do both worse, above all while settling.
