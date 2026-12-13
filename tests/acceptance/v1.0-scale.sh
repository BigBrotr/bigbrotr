#!/bin/sh
# v1.0 exit, row 5 of docs/EXIT.md#v1.0: the whole scale test (docs/spec/code.md#load-test, flag --scale): 5,000
# relays and 2,500 live sockets on the replay server, 1 x live. The script reads the newest report.json of
# `tests/load/run --scale` whose commit has the code under test (tools/longrun job `scale`; docs/spec/code.md#load-report),
# else it runs the harness now. Pass values (row 5; the load test table docs/EXIT.md#load-test):
# - the setup: measures `relays` 5,000 and `live_sockets` 2,500 of row `scale`;
# - load test row 0: `missing` 0 and `extra` 0 at step 1 (the scale test runs 1 x only);
# - the 1 x values of load test row 1: the collector at most 1 core and ClickHouse at most 2 cores (`collector_cores`,
#   `clickhouse_cores` of row `scale`, p95 of 10 s samples);
# - collector memory, last 10 minutes at most 1.1 x the first (`collector_memory_last_first` of row `scale`);
# - oom_kill 0 (`oom_kill` of the report).
# The script prints the commit of the report (docs/EXIT.md#early-proofs; v1.0-freeze.sh reads it).
# Tools: jq, git.
set -eu
ACC_NAME=v1.0-scale
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need jq git
f=$(report loadtest "--scale")
[ "$(jq -r .format "$f")" = loadtest/1 ] || acc_fail "$f is not loadtest/1"
echo "$ACC_NAME: report $f, commit $(jq -r .commit "$f")"
m() { measure "$f" "$@"; }
check "$(m scale relays)" == 5000 "scale: relays"
check "$(m scale live_sockets)" == 2500 "scale: live sockets"
check "$(m 0 missing step 1)" == 0 "row 0 at 1 x: missing"
check "$(m 0 extra step 1)" == 0 "row 0 at 1 x: extra"
check "$(m scale collector_cores)" "<=" 1 "row 1 at 1 x: collector cores"
check "$(m scale clickhouse_cores)" "<=" 2 "row 1 at 1 x: ClickHouse cores"
check "$(m scale collector_memory_last_first)" "<=" 1.1 "collector memory, last 10 min over the first"
check "$(jq -r '[.oom_kill[]] | add' "$f")" == 0 "oom_kill"
echo "$ACC_NAME: row 0, the 1 x values of row 1, collector memory and oom_kill pass"
