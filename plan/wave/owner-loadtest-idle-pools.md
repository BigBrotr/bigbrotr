Title: Owner: a held-out script judges the idle byte pools of v0.2 row 10
Type: Task
Labels: needs-owner
Milestone: v0.2

**Goal.** `tests/acceptance/v0.2-idle-pools.sh` judges `docs/EXIT.md#v0.2` row 10: one collect process in the load test run of rows 1 and 2, and after its last row every byte pool reads 0 bytes.

**Context.** Plan restructure of #1030. Row 10, the idle point (`docs/spec/flow.md#idle-pools`) and the measures `pool_bytes` and `collect_restarts` (`docs/spec/code.md#load-report`, row `idle`) are new; #loadtest-reads-idle-pools writes them. A script of its own, not lines in `v0.2-loadtest.sh`, so #1101 does not wait for the idle reading; `tests/acceptance/run v0.2` runs both, and they read one report. The directory is `PROTECTED` (`tools/profile`). Until #loadtest-reads-idle-pools merges, the script fails with "0 measures match".

**Design.** One new file, `tests/acceptance/v0.2-idle-pools.sh`, mode 755:

```sh
#!/bin/sh
# v0.2 exit, row 10 of docs/EXIT.md#v0.2: the byte pools of collect at idle after the last row of the load test run of
# rows 1 and 2 (docs/spec/flow.md#idle-pools); one collect process: `collect_restarts` is Docker's RestartCount.
# Same report as v0.2-loadtest.sh (docs/spec/code.md#load-report).
# Tools: jq, git.
set -eu
ACC_NAME=v0.2-idle-pools
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need jq git
f=$(report loadtest "--rows 0-5")
[ "$(jq -r .format "$f")" = loadtest/1 ] || acc_fail "$f is not loadtest/1"
check "$(measure "$f" idle collect_restarts)" == 0 "row 10: restarts of the collect container (Docker RestartCount)"
check "$(jq '[.measures[] | select(.row == "idle" and .name == "pool_bytes")] | length' "$f")" == 3 "row 10: idle readings"
for p in live history message; do
  check "$(measure "$f" idle pool_bytes pool "$p" during 5)" == 0 "row 10: idle bytes of the $p pool after row 5"
done
echo "$ACC_NAME: row 10 passes in $f"
```

Checked with `tests/acceptance/lib.sh` on seven hand-made reports: all pools 0 and `collect_restarts` 0 passes; it fails for `history` 4096, no `message` reading, `collect_restarts` 1, a second set of readings, readings with `during` 4, and no `collect_restarts`. `shellcheck -s sh -x` is clean.

**Acceptance**
- [ ] `git show origin/dev:tests/acceptance/v0.2-idle-pools.sh | grep -c 'collect_restarts\|pool_bytes'` prints `4`, and `sh -n tests/acceptance/v0.2-idle-pools.sh` exits 0
