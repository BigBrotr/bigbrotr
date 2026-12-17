Title: The chain tests of the store keep each property with at most half the wall time of today's test binary chain, in binaries that the CI shares balance
Type: Task
Labels: critical
Milestone: v0.2
Lane: store
Depends on: owner-chain-weights

**Goal.** No test binary of `crates/store/tests/chain*` is the floor of a CI share or of a train, and every property of today's `--test chain` is still tested.

**Context.** `crates/store/tests/chain.rs` (59 tests, modules `log`, `writer`, `pg`, `chain`; `chain` holds 30) is one binary. It holds a CI share alone (PR #1550): 110 to 170 s hosted (estimates), 659 s (26 % of all test seconds) on 4 dev cores (#528). A split helps the shares, not `full`; time saved inside a test helps both. Each test migrates its own database pair (`TempDb::new`). More tests at once on one engine pair miss epoch timeouts (#1375). A binary not in `WEIGHTS` of `tools/gate` weighs 1.

**Design.** Measure on 4 cores, as `WEIGHTS` counts: `taskset -c <4 free cores> cargo test -p bigbrotr-store --test <name>`. First the baseline with `<name>` = `chain`: seconds per test (one run per name with `--exact`), the part of `TempDb::new`, the waits. Then, by measured gain: a faster migrated pair (still one database `t_UNIXSECONDS_RANDOM` per test), shorter waits that keep their property, and a split into the binaries `chain_1` to `chain_4` (fixed names; fewer is fine), of similar weight, by module or inside module `chain`. `WEIGHTS` holds these names at 165 s each before this issue starts (#owner-chain-weights). Out of scope: product code, other binaries, the test runner.

**Acceptance**
- [ ] The PR body has the baseline and the result on the same host and engines, one after the other: seconds per test and per binary (the `taskset` command).
- [ ] The largest `chain_*` binary takes at most 50 % of the baseline `--test chain`, all of them together at most 80 %.
- [ ] Oracle: `cargo test -p bigbrotr-store --test 'chain*' -- --list` after the change holds each test name of the baseline list, or a table in the PR body names its replacement and the property it keeps; no `#[ignore` is added.
- [ ] `cargo mutants -p bigbrotr-store -f crates/store/src/chain.rs -j 1 -- --test 'chain*'` (`-j 1`: #1375) catches each mutant that the same command catches on the baseline (both outputs in the PR body).
- [ ] The PR body gives the measured seconds of each binary as lines `--test chain_I <seconds>`, for a later update of `WEIGHTS`.
- [ ] `tools/gate fast` and `cargo test -p bigbrotr-store --test 'chain*'` are green three runs in a row on the dev engines.
