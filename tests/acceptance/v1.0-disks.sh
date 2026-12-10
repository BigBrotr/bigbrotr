#!/bin/sh
# v1.0 exit, row 8 of docs/EXIT.md#v1.0: the owner's run on the target disks, 2 mirrored SATA SSDs (R-25;
# docs/spec/flow.md#load-test, "Disk class run"; issue "Owner: the run on the target disks"). The run happens on a host
# of the owner, never on this VM; the owner copies its results into one folder here, and this script reads it:
#   sh tests/acceptance/v1.0-disks.sh [DIR]      DIR, else $DISKS, else /work/staging/disks
# The folder holds:
#   */report.md   the load test report of rows 1 to 4 (target/loadtest/<time>/ of
#                 `cargo run --release -p bigbrotr-replay -- loadtest ... --steps 1,10,50,100 --rows 1-4`)
#   stall.json    the fio JSON of the disk stall test (tests/acceptance/v1.0-disks-stall.sh probe)
#   cold.tsv      event by id, truly cold: "<id> <ms> <http status>" per id (tests/acceptance/v1.0-disks-cold.sh probe)
#   crash.log     the output of `tests/load/crash-drill --cycles 20` on the target disks
#   optimize.txt  the time of one OPTIMIZE FINAL of a full partition; restore.txt: the time of the restore of the
#                 backup of the row 9 record
#   COMMIT        the commit of the build of the run (docs/EXIT.md#early-proofs)
# Pass values (row 8; rows 1 to 4 of the load test table docs/EXIT.md#load-test, start values there):
# - load test rows 1 to 4 pass; the script takes the measured value of each report line (the last number on the line,
#   with its unit), not the harness's verdict mark:
#   row 1: at 1 x live collector <= 1 core, ClickHouse <= 2 cores; at 10 x live live p95 <= 5 s, chain <= 50% of the
#          epoch, parts <= 100, 0 read pauses;
#   row 2: >= 3,858 events/s and >= 135,000 sightings/s; 0 memory errors; the stage that gives way named;
#   row 3: live p95 <= 5 s; credit settles within 5 min inside 25%; collector memory last 10 min <= 1.1 x the first;
#          history 18 to 21 MB/s; parts < 600; 0 delayed and 0 rejected inserts;
#   row 4: every live session ends where reading stopped (0 that do not); resume under 30 s; 0 confirmed epochs lost;
# - event by id p95 cold at most 200 ms: the script computes the p95 (nearest rank) of cold.tsv itself; every id
#   answered 200, and at least 1,000 ids (the probe);
# - the crash drill passes: the summary line "20 of 20 cycles · <n> acknowledged epochs · 0 lost · 0 locator gaps ·
#   ... 0 invariant violations" and 20 cycle lines, none with 0 bytes lost unsynced (docs/spec/code.md#crash-drill);
# - reported, into the release notes (docs/spec/deploy.md#exit-tests): the stall (the longest 4 KiB fsync while the
#   buffered write runs), the merge time and the restore time.
set -eu
name=v1.0-disks
fail() { echo "$name: $*" >&2; exit 1; }
# measure FILE ERE: for each line that matches ERE (in lower case), "<number> <unit>" of the last number on the line
measure() {
  awk -v re="$2" 'tolower($0) ~ re { n = split($0, w, /[ \t]+/); v = ""
    for (i = 1; i <= n; i++) { t = w[i]; gsub(/,/, "", t)
      if (t ~ /^[0-9]+(\.[0-9]+)?%?$/) { u = "-"; if (t ~ /%$/) { sub(/%$/, "", t); u = "%" }
        else if (i < n && w[i + 1] ~ /^(ms|s|min|h|%|B|kB|MB|GB|TB|GiB|MB\/s|cores?)$/) u = w[i + 1]
        v = t " " u } }
    if (v != "") print v }' "$1"
}
# check NAME ERE OP LIMIT UNIT: every line that matches ERE measures OP (le, lt, ge, eq) LIMIT in UNIT; at least one line
check() {
  vals=$(measure "$report" "$2")
  [ -n "$vals" ] || fail "the report has no line for $1"
  echo "$name: $1: $(echo "$vals" | tr '\n' ' ')(pass: $3 $4 $5)"
  echo "$vals" | while read -r v u; do
    echo "$v $u" | awk -v op="$3" -v lim="$4" -v lu="$5" '{ v = $1; u = $2; if (u ~ /^cores?$/) u = "cores"; if (lu ~ /^cores?$/) lu = "cores"
      f["ms"] = 0.001; f["s"] = 1; f["min"] = 60; f["h"] = 3600; f["B"] = 1; f["kB"] = 1e3; f["MB"] = 1e6; f["GB"] = 1e9; f["TB"] = 1e12; f["GiB"] = 1073741824
      if (u != lu) { if (!(u in f) || !(lu in f)) exit 1; v = v * f[u] / f[lu] }
      exit !((op == "le" && v <= lim) || (op == "lt" && v < lim) || (op == "ge" && v >= lim) || (op == "eq" && v == lim)) }' || exit 1
  done || fail "$1: a measured value is not $3 $4 $5"
}

