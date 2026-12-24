#!/bin/sh
# v0.1 exit, row 2 of docs/EXIT.md#v0.1: the independent live oracle over the 65-minute run on the staging stack.
# oracle/oracle.py has no product code: its own WebSocket client opened two independent sockets (two connections, each
# with its own live subscription {"limit":0}) to each of the first 4 relays of config/tracer-relays.txt for 3,600 s
# and logged (relay, id, receive time, socket) and each reconnect of a socket. The start mode of v0.1-collect.sh starts
# it with collect. This check reads `sightings`, `sessions` and `relays` with its own SQL through clickhouse-client
# (CH: the staging ClickHouse) and requires:
# - the listener ran at least 3,540 s;
# - the rule of docs/spec/code.md "The oracles", Live: the receive time of a socket is the first time it logged the id;
#   a pair (relay, id) is judged only when both oracle sockets got it at most 2 s apart, and its time is the earlier
#   receive time. A pair that one socket did not get, or got more than 2 s after the other, is "relay diverged": its
#   own count per relay, never missing, never found, not in the covered share, no pass value. With no judged pair the
#   check cannot judge and fails;
# - every judged pair whose time falls inside a live session of that relay that covers it (2 s margin at each end; a
#   session covers up to the point reached, and refused_auth, refused_size, refused_age, violation and inconsistent
#   cover nothing: docs/spec/data.md#sessions) has a sighting of method live or live_auth: 0 missing, and 0 found
#   only by another method (a copy fetched again by req hides a lost arrival time);
#   left out and counted: events that fail the id or signature check, are over 512 KiB in canonical form or came in a
#   message over the message limit (513 KiB), or have an ephemeral kind;
# - every relay reached (at least one judged pair) has sightings since the oracle started;
# - covered pairs at least 90% of the judged pairs (start value): the oracle and collect leave from one address, so a
#   relay that drops collect but not the oracle for more than 6 minutes of the hour is a defect to read.
# Printed, no pass value: per relay, the judged share, the lowest minutes, the pairs that came while the other socket
# was down, and each reconnect of an oracle socket with its times.
set -eu
RUN_LOG=${RUN_LOG:-/data/staging/run65m}
python3 tests/acceptance/oracle/oracle.py self-test > /dev/null
test "$(grep -c '^wss\?://' config/tracer-relays.txt)" -eq 20
python3 tests/acceptance/oracle/oracle.py check-live --log "$RUN_LOG/oracle" --min-covered 0.9 --min-seconds 3540
