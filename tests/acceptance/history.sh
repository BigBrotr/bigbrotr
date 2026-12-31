#!/bin/sh
# Does a closed session of history hold what a second reader finds on the relay? Run it while collect runs, during a run
# of run.sh or just after it. The reader (oracle/oracle.py) asks the relay again with paged REQs, for a random stretch
# of at most 1 h of the window of the session; it leaves from the address of collect, so it stays short.
#   sh tests/acceptance/history.sh [LENGTH] [FOLDER]   the run whose sessions it judges, as in run.sh (default 65m)
# REQ: 20 relays of 5 families, one closed `ok` session each: 0 ids missing from the record.
# NIP-77: 5 relays, strfry and one other family, sessions that ended in the last 15 min, looked for during an hour:
# 0 ids missing but those that the session counted unserved; each id that only the record has was there before the
# session, was replaced, deleted or expired; and at most 70 bytes for each id of the relay, over the sessions with
# 10,000 ids or more.
# Tools: docker compose, python3.
set -eu
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need "docker compose" python3
staging "${2:-}"
RUN=$RUNS/run-${1:-65m}
[ -s "$RUN/RUN_START" ] || acc_fail "no $RUN/RUN_START: run.sh start ${1:-65m} did not run"
python3 "$ORACLE/oracle.py" self-test > /dev/null || acc_fail "the self-test of the reader fails"
python3 "$ORACLE/oracle.py" check-windows --method neg --relays 5 --families 2 --hour 3600 --fresh 900 --wait 3600 \
  --run "$RUN" --in-run --bytes-per-id 70 --need-strfry || acc_fail "a NIP-77 session"
python3 "$ORACLE/oracle.py" check-windows --method req --relays 20 --families 5 --hour 3600 --run "$RUN" --in-run || acc_fail "a REQ session"
echo "$ACC_NAME: the sessions of $RUN hold what the relays serve"
