#!/bin/sh
# v1.0 exit, row 8 of docs/EXIT.md#v1.0: the owner's run on the target disks, 2 mirrored SATA SSDs (R-25;
# docs/spec/flow.md#load-test). The run happens on a host of the owner, never on this VM; the owner copies its results
# into the folder /data/staging/disks, and this script judges them:
#   */report.json   the load test report of `tests/load/run --rows 1-4` (loadtest/1, flags "--rows 1-4") and the
#                   crash drill report of `tests/load/crash-drill --cycles 20` (crash-drill/1), from the folders
#                   <git common directory>/loadtest/ and crash-drill/ of that host (docs/spec/code.md#load-report)
#   stall.json      the fio JSON of the disk stall test (tests/acceptance/v1.0-disks-stall.sh probe), with the
#                   field `commit` that the probe adds
#   cold.tsv        event by id cold (tests/acceptance/v1.0-disks-cold.sh probe): a first line "#commit <sha>", then
#                   "<id> <ms> <http status>" per id
#   optimize.txt    the time of one OPTIMIZE FINAL of a full partition: a first line "#commit <sha>" (the build that
#                   ran it), then free text
#   restore.txt     the time of the restore of the backup of the row 9 record: a first line "#commit <sha>", a second
#                   line "#backup <id>", then free text; <id> is the backup of the row 9 drill, which v1.0-restore.sh
#                   writes to /data/staging/run7d/restore-backup.id
# Every result counts only for the code under test (docs/EXIT.md#early-proofs), by the rule of `report` in lib.sh: its
# commit (`commit` of each report and of stall.json, the "#commit" line of cold.tsv, optimize.txt and restore.txt) is an ancestor of the commit under
# test and no build path (ACC_BUILD_PATHS) changed between them. Of several reports of one kind, the newest that counts
# is judged.
# Pass values (row 8; rows 1 to 4 of the load test table docs/EXIT.md#load-test):
# - load test rows 1 to 4 pass, each value from the measures of the report:
#   row 1: at step 1 collector_cores <= 1, clickhouse_cores <= 2; at step 10 live_p95_s <= 5, chain_epoch_max <= 0.5,
#          parts_max <= 100, read_pauses 0;
#   row 2: events_per_s >= 3,858, sightings_per_s >= 135,000, memory_errors 0, gives_way names a stage;
#   row 3: live_p95_s <= 5, credit_spread <= 0.25, collector_memory_last_first <= 1.1, history_mb_s 18 to 21,
#          parts_max < 600, inserts_delayed 0, inserts_rejected 0;
#   row 4: sessions_not_ended_at_stop 0, resume_s < 30, epochs_lost 0;
#   memory passes on the cgroup: every value of `oom_kill` of the report is 0 (docs/EXIT.md#load-test);
# - event by id p95 cold at most 200 ms over at least 1,000 ids: the script computes the p95 (nearest rank) of cold.tsv
#   itself, and every id was answered 200;
# - the crash drill passes: 20 cycles, each with lost unsynced bytes above 0, every acknowledged epoch present, 0
#   locator gaps, 0 by_arrival gaps, 0 statistics differences, 0 invariant violations (a number, or as in doctor/1 an
#   object of counts whose sum is 0) (docs/spec/code.md#crash-drill); each cycle acknowledged at least one epoch, so
#   "every acknowledged epoch present" is not empty; `statistics_tables` names `author_kind` and `current` (the v0.4
#   clause of code.md#crash-drill: they equal their rebuild after the repair);
# - reported, into the release notes (docs/spec/deploy.md#exit-tests): the stall (the longest 4 KiB fsync while the
#   buffered write ran), the merge time and the restore time.
# The script prints the commit of each report (docs/EXIT.md#early-proofs; v1.0-freeze.sh reads it).
# Tools: jq, sort, awk, git.
set -eu
ACC_NAME=v1.0-disks
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need jq sort awk git
dir=/data/staging/disks
[ -d "$dir" ] || acc_fail "no folder $dir: the owner's run on the target disks has not been copied here"
s=$(sha) || exit 1
# same_code COMMIT: the result of COMMIT counts for the commit under test (an ancestor, no build path changed since).
same_code() {
  echo "$1" | grep -qxE '[0-9a-f]{40}' || return 1
  git merge-base --is-ancestor "$1" "$s" 2> /dev/null || return 1
  # shellcheck disable=SC2086 # the paths are words
  [ -z "$(git diff --name-only "$1" "$s" -- $ACC_BUILD_PATHS)" ]
}
# newest FORMAT FLAGS: the newest */report.json in $dir of that format and flags whose commit counts.
newest() {
  seen=""
  for f in $(printf '%s\n' "$dir"/*/report.json | sort -r); do
    [ -f "$f" ] || continue
    [ "$(jq -r '"\(.format) \(.flags)"' "$f" 2> /dev/null)" = "$1 $2" ] || continue
    c=$(jq -r '.commit // ""' "$f")
    if same_code "$c"; then echo "$f"; return 0; fi
    seen="$seen $f ($c)"
  done
  if [ -n "$seen" ]; then
    acc_fail "no $1 report of '$2' in $dir has the code of $s (an ancestor with no build path changed):$seen"
  fi
  acc_fail "no $1 report of '$2' (*/report.json) in $dir"
}
lt=$(newest loadtest/1 "--rows 1-4")
cd=$(newest crash-drill/1 "--cycles 20")
echo "$ACC_NAME: load test report $lt, commit $(jq -r .commit "$lt"); crash drill report $cd, commit $(jq -r .commit "$cd")"

