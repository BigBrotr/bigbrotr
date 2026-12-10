#!/bin/sh
# v0.2 exit, rows 1 and 2 of docs/EXIT.md#v0.2: the load test (setup in docs/spec/flow.md#load-test, harness in
# docs/spec/code.md#load-test) with `memory = "24GB"` and `connections = "auto"` (3,600 sockets: 2,000 live + 1,600
# history), steps 1, 10, 50, 100 x live, on the replay server. The pass values are the table docs/EXIT.md#load-test.
# Pass: rows 1 to 5 each print PASS; row 0, completeness, after every step and in rows 3 to 5: the served log of the
# replay server against `sightings FINAL` by the harness's own SQL: 0 missing, 0 extra. Rows 6 and 7 need v0.3
# commands (`maintain rebuild`, `prune --before`): they are v0.3 row 12.
# The four steps take 80 min and row 3 one hour (estimates): tools/longrun job `loadtest` runs `tests/load/run` and keeps
# its output. LOADTEST_LOG names that output; without it this script runs the harness now.
set -eu
if [ ! -x tests/load/run ]; then
  echo "v0.2-loadtest: tests/load/run does not exist yet (load test harness, lane measure): not built, so not passed" >&2
  exit 1
fi
log=${LOADTEST_LOG:-}
if [ -z "$log" ]; then
  log=$(mktemp); trap 'rm -f "$log"' EXIT
  tests/load/run > "$log" 2>&1 || { tail -n 20 "$log"; exit 1; }
fi
for row in 1 2 3 4 5; do
  grep -Eq "^$row +.* PASS " "$log" || { echo "v0.2-loadtest: row $row does not print PASS" >&2; grep -E "^$row " "$log" >&2; exit 1; }
done
grep -Eq '^0 +completeness +PASS +0 missing · 0 extra over 4 steps' "$log" \
  || { echo "v0.2-loadtest: row 0 completeness is not 0 missing, 0 extra at each of the 4 steps" >&2; exit 1; }
