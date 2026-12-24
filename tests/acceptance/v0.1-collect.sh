#!/bin/sh
# v0.1 exit, row 1 of docs/EXIT.md#v0.1: 65 minutes of `collect` (one hour of span plus the start-up) on the 20 relays
# of config/tracer-relays.txt, on the staging stack (/data/staging, project bigbrotr-staging). Two modes:
#   sh tests/acceptance/v0.1-collect.sh start   when collect starts: writes RUN_START (Unix ms) into $RUN_LOG and
#                                               starts the live oracle of row 2 for 3,600 s (v0.1-oracle.sh)
#   sh tests/acceptance/v0.1-collect.sh         the check, after the run
# The check counts only what was written since RUN_START, with its own SQL through clickhouse-client (CH: the staging
# ClickHouse), so the record of an earlier run on the same volumes counts for nothing. The invariants come from
# `doctor --json` (docs/spec/cli.md#doctor, bigbrotr.doctor/1), over the whole record. Pass values (start values):
# - events first seen since RUN_START >= 1000: the network averaged 1.8 M events a day (measured, test corpus), about 75,000
#   an hour, and the tracer relays are among the busiest; a collector that stops after its first events fails.
# - sightings >= events: every event has at least one sighting.
# - relays with sightings >= 18 of 20: 2 may be down for the hour; a collector with half the relays silent fails.
# - newest minus oldest first_seen since RUN_START >= 3600 s: the record covers the hour.
# - every invariant of doctor/1 is 0, among them sightings_without_event and events_without_sighting.
set -eu
BB=${BB:-docker compose -p bigbrotr-staging exec -T collect bigbrotr}
CH=${CH:-docker compose -p bigbrotr-staging exec -T clickhouse clickhouse-client --user bigbrotr --password bigbrotr}
RUN_LOG=${RUN_LOG:-/data/staging/run65m}
fail() { echo "v0.1-collect: $*" >&2; exit 1; }

if [ "${1:-}" = start ]; then
  mkdir -p "$RUN_LOG"
  python3 -c 'import time; print(int(time.time() * 1000))' > "$RUN_LOG/RUN_START"
  nohup python3 tests/acceptance/oracle/oracle.py listen --count 4 --seconds 3600 --out "$RUN_LOG/oracle" \
    > "$RUN_LOG/oracle.out" 2>&1 &
  echo "v0.1-collect: RUN_START $(cat "$RUN_LOG/RUN_START") written; the live oracle listens for 3,600 s into $RUN_LOG/oracle"
  exit 0
fi

test -s "$RUN_LOG/RUN_START" || fail "no $RUN_LOG/RUN_START: run the start mode when collect starts"
start=$(cat "$RUN_LOG/RUN_START")
want="bigbrotr $(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)"
# a build that is not a release adds "+" and the first 7 digits of its commit (docs/spec/collect.md#user-agent)
$BB --version | cut -d' ' -f1,2 | grep -Eqx "$(printf %s "$want" | sed 's/\./\\./g')(\+[0-9a-f]{7})?" || fail "the staging binary is not $want"
test "$(grep -c '^wss\?://' config/tracer-relays.txt)" -eq 20 || fail "config/tracer-relays.txt does not hold 20 relays"
counts=$($CH --query "SELECT uniqExact(id), count(), uniqExact(relay), toInt64(toUnixTimestamp64Milli(max(fs)) - toUnixTimestamp64Milli(min(fs)))
  FROM (SELECT id, relay, min(first_seen) AS fs FROM bigbrotr.sightings WHERE src = 0
        GROUP BY created_at, id, relay, method HAVING fs >= fromUnixTimestamp64Milli(toInt64($start)))" < /dev/null)
read -r events sightings relays span <<EOF
$counts
EOF
echo "v0.1-collect since RUN_START: events $events, sightings $sightings, relays $relays, span $((span / 1000)) s"
[ "$events" -ge 1000 ] && [ "$sightings" -ge "$events" ] && [ "$relays" -ge 18 ] && [ "$span" -ge 3600000 ] \
  || fail "under 1,000 events, fewer sightings than events, under 18 relays, or a span under 3,600 s"
$BB doctor --json | jq -e '.format == "bigbrotr.doctor/1"
  and (.invariants | has("sightings_without_event") and has("events_without_sighting"))
  and ([.invariants[]] | add) == 0' > /dev/null || fail "doctor: an invariant above 0"
