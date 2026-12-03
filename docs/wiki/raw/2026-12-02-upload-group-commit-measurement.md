# Upload rows committed together: server upload rate before and after (own measurement)

- Date: 2026-12-02 and 2026-12-03.
- Machine: AMD Ryzen 9 9900X (12 cores, 24 logical CPUs), 61 GB RAM, NVMe SSD with NTFS,
  Windows 11 Pro 10.0.26300, Windows Defender real-time protection on. The machine ran other
  programs at the same time (other agents built and tested in parallel worktrees).
- Linux: the same machine, WSL2 Ubuntu, kernel 6.18.58.1-microsoft-standard-WSL2, ext4 on the
  WSL virtual disk, copies of the source tree in the WSL file system; not a native Linux
  host and not a NAS.
- Build: release profile, Rust 1.100.0 per `rust-toolchain.toml`, Hangar Drive 0.2.3 on commit
  `05ccedb`. "Before" is `05ccedb` with only the benchmark added; "after" is the same plus the
  group commit (`server/src/service/objects/batch.rs`).
- Server: the real sync server (`hangar_drive_server::build` and `serve`) in the test process,
  on `127.0.0.1`, real object store and SQLite as shipped (WAL, `synchronous = FULL`). Manual
  clock; the upload rate limit set to 100,000,000 a minute on the parsed configuration, so it
  is out of the way; uploads in flight per account at least 8 and at least the width.
- Harness: `server/tests/upload_bench.rs` (`#[ignore]`): one account, one folder, 4000 chunks of
  4096 plaintext bytes (4398 bytes on the wire) per width, each width with a fresh data folder;
  `width` keep-alive connections, each sending its uploads one after the other; bodies made
  before the clock starts. Throughput is objects over wall time; latency per upload.

## Commands

```
cargo test -p hangar-drive-server --release --test upload_bench -- --ignored --nocapture
HANGAR_DRIVE_BENCH_WIDTHS=8,16 cargo test -p hangar-drive-server --release --locked --test upload_bench -- --ignored --nocapture
```

On Linux in two copies of the source tree, one before and one after, run alternately.

## Windows, objects per second

| Width | Before, runs 1 / 2 / 3 | After, runs 1 / 2 / 3 | Bound: before with `synchronous = OFF` (one run) |
| --- | --- | --- | --- |
| 1 | 186 / 105 / 164 | 173 / 200 / 192 | 200 |
| 4 | 568 / 500 / 449 | 578 / 539 / 647 | 543 |
| 8 | 456 / 656 / 458 | 705 / 751 / 706 | 662 |
| 16 | 603 / 623 / 521 | 858 / 858 / 773 | 675 |

Order of the runs: before 1, the bound, after 1 and 2, before 2 and 3 (the server code set back
to `05ccedb` in the worktree, the benchmark kept), after 3. The bound run switched off every
SQLite flush in `db.rs` for that one run only, to see what the database flush costs at most; it
is not a configuration anyone ships.

Latency, before run 1 against after run 1, p50 / p99 in ms:

```
width  1: before 4.9 / 13.4    after 5.2 / 17.1
width  4: before 6.0 / 21.7    after 6.3 / 15.1
width  8: before 13.6 / 67.5   after 9.6 / 40.3
width 16: before 21.9 / 144.7  after 16.6 / 56.4
```

Raw lines of before run 1 and after run 1:

```
bench: uploads width  1: 4000 objects of 4398 B in 21.46 s, 186 objects/s; latency p50 4.9 ms, p90 6.2 ms, p99 13.4 ms, max 160.3 ms
bench: uploads width  4: 4000 objects of 4398 B in 7.04 s, 568 objects/s; latency p50 6.0 ms, p90 8.6 ms, p99 21.7 ms, max 120.0 ms
bench: uploads width  8: 4000 objects of 4398 B in 8.78 s, 456 objects/s; latency p50 13.6 ms, p90 25.1 ms, p99 67.5 ms, max 287.5 ms
bench: uploads width 16: 4000 objects of 4398 B in 6.64 s, 603 objects/s; latency p50 21.9 ms, p90 35.9 ms, p99 144.7 ms, max 194.7 ms

bench: uploads width  1: 4000 objects of 4398 B in 23.15 s, 173 objects/s; latency p50 5.2 ms, p90 7.1 ms, p99 17.1 ms, max 122.1 ms
bench: uploads width  4: 4000 objects of 4398 B in 6.92 s, 578 objects/s; latency p50 6.3 ms, p90 8.6 ms, p99 15.1 ms, max 60.4 ms
bench: uploads width  8: 4000 objects of 4398 B in 5.68 s, 705 objects/s; latency p50 9.6 ms, p90 14.9 ms, p99 40.3 ms, max 109.9 ms
bench: uploads width 16: 4000 objects of 4398 B in 4.66 s, 858 objects/s; latency p50 16.6 ms, p90 25.8 ms, p99 56.4 ms, max 80.4 ms
```

## Linux (WSL2, ext4 on the virtual disk), objects per second

| Width | Before, runs | After, runs |
| --- | --- | --- |
| 1 | 47, 50, 70 | 78, 62 |
| 4 | 235, 110, 155 | 223, 120 |
| 8 | 299, 267, 197, 243, 326, 366 | 251, 116, 326, 296, 379 |
| 16 | 221, 248, 312, 279, 266, 327 | 319, 303, 415, 400, 352 |

The first "before" run (47, 235, 299, 221) ran alone; the others alternated before, after,
before, after (all four widths twice, then widths 8 and 16 three times). Median at width 8:
before 283, after 296; at width 16: before 273, after 352.

## Reading

- On Windows the server's database flush per upload was not the cost of a single upload: with
  every SQLite flush switched off, one upload at a time still took about 4.3 ms (200 a second).
  The file of each upload (written, flushed, renamed into place) is most of it, and Defender
  scans each new file. Group commit leaves a single upload as it was (173 to 200 against 105 to
  186 a second; within the spread).
- With several uploads at once the commits were the queue: before, the commits of one server
  went one after the other, one WAL flush each. With group commit, 8 uploads at once reach 705
  to 751 a second (456 to 656 before), 16 reach 773 to 858 (521 to 623 before), and the tail
  latency drops (p99 at 16: 56 ms against 145 ms). This is above the bound measured with no
  database flush at all (662 and 675): one transaction for many rows also saves the turn
  handovers and transaction starts of the writer queue, not only the flush.
- On WSL2 the spread between runs is larger than the effect at widths 1 to 8. At width 16 every
  "after" run (303 to 415) is above the median of "before" (273), and three of five above the
  best "before" run (327): about a quarter more by the medians. Each upload there still costs a flush of its file and one of its
  directory (ext4 journal commits), which group commit does not touch; the database's flush is
  one of three.
- Nothing measured got slower beyond the spread.
- Not measured: a native Linux host, the NAS, a spinning disk, a real network or reverse proxy,
  and the whole first sync of `crates/hangar-drive-sync/tests/throughput_bench.rs` with the
  new server.
