Title: Owner: the v0.2 load test script judges the idle byte pools of row 10
Type: Task
Labels: needs-owner
Milestone: v0.2

**Goal.** `tests/acceptance/v0.2-loadtest.sh` judges `docs/EXIT.md#v0.2` row 10: at the end of each collect process of the load test, every byte pool reads 0 bytes.

**Context.** Plan restructure of #1030: the issue asked the load test to read every pool at 0 when idle, but no exit row, report measure or script line held that check. This plan adds row 10, the idle point (`docs/spec/flow.md#permits`) and the measure `pool_bytes` of row `idle` (`docs/spec/code.md#load-report`); #loadtest-reads-idle-pools writes it. The file is `PROTECTED` (`tools/profile`): the owner's. Until that issue merges, a report has no `idle` measure and the new lines fail with "0, want >= 1", as the other rows fail before their mechanism.

**Design.** Two changes, nothing else.
- Line 2, from `# v0.2 exit, rows 1 and 2 of docs/EXIT.md#v0.2: the load test (setup in docs/spec/flow.md#load-test, harness and report`
  to `# v0.2 exit, rows 1, 2 and 10 of docs/EXIT.md#v0.2: the load test (setup in docs/spec/flow.md#load-test, harness and report`
- Before the line `check "$(jq -r '.oom_kill.collect' "$f")" == 0 "oom_kill of collect"`, insert:

```sh
# Row 10: every byte pool at 0 bytes at idle, at the end of each collect process (docs/spec/flow.md#permits)
for p in live history message; do
  n=$(jq --arg p "$p" '[.measures[] | select(.row == "idle" and .name == "pool_bytes" and .pool == $p)] | length' "$f")
  check "$n" ">=" 1 "row 10: idle readings of the $p pool"
  x=$(jq --arg p "$p" '[.measures[] | select(.row == "idle" and .name == "pool_bytes" and .pool == $p and .value != 0)] | length' "$f")
  check "$x" == 0 "row 10: idle readings of the $p pool above 0 bytes"
done
```

Checked on three hand-made reports with the `check` of `tests/acceptance/lib.sh`: all three pools at 0 passes; `history` at 4096 fails with `row 10: idle readings of the history pool above 0 bytes: 1, want == 0`; no `message` reading fails with `row 10: idle readings of the message pool: 0, want >= 1`. `shellcheck -s sh` is clean.

**Acceptance**
- [ ] `git show origin/dev:tests/acceptance/v0.2-loadtest.sh | grep -c 'pool_bytes'` prints `2`, and `sh -n tests/acceptance/v0.2-loadtest.sh` exits 0
