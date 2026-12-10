#!/bin/sh
# v0.3 exit, row 14 of docs/EXIT.md#v0.3: the smallest supported memory (docs/spec/flow.md#load-test): load test rows
# 1, 3, 4 and 7 at `memory = "6GB"` with `--relays seeds:20`, about 2 h (estimate). Pass, from the measures of
# docs/spec/code.md#load-report:
# - each of rows 1, 3, 4 and 7 passes its values of docs/EXIT.md#load-test;
# - collector memory, last 10 min at most 1.1 x the 10 min before (`small` `collector_memory_last_previous`);
# - `oom_kill` 0 for collect and ClickHouse.
# The script reads the newest report.json of `tests/load/run --memory 6GB --relays seeds:20 --rows 1,3,4,7` with the
# code under test, else it runs the harness now.
# Tools: jq, git.
set -eu
ACC_NAME=v0.3-smallmem
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need jq git
f=$(report loadtest "--memory 6GB --relays seeds:20 --rows 1,3,4,7")
[ "$(jq -r .format "$f")" = loadtest/1 ] || acc_fail "$f is not loadtest/1"
{ [ "$(jq -r .setup.memory "$f")" = 6GB ] && [ "$(jq -r .setup.relays "$f")" = 20 ]; } \
  || acc_fail "$f: setup is not memory 6GB with 20 relays"
m() { measure "$f" "$@"; }
check "$(m 1 collector_cores step 1)" "<=" 1 "row 1 at 1 x: collector cores"
check "$(m 1 clickhouse_cores step 1)" "<=" 2 "row 1 at 1 x: ClickHouse cores"
check "$(m 1 live_p95_s step 10)" "<=" 5 "row 1 at 10 x: live p95 s"
check "$(m 1 chain_epoch_max step 10)" "<=" 0.5 "row 1 at 10 x: chain over the epoch"
check "$(m 1 parts_max step 10)" "<=" 100 "row 1 at 10 x: parts"
check "$(m 1 read_pauses step 10)" == 0 "row 1 at 10 x: read pauses"
check "$(m 3 live_p95_s)" "<=" 5 "row 3: live p95 s"
check "$(m 3 credit_spread)" "<=" 0.25 "row 3: credit spread (docs/spec/flow.md#credit-settles)"
check "$(m 3 collector_memory_last_first)" "<=" 1.1 "row 3: collector memory, last 10 min over the first"
check "$(m 3 history_mb_s)" ">=" 18 "row 3: history MB/s"
check "$(m 3 history_mb_s)" "<=" 21 "row 3: history MB/s"
check "$(m 3 parts_max)" "<" 600 "row 3: parts"
check "$(m 3 inserts_delayed)" == 0 "row 3: delayed inserts"
check "$(m 3 inserts_rejected)" == 0 "row 3: rejected inserts"
check "$(m 4 sessions_not_ended_at_stop)" == 0 "row 4: live sessions not ended where reading stopped"
check "$(m 4 resume_s)" "<" 30 "row 4: resume s"
check "$(m 4 epochs_lost)" == 0 "row 4: confirmed epochs lost"
check "$(m 7 credit_zero_ticks)" "<=" 2 "row 7: ticks to credit 0"
check "$(m 7 live_held_at_guard)" == 0 "row 7: live subscriptions the guard did not close"
check "$(m 7 inserts_rejected)" == 0 "row 7: rejected inserts"
check "$(m 7 prune_freed_bytes)" ">" 0 "row 7: bytes that prune --before freed"
check "$(m 7 resume_s)" "<" 60 "row 7: resume s"
check "$(m 7 gaps_not_req)" == 0 "row 7: gaps that did not return as req"
check "$(m small collector_memory_last_previous)" "<=" 1.1 "collector memory, last 10 min over the 10 min before"
check "$(jq -r .oom_kill.collect "$f")" == 0 "oom_kill of collect"
check "$(jq -r .oom_kill.clickhouse "$f")" == 0 "oom_kill of ClickHouse"
echo "$ACC_NAME: rows 1, 3, 4, 7 pass at 6GB with seeds:20 in $f"
