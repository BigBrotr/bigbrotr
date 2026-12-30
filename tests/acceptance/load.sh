#!/bin/sh
# Does the installation hold the load? The harness of docs/spec/code.md#load-test, and its report judged.
#   sh tests/acceptance/load.sh [PART...]   default: rows scale read
#     rows        rows 0 to 7 of docs/EXIT.md#load-test at 24 GB, and the byte pools idle after them; about 4 h
#     scale       5,000 relays with 2,500 live sockets for 20 min
#     read        reads while the writer runs at 300,000 sightings/s
#     serve       the same with the point reads through `serve`
#     public      1,000 anonymous addresses at their limit, and 10,000 of one IPv6 /48, against the operator
#     small       rows 0, 1, 3, 4 and 7 at 3 GB with 20 relays; about 2 h
#     disks       rows 0 to 4, for disks.sh
#     density     one month with 10 G sightings; about 11 h
#     multimonth  six full months and a sync into all of them; about 2 days
# The harness judges rows 0 to 7 and the read load by loadtest/pass.rs, which a test holds equal to the page, and says
# `rows_passed`. This script asks what that number does not say: the setup, a step that is missing, the OOM kills and
# the idle pools. The other parts are judged here. A measure that the harness does not have yet fails with its name.
# BB_CORPUS names the copy of the test corpus that the harness reads (tests/load/run); DENSITY_CORPUS and
# MULTIMONTH_CORPUS do it for the last two parts.
# Tools: jq, git.
set -eu
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need jq git

# judge FILE: each line of stdin is "ROW NAME OP LIMIT [KEY VALUE ...]", as `measure` and `check` take them.
judge() {
  while read -r row name op limit pairs; do
    # shellcheck disable=SC2086 # the pairs are words
    v=$(measure "$1" "$row" "$name" $pairs) || exit 1
    check "$v" "$op" "$limit" "$part: row $row $name${pairs:+ ($pairs)}"
  done
}
# load ARGS: one run of the load test; F is its report, with no OOM kill.
load() {
  F=$(harness loadtest tests/load/run "$@") || exit 1
  no_kill
}
no_kill() {
  [ "$(jq -r .format "$F")" = loadtest/1 ] || acc_fail "$F is not loadtest/1"
  [ "$(jq -r '[.oom_kill.collect, .oom_kill.clickhouse] | join(" ")' "$F")" = "0 0" ] \
    || acc_fail "$part: oom_kill is not 0 for collect and ClickHouse: $(jq -c .oom_kill "$F")"
}
passed() {  # passed N: the harness judged N rows and each passed
  [ "$(tail -n 1 "$ACC_WORK/$ACC_NAME-loadtest.log")" = "rows_passed $1" ] \
    || acc_fail "$part: $(tail -n 1 "$ACC_WORK/$ACC_NAME-loadtest.log"), want rows_passed $1 ($ACC_WORK/$ACC_NAME-loadtest.log)"
}
row0() {  # row0 KEY VALUE...: nothing missing and nothing extra at each of these places
  key=$1; shift
  for at in "$@"; do printf '0 missing == 0 %s %s\n0 extra == 0 %s %s\n' "$key" "$at" "$key" "$at"; done | judge "$F"
}

rows() {
  load --rows 0-7
  passed 8
  [ "$(jq -r '"\(.setup.memory) \(.setup.connections)"' "$F")" = "24GB 3600" ] || acc_fail "$F: the setup is not 24GB and 3,600 connections"
  row0 step 1 10 50 100
  row0 during 3 4 5 6 7
  judge "$F" <<'END'
3 stats_job_s >= 360
3 stats_gap_max_s <= 120
END
  # The pools of bytes are empty after a run, on one collect process for each of its three stacks.
  check "$(jq '[.measures[] | select(.row == "idle" and .name == "pool_bytes")] | length' "$F")" == 9 "idle readings of the pools"
  ids=""; starts=""
  for d in 3 5 7; do
    for p in live history message; do echo "idle pool_bytes == 0 pool $p during $d"; done | judge "$F"
    c=$(measure "$F" idle collect_container at start during "$d")
    echo "$c" | grep -qxE '[0-9a-f]{64}' || acc_fail "the collect container of the stack of row $d is '$c', not an id"
    [ "$(measure "$F" idle collect_container at idle during "$d")" = "$c" ] || acc_fail "the stack of row $d has another collect container at its idle reading"
    t=$(measure "$F" idle collect_started_ms at start during "$d")
    check "$t" ">" 0 "start of collect on the stack of row $d"
    check "$(measure "$F" idle collect_started_ms at idle during "$d")" == "$t" "start of collect at the idle reading of the stack of row $d"
    ids="$ids $c"; starts="$starts $t"
  done
  for x in "$ids" "$starts"; do
    # shellcheck disable=SC2086 # the values are words
    [ "$(printf '%s\n' $x | sort -u | grep -c .)" = 3 ] || acc_fail "rows 3, 5 and 7 did not run on three collect processes:$x"
  done
}

disks() { load --rows 0-4; passed 5; }

scale() {
  load --scale --minutes 20
  row0 step 1
  judge "$F" <<'END'
scale relays == 5000
scale live_sockets == 2500
scale minutes >= 20
scale collector_cores <= 1
scale clickhouse_cores <= 2
scale collector_memory_last_first <= 1.1
END
}

