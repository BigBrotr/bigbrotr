#!/bin/sh
# v0.3 exit, row 14 of docs/EXIT.md#v0.3: the smallest supported memory (docs/spec/flow.md#load-test): load test rows
# 1, 3, 4 and 7 at `memory = "6GB"` with `--relays seeds:20`, live units and history scaled to that file, about 2 h
# (estimate). Pass:
# - the stack line of the report says memory = "6GB" and 20 relays;
# - rows 1, 3, 4 and 7 each print PASS (their values: docs/EXIT.md#load-test);
# - collector memory, last 10 min at most 1.1 x the 10 min before: the report line of that ratio, checked again here;
# - oom_kill 0.
# tools/longrun job `loadtest` runs the harness; SMALLMEM_LOG names the output of this run, else this script runs
# `tests/load/run --memory 6GB --relays seeds:20 --rows 1,3,4,7` now. The specification names the run, not the
# flags of tests/load/run, nor the words of the memory ratio line: both are this script's reading.
set -eu
fail() { echo "v0.3-smallmem: $*" >&2; exit 1; }
[ -x tests/load/run ] || fail "tests/load/run does not exist yet (load test harness, lane measure): not built, so not passed"
log=${SMALLMEM_LOG:-}
if [ -z "$log" ]; then
  log=$(mktemp); trap 'rm -f "$log"' EXIT
  tests/load/run --memory 6GB --relays seeds:20 --rows 1,3,4,7 > "$log" 2>&1 || { tail -n 20 "$log"; exit 1; }
fi
grep -Eq '^stack .*memory = "6GB".* 20 relays' "$log" || fail "the report is not a run at memory = \"6GB\" with 20 relays"
for r in 1 3 4 7; do
  { grep -E "^(row )?$r +" "$log" | grep -Eq ' (PASS|✓)( |$)' && ! grep -E "^(row )?$r +" "$log" | grep -Eq ' (FAIL|✗)( |$)'; } \
    || { grep -E "^(row )?$r " "$log" >&2; fail "row $r does not print PASS"; }
done
ratio=$(grep -iE 'collector memory.*last 10 min.*10 (min )?before' "$log" | grep -oE '[0-9]+\.[0-9]+' | tail -n 1)
test -n "$ratio" || fail "the report gives no collector memory ratio of the last 10 min to the 10 min before"
awk -v v="$ratio" 'BEGIN { exit !(v <= 1.1) }' || fail "collector memory, last 10 min $ratio x the 10 min before (want at most 1.1)"
{ grep -Eq 'oom_kill 0( |$)' "$log" && ! grep -Eq 'oom_kill [1-9]' "$log"; } || fail "oom_kill is not 0"
echo "v0.3-smallmem: rows 1, 3, 4, 7 PASS at 6GB, seeds:20; collector memory ratio $ratio; oom_kill 0"
