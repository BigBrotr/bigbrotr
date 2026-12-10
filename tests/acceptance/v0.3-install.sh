#!/bin/sh
# v0.3 exit, row 4 of docs/EXIT.md#v0.3: install on a clean host as a non-root user (docs/spec/deploy.md#exit-tests).
# In a new empty folder, as the operator's uid: compose.yaml of the build, `init --yes`, `docker compose up -d --wait`,
# then 1 h of collect. Meanwhile the independent oracle (oracle/oracle.py, no product code) listens to the first 4
# relays of config/seeds.txt. Pass:
# - the script runs as a user other than root, and the data folder belongs to that user;
# - after the hour: `config check` and `doctor` exit 0;
# - `bigbrotr event <id> --json` of an id that the oracle logged (a valid event, logged between minute 10 and minute
#   55, of a kind outside the ephemeral range, the encrypted group and the restricted set) exits 0 and prints
#   bigbrotr.event/1 with that event (id, pubkey, kind, created_at, sig equal to the bytes the oracle received) and its
#   presence: served + announced + absent + unknown = relays, and served at least 1;
# - `bigbrotr sql` (the reader user) returns that id from bb.event.
set -eu
ACC_NAME=v0.3-install
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
ORACLE=tests/acceptance/oracle/oracle.py
[ "$(id -u)" -ne 0 ] || acc_fail "run this check as a user other than root"
candidate
test -s config/seeds.txt || acc_fail "no config/seeds.txt: the seed list is not shipped yet"
trap down_all EXIT

install install; a=$DIR
{ [ "$(stat -c %u "$a/data/clickhouse")" = "$(id -u)" ] && [ "$(stat -c %u "$a/data/postgres")" = "$(id -u)" ]; } \
  || acc_fail "the data folder does not belong to the user who ran init"
sed -n 's/^\(wss\{0,1\}:\/\/[^ #]*\).*/\1/p' config/seeds.txt | head -n 4 > "$a/oracle-relays.txt"
up "$a"
python3 "$ORACLE" listen --relays "$a/oracle-relays.txt" --count 4 --seconds 3300 --out "$a/oracle" > "$a/oracle.out" 2>&1 &
sleep 3600
wait

bb "$a" config check > /dev/null || acc_fail "config check exited $? after 1 h of collect"
bb "$a" doctor > "$a/doctor.out" || acc_fail "doctor exited $? after 1 h of collect (want 0)"

pick=$(python3 - "$a/oracle" <<'EOF'
import json, os, sys
sys.path.insert(0, "tests/acceptance/oracle")
from oracle import valid
log = sys.argv[1]
done = json.load(open(os.path.join(log, "done")))
events = {}
for line in open(os.path.join(log, "events.jsonl")):
    e = json.loads(line)["event"]
    events[e.get("id")] = e
skip = {4, 13, 445, 1059, 1234, 7374, 7375, 7376, 10013, 17375, 30024, 31234, 78, 30078}
for line in open(os.path.join(log, "pairs.tsv")):
    url, eid, created, t, kind, size = line.rstrip("\n").split("\t")
    k, t = int(kind), int(t)
    if done["start_ms"] + 600000 <= t <= done["start_ms"] + 3300000 and k not in skip and not 20000 <= k < 30000 \
            and eid in events and valid(events[eid]):
        e = events[eid]
        print(e["id"], e["pubkey"], e["kind"], e["created_at"], e["sig"])
        break
EOF
)
test -n "$pick" || acc_fail "the oracle logged no valid event to look up"
read -r id pubkey kind created sig <<EOF
$pick
EOF
echo "$ACC_NAME: oracle id $id (kind $kind)"
bb "$a" event "$id" --json > "$a/event.json" || acc_fail "event $id exited $? (want 0)"
jq -e --arg id "$id" --arg pk "$pubkey" --argjson k "$kind" --argjson c "$created" --arg sig "$sig" \
  '.format == "bigbrotr.event/1" and .event.id == $id and .event.pubkey == $pk and .event.kind == $k
   and .event.created_at == $c and .event.sig == $sig
   and (.presence | .served + .announced + .absent + .unknown == .relays and .served >= 1)' "$a/event.json" > /dev/null \
  || acc_fail "event $id --json is not that event with its presence (served at least 1, the four words adding up to relays)"
bb "$a" sql "SELECT id FROM bb.event WHERE kind = $kind AND created_at = $created AND id = '$id'" --json > "$a/sql.json" \
  || acc_fail "sql as reader exited $?"
jq -e --arg id "$id" '.format == "bigbrotr.sql/1" and (.items | length) == 1
  and (.items[0] | if type == "object" then .id else .[0] end) == $id' "$a/sql.json" > /dev/null \
  || acc_fail "sql as reader does not return $id from bb.event"
