# Command latency with the plan made in steps, measured again (acceptance review)

- Date: 2026-12-04
- Measured by: the acceptance review of the change "large folders planned in steps", on the
  same machine as `2026-12-03-stepwise-planning-measurement.md`, which ran other programs in
  parallel at the time (parallel load; the CPU load was not recorded).
- Build: release profile, the second step of the change as it stood for the review (before the
  fixes of the security and acceptance reviews).
- Harness and data set as in `2026-12-03-stepwise-planning-measurement.md`:
  `crates/hangar-drive-sync/tests/throughput_bench.rs` test `command_latency` (`#[ignore]`), the
  real sync server in the test process on `localhost`, a command that does nothing every
  second, 184,000 files of 1 to 4 KiB in 1,840 directories. The run ends when every file is
  hashed.

## Output (verbatim)

```
bench: ran 230.1 s: walk until 12.1 s, hashing until 230.1 s; 220 commands
bench: wait     all: n   220, p50     31 ms, p90     95 ms, p99    235 ms, max    386 ms; over 100 ms 21, over 250 ms 1, over 1 s 0
bench: wait prepare: n   208, p50     32 ms, p90     97 ms, p99    235 ms, max    386 ms; over 100 ms 21, over 250 ms 1, over 1 s 0
bench:       386 ms at  128.6 s (prepare)
bench:       248 ms at  130.0 s (prepare)
```

## Reading

One of 220 commands waited longer than 250 ms (386 ms), another 248 ms, both within 1.5 s of
each other during the preparation; the median and p90 are close to the first run of the second
step (26 and 68 ms there). Which part of a pass held those two commands was not recorded.
