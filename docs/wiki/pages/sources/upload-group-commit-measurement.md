---
title: Upload rows committed together (measurement)
type: source
tags: [server, uploads, sqlite, group-commit, performance, measurement, windows, linux]
sources: ["[[sync-throughput-measurement]]"]
raw: raw/2026-12-02-upload-group-commit-measurement.md
url:
retrieved: 2026-12-02
created: 2026-12-02
updated: 2026-12-03
---

# Upload rows committed together (measurement)

Own measurement of the sync server's upload path before and after the group commit (amendment
"uploads committed together" in [[0001-foundation]]). Windows 11 Pro 10.0.26300 on NVMe with
NTFS and Defender on, and WSL2 (ext4 on the virtual disk) on the same machine; release build,
Hangar Drive 0.2.3 on `05ccedb`, the real server in the test process on `127.0.0.1` with SQLite
as shipped (WAL, `synchronous = FULL`), the upload rate limit out of the way. Harness:
`server/tests/upload_bench.rs` (4000 chunks of 4 KiB per width, `width` keep-alive connections
of one account).

## Key points

- **A single upload is unchanged.** On Windows one upload at a time takes about 5 ms either way
  (105 to 200 a second over all runs); even with every SQLite flush switched off it was 4.3 ms.
  The file of each upload, its flush and rename, and the virus scanner make most of that.
- **Several uploads at once: 1.4 to 1.5 times as many a second on Windows** (means 1.38 and
  1.42, medians 1.54 and 1.42). Width 8: 705, 751 and 706 a second after, 456, 656 and 458
  before; width 16: 858, 858 and 773 after, 603,
  623 and 521 before. Tail latency at width 16: p99 56 ms after against 145 ms before.
- **More than the flush alone:** the "after" figures at 8 and 16 lie above a run without any
  database flush (662 and 675): one transaction for many rows also saves the writer queue's
  handovers and the transaction starts, not only the WAL flush.
- **WSL2: a gain at width 16, the spread above it below.** Medians at width 16: 352 a second
  after, 273 before (five and six runs); at width 8: 296 against 283, within the spread of
  116 to 379. Each upload there still costs a journal commit for its file and one for its
  directory, which the group commit does not touch.
- Nothing measured got slower beyond the spread.

## Significance for Hangar Drive

The server takes the uploads of several devices or a device with several workers at a higher
rate, and a first sync of many small files is less bound by the one database write path. The
upload rate limit (`HANGAR_DRIVE_UPLOADS_PER_MINUTE`, default 1200 a minute) still decides first
on a real server; the per-object file flushes are now the larger part of the disk's work.

> [!question] Unverified
> No native Linux host, no NAS, no spinning disk, no real network or reverse proxy, and no new
> run of the whole first sync (`crates/hangar-drive-sync/tests/throughput_bench.rs`). WSL2's
> virtual disk is a poor stand-in for the owner's NAS: its runs spread by a factor of up to
> three.
