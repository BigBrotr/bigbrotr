Title: On the simulated HDD the load test fails unless doctor --probe and init name the HDD as the usual cause of slowness
Type: Task
Milestone: v0.3
Lane: measure
Depends on: v03-measure-machine-promise, v03-app-init-disk-class

**Goal.** The `tools/longrun` job `machine-hdd` fails when `doctor --probe` or `init` on the simulated HDD does not name the HDD, as the owner's rule asks.

**Context.** The owner, 2026-12-21 (#2025; the `DECISIONS.md` row "The smallest supported machine stays"): `machine-hdd` judges only that nothing is lost (row 0 at 1 × live, the job line `tests/load/run --machine hdd --rows 0 --steps 1`) and that `doctor` and `init` name the HDD as the usual cause of slowness (`docs/spec/flow.md#load-test`, "Small machine"). The class: #v03-ops-disk-class, `init`: #v03-app-init-disk-class. The throttle of `tests/load/machine.yaml` is set per container (`blkio_config` of `clickhouse` and `postgres`), so a command that runs in another container without it sees a fast disk. Under the HDD profile at most 75 synced writes a second finish on XFS (measured; 150 where a synced write costs one operation), whatever the host disk: under the 200 of the class rule.

**Design.** In machine mode, after row 0, the harness runs `bigbrotr doctor --probe --json` and `bigbrotr init --yes --json --data <folder>` once each in a container of the stack's image with the profile's `blkio_config` on the device of the data volume, the folder on that volume, and the 8 GB of the machine as its memory limit; it reads the class of each document. The report has `setup.machine.disk_class` with `doctor` and `init`. On `hdd` the run exits 1 unless both are `hdd`; on `ssd` the classes are reported, not judged. `rows_passed` counts rows only. Out of scope: the class rule, the job lines.

**Acceptance**
- [ ] `loadtest::machine_disk_class_judge` (oracle: a list written by hand): planted classes (`hdd`, `hdd`), (`hdd`, `ssd`), (`ssd`, `hdd`), (`unknown`, `hdd`) and a missing document give pass, fail, fail, fail, fail on `hdd`, and no verdict on `ssd`
- [ ] `tests/load/run --machine hdd --rows 0 --steps 1 --quick` ends with `rows_passed 1`, exit 0, and its report has `setup.machine.disk_class` `hdd` for both commands (output in the PR)
- [ ] `tests/load/run` usage and `tests/load/machine.yaml` name the check