dir=${1:-${DISKS:-/work/staging/disks}}
[ -d "$dir" ] || fail "no folder $dir: the owner's run on the target disks has not been copied here (issue of row 8)"
test -s "$dir/COMMIT" || fail "no $dir/COMMIT: the run does not name the commit of its build"
echo "$name: run of commit $(cat "$dir/COMMIT") in $dir"
report=$(find "$dir" -name report.md | sort | tail -n 1)
[ -n "$report" ] || fail "no load test report (*/report.md) in $dir"

check "row 1 1 x live: collector cores" '^row 1 .*(^|[^0-9])1 ?(×|x) .*collector.*core' le 1 cores
check "row 1 1 x live: ClickHouse cores" '^row 1 .*(^|[^0-9])1 ?(×|x) .*clickhouse.*core' le 2 cores
check "row 1 10 x live: live p95" '^row 1 .*10 ?(×|x) .*live p95' le 5 s
check "row 1 10 x live: chain share of the epoch" '^row 1 .*10 ?(×|x) .*chain' le 50 %
check "row 1 10 x live: parts" '^row 1 .*10 ?(×|x) .*parts' le 100 -
check "row 1 10 x live: read pauses" '^row 1 .*10 ?(×|x) .*pauses' eq 0 -
check "row 2 events/s" '^row 2 .*events/s' ge 3858 -
check "row 2 sightings/s" '^row 2 .*sightings/s' ge 135000 -
check "row 2 memory errors" '^row 2 .*memory errors' eq 0 -
grep -Eiq '^row 2 .*(gives way|saturated stage)' "$report" || fail "row 2 does not name the stage that gives way"
check "row 3 live p95" '^row 3 .*live p95' le 5 s
check "row 3 credit settles" '^row 3 .*credit settles' le 5 min
check "row 3 credit band" '^row 3 .*credit band' le 25 %
check "row 3 collector memory last 10 min / first" '^row 3 .*collector memory' le 1.1 -
check "row 3 history at least" '^row 3 .*history' ge 18 MB/s
check "row 3 history at most" '^row 3 .*history' le 21 MB/s
check "row 3 parts" '^row 3 .*parts' lt 600 -
check "row 3 delayed inserts" '^row 3 .*delayed' eq 0 -
check "row 3 rejected inserts" '^row 3 .*rejected' eq 0 -
check "row 4 live sessions not ended where reading stopped" '^row 4 .*not ended where reading stopped' eq 0 -
check "row 4 resume" '^row 4 .*resume' lt 30 s
check "row 4 confirmed epochs lost" '^row 4 .*epochs lost' eq 0 -

test -s "$dir/cold.tsv" || fail "no $dir/cold.tsv: run tests/acceptance/v1.0-disks-cold.sh probe on the target-disk host"
awk 'NF >= 3 { n++; if ($3 != 200) bad++; ms[n] = $2 } END {
  if (n < 1000) { print "v1.0-disks: " n " cold ids, under 1,000"; exit 1 }
  if (bad) { print "v1.0-disks: " bad " ids not answered with 200"; exit 1 }
  for (i = 1; i <= n; i++) for (j = i + 1; j <= n; j++) if (ms[j] < ms[i]) { t = ms[i]; ms[i] = ms[j]; ms[j] = t }
  k = int(0.95 * n); if (k < 0.95 * n) k++
  printf "v1.0-disks: event by id cold: %d ids, p95 %.1f ms (pass: at most 200 ms)\n", n, ms[k]
  exit !(ms[k] <= 200) }' "$dir/cold.tsv" >&2 || fail "event by id p95 cold over 200 ms, or the sample is not valid"

test -s "$dir/crash.log" || fail "no $dir/crash.log: the crash drill of 20 cycles did not run on the target disks"
grep -Eq '20 of 20 cycles · [0-9,]+ acknowledged epochs · 0 lost · 0 locator gaps · (.* · )?0 invariant violations' "$dir/crash.log" \
  || fail "the crash drill summary is not 20 of 20 cycles with 0 lost, 0 locator gaps, 0 invariant violations"
cycles=$(grep -Ec '^[0-9]+ +' "$dir/crash.log")
zero=$(grep -E '^[0-9]+ +' "$dir/crash.log" | grep -Ec ' 0(\.0+)? ?(B|kB|KB|MB) ' || true)
{ [ "$cycles" -eq 20 ] && [ "$zero" -eq 0 ]; } || fail "$cycles crash drill cycle lines, $zero with 0 bytes lost unsynced (want 20 and 0)"

echo "$name: reported, into the release notes:"
test -s "$dir/stall.json" || fail "no $dir/stall.json: run tests/acceptance/v1.0-disks-stall.sh probe on the target-disk host"
jq -r '[.jobs[] | select(.jobname == "fsync4k") | .sync.lat_ns.max] | max
  | "  stall: the longest 4 KiB fsync while the buffered write ran: \(. / 1e9) s"' "$dir/stall.json" \
  || fail "stall.json is not the fio JSON of the job fsync4k"
for f in optimize restore; do
  test -s "$dir/$f.txt" || fail "no $dir/$f.txt: the $f time is not measured"
  sed "s/^/  $f: /" "$dir/$f.txt"
done
echo "$name: rows 1 to 4, event by id cold and the crash drill pass on the target disks"