m() { measure "$lt" "$@"; }
check "$(m 1 collector_cores step 1)" "<=" 1 "row 1 at 1 x: collector cores"
check "$(m 1 clickhouse_cores step 1)" "<=" 2 "row 1 at 1 x: ClickHouse cores"
check "$(m 1 live_p95_s step 10)" "<=" 5 "row 1 at 10 x: live p95 s"
check "$(m 1 chain_epoch_max step 10)" "<=" 0.5 "row 1 at 10 x: chain over the epoch"
check "$(m 1 parts_max step 10)" "<=" 100 "row 1 at 10 x: parts"
check "$(m 1 read_pauses step 10)" == 0 "row 1 at 10 x: read pauses"
check "$(m 2 events_per_s)" ">=" 3858 "row 2: events/s"
check "$(m 2 sightings_per_s)" ">=" 135000 "row 2: sightings/s"
check "$(m 2 memory_errors)" == 0 "row 2: memory errors"
g=$(m 2 gives_way); { [ -n "$g" ] && [ "$g" != null ]; } || acc_fail "row 2: no stage that gives way is named"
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
check "$(jq -r '[.oom_kill[]] | add' "$lt")" == 0 "memory of rows 1 to 4: oom_kill of the cgroups (docs/EXIT.md#load-test)"

test -s "$dir/cold.tsv" || acc_fail "no $dir/cold.tsv: run tests/acceptance/v1.0-disks-cold.sh probe on the target-disk host"
c=$(sed -n '1s/^#commit \([0-9a-f]*\)$/\1/p' "$dir/cold.tsv")
same_code "$c" || acc_fail "$dir/cold.tsv is of commit '${c:-none}', which has not the code of $s: run the cold probe again"
echo "$ACC_NAME: cold.tsv, commit $c"
n=$(awk 'NF >= 3 && $1 !~ /^#/' "$dir/cold.tsv" | wc -l | tr -d ' ')
check "$n" ">=" 1000 "cold ids timed"
check "$(awk 'NF >= 3 && $1 !~ /^#/ && $3 != 200' "$dir/cold.tsv" | wc -l | tr -d ' ')" == 0 "cold ids not answered with 200"
p95=$(awk 'NF >= 3 && $1 !~ /^#/ { print $2 }' "$dir/cold.tsv" | sort -g | awk -v n="$n" '{ v[NR] = $1 } END { k = int(0.95 * n); if (k < 0.95 * n) k++; print v[k] }')
echo "$ACC_NAME: event by id cold: $n ids, p95 $p95 ms"
check "$p95" "<=" 200 "event by id p95 cold, ms"

[ "$(jq '.cycles | length' "$cd")" = 20 ] || acc_fail "the crash drill report holds $(jq '.cycles | length' "$cd") cycles, not 20"
for k in 'lost_unsynced_bytes <= 0' 'present_epochs != .acked_epochs' 'locator_gaps != 0' 'by_arrival_gaps != 0' \
         'statistics_differences != 0' 'invariants | if type == "object" then ([.[]] | add // 0) else . end != 0'; do
  check "$(jq "[.cycles[] | select(.$k)] | length" "$cd")" == 0 "crash drill cycles with $k"
done
check "$(jq '[.cycles[] | select((.acked_epochs | if type == "array" then length else . end) as $n
  | ($n | type) != "number" or $n <= 0)] | length' "$cd")" == 0 "crash drill cycles that acknowledged no epoch"
for t in author_kind current; do
  jq -e --arg t "$t" '.statistics_tables | type == "array" and index($t) != null' "$cd" > /dev/null \
    || acc_fail "the crash drill report's statistics_tables does not name $t (docs/spec/code.md#crash-drill, v0.4)"
done

echo "$ACC_NAME: reported, into the release notes:"
test -s "$dir/stall.json" || acc_fail "no $dir/stall.json: run tests/acceptance/v1.0-disks-stall.sh probe on the target-disk host"
c=$(jq -r '.commit // ""' "$dir/stall.json" 2> /dev/null || true)
same_code "$c" || acc_fail "$dir/stall.json is of commit '${c:-none}', which has not the code of $s: run the stall probe again"
jq -e -r '[.jobs[] | select(.jobname == "fsync4k") | .sync.lat_ns.max] | if length == 1 then
  "  stall: the longest 4 KiB fsync while the buffered write ran: \(.[0] / 1e9) s" else error("no job fsync4k") end' "$dir/stall.json" \
  || acc_fail "$dir/stall.json is not the fio JSON of the job fsync4k"
for f in optimize restore; do
  test -s "$dir/$f.txt" || acc_fail "no $dir/$f.txt: the $f time is not measured"
  c=$(sed -n '1s/^#commit \([0-9a-f]*\)$/\1/p' "$dir/$f.txt")
  same_code "$c" || acc_fail "$dir/$f.txt is of commit '${c:-none}', which has not the code of $s: measure the $f time again"
done
b=$(sed -n '2s/^#backup \([^[:space:]]*\)$/\1/p' "$dir/restore.txt")
want=$(cat /data/staging/run7d/restore-backup.id 2> /dev/null || true)
[ -n "$want" ] || acc_fail "no /data/staging/run7d/restore-backup.id: the restore drill of row 9 (v1.0-restore.sh) has not run"
[ "$b" = "$want" ] || acc_fail "$dir/restore.txt restores the backup '${b:-none}', not $want of the row 9 drill"
for f in optimize restore; do grep -v '^#' "$dir/$f.txt" | sed "s/^/  $f: /"; done
echo "$ACC_NAME: rows 1 to 4, event by id cold and the crash drill pass on the target disks"
