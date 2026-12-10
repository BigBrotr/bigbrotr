#!/bin/sh
# v0.6 exit, row 6 of docs/EXIT.md#v0.6: the read load through `serve` (docs/spec/code.md#load-test, row "Read load"):
# v0.3 row 17 with the point reads through `serve`. The harness feeds the store write chain directly at 300,000
# sightings/s and 20,000 events/s; 128 clients of the point reads (the reads of `event` and `relay show`) through the
# HTTP API of serve; 32 clients of heavy SQL scans as `reader`. The load harness is the client, with no product code.
# Pass values (start values):
# - the writer keeps its rate: chain p50 under the 2 s epoch;
# - point reads through serve: p99 at most 200 ms; relays of an event: p99 at most 500 ms;
# - the heavy scans do not lower the writer rate: with the 32 scans running, the writer still writes the fed
#   300,000 sightings/s and 20,000 events/s.
# The report lines the script reads, in the form of the load test report of docs/spec/code.md#load-test (columns apart
# by two or more spaces: test, check, pass value, measured, mark; a time measured in ms or s):
#   read  point reader clients through serve            read  heavy scan clients
#   read  feed sightings/s                              read  feed events/s          (the setup)
#   read  128 point readers: writer chain p50
#   read  serve point reads p99                         read  serve relays of an event p99
#   read  writer sightings/s with heavy scans           read  writer events/s with heavy scans
# The script compares each measured value with the pass value itself; the mark of the harness is not read.
# The load takes under two hours (estimate): tools/longrun job `loadtest` runs `tests/load/run` and keeps its report.
# LOADTEST_LOG names that report; without it this script runs the harness now.
set -eu
TEST="read"
fail() { echo "v0.6-readload: $*" >&2; exit 1; }
if [ ! -x tests/load/run ]; then
  fail "tests/load/run does not exist yet (load test harness, lane measure): not built, so not passed"
fi
log=${LOADTEST_LOG:-}
if [ -z "$log" ]; then
  log=$(mktemp); trap 'rm -f "$log"' EXIT
  tests/load/run > "$log" 2>&1 || { tail -n 20 "$log"; exit 1; }
fi
# measured LABEL: the measured column of the line "read  LABEL  ...", in ms for a time, else the bare number.
measured() {
  awk -v t="$TEST" -v l="$1" '
    { sub(/^ +/, ""); n = split($0, f, /  +/) }
    n >= 4 && f[1] == t && f[2] == l {
      m = f[n]; if (m == "✓" || m == "✗") m = f[n - 1]
      gsub(/,/, "", m); split(m, p, " "); v = p[1] + 0
      if (p[2] == "s") v *= 1000
      print v; found = 1; exit }
    END { exit !found }' "$log"
}
# need LABEL OP LIMIT: the measured value of LABEL against LIMIT (ms for a time).
need() {
  v=$(measured "$1") || fail "the report has no line '$TEST  $1': not measured, so not passed"
  awk -v v="$v" -v op="$2" -v x="$3" 'BEGIN { exit !((op == "<=" && v <= x) || (op == "<" && v < x) || (op == ">=" && v >= x)) }' \
    || fail "$1: measured $v, pass value $2 $3"
  echo "v0.6-readload: $1: $v ($2 $3)"
}
need "point reader clients through serve" ">=" 128
need "heavy scan clients" ">=" 32
need "feed sightings/s" ">=" 300000
need "feed events/s" ">=" 20000
need "128 point readers: writer chain p50" "<" 2000
need "serve point reads p99" "<=" 200
need "serve relays of an event p99" "<=" 500
need "writer sightings/s with heavy scans" ">=" 300000
need "writer events/s with heavy scans" ">=" 20000
