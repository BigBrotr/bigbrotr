#!/bin/sh
# v0.1 exit, row 2 of docs/EXIT.md#v0.1: the independent live oracle over the 65-minute run on the staging stack.
# oracle/oracle.py has no product code: its own WebSocket client held a live subscription ({"limit":0}) to the first 4
# relays of config/tracer-relays.txt for 3,600 s and logged (relay, id). The start mode of v0.1-collect.sh starts it with
# collect. This check reads `sightings`, `sessions` and `relays` with its own SQL through clickhouse-client (CH: the
# staging ClickHouse) and requires:
# - the listener ran at least 3,540 s;
# - every logged pair whose receive time falls inside a live session of that relay that covers it (2 s margin at each
#   end; a session covers up to the point reached, and refused_auth, refused_size, refused_age, violation and
#   inconsistent cover nothing: docs/spec/data.md#sessions) has a sighting of method live or live_auth: 0 missing, and
#   0 found only by another method (a copy fetched again by req hides a lost arrival time);
#   left out and counted: events that fail the id or signature check, are over 512 KiB in canonical form or came in a
#   message over the message limit (513 KiB), or have an ephemeral kind;
# - every relay the oracle reached has sightings since the oracle started;
# - covered pairs at least 90% of the logged pairs (start value): the oracle and collect leave from one address, so a
#   relay that drops collect but not the oracle for more than 6 minutes of the hour is a defect to read.
set -eu
RUN_LOG=${RUN_LOG:-/work/staging/run65m}
python3 tests/acceptance/oracle/oracle.py self-test > /dev/null
test "$(grep -c '^wss\?://' config/tracer-relays.txt)" -eq 20
python3 tests/acceptance/oracle/oracle.py check-live --log "$RUN_LOG/oracle" --min-covered 0.9 --min-seconds 3540
