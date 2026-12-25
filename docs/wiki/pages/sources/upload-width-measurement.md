---
title: More small uploads at once (measurement)
type: source
tags: [app, uploads, performance, measurement, nas, linux]
sources: ["[[intake-log-measurement]]"]
raw: raw/2026-12-25-upload-width-measurement.md
url:
retrieved: 2026-12-25
created: 2026-12-25
updated: 2026-12-25
---

# More small uploads at once (measurement)

Own measurement of a first sync before and after the app sends up to 16 small objects at once
(amendment "more small uploads at once" in [[0001-foundation]]), in WSL2 with the server's data on
a disk that takes 40 ms per flush (dm-delay), btrfs and ext4.

## Key points

- **Many small files:** 600 files on btrfs 23.6 s instead of 72.3 s, on ext4 14.1 instead of
  40.8 s. 4500 files on ext4 182.1 instead of 396.5 s; there the server's default upload rate
  (3000 a minute) then decides.
- **A large file is not slower:** 512 MiB, three alternating runs each on a busy machine, 16.3 to
  20.1 s after and 16.9 to 19.0 s before.
- **An older server (8 uploads per account) costs nothing to speak of:** 75.8 s against 72.3 s.
- **Commands:** without load a pause is taken as fast as before. Under load it is slower (debug
  build, mostly about twice; on one core 93 to 226 ms instead of 9 to 54). Cause: the queue before
  the sealing threads is as long as the width. The obvious fix loses intermediate commits.
- **Server memory:** 0.80 MiB of heap per upload of 4 MiB in flight, 26 MiB for an account of 32
  (1.16 MiB before the read buffer was bounded).
- **The server alone** keeps gaining up to 32 at once: btrfs 16, 31, 53 and 91 objects a second
  at 4, 8, 16 and 32.

## Significance for Hangar Drive

On a slow disk the number of small uploads in flight set the rate of a first sync; it is now four
times as high.

> [!question] Unverified
> The NAS itself, spinning disks, a real network, Windows as the server's host, and the server's
> resident memory. Most values are single runs.
