#!/bin/sh
# v0.2 exit, row 10 of docs/EXIT.md#v0.2 (docs/spec/flow.md#idle-pools): one collect process in the load test run of
# rows 1 and 2 (the container id and State.StartedAt of collect are the same after `up` and at the idle reading;
# RestartCount goes back to 0 at a `docker restart`), and each byte pool 0 at idle after its last row.
# Same report as v0.2-loadtest.sh (docs/spec/code.md#load-report).
# Tools: jq, git.
set -eu
ACC_NAME=v0.2-idle-pools
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need jq git
f=$(report loadtest "--rows 0-5")
[ "$(jq -r .format "$f")" = loadtest/1 ] || acc_fail "$f is not loadtest/1"
c0=$(measure "$f" idle collect_container at start)
c1=$(measure "$f" idle collect_container at idle)
echo "$c0" | grep -qxE '[0-9a-f]{64}' || acc_fail "row 10: the collect container at the start is '$c0', not a container id"
[ "$c1" = "$c0" ] || acc_fail "row 10: collect is the container '$c1' at the idle reading, $c0 at the start"
t0=$(measure "$f" idle collect_started_ms at start)
t1=$(measure "$f" idle collect_started_ms at idle)
check "$t0" ">" 0 "row 10: start time of collect at the start of the run"
check "$t1" == "$t0" "row 10: start time of collect at the idle reading (another process than at the start)"
check "$(jq '[.measures[] | select(.row == "idle" and .name == "pool_bytes")] | length' "$f")" == 3 "row 10: idle readings"
for p in live history message; do
  check "$(measure "$f" idle pool_bytes pool "$p" during 5)" == 0 "row 10: idle bytes of the $p pool after row 5"
done
echo "$ACC_NAME: row 10 passes in $f"
