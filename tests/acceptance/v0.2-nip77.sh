#!/bin/sh
# v0.2 exit, row 6 of docs/EXIT.md#v0.2: NIP-77 interoperability on real relays, on the staging stack. Run it during
# the 65 min run of row 4 (v0.2-run.sh), while collect runs: it judges sessions that ended in the last 15 minutes,
# newest first, and polls for up to 60 min until it has checked 5 relays.
# For each relay, an independent paged REQ walk (oracle/oracle.py, no product code) of a random sub-window of at most
# 1 h of the closed part of an `ok` `neg` session's window (a session with `missing` above 100 is not taken: its
# `unserved` list holds only the first 100 of its unserved ids, docs/spec/collect.md#nip77):
# - every id of the walk is in the record of that relay or in the session's `unserved`: 0 missing; the line of each
#   relay prints `unserved N`, the count of the walk ids with no sighting that are in `unserved`;
# - every id of the record that the walk does not return is explained: seen on that relay before the session started
#   (so it was on the session's `have` side), an older version of a replaceable or addressable event (NIP-01 lets a
#   relay keep only the latest), named by a kind 5 of its author that the relay serves (NIP-09), or expired (NIP-40):
#   0 other;
# - strfry and at least one other software family among the checked relays (tests/acceptance/data/families.tsv);
# - the session bytes over `remote_ids`, summed over every `ok` `neg` session since RUN_START of the run with at
#   least 10,000 remote ids, at most 70 B per id (start value; the study "NIP-77 share" measures it).
# The 72 h run of v1.0 does not repeat this row.
set -eu
RUN_LOG=${RUN_LOG:-/work/staging/run-v0.2}
python3 tests/acceptance/oracle/oracle.py self-test > /dev/null
python3 tests/acceptance/oracle/oracle.py check-windows --method neg --relays 5 --families 2 --hour 3600 --fresh 900 \
  --wait 3600 --run "$RUN_LOG" --in-run --bytes-per-id 70 --need-strfry
