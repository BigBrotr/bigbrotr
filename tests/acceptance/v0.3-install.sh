#!/bin/sh
# v0.3 exit, row 4 of docs/EXIT.md#v0.3: install on a clean host as a non-root user (docs/spec/deploy.md#exit-tests).
# The clean host is a new Docker host in a container (docker:28-dind, a new volume): its image cache is empty, and the
# install runs as `op`, a user that is not root and is in the `docker` group. In an empty folder, as op: compose.yaml of
# the build (CI artefact `candidate`), `init --yes` (docs/spec/deploy.md#compose), then `docker compose up -d --wait`
# and 1 h of collect. Meanwhile the independent oracle (oracle/oracle.py, no product code) listens on this host to the
# first 4 relays of config/seeds.txt. Pass:
# - before `init` the cache of the clean host holds no image; before `docker compose up` it holds only the BigBrotr
#   image that `init` ran: no engine image of the release;
# - the data folder belongs to op;
# - after the hour: `config check` and `doctor` exit 0;
# - `bigbrotr event <id> --json` of an id that the oracle logged (a valid event, logged between minute 10 and minute
#   55, of a kind outside the ephemeral range, the encrypted group and the restricted set) exits 0 and prints
#   bigbrotr.event/1 with that event (id, pubkey, kind, created_at, sig equal to the bytes the oracle received) and its
#   presence: served + announced + absent + unknown = relays, and served at least 1;
# - `bigbrotr sql` (the reader user) returns that id from bb.event.
# Tools: docker, jq, python3, gh, git, sha256sum.
set -eu
ACC_NAME=v0.3-install
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need docker jq python3
ORACLE=tests/acceptance/oracle/oracle.py
candidate ""
test -s config/seeds.txt || acc_fail "no config/seeds.txt: the seed list is not shipped yet"
h=acc-cleanhost
cleanup() { docker rm -f "$h" > /dev/null 2>&1 || true; docker volume rm "$h" > /dev/null 2>&1 || true; }
cleanup; trap cleanup EXIT
docker run -d --privileged --name "$h" -e DOCKER_TLS_CERTDIR= -v "$h:/var/lib/docker" --entrypoint sh docker:28-dind \
  -c 'addgroup -S docker 2> /dev/null; adduser -D -u 1000 op; addgroup op docker; exec dockerd-entrypoint.sh' > /dev/null \
  || acc_fail "the clean host (docker:28-dind) did not start"
on() { docker exec -u op -w /srv/bb "$h" "$@"; }   # a command as op in the install folder of the clean host
bb() { shift; on ./bigbrotr "$@"; }                     # bb DIR ARGS, as lib.sh: DIR is ignored here
for _ in $(seq 60); do docker exec -u op "$h" docker info > /dev/null 2>&1 && break; sleep 2; done
docker exec -u op "$h" sh -c 'id -u; id -Gn' | tr '\n' ' ' | grep -qE '^[1-9][0-9]* .*\bdocker\b' \
  || acc_fail "op on the clean host is root or not in the docker group, or its Docker does not answer"
[ -z "$(docker exec -u op "$h" docker image ls -q)" ] || acc_fail "the image cache of the clean host is not empty"
docker exec "$h" sh -c "mkdir -p /srv/bb && chown op /srv/bb"
docker cp "$CANDIDATE/compose.yaml" "$h:/srv/bb/compose.yaml" && docker exec "$h" chown op /srv/bb/compose.yaml
on sh -c "docker run --rm --user \"\$(id -u):\$(id -g)\" -v \"\$PWD:/work\" -w /work '$IMAGE' init --yes" > "$ACC_WORK/install-init.out" 2>&1 \
  || { tail -n 20 "$ACC_WORK/install-init.out" >&2; acc_fail "init --yes on the clean host failed"; }
imgs=$(on docker image ls -q | sort -u)
[ "$imgs" = "$(on docker image inspect -f '{{.Id}}' "$IMAGE" | cut -c8-19)" ] \
  || acc_fail "before docker compose up the clean host holds images other than the BigBrotr image of init: $(on docker image ls --format '{{.Repository}}:{{.Tag}}' | tr '\n' ' ')"
{ on ./bigbrotr config check > /dev/null && on ./bigbrotr config env > /dev/null && on docker compose up -d --wait > /dev/null 2>&1; } \
  || acc_fail "the stack on the clean host did not start (config check, config env, docker compose up -d --wait)"
data=$(on sed -n 's/^BIGBROTR_DATA=//p' .env | tail -n 1)
[ -n "$data" ] || acc_fail ".env on the clean host names no BIGBROTR_DATA"
for d in clickhouse postgres; do
  [ "$(on stat -c %u "$data/$d")" = 1000 ] || acc_fail "the data folder $data/$d does not belong to op"
done
a="$ACC_WORK/install"; rm -rf "$a"; mkdir -p "$a"
sed -n 's/^\(wss\{0,1\}:\/\/[^ #]*\).*/\1/p' config/seeds.txt | head -n 4 > "$a/oracle-relays.txt"
python3 "$ORACLE" listen --relays "$a/oracle-relays.txt" --count 4 --seconds 3300 --out "$a/oracle" > "$a/oracle.out" 2>&1 &
sleep 3600
wait

on ./bigbrotr config check > /dev/null || acc_fail "config check exited $? after 1 h of collect"
on ./bigbrotr doctor > "$a/doctor.out" || acc_fail "doctor exited $? after 1 h of collect (want 0)"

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
