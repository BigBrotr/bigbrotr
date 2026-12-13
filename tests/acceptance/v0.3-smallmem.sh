#!/bin/sh
# v0.3 exit, row 14 of docs/EXIT.md#v0.3: the smallest supported memory (docs/spec/flow.md#load-test): load test rows
# 1, 3, 4 and 7 at `memory = "6GB"` with `--relays seeds:20`, about 2 h (estimate). Pass, from the measures of
# docs/spec/code.md#load-report:
# - each of rows 1, 3, 4 and 7 passes its values of docs/EXIT.md#load-test, but row 3's history range is read as
#   90% to 105% of the `bandwidth` of the 6GB `bigbrotr.toml` of the run (18 to 21 MB/s at 20 MB/s), from
#   `setup.bandwidth_bytes_s` of the report (bytes per second; MB is 10^6 B);
# - load test row 0 (completeness) passes after each step of row 1 (1 x and 10 x) and during each of rows 3, 4 and 7:
#   `missing` 0 and `extra` 0 (docs/spec/code.md#load-report);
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
# setup.relays as in its bigbrotr.toml (docs/spec/code.md#load-report): the 20 URLs that init wrote, or seeds:20.
{ [ "$(jq -r .setup.memory "$f")" = 6GB ] && jq -e '.setup.relays | . == 20 or . == "20" or . == "seeds:20" or (type == "array" and length == 20)' "$f" > /dev/null; } \
  || acc_fail "$f: setup is not memory 6GB with 20 relays (20 or seeds:20)"
m() { measure "$f" "$@"; }
bw=$(jq -r '.setup.bandwidth_bytes_s // empty' "$f" | awk '/^[0-9.]+$/ { print $1 / 1e6 }')
[ -n "$bw" ] || acc_fail "$f: setup.bandwidth_bytes_s is missing or not a number: row 3's history range is a share of the bandwidth of the 6GB bigbrotr.toml"
check "$bw" ">" 0 "$f: setup.bandwidth_bytes_s in MB/s (0 is no limit: no range to judge row 3's history against)"
# Row 0 after each step of row 1 and during rows 3, 4 and 7
for s in 1 10; do
  check "$(m 0 missing step "$s")" == 0 "row 0 at step $s: missing"
  check "$(m 0 extra step "$s")" == 0 "row 0 at step $s: extra"
done
for r in 3 4 7; do
  check "$(m 0 missing during "$r")" == 0 "row 0 during row $r: missing"
  check "$(m 0 extra during "$r")" == 0 "row 0 during row $r: extra"
done
check "$(m 1 collector_cores step 1)" "<=" 1 "row 1 at 1 x: collector cores"
check "$(m 1 clickhouse_cores step 1)" "<=" 2 "row 1 at 1 x: ClickHouse cores"
check "$(m 1 live_p95_s step 10)" "<=" 5 "row 1 at 10 x: live p95 s"
check "$(m 1 chain_epoch_max step 10)" "<=" 0.5 "row 1 at 10 x: chain over the epoch"
check "$(m 1 parts_max step 10)" "<=" 100 "row 1 at 10 x: parts"
check "$(m 1 read_pauses step 10)" == 0 "row 1 at 10 x: read pauses"
check "$(m 3 live_p95_s)" "<=" 5 "row 3: live p95 s"
check "$(m 3 credit_spread)" "<=" 0.25 "row 3: credit spread (docs/spec/flow.md#credit-settles)"
check "$(m 3 collector_memory_last_first)" "<=" 1.1 "row 3: collector memory, last 10 min over the first"
lo=$(awk -v b="$bw" 'BEGIN { print 0.9 * b }'); hi=$(awk -v b="$bw" 'BEGIN { print 1.05 * b }')
check "$(m 3 history_mb_s)" ">=" "$lo" "row 3: history MB/s (90% of bandwidth $bw MB/s)"
check "$(m 3 history_mb_s)" "<=" "$hi" "row 3: history MB/s (105% of bandwidth $bw MB/s)"
check "$(m 3 parts_max)" "<" 600 "row 3: parts"
check "$(m 3 inserts_delayed)" == 0 "row 3: delayed inserts"
check "$(m 3 inserts_rejected)" == 0 "row 3: rejected inserts"
check "$(m 4 sessions_not_ended_at_stop)" == 0 "row 4: live sessions not ended where reading stopped"
check "$(m 4 resume_s)" "<" 30 "row 4: resume s"
check "$(m 4 epochs_lost)" == 0 "row 4: confirmed epochs lost"
check "$(m 7 volume_bytes)" == 8589934592 "row 7: the setup, bytes of the ClickHouse data volume (8 GiB)"
check "$(m 7 history_guard_reached)" == 1 "row 7: free disk fell under the history guard (1)"
check "$(m 7 collection_guard_reached)" == 1 "row 7: free disk fell under the collection guard (1)"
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