read_load() {
  load --read-load "$@"
  judge "$F" <<'END'
read point_clients == 128
read scan_clients == 32
read fed_sightings_per_s >= 300000
read fed_events_per_s >= 20000
END
  passed 1
}

small() {
  load --memory 3GB --relays seeds:20 --rows 1,3,4,7
  { [ "$(jq -r .setup.memory "$F")" = 3GB ] && jq -e '.setup.relays | . == 20 or . == "20" or . == "seeds:20" or (type == "array" and length == 20)' "$F" > /dev/null; } \
    || acc_fail "$F: the setup is not 3GB with 20 relays"
  bw=$(jq -r '.setup.bandwidth_bytes_s // empty' "$F")
  check "${bw:-none}" ">" 0 "setup.bandwidth_bytes_s, against which the history of row 3 is judged"
  row0 step 1 10
  row0 during 3 4 7
  judge "$F" <<END
1 collector_cores <= 1 step 1
1 clickhouse_cores <= 2 step 1
1 live_p95_s <= 5 step 10
1 chain_epoch_max <= 0.5 step 10
1 parts_max <= 100 step 10
1 read_pauses == 0 step 10
3 live_p95_s <= 5
3 credit_spread <= 0.25
3 collector_memory_last_first <= 1.1
3 history_mb_s >= $(awk -v b="$bw" 'BEGIN { print 0.9 * b / 1e6 }')
3 history_mb_s <= $(awk -v b="$bw" 'BEGIN { print 1.05 * b / 1e6 }')
3 parts_max < 600
3 inserts_delayed == 0
3 inserts_rejected == 0
4 sessions_not_ended_at_stop == 0
4 resume_s < 30
4 epochs_lost == 0
7 volume_bytes == 8589934592
7 history_guard_reached == 1
7 collection_guard_reached == 1
7 credit_zero_ticks <= 2
7 live_held_at_guard == 0
7 inserts_rejected == 0
7 prune_freed_bytes > 0
7 resume_s < 60
7 gaps_not_req == 0
small collector_memory_last_previous <= 1.1
END
}

public() {
  load --public-load
  anon=$(measure "$F" public anon_addresses) || exit 1
  # over_budget_other_status counts each answer but 422, 429 and 503, so also a 200.
  judge "$F" <<END
public anon_addresses >= 1000
public addresses_at_limit == $anon
public addresses_one_48 >= 10000
public writer_live_x >= 10
public token_requests_per_s >= 1
public operator_event_requests > 0
public operator_sql_requests > 0
public over_budget_requests > 0
public live_p95_s <= 5
public read_pauses == 0
public over_budget_other_status == 0
public over_budget_slower == 0
public operator_point_p99_ms <= 200
public operator_503_busy == 0
END
}

# read_paths ROW ID [KEY VALUE]: each path of docs/spec/api.md#read-paths at most twice its p99 on the test corpus.
read_paths() {
  row=$1; id=$2; shift 2
  printf '%s read_ms <= %s path %s'"${1:+ $*}"'\n' "$row" 20.6 "$id" "$row" 72 address "$row" 14 by_author "$row" 35.2 tags \
    "$row" 6 by_time "$row" 27 relay_sightings | judge "$F"
}
whole() { [ "$(jq .partial "$F")" = false ] || acc_fail "$F is partial: $(jq -c .partial_reasons "$F")"; }

density() {
  F=$(harness density gates/density/run --max-hours 11) || exit 1
  whole
  free=$(measure "$F" density free_bytes) || exit 1
  judge "$F" <<END
density sightings_month >= 10000000000
density optimize_final_s >= 0
density chain_epoch_max < 0.5
density compaction_need_bytes <= $free
density import_unequal == 0
density scan_rows >= 1 view bb.event
density scan_rows >= 1 view bb.sighting
density scan_peak_bytes <= 4000000000 view bb.event
density scan_peak_bytes <= 4000000000 view bb.sighting
density day_pass_s >= 0
END
  for n in 1 10 30 100; do read_paths density id_index parts "$n"; done
  measure "$F" density import_orders | jq -e 'contains(["oldest-first"]) and contains(["newest-first"])' > /dev/null \
    || acc_fail "the month was not imported in both orders, oldest first and newest first"
  echo "$ACC_NAME: the day pass took $(measure "$F" density day_pass_s) s, the rebuild of the month $(measure "$F" density rebuild_s) s (reported)"
}

multimonth() {
  F=$(harness multimonth gates/multimonth/run) || exit 1
  whole
  largest=$(measure "$F" multimonth largest_partition_bytes) || exit 1
  judge "$F" <<END
multimonth months >= 6
multimonth backlog_cleared_s <= 172800
multimonth peak_disk_need_bytes <= $(awk -v l="$largest" 'BEGIN { printf "%.0f", 1.4 * l }')
multimonth chain_epoch_max < 0.5
multimonth rewrites_over_replaced == 0
END
  read_paths multimonth event_by_id
}

[ $# -gt 0 ] || set -- rows scale read
for part in "$@"; do
  case $part in
    rows|disks|scale|small|public|density|multimonth) "$part" ;;
    read) read_load ;;
    serve) read_load --through-serve ;;
    *) acc_fail "no part '$part' (see the head of this file)" ;;
  esac
  echo "$ACC_NAME: $part passes ($F)"
done
