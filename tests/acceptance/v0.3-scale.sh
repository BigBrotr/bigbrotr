#!/bin/sh
# v0.3 exit, row 2 of docs/EXIT.md#v0.3: one step of the scale test (docs/spec/code.md#load-test): 5,000 relays,
# 2,500 live sockets, 1 x live for 20 min. Pass: load test row 0 (docs/EXIT.md#load-test): 0 missing, 0 extra at that
# step; `oom_kill` 0 for collect and ClickHouse. The `scale` measures confirm the setup.
# The script reads the newest report.json of `tests/load/run --scale --minutes 20` with the code under test, else it
# runs the step now (about 30 min).
# Tools: jq, git.
set -eu
ACC_NAME=v0.3-scale
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need jq git
f=$(report loadtest "--scale --minutes 20")
[ "$(jq -r .format "$f")" = loadtest/1 ] || acc_fail "$f is not loadtest/1"
m() { measure "$f" "$@"; }
check "$(m scale relays)" == 5000 "scale: relays"
check "$(m scale live_sockets)" == 2500 "scale: live sockets"
check "$(m scale minutes)" ">=" 20 "scale: minutes at 1 x live"
check "$(m 0 missing step 1)" == 0 "row 0 at 1 x: missing"
check "$(m 0 extra step 1)" == 0 "row 0 at 1 x: extra"
check "$(jq -r .oom_kill.collect "$f")" == 0 "oom_kill of collect"
check "$(jq -r .oom_kill.clickhouse "$f")" == 0 "oom_kill of ClickHouse"
echo "$ACC_NAME: row 2 passes in $f"
