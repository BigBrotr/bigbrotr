#!/bin/sh
# v0.2 exit, rows 1 and 2 of docs/EXIT.md#v0.2: the load test (setup in docs/spec/flow.md#load-test, harness and report
# in docs/spec/code.md#load-test) at `memory = "24GB"`, `connections = "auto"` (3,600), steps 1, 10, 50, 100 x live,
# on the replay server; rows 1 to 5 with row 0 after each step and in rows 3 to 5. Pass values: docs/EXIT.md#load-test.
# The script reads the measures of the newest report.json of `tests/load/run --rows 0-5` whose commit has the code under
# test (tools/longrun job `loadtest`), else it runs the harness now (80 min for the steps, 1 h for row 3, estimates).
# Tools: jq, git.
set -eu
ACC_NAME=v0.2-loadtest
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need jq git
f=$(report loadtest "--rows 0-5")
m() { measure "$f" "$@"; }
[ "$(jq -r .format "$f")" = loadtest/1 ] || acc_fail "$f is not loadtest/1"
{ [ "$(jq -r .setup.memory "$f")" = 24GB ] && [ "$(jq -r .setup.connections "$f")" = 3600 ]; } \
  || acc_fail "$f: setup is not memory 24GB and 3,600 connections"
# Row 0 after each step and during rows 3 to 5
for s in 1 10 50 100; do
  check "$(m 0 missing step "$s")" == 0 "row 0 at step $s: missing"
  check "$(m 0 extra step "$s")" == 0 "row 0 at step $s: extra"
done
for r in 3 4 5; do
  check "$(m 0 missing during "$r")" == 0 "row 0 during row $r: missing"
  check "$(m 0 extra during "$r")" == 0 "row 0 during row $r: extra"
done
# Row 1
check "$(m 1 collector_cores step 1)" "<=" 1 "row 1 at 1 x: collector cores"
check "$(m 1 clickhouse_cores step 1)" "<=" 2 "row 1 at 1 x: ClickHouse cores"
check "$(m 1 live_p95_s step 10)" "<=" 5 "row 1 at 10 x: live p95 s"
check "$(m 1 chain_epoch_max step 10)" "<=" 0.5 "row 1 at 10 x: chain over the epoch"
check "$(m 1 parts_max step 10)" "<=" 100 "row 1 at 10 x: parts"
check "$(m 1 read_pauses step 10)" == 0 "row 1 at 10 x: read pauses"
# Row 2
check "$(m 2 events_per_s)" ">=" 3858 "row 2: events/s"
check "$(m 2 sightings_per_s)" ">=" 135000 "row 2: sightings/s"
check "$(m 2 memory_errors)" == 0 "row 2: memory errors"
g=$(m 2 gives_way); { [ -n "$g" ] && [ "$g" != null ]; } || acc_fail "row 2: no stage that gives way is named"
# Row 3
check "$(m 3 live_p95_s)" "<=" 5 "row 3: live p95 s"
check "$(m 3 credit_spread)" "<=" 0.25 "row 3: credit spread (docs/spec/flow.md#credit-settles)"
check "$(m 3 collector_memory_last_first)" "<=" 1.1 "row 3: collector memory, last 10 min over the first"
check "$(m 3 history_mb_s)" ">=" 18 "row 3: history MB/s"
check "$(m 3 history_mb_s)" "<=" 21 "row 3: history MB/s"
check "$(m 3 parts_max)" "<" 600 "row 3: parts"
check "$(m 3 inserts_delayed)" == 0 "row 3: delayed inserts"
check "$(m 3 inserts_rejected)" == 0 "row 3: rejected inserts"
# Row 4
check "$(m 4 sessions_not_ended_at_stop)" == 0 "row 4: live sessions not ended where reading stopped"
check "$(m 4 resume_s)" "<" 30 "row 4: resume s"
check "$(m 4 epochs_lost)" == 0 "row 4: confirmed epochs lost"
# Row 5
x=$(m 5 others_live_p95_change); check "${x#-}" "<" 0.10 "row 5: others' live p95 change, absolute (it was $x)"
check "$(m 5 others_lag_s)" "<" 5 "row 5: others' lag s"
check "$(m 5 sightings_false_sig)" == 0 "row 5: sightings from false signatures"
check "$(m 5 sightings_unserved)" == 0 "row 5: sightings from unserved announcements"
check "$(m 5 broad_filter_flagged)" == 1 "row 5: broad-filter relay flagged"
check "$(m 5 broad_filter_ok_sessions)" == 0 "row 5: ok sessions of the broad-filter relay"
check "$(m 5 leave_out_not_inconsistent)" == 0 "row 5: sessions of the relay that leaves ids out, not inconsistent"
check "$(m 5 hide_not_inconsistent)" == 0 "row 5: sessions of the relay that hides an event, not inconsistent"
check "$(m 5 slow_reader_not_ended)" == 0 "row 5: slow-reader live sessions not ended at a pause"
check "$(m 5 slow_reader_missing)" == 0 "row 5: row 0 missing for the slow-reader relay"
check "$(m 5 refuse_429_before_120s)" == 0 "row 5: connections or requests to the 429 host before 120 s"
check "$(m 5 rate_limited_over_limit)" == 0 "row 5: requests over the limit of the rate-limited host"
check "$(m 5 flood_pause_ends_max_hour)" "<=" 3 "row 5: live sessions of the 5,000 events/s relay ended by the pause limit in an hour"
check "$(m 5 flood_live_closed)" == 1 "row 5: live subscription of the 5,000 events/s relay closed for the hour"
check "$(m 5 restricted_samples)" == 0 "row 5: samples of kinds 4 and 1059"
check "$(m 5 restricted_absences)" == 0 "row 5: absences of kinds 4 and 1059"
check "$(m 5 ignore_until_paged)" == 0 "row 5: the IgnoreUntil relay is class paged"
check "$(m 5 depth_limit_paged)" == 1 "row 5: the DepthLimit relay keeps class paged"
check "$(m 5 depth_limit_written)" == 1 "row 5: the DepthLimit relay has its depth limit"
check "$(jq -r '.oom_kill.collect' "$f")" == 0 "oom_kill of collect"
check "$(jq -r '.oom_kill.clickhouse' "$f")" == 0 "oom_kill of ClickHouse"
echo "$ACC_NAME: rows 0 to 5 pass in $f"
