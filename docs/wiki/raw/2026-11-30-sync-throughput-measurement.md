# Sync throughput of a first sync (own measurement)

- Date: 2026-11-30
- Machine: AMD Ryzen 9 9900X (12 cores, 24 logical CPUs), 61 GB RAM, NVMe SSD (Kingston
  SFYRD2000G) with NTFS, Windows 11 Pro 10.0.26300, Windows Defender real-time protection on.
- Build: release profile (`--release`, what the app ships), Rust 1.100.0 per
  `rust-toolchain.toml`, Hangar Drive 0.2.3 on commit `b1c9c20` plus the working tree of this
  change. The machine ran other programs at the same time; runs of the same configuration
  differ by up to a factor of two (see the repeated runs), so only differences well beyond that
  count.
- Server: the real sync server (`hangar_drive_server::build` and `serve`) in the test process
  on `localhost`, data folder on the same NVMe disk, SQLite in WAL mode with
  `synchronous = FULL` as shipped. No network, no reverse proxy, no TLS.
- Harness: `crates/hangar-drive-sync/tests/throughput_bench.rs` (all tests `#[ignore]`). The
  data set lives below `tests/.tmp/bench/.git/` and is deterministic noise.

## Commands

```
cargo test -p hangar-drive-sync --release --test throughput_bench -- --ignored --nocapture --test-threads 1
HANGAR_DRIVE_BENCH_UPLOADS_PER_MINUTE=1000000 cargo test ... first_sync ...
HANGAR_DRIVE_BENCH_FOLDERS=4 ... first_sync ...
HANGAR_DRIVE_BENCH_STOP_AFTER_HASH=1 ... first_sync ...
HANGAR_DRIVE_BENCH_SMALL=184000 HANGAR_DRIVE_BENCH_SMALL_MAX_KIB=4 HANGAR_DRIVE_BENCH_LARGE=0 \
  HANGAR_DRIVE_BENCH_STOP_AFTER_HASH=1 HANGAR_DRIVE_BENCH_LIMIT_S=900 ... first_sync ...
```

`HANGAR_DRIVE_BENCH_UPLOADS_PER_MINUTE=1000000` is set on the parsed server configuration and
takes the upload rate limit out of the way (a real server accepts 60 to 12000), to see what the
client and the server's disk path manage on their own.

Data sets:

- "20k": 20,000 small files of 1 to 64 KiB (635 MiB, 100 per directory, four parts) plus four
  files of 512 MiB (2,048 MiB); 20,004 files, 2,683 MiB.
- "184k": 184,000 small files of 1 to 4 KiB (449 MiB), no large files: the file count of the
  owner's large folder (184,000 files, a Rust `target` directory among them), without its
  163 GB.

## Walk, hash and seal (20k, `walk_hash_and_seal`)

The walk of the whole folder through `LocalFs::list` (one handle per entry for its stat and
file ID):

```
bench: walk 1: 20004 files in 0.313 s (63947 files/s)
bench: walk 2: 20004 files in 0.317 s (63160 files/s)
```

Hashing the 20,000 small files with `chunker::hash_many` at several widths, warm page cache,
after one untimed pass (the first open of a freshly written file pays for the virus scanner):

| Width | Before: stat, read, stat by path (files/s) | After: one open per file (files/s) |
| --- | --- | --- |
| 1 | 1021 | 1207 |
| 4 | 2714 | 3112 |
| 8 | 3396 | 3452 |
| 12 | | 3563 |
| 16 | 3549 | 3692 |
| 23 | | 3651 (clamped to 16) |

The first run without the untimed pass (fresh files, virus scanner) gave 954, 2023, 2528 and
2897 files/s at 1, 4, 8 and 16. Per small file the cost is the opens and closes, not the
keyed hash (HMAC-SHA-256 of 32 KiB takes microseconds): each operation of `LocalFs` opens every
directory from the root down (security review L1), so a hash by path opened the chain three
times. Above 8 workers the file system and the scanner are the limit.

Large files (four of 512 MiB, so at most four workers do anything):

```
bench: hash large width  1: 4 files, 1.216 s, 3 files/s, 1685 MiB/s
bench: hash large width  2: 4 files, 0.757 s, 5 files/s, 2706 MiB/s
bench: hash large width  4: 4 files, 0.448 s, 9 files/s, 4575 MiB/s
```

Sealing (read a 4 MiB chunk again, XChaCha20-Poly1305), 128 chunks of one large file split
over the threads:

```
bench: seal width  1: 128 chunks of 4 MiB, 1.133 s, 452 MiB/s
bench: seal width  2: 128 chunks of 4 MiB, 0.623 s, 822 MiB/s
bench: seal width  4: 128 chunks of 4 MiB, 0.389 s, 1316 MiB/s
bench: seal width  8: 128 chunks of 4 MiB, 0.317 s, 1613 MiB/s
bench: seal width 12: 128 chunks of 4 MiB, 0.253 s, 2025 MiB/s
bench: seal width 16: 128 chunks of 4 MiB, 0.246 s, 2080 MiB/s
```

## First sync through the engine (20k, `first_sync`), code before this change

```
server at 12000 uploads/min:   first sync done in 195.4 s (176 passes): walk until 1.3 s, hashing until 36.1 s; 102 files/s, 13.7 MiB/s overall
server unlimited:              first sync done in 131.5 s (119 passes): walk until 1.3 s, hashing until 21.8 s; 152 files/s, 20.4 MiB/s overall
unlimited, UPLOAD_WORKERS = 8: first sync done in 133.6 s (117 passes): walk until 1.2 s, hashing until 29.9 s; 150 files/s, 20.1 MiB/s overall
unlimited, 4 folders:          first sync done in 120.8 s (96 passes): walk until 1.4 s, hashing until 34.5 s; 166 files/s, 22.2 MiB/s overall
```

