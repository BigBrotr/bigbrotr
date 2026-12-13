#!/bin/sh
# v0.6 exit, row 6 of docs/EXIT.md#v0.6: v0.3 row 17 with the point reads through `serve` (docs/spec/code.md#load-test):
# the harness feeds the store write chain directly at 300,000 sightings/s and 20,000 events/s; 128 clients of the
# point reads through serve; 32 clients of heavy scans as `reader`.
# The script reads the measures of row `read` (docs/spec/code.md#load-report) of the newest report.json of
# `tests/load/run --read-load --through-serve` with the code under test, else it runs the harness now:
# - setup: point_clients >= 128; scan_clients >= 32; fed_sightings_per_s >= 300,000; fed_events_per_s >= 20,000;
# - the writer keeps its rate: chain_p50_s under the 2 s epoch;
# - point reads p99 at most 200 ms; relays of an event p99 at most 500 ms;
# - while the heavy scans run the writer holds 300,000 sightings/s and 20,000 events/s (start values).
# Tools: jq, git.
set -eu
ACC_NAME=v0.6-readload
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need jq git
rep=$(report loadtest "--read-load --through-serve")
[ "$(jq -r .format "$rep")" = loadtest/1 ] || acc_fail "$rep is not loadtest/1"
m() { measure "$rep" read "$1"; }
check "$(m point_clients)" ">=" 128 "point-read clients through serve"
check "$(m scan_clients)" ">=" 32 "heavy scan clients"
check "$(m fed_sightings_per_s)" ">=" 300000 "fed sightings/s"
check "$(m fed_events_per_s)" ">=" 20000 "fed events/s"
check "$(m chain_p50_s)" "<" 2 "writer chain p50 s (the epoch is 2 s)"
check "$(m point_p99_ms)" "<=" 200 "point reads through serve p99 ms"
check "$(m relays_of_event_p99_ms)" "<=" 500 "relays of an event p99 ms"
check "$(m writer_sightings_per_s)" ">=" 300000 "writer sightings/s while the scans run"
check "$(m writer_events_per_s)" ">=" 20000 "writer events/s while the scans run"
echo "$ACC_NAME: every value of the row passes in $rep"
