#!/bin/sh
# v0.3 exit, row 2 of docs/EXIT.md#v0.3: one step of the scale test (docs/spec/code.md#load-test): the replay server
# serves 5,000 registered relays, collect holds 2,500 live sockets at the computed `connections`, 1 x live for 20 min,
# at the computed memory. Pass: load test row 0 (docs/EXIT.md#load-test): 0 missing, 0 extra, by the harness's own
# SQL against the served log of the replay server; oom_kill 0 (cgroup memory.events of collect and ClickHouse).
# The whole scale test is a row of v1.0, which no stage waits for. SCALE_LOG names the output of the harness (the
# tools/longrun job `scale` with one step); without it this script runs the step now (about 30 min).
set -eu
if [ ! -x tests/load/run ]; then
  echo "v0.3-scale: tests/load/run does not exist yet (load test harness, lane measure): not built, so not passed" >&2
  exit 1
fi
log=${SCALE_LOG:-}
if [ -z "$log" ]; then
  log=$(mktemp); trap 'rm -f "$log"' EXIT
  tests/load/run --scale --steps 1 > "$log" 2>&1 || { tail -n 20 "$log"; exit 1; }
fi
{ grep -Eq '5,000 relays' "$log" && grep -Eq '2,500 live' "$log"; } \
  || { echo "v0.3-scale: the report does not name 5,000 relays and 2,500 live sockets" >&2; exit 1; }
grep -Eq '^1 x +' "$log" || { echo "v0.3-scale: the report has no 1 x live step" >&2; exit 1; }
grep -Eq '^0 +completeness +PASS +0 missing · 0 extra' "$log" \
  || { echo "v0.3-scale: row 0 completeness is not 0 missing, 0 extra" >&2; grep -E '^0 ' "$log" >&2; exit 1; }
{ grep -Eq 'oom_kill 0( |$)' "$log" && ! grep -Eq 'oom_kill [1-9]' "$log"; } \
  || { echo "v0.3-scale: oom_kill is not 0" >&2; exit 1; }
