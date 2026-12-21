Title: Run: six full months, then one history sync into all six, as soon as the study gives the layout, pass EXIT v1.0 row 7
Type: Task
Milestone: v1.0
Depends on: #950

Replaces: #921

**Goal.** `tools/longrun` job `multimonth` ran as soon as the study #950 has decided the layout, and its report passes `v1.0-multimonth.sh` (`docs/EXIT.md#v1.0` row 7).

**Context.** `docs/EXIT.md#v1.0` row 7 holds the pass values (start values) and its six read paths; the harness of #1811 measures them (the comments of #921: a `--quick` run measured `event_by_id` p99 388 ms against 20.6 ms). `docs/spec/code.md#load-test` row "Many months": about 1.8 TB on `/work`, up to 2.3 TB at peak, about 3 days (estimates); job `multimonth` (`gates/multimonth/run`, timeout 96 h, prints `months N`). The code is no product code but `bigbrotr migrate` and the schema: `gates/multimonth/` and `gates/density/` exist. `docs/EXIT.md#early-proofs` (the owner, 2026-12-20): the report counts at v1.0 while no file of its paths (schema, `compose.yaml`, `gates/multimonth/`, `gates/density/`) changed since its commit; else the job runs again, and only it. The study #950 queues the same job: when that run passes row 7, it is the proof. The first plan (#921) waited for the v0.3 close.

**Design.** When the result of #950 is a run on a commit whose paths have not changed since, judge it. Else, while #run-import is in flight or has `needs-time`: comment `Check after: <now + 24 h>`, label `needs-time`, end (the import and this job can fill `/work` together: the review of PR #1965). Else `tools/longrun add multimonth` (cores 16 to 23), comment `Check after: <now + 96 h, UTC, as 2027-01-05T14:00Z>`, label `needs-time`, end. The result line of `.git/longrun/results` holds `commit=<sha>`. A failure: `needs-time` removed and one `correctness` issue per defect; the job runs again on a build with the fixes. Out of scope: the fixes; the layout decision (the study).

**Acceptance**
- [ ] The comment that queues the job shows #run-import at that time: not in flight, no `needs-time`
- [ ] `tools/longrun status` shows `multimonth ok count=6` with its `commit=<sha>`
- [ ] `COMMIT=<sha> sh tests/acceptance/v1.0-multimonth.sh` exits 0 on the run's report: `docs/EXIT.md#v1.0` row 7 (Multi-month)
- [ ] A comment whose first line is `Proof: v1.0 row 7: ok commit=<sha>` gives each value of row 7 with its mark and measured number
