Title: Load test row 3 runs first on a stack of its own, with 1 x live and an hour of corpus history from the store, and writes its seven measures and row 0 during 3
Milestone: v0.2
Lane: measure
Depends on: v02-replay-history-store, v02-loadtest-row0-history, owner-v02-idle-pools-two-stacks

Replaces: #1372

**Goal.** `tests/load/run --rows 3` and `--rows 0-5` run row 3 as `docs/spec/code.md#load-row3` says, and write its seven measures, `setup.history`, row 0 `during` 3 and the idle reading of its stack, in place of `not run`. The PR says `Closes #1372`.

**Context.** `crates/replay/src/loadtest/mod.rs`: `row3_missing`, `export`, the run order, `run` (the `work` folder); `stack.rs`: `up`, `down`; `pass.rs`; `scale.rs`: `collector_memory_last_first`; `idle.rs`. Held-out: `tests/acceptance/v0.2-loadtest.sh`, `v0.2-idle-pools.sh`. Skip lines: `crates/replay/src/loadtest/crash.rs` (#1747, #1737).

**Design.**
- The export: `export` sorted by `created_at`, then `id`, cut by the least-bytes rule of `docs/spec/code.md#history-store` (DuckDB counts per day, as its cutoff); the newest events the live feed needs go live, the rest into `Store::build`. `--quick`: generated events, 90 days.
- The capacity of the layout, computed before `up` (the section's formula).
- Row 3 first, on its own stack (classes by rank parity, hostile relays stopped and `dormant`), its idle reading, `down`; then the run as today.
- The clock from the first history request of a fed relay; the seven measures; row 0 `during` 3 (#v02-loadtest-row0-history).
- `work/pid`, and the removal of dead runs' `work` folders at the start.

Out of scope: the hour on the real corpus (#v02-loadtest-rows-pass).

**Acceptance**
- [ ] `loadtest::history_export_least_bytes` (DuckDB): on a 3-file corpus fixture the export holds the newest events down to the first whose least bytes reach the target, live events left out, sorted; a target above the fixture stops the harness before any `up` with the bytes held and needed (hostile)
- [ ] `loadtest::row3_capacity`: 1,984 relays on 62 addresses at 20 MB/s pass; 20 relays on one address at 5 MB/s are refused with the computed MB/s; each against the test's own arithmetic
- [ ] `loadtest::row3_clock_starts_at_history` (race): a live subscription (`limit` 0) and a NIP-11 GET start nothing; the first `COUNT`, `NEG-OPEN` or `REQ` with `since` and `limit` above 0 of a fed relay starts it, also after live copies
- [ ] `loadtest::row3_measures`: from fixed series, `history_mb_s` leaves out `live` and the first 300 s, the insert counts are rises, `credit_spread` follows `docs/spec/flow.md#credit-settles`
- [ ] `loadtest::dead_work_removed`: a `work` folder whose pid is gone is removed at the start; one with a live pid stays
- [ ] `tests/load/run --rows 0-5 --quick`: the seven measures, `setup.history`, row 0 `during` 3 with `missing` and `extra` 0, and the `idle` values `during` 3 and 5 from two containers; `report.md` in the PR
