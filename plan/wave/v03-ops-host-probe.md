Title: doctor --probe measures the host (fsync, write rate, signatures per core) and warns when it is too weak for the configured relays
Type: Feature
Labels: critical
Milestone: v0.3
Lane: store-ops, store, store-schema, app

Replaces: #1804

**Goal.** `bigbrotr doctor --probe` measures the machine in about 10 s and warns when it is too weak for the configured relays, before the product fails weeks later; `init` uses the same probe (#v03-app-init-probe-schema).

**Context.** #1804 moved to the lane that owns `doctor` (`OpsCmd`); its `init` part is #v03-app-init-probe-schema. Nothing measures the disk (fsync p99, write rate) or the CPU (signature checks per core) of an installation, and every speed-dependent exit row is judged only on this VM. Report: /work/scratch/studies/machine-tuned-2026-12-19.md on the development host, finding 11. The smallest supported machine: `docs/spec/config.md` (rule 2 of a default); the need of the configured relays: the arithmetic of `docs/spec/deploy.md#sizing`.

**Design.** A short host probe in `crates/store/src/ops/`: fsync p99 of small synced writes and the sequential write rate in the data folder, signature verifications per second per core, the cores; the probe takes its clock and its writes from the caller, so a test can make it slow. A data folder that the process cannot write gives a finding that names it, never a number. `doctor --probe` adds the numbers to `bigbrotr.doctor/1` (`crates/store/schemas/doctor-1.json` gains keys only) and one `warn` finding per limit under the configured need, exit 0. With no checked configuration (`Facts::config` is `None`) it gives the numbers and no `warn` finding, as `doctor` then shows no guards. The probe writes one temporary file in the data folder and removes it: the spec change of box 3 says so (`docs/spec/cli.md#doctor`: `doctor` changes nothing). The issue names the lanes of its planned repairs (`docs/spec/code.md#compile-rule`): the new flag of `OpsCmd::Doctor` takes `false` in its literals in `crates/store/tests/chain_common/mod.rs` (lane `store`) and `crates/store/tests/schema/users.rs` (lane `store-schema`), and the new field of `DoctorDoc` takes its absent value in the test literals of `crates/bigbrotr/src/render.rs` (lane `app`). Out of scope: an automatic change of the configuration; `init`.

**Acceptance**
- [ ] `doctor::probe_warns` (oracle: the test's own arithmetic from the injected numbers and `docs/spec/deploy.md#sizing`): with a probe made slow, fsync p99, write rate and signatures each under the need of the configured relays in turn, `doctor --probe --json` holds the numbers and exactly one `warn` finding for the slow limit, exit 0; with a fast probe none
- [ ] `doctor::probe_folder_unreachable` (restricted): a data folder that the process cannot write gives a finding that names the folder, and no number
- [ ] docs/spec/cli.md and config.md name the probe (Spec change lines).
