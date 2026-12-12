#!/bin/sh
# v0.3 exit, row 17 of docs/EXIT.md#v0.3: read load (docs/spec/code.md#load-test). The harness feeds the store write
# chain directly at 300,000 sightings/s and 20,000 events/s, with 128 clients of the bb.* lookup views and 32 clients
# of heavy scans as `reader`. Pass (start values), from the `read` measures of docs/spec/code.md#load-report:
# - the setup: 128 point clients, 32 scan clients, fed at 300,000 sightings/s and 20,000 events/s;
# - the writer keeps its rate: chain p50 under the 2 s epoch (`chain_p50_s` < 2);
# - point reads p99 at most 200 ms (`point_p99_ms`); relays of an event at most 500 ms (`relays_of_event_p99_ms`);
# - while the heavy scans run the writer holds 300,000 sightings/s and 20,000 events/s (`writer_*_per_s`).
# The script reads the newest report.json of `tests/load/run --read-load` with the code under test, else it runs it now.
# Tools: jq, git.
set -eu
ACC_NAME=v0.3-readload
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need jq git
f=$(report loadtest "--read-load")
[ "$(jq -r .format "$f")" = loadtest/1 ] || acc_fail "$f is not loadtest/1"
m() { measure "$f" read "$@"; }
check "$(m point_clients)" == 128 "point clients"
check "$(m scan_clients)" == 32 "heavy scan clients"
check "$(m fed_sightings_per_s)" ">=" 300000 "fed sightings/s"
check "$(m fed_events_per_s)" ">=" 20000 "fed events/s"
check "$(m chain_p50_s)" "<" 2 "writer chain p50 s"
check "$(m point_p99_ms)" "<=" 200 "point reads p99 ms"
check "$(m relays_of_event_p99_ms)" "<=" 500 "relays of an event p99 ms"
check "$(m writer_sightings_per_s)" ">=" 300000 "writer sightings/s while the scans run"
check "$(m writer_events_per_s)" ">=" 20000 "writer events/s while the scans run"
echo "$ACC_NAME: row 17 passes in $f"
