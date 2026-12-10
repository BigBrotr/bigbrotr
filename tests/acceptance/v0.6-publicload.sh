#!/bin/sh
# v0.6 exit, row 5 of docs/EXIT.md#v0.6: the public load (docs/spec/code.md#load-test, row "Public load"). serve in
# `public` mode; anonymous reads from 1,000 client addresses at the per-address limits plus 10,000 addresses of one
# IPv6 /48; the writer at 10 x live; during the load one token request per second, and `bigbrotr event` and
# `bigbrotr sql` from the operator. The load harness is the client: it counts the answers it gets, with no product code.
# Pass values (start values):
# - live p95 at most 5 s;
# - 0 read pauses;
# - every over-budget anonymous request refused with 422, 429 or 503: 0 answered with another code;
# - no over-budget anonymous request slower than its budget: 0;
# - the operator's requests keep the point-read p99 of v0.3 row 17: at most 200 ms;
# - the operator's requests get no `503 busy`: 0.
# The report lines the script reads, in the form of the load test report of docs/spec/code.md#load-test (columns apart
# by two or more spaces: test, check, pass value, measured, mark; a time measured in ms or s):
#   public  anonymous client addresses                  public  addresses of one IPv6 /48
#   public  writer rate x live                          public  token requests per second
#   public  operator event requests                     public  operator sql requests
#   public  over-budget anonymous requests              (the setup; the last one above 0, so the next two judge
#                                                        something)
#   public  live p95                                    public  read pauses
#   public  over-budget answered other than 422, 429, 503
#   public  over-budget slower than the budget
#   public  operator point reads p99                    public  operator 503 busy
# The script compares each measured value with the pass value itself; the mark of the harness is not read.
# The load takes under two hours (estimate): tools/longrun job `loadtest` runs `tests/load/run` and keeps its report.
# LOADTEST_LOG names that report; without it this script runs the harness now.
set -eu
TEST="public"
fail() { echo "v0.6-publicload: $*" >&2; exit 1; }
if [ ! -x tests/load/run ]; then
  fail "tests/load/run does not exist yet (load test harness, lane measure): not built, so not passed"
fi
log=${LOADTEST_LOG:-}
if [ -z "$log" ]; then
  log=$(mktemp); trap 'rm -f "$log"' EXIT
  tests/load/run > "$log" 2>&1 || { tail -n 20 "$log"; exit 1; }
fi
# measured LABEL: the measured column of the line "public  LABEL  ...", in ms for a time, else the bare number.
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
  awk -v v="$v" -v op="$2" -v x="$3" 'BEGIN { exit !((op == "<=" && v <= x) || (op == ">=" && v >= x) || (op == "==" && v == x) || (op == ">" && v > x)) }' \
    || fail "$1: measured $v, pass value $2 $3"
  echo "v0.6-publicload: $1: $v ($2 $3)"
}
need "anonymous client addresses" ">=" 1000
need "addresses of one IPv6 /48" ">=" 10000
need "writer rate x live" ">=" 10
need "token requests per second" ">=" 1
need "operator event requests" ">" 0
need "operator sql requests" ">" 0
need "over-budget anonymous requests" ">" 0
need "live p95" "<=" 5000
need "read pauses" "==" 0
need "over-budget answered other than 422, 429, 503" "==" 0
need "over-budget slower than the budget" "==" 0
need "operator point reads p99" "<=" 200
need "operator 503 busy" "==" 0
