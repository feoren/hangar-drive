# Small uploads share a log: server upload rate before and after (own measurement)

- Date: 2026-12-24.
- Machine: AMD Ryzen 9 9900X, NVMe SSD with NTFS, Windows 11 Pro 10.0.26300. Linux: the same
  machine, WSL2 Ubuntu 26.04.1, kernel 6.18.58.1-microsoft-standard-WSL2, source copy in the WSL
  file system. Not a native Linux host and not a NAS.
- Build: release profile, Hangar Drive 0.3.5 in development. "Before" is commit `2dbcff4`;
  "after" is the same plus the intake log (`server/src/store/intake.rs`) as described in ADR 0001,
  amendment 2026-12-24, with segments filled with zeros ahead. "Without fill" is the first
  version of it, whose segments grew with each flush.
- Harness: `server/tests/upload_bench.rs`, the real server in the test process on `127.0.0.1`,
  SQLite as shipped (WAL, `synchronous = FULL`), upload rate limit out of the way, objects of
  4398 bytes, one account and folder, `width` keep-alive connections.
- Slow disk stand-in: loop device on a file in `/dev/shm`, dm-delay with 0 ms for reads and
  writes and 40 ms for flushes, ext4 or btrfs on it with default options, mounted in a private
  mount namespace. A probe (10 times write 4 KiB and fsync) ran before each run and gave 39.8 to
  42.7 ms in the runs tabled below unless noted. dm-delay delays each flush by itself: two at
  once take 40 ms together, which a RAID of spinning disks does not promise. It has no seek time.

## Commands

```
HANGAR_DRIVE_BENCH_WIDTHS=1,4,8 cargo test -p hangar-drive-server --release --test upload_bench uploads_per -- --ignored --nocapture
HANGAR_DRIVE_BENCH_WAIT_S=45 cargo test -p hangar-drive-server --release --test upload_bench settling -- --ignored --nocapture
dmsetup create <name> --table "0 <sectors> delay <loop> 0 0 <loop> 0 0 <loop> 0 40"
```

## 40 ms per flush, objects a second (p50 / p99 latency in ms), one run each

| Width | ext4 before | ext4 after | btrfs before | btrfs after |
| --- | --- | --- | --- | --- |
| 1 | 6 (160.7 / 204.5) | 12 (80.0 / 119.4) | 5 (200.2 / 239.8) | 12 (84.6 / 104.5) |
| 4 | 11 (320.6 / 558.9) | 31 (123.5 / 224.0) | 9 (403.4 / 719.4) | 16 (240.1 / 401.0) |
| 8 | 12 (640.0 / 1119.3) | 58 (127.9 / 284.1) | 10 (720.7 / 1318.9) | 31 (240.3 / 481.1) |
| 16 | 12 (1199.9 / 2480.5) | 91 (139.5 / 439.9) | 11 (1319.7 / 3121.3) | 58 (240.3 / 612.8) |

Objects per run: before 200, 400, 600, 800; after 400, 1200, 2400, 4000.

Without fill (widths 1, 4, 8): ext4 12, 17, 32; btrfs 12, 16, 30.

A second run of "after" while other builds ran on the machine (probe 39.9 to 58.1 ms), widths 1,
4, 8: ext4 11, 31, 52; btrfs 10, 16, 29.

After the fixes of the security review of the same day, one run, ext4, width 4, 1200 objects (probe
39.9 ms): 32 (123.6 / 239.8), p90 125.0, max 287.6, 37.91 s in all.

## 40 ms per flush, 12,000 objects at width 8 (background settling runs meanwhile)

- ext4: 54 a second over 221 s; per half minute 56 55 54 55 51 55 54.
- btrfs: 31 a second over 385 s; per half minute 31 in all twelve.

## Settling and replaying 4000 objects (store alone, installed by 32 threads)

| Disk | Installed in | Written again at a start | Settled at once | Settled 45 s later |
| --- | --- | --- | --- | --- |
| ext4, 40 ms | 10.1 s | 0.60 s, 0.63 s | 40.1 s | 40.1 s |
| btrfs, 40 ms | 10.1 s | 0.86 s, 0.84 s | 18.1 s | 0.1 s |
| WSL virtual disk, ext4 (3 runs) | 2.0 to 2.2 s | 0.31 to 0.50 s | not measured | 0.5 to 0.9 s |
| Windows, NTFS (1 run) | 4.2 s | 8.05 s | not measured | 0.4 s |

## Fast disks, 4000 objects per width, three runs, objects a second

| Width | Windows before | Windows after | WSL ext4 before | WSL ext4 after |
| --- | --- | --- | --- | --- |
| 1 | 155, 117, 156 | 135, 147, 121 | 68, 100, 53 | 169, 160, 160 |
| 4 | 472, 322, 543 | 447, 492, 372 | 247, 301, 177 | 427, 388, 413 |
| 8 | 473, 279, 512 | 619, 676, 589 | 146, 413, 235 | 638, 575, 584 |

p99 at width 8 in ms: Windows 63.0, 161.1, 85.0 before, 37.6, 54.9, 53.0 after; WSL 160.2, 34.5,
97.2 before, 23.4, 25.1, 25.4 after.