An experiment, not kept: the server without its flushes (SQLite `synchronous = OFF`, no
`sync_all` of the staged upload) gave 104.2 s, and 112.9 s with timing output per round.

Objects sent: 40,740 (20,004 manifests, 20,000 chunks of small files, 512 chunks of the large
files, the directory nodes). With 4 or 8 upload workers alike the upload phase moved about 370
objects a second: the server stores each object with a flush of the staged file and one SQLite
commit with `synchronous = FULL`, and the commits of all uploads go one after the other through
the single write path. Without the flushes it moved about 650 a second.

Timing per round (temporary instrumentation, server without flushes): during the preparation
each pass spent about 1.1 s in the scan (walk again plus hashing to the budget), 0.25 s in the
upload (a quarter of the budget) and a growing rest in planning and publishing (0.3 to 0.8 s);
after the preparation each pass spent about 0.95 s uploading.

## Preparation alone (20k, `HANGAR_DRIVE_BENCH_STOP_AFTER_HASH=1`, server unlimited)

Temporary switches in one build: A without the carried files of this change (every directory
holding a waiting file listed again), B with them, C with them and 8 hashing workers, D as C
with batches of 256 files instead of 32. Two runs each, alternating:

```
A rep1: preparation done in 30.5 s (19 passes); walk before hashing 7989 ms over 19 passes
B rep1: preparation done in 17.5 s (11 passes); 1884 ms over 11 passes
C rep1: preparation done in 16.1 s (10 passes); 1790 ms over 10 passes
D rep1: preparation done in 18.4 s (10 passes); 2128 ms over 10 passes
A rep2: preparation done in 62.6 s (38 passes); 22284 ms over 38 passes
B rep2: preparation done in 16.9 s (11 passes); 1945 ms over 11 passes
C rep2: preparation done in 14.3 s (9 passes); 1439 ms over 9 passes
D rep2: preparation done in 14.1 s (8 passes); 1376 ms over 8 passes
```

The walk figures include the first full walk (about 1.2 s); a later pass walked 0.4 to 0.6 s
in A and 0.05 to 0.1 s in B to D. Larger batches (D) brought nothing beyond the spread, so the
batch of 32 files stays.

## Preparation alone (184k)

Before `Budget::hash_until` (carried files and 8 workers already in, config C): the run was
stopped after 684 s with 120,608 of 184,000 files hashed:

```
 70.0 s pass 21 files 14272
138.4 s pass 43 files 32192
289.9 s pass 82 files 68736
519.5 s pass 118 files 97696
684.4 s pass 142 files 120608
totals over 142 rounds: round 675 s, scan 343 s (walk and identification 205 s, hashing 139 s), upload 36 s
```

Each pass spent 1.0 to 1.5 s on the walk taken from the index and the identification of all
184,000 items before anything was hashed, then hashed for a quarter of the budget (about 750
files), and its planning and publishing grew from 0.3 s to 4.5 s with the size of the trees.

After (`Budget::hash_until`: hashing gets at least three times the walk, at most 5 s):

```
bench: preparation done in 208.0 s (15 passes): walk until 15.6 s; 885 files/s, 2.2 MiB/s hashed
 15.6 s pass 1 files 16352
 56.4 s pass 5 files 71232
108.4 s pass 9 files 120160
157.1 s pass 12 files 158112
195.1 s pass 14 files 182624
totals over 15 rounds: round 206 s, scan 128 s (walk and identification 30 s), publish 65 s (upload 3.9 s of it), plan 7 s
```

A pass took 8 to 17 s instead of 2 to 9 s. A waiting command still stops the hashing at the
next file; the publish of a large tree (up to 8.7 s here) does not stop for one, as before.

## Final state, first sync (20k)

Code of this change without any instrumentation:

```
unlimited, run 1:    first sync done in 134.4 s (121 passes): walk until 4.4 s, hashing until 15.7 s; 149 files/s, 20.0 MiB/s overall
unlimited, run 2:    first sync done in 136.1 s (122 passes): walk until 4.3 s, hashing until 16.8 s; 147 files/s, 19.7 MiB/s overall
unlimited, 4 folders: first sync done in 142.4 s (118 passes): walk until 5.3 s, hashing until 20.9 s; 140 files/s, 18.8 MiB/s overall
12000 uploads/min:   first sync done in 204.4 s (190 passes): walk until 4.3 s, hashing until 15.1 s; 98 files/s, 13.1 MiB/s overall
```

"walk until" is the end of the first pass, which now hashes for three times its walk as well.
The whole first sync stays at the server's pace (about 370 stored objects a second, or the rate
limit): the preparation ends earlier, the uploads take as long. At 12000 uploads a minute the
40,740 objects need at least 3.4 windows of the limiter's fixed minute; where the windows fall
decides between about 195 and 245 s (one earlier run of this change, with instrumentation, gave
244.6 s), so these totals do not compare client versions.

## Arithmetic for the owner's folders

Objects of a first sync: one manifest per file, one chunk per small file and one per 4 MiB of
a large file, plus the directory nodes. 184,000 files with 163 GB are at least about 184,000
manifests and 39,000 chunks of 4 MiB plus a chunk per small file, so in the order of 300,000 to
370,000 uploads. At the server's default of 1,200 uploads a minute per account that is 4 to 5
hours whatever the client does; at the highest setting, 12,000 a minute, 25 to 31 minutes,
provided the server's disk takes 200 stored objects a second (each one flush of a file and one
SQLite commit with a flush). 163 GB over a 1 Gbit/s line take at least 22 minutes.
