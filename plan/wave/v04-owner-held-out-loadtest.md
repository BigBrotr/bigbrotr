Title: Owner: the held-out script of load test row 3 with the v0.4 jobs
Type: Task
Labels: needs-owner
Milestone: v0.4

**Goal.** `tests/acceptance/v0.4-loadtest.sh` judges load test row 3 with the v0.4 jobs active (`docs/EXIT.md#v0.4` row 13), so that the v0.4 close cannot pass a run whose jobs were idle.

**Context.** `docs/spec/code.md#load-test`: a release that adds a background job passes row 3 again with it active, and a red row blocks the tag. No v0.4 script reads a load report today. This script copies the two bounds of row 13 (start values); #v04-measure-crash-statistics builds their measures. A plan PR that moves one has a `needs-owner` file with the new script line. `tests/acceptance/` is the owner's.

**Design.** The new file (tried on planted reports: idle jobs, 359 s, a gap of 121 s and a missing measure each exit 1):

```sh
#!/bin/sh
# v0.4 exit, row 13 of docs/EXIT.md#v0.4: load test row 3 with the jobs of v0.4 active (docs/spec/code.md#closed-days).
# It reads the newest report.json of `tests/load/run --rows 3` with the code under test, else runs the harness now
# (about 1 h, estimate). Pass values: row 3 of docs/EXIT.md#load-test, row 0 during it, the two bounds on the jobs.
# Tools: jq, git.
set -eu
ACC_NAME=v0.4-loadtest
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need jq git
f=$(report loadtest "--rows 3")
[ "$(jq -r .format "$f")" = loadtest/1 ] || acc_fail "$f is not loadtest/1"
m() { measure "$f" "$@"; }
check "$(m 0 missing during 3)" == 0 "row 0 during row 3: missing"
check "$(m 0 extra during 3)" == 0 "row 0 during row 3: extra"
check "$(m 3 live_p95_s)" "<=" 5 "row 3: live p95 s"
check "$(m 3 credit_spread)" "<=" 0.25 "row 3: credit spread"
check "$(m 3 collector_memory_last_first)" "<=" 1.1 "row 3: collector memory, last over first"
check "$(m 3 history_mb_s)" ">=" 18 "row 3: history MB/s"
check "$(m 3 history_mb_s)" "<=" 21 "row 3: history MB/s"
check "$(m 3 parts_max)" "<" 600 "row 3: parts"
check "$(m 3 inserts_delayed)" == 0 "row 3: delayed inserts"
check "$(m 3 inserts_rejected)" == 0 "row 3: rejected inserts"
check "$(m 3 stats_job_s)" ">=" 360 "row 3: job statement s (start value)"
check "$(m 3 stats_gap_max_s)" "<=" 120 "row 3: longest gap s (start value)"
check "$(jq -r .oom_kill.collect "$f")" == 0 "oom_kill of collect"
check "$(jq -r .oom_kill.clickhouse "$f")" == 0 "oom_kill of ClickHouse"
echo "$ACC_NAME: row 3 with the v0.4 jobs passes in $f"
```

**Acceptance**
- [ ] `tests/acceptance/v0.4-loadtest.sh` is on `dev` and `sh -n` passes on it
