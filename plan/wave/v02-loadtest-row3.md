Title: Load test row 3 runs first on a stack of its own, with 1 x live and an hour of corpus history from the store, and writes its seven measures and row 0 during 3
Milestone: v0.2
Lane: measure
Depends on: v02-replay-history-store, v02-loadtest-row0-history

Replaces: #1372

**Goal.** `tests/load/run --rows 3` and `--rows 0-5` run row 3 as `docs/spec/code.md#load-row3` says, and write `live_p95_s`, `credit_spread`, `collector_memory_last_first`, `history_mb_s`, `parts_max`, `inserts_delayed`, `inserts_rejected`, `setup.history` and row 0 `during` 3 in place of `not run`.

**Context.** `crates/replay/src/loadtest/mod.rs`: `row3_missing`, `export`, the run order; `stack.rs`: `Stack::up`, `down`; `pass.rs`: the pass values of row 3; `scale.rs`: `collector_memory_last_first`. Held-out scripts: `tests/acceptance/v0.2-loadtest.sh` (`--rows 0-5`) and `v0.3-smallmem.sh` (`--memory 6GB --relays seeds:20 --rows 1,3,4,7`). Skip lines: `crates/replay/src/loadtest/crash.rs` (#1747, #1737).

**Design.**
- The history export: `export` sorted by `created_at`, then `id`, cut by the least-bytes rule of `docs/spec/code.md#history-store` with DuckDB counts per day (as the cutoff of `export`); the newest events that the live feed of the row needs (with the margin of `needed`) go live, the rest into `Store::build` in `work/history`. `--quick`: generated events, 90 days.
- Row 3 first, on its own stack and relays (classes by the parity of the rank; the hostile relays stopped and `dormant`), `down` after its checks; then the run as today.
- The clock of the row from the first history request of a fed relay; the seven measures; row 0 `during` 3 (#v02-loadtest-row0-history).

Out of scope: the hour on the real corpus (the `loadtest` job; #v02-loadtest-rows-pass judges it).

**Acceptance**
- [ ] `loadtest::history_export_least_bytes` (engine-free, DuckDB): on a corpus fixture of 3 Parquet files the export holds the newest events down to the first whose least bytes reach the target, with the live events left out and sorted by `created_at`, then `id`; a target above the fixture stops the harness before any `up` with the bytes it holds and the bytes it needs (hostile)
- [ ] `loadtest::row3_clock_starts_at_history`: a live subscription (`limit` 0) and a NIP-11 GET start nothing; the first `COUNT`, `NEG-OPEN` or `REQ` with `since` and `limit` above 0 of a fed relay starts the clock, also when live copies came first (race)
- [ ] `loadtest::row3_measures`: from fixed sample series, `history_mb_s` leaves out `live` and the first 300 s, `inserts_delayed` and `inserts_rejected` are rises, `credit_spread` follows `docs/spec/flow.md#credit-settles`; each value against the test's own arithmetic
- [ ] `tests/load/run --rows 3 --quick` writes the seven measures, `setup.history` and row 0 `during` 3 with `missing` 0 and `extra` 0, row 3 on a stack of its own before the steps; `report.md` in the PR
- [ ] `tests/load/run --rows 0-2 --quick` has one stack, and its rows and its row `idle` are as before this issue
