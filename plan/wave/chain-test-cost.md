Title: The chain tests of the store keep each property with at most half the wall time of today's test binary chain, in binaries that the CI shares balance
Type: Task
Labels: critical
Milestone: v0.2
Lane: store

**Goal.** No test binary of `crates/store/tests/chain*` is the floor of a CI share or of a train, and every property of today's `--test chain` is still tested.

**Context.** `crates/store/tests/chain.rs` (59 tests, modules `log`, `writer`, `pg`, `chain`) is one binary. In the shares of `tools/gate tests` (PR #1550) it holds a share alone: 110 to 170 s hosted (estimates), 659 s (26 % of all test seconds) on 4 cores of the loaded dev host, 166 of 687 s in a 16-core `.git/gate.log` (#528). Cargo runs test binaries one after the other: a split helps the shares, not `full`; time saved inside a test helps both. Each test migrates its own database pair (`TempDb::new`, `crates/store/src/testkit.rs`). More tests at once on one engine pair miss epoch timeouts (#1375).

**Design.** First the baseline: the seconds of each test of `--test chain` on the dev engines (stable `cargo test` prints none: a timer per test, or one run per name with `--exact`), the part of `TempDb::new`, and the waits (polls, timeouts, `sleepEachRow`). Then, by measured gain: a faster migrated pair per test (still one database `t_UNIXSECONDS_RANDOM` per test), shorter waits that keep their property, and a split by module into binaries `chain_*` of similar weight. `tools/gate` is a core file: the PR body gives the `tools/gate weights` lines of the new units for the owner. Out of scope: product code, other binaries, the test runner (`DECISIONS.md`: `cargo test`).

**Acceptance**
- [ ] The PR body has the baseline and the result from the same host and engines, run one after the other: seconds per test, and per `chain*` binary in the gate log.
- [ ] The largest `chain*` binary takes at most 50 % of the baseline `--test chain`, all `chain*` binaries together at most 80 %.
- [ ] Oracle: `cargo test -p bigbrotr-store --test 'chain*' -- --list` after the change holds each test name of the baseline list, or a table in the PR body names its replacement and the property it keeps; no `#[ignore` is added.
- [ ] `cargo mutants -p bigbrotr-store -f crates/store/src/chain.rs -j 2 -- --test 'chain*'` on the new binaries catches each mutant that the same command catches on the baseline (both outputs in the PR body).
- [ ] `tools/gate fast` and `cargo test -p bigbrotr-store --test 'chain*'` are green three runs in a row on the dev engines.
