#!/bin/sh
# v0.1 exit: 65 minutes of `collect` (one hour of span plus the start-up) on the 20 relays of config/tracer-relays.txt,
# in the stack of compose.yaml, leave a record that breaks no write rule: every invariant of doctor is 0, among them
# sightings_without_event and events_without_sighting. BB is the binary inside the collect service.
# The fields: docs/spec/cli.md#doctor (format bigbrotr.doctor/1, frozen at v0.1).
set -eu
BB=${BB:-docker compose exec -T collect bigbrotr}
want="bigbrotr $(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)"
test "$($BB --version)" = "$want"
test "$(grep -c '^wss\?://' config/tracer-relays.txt)" -eq 20
$BB doctor --json | jq -e '
  .format == "bigbrotr.doctor/1" and .data.events > 0 and .data.sightings >= .data.events
  and .data.relays_with_sightings >= 10 and .data.span_s >= 3600
  and (.invariants | has("sightings_without_event") and has("events_without_sighting"))
  and ([.invariants[]] | add) == 0
' > /dev/null
