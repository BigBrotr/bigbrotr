#!/bin/sh
# v0.2 exit, row 10 of docs/EXIT.md#v0.2 (docs/spec/flow.md#idle-pools): one collect process on each of the two
# stacks of the load test run of rows 1 and 2 (row 3 has a stack of its own, docs/spec/code.md#load-row3; the steps,
# row 4 and row 5 run on the other). On each stack the container id and State.StartedAt of collect are the same after
# its `up` and at its idle reading (RestartCount goes back to 0 at a `docker restart`), and each byte pool is 0 at
# that reading: after row 3 on its stack, after row 5 on the other. The two stacks have two collect containers and two
# start times. Same report as v0.2-loadtest.sh (docs/spec/code.md#load-report, the row `idle`: each value carries
# `during`, 3 or 5).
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
  [ "$c1" = "$c0" ] || acc_fail "row 10: collect of the stack of row $d is the container '$c1' at the idle reading, $c0 at the start"
  t0=$(measure "$f" idle collect_started_ms at start during "$d")
  t1=$(measure "$f" idle collect_started_ms at idle during "$d")
  check "$t0" ">" 0 "row 10: start time of collect on the stack of row $d"
  check "$t1" == "$t0" "row 10: start time of collect at the idle reading of the stack of row $d (another process than at the start)"
  for p in live history message; do
    check "$(measure "$f" idle pool_bytes pool "$p" during "$d")" == 0 "row 10: idle bytes of the $p pool after row $d"
  done
done
[ "$(measure "$f" idle collect_container at start during 3)" != "$(measure "$f" idle collect_container at start during 5)" ] \
  || acc_fail "row 10: rows 3 and 5 ran on one collect container, not on two stacks"
[ "$(measure "$f" idle collect_started_ms at start during 3)" != "$(measure "$f" idle collect_started_ms at start during 5)" ] \
  || acc_fail "row 10: collect has one start time on the stacks of rows 3 and 5, not two"
echo "$ACC_NAME: row 10 passes in $f"
