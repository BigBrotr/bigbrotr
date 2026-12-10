#!/bin/sh
# v0.2 exit, row 5 of docs/EXIT.md#v0.2: the history oracle, on the staging stack after the 65 min run of row 4
# (v0.2-run.sh; RUN_LOG names its folder). For 20 relays of at least 5 software families (the fixture
# tests/acceptance/data/families.tsv, from the test corpus), one `ok` `req` session of the run (started since
# RUN_START) over a closed window (older than 1 day) each: every id that an independent paged REQ walk of a
# random sub-window of at most 1 h returns (oracle/oracle.py, no product code) is in `sightings` of that relay with
# src 0: 0 missing. A walk never covers more than 1 h, so it stays short on the address that collect shares. The record
# is read with the oracle's own SQL through clickhouse-client (CH: the staging ClickHouse).
set -eu
python3 tests/acceptance/oracle/oracle.py self-test > /dev/null
RUN_LOG=${RUN_LOG:-/work/staging/run-v0.2}
python3 tests/acceptance/oracle/oracle.py check-windows --method req --relays 20 --families 5 --hour 3600 --run "$RUN_LOG" --in-run
