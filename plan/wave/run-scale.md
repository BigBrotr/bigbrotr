Title: Run: tools/longrun runs the whole scale test, 5,000 relays and 2,500 live sockets, as soon as its code is in dev, and it passes EXIT v1.0 row 5
Type: Task
Milestone: v1.0
Lane: measure
Locks: process
Depends on: #1769

Replaces: #919

**Goal.** A `tools/longrun` job runs the whole scale test with the flags that `v1.0-scale.sh` reads, it ran as soon as load test rows 1 to 5 pass (#1769), and its report passes `v1.0-scale.sh` (`docs/EXIT.md#v1.0` row 5).

**Context.** `docs/EXIT.md#v1.0` row 5 holds the pass values. `docs/spec/code.md#load-test` row "Scale": the whole test is long (timeout 12 h); one step of 20 min is the fast row `docs/EXIT.md#v0.3` row 2, job `scale` (`tests/load/run --scale --minutes 20`, #1857). `v1.0-scale.sh` reads the newest report whose flags are `--scale`, so no job of `tools/longrun` writes it today. `docs/EXIT.md#early-proofs` (the owner, 2026-12-20): the report counts at v1.0 while no file of its paths (build, stack, load) changed since its commit; else the job runs again. The first plan (#919) waited for the v0.3 close.

**Design.** One PR adds the job `scale-whole` to `tools/longrun`: command `tests/load/run --scale`, pattern `rows_passed (\d+)`, no cadence (it runs only by `add`), REQUIRES `tests/load/run`, the `STACK_KB` of `scale` (the computed memory of the whole network, "11GB"), in PAUSE, the default timeout of 12 h, and `HELD_OUT` names `tests/acceptance/v1.0-scale.sh`, so the self-test compares its flags with the report that the script reads. After the merge: `tools/longrun add scale-whole`, comment `Check after: <now + 12 h, UTC, as 2027-01-05T14:00Z>`, label `needs-time`, end. A red row removes `needs-time` and opens a `correctness` issue that goes ahead of the others (`docs/spec/code.md#load-test`); after its fix the job runs again. Out of scope: the fixes; the scale harness itself.

**Acceptance**
- [ ] `tools/longrun --self-test` passes with the job `scale-whole` and its `HELD_OUT` line
- [ ] `tools/longrun status` shows `scale-whole ok` with its `commit=<sha>`
- [ ] `COMMIT=<sha> sh tests/acceptance/v1.0-scale.sh` exits 0 on that report: `docs/EXIT.md#v1.0` row 5 (Scale test)
- [ ] A comment whose first line is `Proof: v1.0 row 5: ok commit=<sha>` gives row 0 (0 missing, 0 extra), the row 1 values, the collector memory ratio, `oom_kill` and the first saturated stage
