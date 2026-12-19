Title: Owner: v0.2-idle-pools.sh reads the idle pools of both stacks of the load test run, the stack of row 3 and the stack of the steps
Labels: needs-owner
Milestone: v0.2

**Goal.** The held-out check of `docs/EXIT.md#v0.2` row 10 judges both collect processes of a `--rows 0-5` run, as its erratum in the restructure of #1372 says.

**Context.** Load test row 3 has its own stack and idle reading, `during` 3 (`docs/spec/code.md#load-row3`). The script wants 3 `pool_bytes` readings and one `collect_container` `at start`; the two stacks give 6 and 2. #v02-loadtest-row3 waits for this step.

**Design.** Replace `tests/acceptance/v0.2-idle-pools.sh` with:

```sh
#!/bin/sh
# v0.2 exit, row 10 of docs/EXIT.md#v0.2 (docs/spec/flow.md#idle-pools): one collect process on each of the two
# stacks of the load test run (docs/spec/code.md#load-row3), each byte pool 0 at idle after rows 3 and 5.
# Tools: jq, git.
set -eu
ACC_NAME=v0.2-idle-pools
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need jq git
f=$(report loadtest "--rows 0-5")
[ "$(jq -r .format "$f")" = loadtest/1 ] || acc_fail "$f is not loadtest/1"
check "$(jq '[.measures[] | select(.row == "idle" and .name == "pool_bytes")] | length' "$f")" == 6 "row 10: idle readings"
for d in 3 5; do
  c0=$(measure "$f" idle collect_container at start during "$d")
  c1=$(measure "$f" idle collect_container at idle during "$d")
  echo "$c0" | grep -qxE '[0-9a-f]{64}' || acc_fail "row 10: collect of the stack of row $d at its start is '$c0', not a container id"
  [ "$c1" = "$c0" ] || acc_fail "row 10: collect of the stack of row $d is '$c1' at the idle reading, $c0 at the start"
  t0=$(measure "$f" idle collect_started_ms at start during "$d")
  t1=$(measure "$f" idle collect_started_ms at idle during "$d")
  check "$t0" ">" 0 "row 10: start time of collect on the stack of row $d"
  check "$t1" == "$t0" "row 10: start time of collect at the idle reading of the stack of row $d"
  for p in live history message; do
    check "$(measure "$f" idle pool_bytes pool "$p" during "$d")" == 0 "row 10: idle bytes of the $p pool after row $d"
  done
done
[ "$(measure "$f" idle collect_container at start during 3)" != "$(measure "$f" idle collect_container at start during 5)" ] \
  || acc_fail "row 10: rows 3 and 5 ran on one collect container, not on two stacks"
echo "$ACC_NAME: row 10 passes in $f"
```

**Acceptance**
- [ ] `tests/acceptance/v0.2-idle-pools.sh` holds the script above on `dev`
