#!/bin/sh
# v0.1 exit, row 2 of docs/EXIT.md#v0.1: the independent live oracle over the 65-minute run on the staging stack.
# oracle/oracle.py has no product code: its own WebSocket client opened two independent sockets (two connections, each
# with its own live subscription {"limit":0}) to each of the first 4 relays of config/tracer-relays.txt for 3,600 s
# and logged (relay, id, receive time, socket) and each reconnect of a socket. The start mode of v0.1-collect.sh starts
# it with collect. This check reads `sightings`, `sessions` and `relays` with its own SQL through clickhouse-client
# (CH: the staging ClickHouse) and requires:
# - the listener ran at least 3,540 s;
# - a pair (relay, id) is agreed when both oracle sockets got it with receive times at most 2 s apart; its time is the
#   earlier receive time, the closer one to the moment the relay sent it. A pair that only one socket got while the
#   other was live, or got more than 2 s apart, is "relay diverged"; one that a socket got while the other was down
#   is "oracle gap";
# - a relay is a witness for the hour when at least 90% of its logged pairs are agreed. The oracle's own log decides
#   this, never the record: a relay that sends different events on two sockets of one client is no stable truth.
#   At least 3 witnesses of the 4 relays, else FAIL. A relay that is not a witness is printed with its agreed share
#   and its lowest minutes ("NOT A WITNESS"), and is not judged;
# - for each witness: every agreed pair whose time falls inside a live session of that relay that covers it (2 s
#   margin at each end; a session covers up to the point reached, and refused_auth, refused_size, refused_age,
#   violation and inconsistent cover nothing: docs/spec/data.md#sessions) has a sighting of method live or live_auth:
#   0 missing, and 0 found only by another method (a copy fetched again by req hides a lost arrival time);
#   left out and counted: events that fail the id or signature check, are over 512 KiB in canonical form or came in a
#   message over the message limit (513 KiB), or have an ephemeral kind;
# - each witness has sightings since the oracle started;
# - for each witness, covered pairs at least 90% of its agreed pairs (start value): the oracle and collect leave from
#   one address, so a relay that drops collect but not the oracle for more than 6 minutes of the hour is a defect to
#   read.
set -eu
RUN_LOG=${RUN_LOG:-/work/staging/run65m}
python3 tests/acceptance/oracle/oracle.py self-test > /dev/null
test "$(grep -c '^wss\?://' config/tracer-relays.txt)" -eq 20
python3 tests/acceptance/oracle/oracle.py check-live --log "$RUN_LOG/oracle" --min-covered 0.9 --min-seconds 3540
