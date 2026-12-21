Title: The small simulated machine of the load test runs the promise: memory = "6GB" with the units of --relays seeds:20
Type: Task
Milestone: v0.3
Lane: measure
Locks: process
Depends on: #668

**Goal.** `tests/load/run --machine ssd|hdd` runs the smallest supported machine as `docs/EXIT.md#v0.3` row 14 defines it, so the `tools/longrun` job `machine-ssd` judges the promise and nothing beyond it.

**Context.** The owner, 2026-12-21 (#2025; the `DECISIONS.md` row "The smallest supported machine stays"): `machine-ssd` keeps rows 0, 1 and 3, "that is the promise" (row 14: `memory = "6GB"`, `--relays seeds:20`), and a defect it shows is a product defect, never a raised limit (`docs/spec/flow.md#load-test`, "Small machine"). Today `--machine` sets `memory = "8GB"` (`MEMORY` in `crates/replay/src/loadtest/machine.rs`), conflicts with `--memory`, and runs the 2,000 relays at the units of the load test (1 × live = 10 M events a day). At `"6GB"` 2,000 relays do not fit the collect share (`docs/spec/config.md#shares`, the row "the smallest memory, discovered"), so the setup is the one of #668. `tools/longrun` reads `MEMORY` for `STACK_KB` of both machine jobs (its self-test, "the stack of the small machine").

**Design.** `--machine` takes the setup of #668: `memory = "6GB"`, the 20 replay relays at the units of line 20 of the seed header, `bigbrotr.toml` and `config env` as #668 writes them; the 4 cores and the disk profile stay. `STACK_KB` of `machine-ssd` and `machine-hdd` in `tools/longrun` follows `MEMORY`. The report's `setup.machine` says the memory and the relays; the doc lines of `tests/load/run`, `tests/load/machine.yaml` and `machine.rs` say the same. Out of scope: the HDD check (#v03-measure-machine-hdd-named), the numbers of the profiles, the job lines.

**Acceptance**
- [ ] `loadtest::machine_runs_the_promise` (oracle: the values of `docs/EXIT.md#v0.3` row 14, typed in the test): the setup of a `--machine ssd` run is `memory = "6GB"` with 20 relays at the units of line 20 of a fixture header
- [ ] `python3 tools/longrun --self-test` passes, with `STACK_KB` of both machine jobs equal to `MEMORY` of `machine.rs`
- [ ] `tests/load/run --machine hdd --rows 0 --steps 1 --quick` ends with `rows_passed 1`, and its report has `setup.machine` with `memory` `6GB` and 20 relays (output in the PR)
