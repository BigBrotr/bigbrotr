#!/bin/sh
# v0.3 exit, row 17 of docs/EXIT.md#v0.3: read load (docs/spec/code.md#load-test). The harness feeds the store write
# chain directly at 300,000 sightings/s and 20,000 events/s (no sockets, no admission), with 128 clients of the bb.*
# lookup views and 32 clients of heavy SQL scans, all as `reader`. Pass (start values):
# - the writer keeps its rate: chain p50 under the 2 s epoch;
# - point reads p99 at most 200 ms; relays of an event at most 500 ms;
# - the heavy scans do not lower the writer rate: with the 32 scans running, the writer still writes the fed rate,
#   at least 300,000 sightings/s and 20,000 events/s.
# The report lines start with `read` (code.md#load-test: "read 128 point readers: writer chain p50 < 2 s 1.15 s ✓");
# only that line has a fixed form, so the other patterns are this script's reading. READLOAD_LOG names the output of
# the run (tools/longrun job `loadtest`), else this script runs `tests/load/run --read-load` now (the flag is not in
# the specification either).
set -eu
fail() { echo "v0.3-readload: $*" >&2; exit 1; }
[ -x tests/load/run ] || fail "tests/load/run does not exist yet (load test harness, lane measure): not built, so not passed"
log=${READLOAD_LOG:-}
if [ -z "$log" ]; then
  log=$(mktemp); trap 'rm -f "$log"' EXIT
  tests/load/run --read-load > "$log" 2>&1 || { tail -n 20 "$log"; exit 1; }
fi
grep -E '^read ' "$log" || fail "the report has no read load lines"
# value PATTERN: the measured number of the read line that matches PATTERN (the last number of the line).
value() { grep -E '^read ' "$log" | grep -iE "$1" | head -n 1 | grep -oE '[0-9][0-9,]*(\.[0-9]+)?' | tail -n 1 | tr -d ,; }
le() { awk -v v="$1" -v w="$2" 'BEGIN { exit !(v != "" && v + 0 <= w + 0) }'; }
lt() { awk -v v="$1" -v w="$2" 'BEGIN { exit !(v != "" && v + 0 < w + 0) }'; }
grep -E '^read ' "$log" | grep -E '128 point readers' | grep -q 'writer chain p50' || fail "no writer chain p50 under 128 point readers"
p50=$(value '128 point readers.*writer chain p50')
lt "$p50" 2 || fail "writer chain p50 ${p50:-no value} s under 128 point readers (want under 2 s)"
p99=$(value 'point reads? p99')
le "$p99" 200 || fail "point reads p99 ${p99:-no value} ms (want at most 200 ms)"
rel=$(value 'relays of an event')
le "$rel" 500 || fail "relays of an event ${rel:-no value} ms (want at most 500 ms)"
rate() { grep -E '^read ' "$log" | grep -i '32 heavy scans' | head -n 1 | sed -n "s/.*[^0-9,.]\([0-9][0-9,]*\) *$1\/s.*/\1/p" | tr -d ,; }
s=$(rate sightings); e=$(rate events)
{ le 300000 "$s" && le 20000 "$e"; } \
  || fail "with 32 heavy scans the writer wrote ${s:-no value} sightings/s and ${e:-no value} events/s (want the fed 300,000 and 20,000)"
echo "v0.3-readload: chain p50 $p50 s, point p99 $p99 ms, relays of an event $rel ms, writer under scans $s sightings/s, $e events/s"
