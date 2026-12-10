#!/bin/sh
# v1.0 exit, row 5 of docs/EXIT.md#v1.0: the whole scale test (docs/spec/code.md#load-test, row "Scale";
# docs/spec/flow.md#load-test): 5,000 registered relays and 2,500 live sockets on the replay server, 1 x live, the computed
# `connections`. tools/longrun job `scale` (`tests/load/run --scale`, timeout 12 h) runs it and leaves the report
# target/loadtest/<time>/report.md. SCALE_REPORT names that report; without it this script runs the harness now.
# Pass values (row 5; the load test table docs/EXIT.md#load-test for rows 0 and 1):
# - load test row 0: every completeness line of the report measures 0 (0 missing, 0 extra);
# - load test row 1: at 1 x live the collector at most 1 core and ClickHouse at most 2 cores; at 10 x live live p95 <= 5 s,
#   chain <= 50% of the epoch, parts <= 100, 0 read pauses;
# - collector memory, last 10 minutes at most 1.1 x the first 10 minutes;
# - oom_kill 0.
# The script does not take the harness's verdict marks: it takes the measured value of each report line (the last
# number on the line, with its unit) and compares it with the pass value above. Report lines, as code.md#load-test shows
# them: "row <n>  <check>  <pass value>  <measured>  <mark>", "scale  <check>  <pass value>  <measured>  <mark>" and one
# line "oom_kill <n> · ...". Long proofs may count early (docs/EXIT.md#early-proofs): the script prints the commit of
# the build that the report names.
set -eu
name=v1.0-scale
fail() { echo "$name: $*" >&2; exit 1; }
# measure FILE ERE: for each line that matches ERE (in lower case), "<number> <unit>" of the last number on the line
measure() {
  awk -v re="$2" 'tolower($0) ~ re { n = split($0, w, /[ \t]+/); v = ""
    for (i = 1; i <= n; i++) { t = w[i]; gsub(/,/, "", t)
      if (t ~ /^[0-9]+(\.[0-9]+)?%?$/) { u = "-"; if (t ~ /%$/) { sub(/%$/, "", t); u = "%" }
        else if (i < n && w[i + 1] ~ /^(ms|s|min|h|%|B|kB|MB|GB|TB|GiB|cores?)$/) u = w[i + 1]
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

report=${SCALE_REPORT:-}
if [ -z "$report" ]; then
  if [ ! -x tests/load/run ]; then
    echo "$name: tests/load/run does not exist yet (load test harness with --scale, lane measure): not built, so not passed" >&2
    exit 1
  fi
  log=$(mktemp); trap 'rm -f "$log"' EXIT
  tests/load/run --scale > "$log" 2>&1 || { tail -n 20 "$log"; exit 1; }
  report=$(find target/loadtest -name report.md 2> /dev/null | sort | tail -n 1)  # <time> folders sort by time
fi
[ -s "$report" ] || fail "no report $report: the scale job did not write one"
echo "$name: report $report; build $(grep -o -m 1 'dev-[0-9a-f]\{7,40\}' "$report" || echo 'not named in the report')"

{ grep -q '5,000 relays' "$report" && grep -q '2,500 live' "$report"; } \
  || fail "the report is not of the scale test: its header does not name 5,000 relays and 2,500 live sockets"
check "row 0 copies missing" '^row 0 .*missing' eq 0 -
check "row 0 extra sightings" '^row 0 .*extra' eq 0 -
check "row 1 1 x live: collector cores" '^row 1 .*(^|[^0-9])1 ?(×|x) .*collector.*core' le 1 cores
check "row 1 1 x live: ClickHouse cores" '^row 1 .*(^|[^0-9])1 ?(×|x) .*clickhouse.*core' le 2 cores
check "row 1 10 x live: live p95" '^row 1 .*10 ?(×|x) .*live p95' le 5 s
check "row 1 10 x live: chain share of the epoch" '^row 1 .*10 ?(×|x) .*chain' le 50 %
check "row 1 10 x live: parts" '^row 1 .*10 ?(×|x) .*parts' le 100 -
check "row 1 10 x live: read pauses" '^row 1 .*10 ?(×|x) .*pauses' eq 0 -
check "collector memory, last 10 min / first 10 min" '^scale .*collector memory' le 1.1 -
n=$(sed -n 's/^.*oom_kill \([0-9][0-9]*\).*$/\1/p' "$report" | sort -n | tail -n 1)
echo "$name: oom_kill: ${n:-none}"
[ "${n:-x}" = 0 ] || fail "oom_kill is ${n:-not in the report}, not 0"
echo "$name: rows 0 and 1, collector memory and oom_kill pass"
