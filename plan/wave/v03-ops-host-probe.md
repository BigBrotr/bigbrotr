Title: doctor --probe measures the host (fsync, write rate, signatures per core) and warns when it is too weak for the configured relays
Type: Feature
Labels: critical
Milestone: v0.3
Lane: store-ops

Replaces: #1804

**Goal.** `bigbrotr doctor --probe` measures the machine in about 10 s and warns when it is too weak for the configured relays, before the product fails weeks later; `init` uses the same probe (#v03-app-init-probe-schema).

**Context.** #1804 moved to the lane that owns `doctor` (`OpsCmd`, `ROADMAP.md` lanes); its `init` part is #v03-app-init-probe-schema. `init` decides on memory alone. Nothing measures the disk (fsync p99, write rate) or the CPU (signature checks per core) of an installation, and every speed-dependent exit row is judged only on this VM (v1.0 row 8 leaves it for one class of disk). Report: /work/scratch/studies/machine-tuned-2026-12-19.md on the development host, finding 11 (lead audit of 2026-12-19: product choices tuned on this VM). The smallest supported machine: `docs/spec/config.md` (rule 2 of a default); the need of the configured relays: the arithmetic of `docs/spec/deploy.md#sizing`.

**Design.** A short host probe in `crates/store/src/ops/`: fsync p99 of small synced writes and the sequential write rate in the data folder, signature verifications per second per core, the cores; the probe takes its clock and its writes from the caller, so a test can make it slow. A data folder that the process cannot write gives a finding that names it, never a number. `doctor --probe` adds the numbers to `bigbrotr.doctor/1` (`crates/store/schemas/doctor-1.json` gains keys only) and one `warn` finding per limit under the configured need, exit 0. The test literals of other lanes take the new field and flag under the compile rule (`docs/spec/code.md#compile-rule`), as #1530 did. Out of scope: an automatic change of the configuration; `init` (#v03-app-init-probe-schema).

**Acceptance**
- [ ] `doctor::probe_warns` (oracle: the test's own arithmetic from the injected numbers and `docs/spec/deploy.md#sizing`): with a probe made slow, fsync p99, write rate and signatures each under the need of the configured relays in turn, `doctor --probe --json` holds the numbers and exactly one `warn` finding for the slow limit, exit 0; with a fast probe none
- [ ] `doctor::probe_folder_unreachable` (restricted): a data folder that the process cannot write gives a finding that names the folder, and no number
- [ ] docs/spec/cli.md and config.md name the probe (Spec change lines).
