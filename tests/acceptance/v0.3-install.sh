#!/bin/sh
# v0.3 exit, row 4 of docs/EXIT.md#v0.3: install on a clean host as a non-root user (docs/spec/deploy.md#exit-tests).
# The clean host is a new Docker host in a container (docker:28-dind, a new volume): its image cache is empty, and the
# install runs as `op`, a user that is not root and is in the `docker` group. In an empty folder, as op: compose.yaml of
# the build (CI artefact `candidate`), `init --yes` (docs/spec/deploy.md#compose), then `docker compose up -d --wait`
# and 1 h of collect. Meanwhile the independent oracle (oracle/oracle.py, no product code) listens on this host to the
# first 4 relays of config/seeds.txt of the commit under test (the shipped file). Pass:
# - before `init` the cache of the clean host holds no image; before `docker compose up` it holds only the BigBrotr
#   image that `init` ran: no engine image of the release;
# - the data folder belongs to op;
# - after the hour: `config check` and `doctor` exit 0;
# - `bigbrotr event <id> --json` of an id that the oracle logged (a pair that both oracle sockets got within 2 s, a
#   valid event, logged between minute 10 and minute 55, of a kind outside the ephemeral range, the encrypted group and
#   the restricted set, of at most MAX_EVENT and in a message of at most MAX_MESSAGE of oracle.py; the first such pair inside a covering live session of its relay
#   with a sighting of that relay in the record, by the script's own SQL, as check-live judges a pair) exits 0 and prints
#   bigbrotr.event/1 with that event (id, pubkey, kind, created_at, sig equal to the bytes the oracle received) and its
#   presence: served + announced + absent + unknown = relays, and served at least 1; the relay the oracle got the
#   event from is a `served` relay of `bigbrotr event <id>` (the first page of its sightings; bb.sightings_of as reader
#   when that page is full);
# - `bigbrotr sql` (the reader user: currentUser() in the same query is `reader`, docs/spec/cli.md#sql) returns that id
#   from bb.event.
# Tools: docker, jq, python3, gh, git, sha256sum.
set -eu
ACC_NAME=v0.3-install
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need docker jq python3 gh git sha256sum
ORACLE=tests/acceptance/oracle/oracle.py
candidate ""
c=$(sha) || exit 1
seeds=$(git show "$c:config/seeds.txt" 2> /dev/null) || seeds=""
[ -n "$seeds" ] || acc_fail "no config/seeds.txt in the commit under test: the seed list is not shipped yet"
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
on sh -c "docker run --rm --user \"\$(id -u):\$(id -g)\" -v \"\$PWD:/run/bigbrotr\" -w /run/bigbrotr '$IMAGE' init --yes" > "$ACC_WORK/install-init.out" 2>&1 \
  || { tail -n 20 "$ACC_WORK/install-init.out" >&2; acc_fail "init --yes on the clean host failed"; }
imgs=$(on docker image ls -q | sort -u)
[ "$imgs" = "$(on docker image inspect -f '{{.Id}}' "$IMAGE" | cut -c8-19)" ] \
  || acc_fail "before docker compose up the clean host holds images other than the BigBrotr image of init: $(on docker image ls --format '{{.Repository}}:{{.Tag}}' | tr '\n' ' ')"
{ on ./bigbrotr config check > /dev/null && on docker compose up -d --wait > /dev/null 2>&1; } \
  || acc_fail "the stack on the clean host did not start (config check, docker compose up -d --wait)"
data=$(on sed -n 's/^BIGBROTR_DATA=//p' .env | tail -n 1)
[ -n "$data" ] || acc_fail ".env on the clean host names no BIGBROTR_DATA"
for d in clickhouse postgres; do
  [ "$(on stat -c %u "$data/$d")" = 1000 ] || acc_fail "the data folder $data/$d does not belong to op"
done
a="$ACC_WORK/install"; rm -rf "$a"; mkdir -p "$a"
printf '%s\n' "$seeds" | sed -n 's/^\(wss\{0,1\}:\/\/[^ #]*\).*/\1/p' | head -n 4 > "$a/oracle-relays.txt"
python3 "$ORACLE" listen --relays "$a/oracle-relays.txt" --count 4 --seconds 3300 --out "$a/oracle" > "$a/oracle.out" 2>&1 &
sleep 3600
wait

on ./bigbrotr config check > /dev/null || acc_fail "config check exited $? after 1 h of collect"
on ./bigbrotr doctor > "$a/doctor.out" || acc_fail "doctor exited $? after 1 h of collect (want 0)"

# The id to look up: the first judged pair (both oracle sockets got it within 2 s; its time is the earlier receive
# time, as check-live), in time order, that passes the filter above, is at most MAX_EVENT in
# canonical form and came in a message of at most MAX_MESSAGE (the product refuses larger ones by design, and
# check-live leaves them out too), lies inside a covering live session of that relay (2 s margin, as check-live), and
# has a sighting (src 0) of that relay in the record, by the script's own SQL on the ClickHouse of the clean host.
CH="docker exec -i -u op -w /srv/bb $h sh -c 'CLICKHOUSE_PASSWORD=\$(cat secrets/ch_admin) exec docker compose exec -T -e CLICKHOUSE_PASSWORD clickhouse clickhouse-client --user admin \"\$@\"' sh"
pick=$(CH=$CH python3 - "$a/oracle" <<'EOF'
import json, os, sys, time
sys.path.insert(0, "tests/acceptance/oracle")
from oracle import valid, canonical_size, norm, quote, sql, load_log, agreement, MAX_EVENT, MAX_MESSAGE, NOTHING, RELAYS, DB
log = sys.argv[1]
done, rows, _, _ = load_log(log)
events = {}
for line in open(os.path.join(log, "events.jsonl")):
    e = json.loads(line)["event"]
    events[e.get("id")] = e
skip = {4, 13, 445, 1059, 1234, 7374, 7375, 7376, 10013, 17375, 30024, 31234, 78, 30078}
cands = []
for (url, eid), (verdict, t, created, k, size, _, _) in sorted(agreement(rows).items(), key=lambda kv: kv[1][1]):
    if verdict != "agreed" or not done["start_ms"] + 600000 <= t <= done["start_ms"] + 3300000 or k in skip \
            or 20000 <= k < 30000 or size > MAX_MESSAGE or eid not in events or not valid(events[eid]) \
            or (canonical_size(events[eid]) or MAX_EVENT + 1) > MAX_EVENT:
        continue
    cands.append((url, eid, created, t))
now = int(time.time() * 1000)
sessions = {}
for url, started, ended, status in sql(
        "SELECT r.nurl, toUnixTimestamp64Milli(s.started), toUnixTimestamp64Milli(s.ended), toString(s.status) "
        "FROM %s.sessions AS s FINAL INNER JOIN %s AS r ON r.id = s.relay WHERE s.method = 'live' AND r.nurl IN (%s)"
        % (DB, RELAYS, ",".join(quote(norm(u)) for u in done["relays"]) or "''")):
    if status not in NOTHING:
        sessions.setdefault(url, []).append((int(started), int(ended) if int(ended) > 0 else now))
covered = [c for c in cands if any(a + 2000 <= c[3] <= b - 2000 for a, b in sessions.get(c[0], []))]
found = {(u, i) for u, i in sql(
    "SELECT DISTINCT p.url, p.id FROM pairs AS p INNER JOIN (SELECT r.nurl AS url, lower(hex(s.id)) AS id FROM %s.sightings AS s "
    "INNER JOIN %s AS r ON r.id = s.relay WHERE s.src = 0 AND s.created_at IN (SELECT created_at FROM pairs)) AS s "
    "ON s.url = p.url AND s.id = p.id" % (DB, RELAYS),
    ("pairs", "url String, id String, created_at UInt64", [(u, i, c) for u, i, c, _ in covered]))} if covered else set()
print("oracle ids: %d candidates, %d inside a covering live session, %d of them in the record" % (len(cands), len(covered), len(found)),
      file=sys.stderr)
for u, i, _, _ in covered:
    if (u, i) in found:
        e = events[i]
        print(e["id"], e["pubkey"], e["kind"], e["created_at"], e["sig"], u)
        break
EOF
)
test -n "$pick" || acc_fail "no oracle id to look up: no valid logged event inside a covering live session has a sighting of that relay in the record"
read -r id pubkey kind created sig url <<EOF
$pick
EOF
echo "$ACC_NAME: oracle id $id (kind $kind) from $url"
bb "$a" event "$id" --json > "$a/event.json" || acc_fail "event $id exited $? (want 0)"
jq -e --arg id "$id" --arg pk "$pubkey" --argjson k "$kind" --argjson c "$created" --arg sig "$sig" \
  '.format == "bigbrotr.event/1" and .event.id == $id and .event.pubkey == $pk and .event.kind == $k
   and .event.created_at == $c and .event.sig == $sig
   and (.presence | .served + .announced + .absent + .unknown == .relays and .served >= 1)' "$a/event.json" > /dev/null \
  || acc_fail "event $id --json is not that event with its presence (served at least 1, the four words adding up to relays)"
# The presence is tied to the oracle's fact: the relay the oracle got the event from is one of the relays that the
# product lists as `served`. `bigbrotr event <id>` (the command of the row) prints the first page of
# bigbrotr.sightings/1, one line per relay and method (docs/spec/cli.md#event); when that page is full (100 lines, the
# default limit of docs/spec/api.md) and lacks the relay, the full list is bb.sightings_of as reader: a row of that
# relay, import_id NULL, with a method other than neg (neg is `announced`).
bb "$a" event "$id" > "$a/event.txt" || acc_fail "event $id exited $? (want 0)"
lines=$(awk '$1 ~ /^wss?:\/\// && ($2 == "served" || $2 == "announced")' "$a/event.txt" | wc -l)
if awk -v u="$url" '{ r = tolower($1); sub(/\/+$/, "", r) } r == u && $2 == "served" { f = 1 } END { exit !f }' "$a/event.txt"; then
  echo "$ACC_NAME: event $id lists $url as served"
elif [ "$lines" -ge 100 ]; then
  bb "$a" sql "SELECT relay, method, import_id FROM bb.sightings_of(id = '$id')" --json > "$a/sightings-of.json" \
    || acc_fail "sql of bb.sightings_of as reader exited $?"
  jq -e --arg u "$url" '.format == "bigbrotr.sql/1" and any(.items[]; (if type == "object" then [.relay, .method, .import_id] else . end)
      | (.[0] | ascii_downcase | sub("/+$"; "")) == $u and .[1] != "neg" and .[2] == null)' "$a/sightings-of.json" > /dev/null \
    || acc_fail "the product does not list $url, the relay the oracle got $id from, as served (event: first page full; bb.sightings_of)"
  echo "$ACC_NAME: bb.sightings_of($id) lists $url as served (the first page of event is full)"
else
  acc_fail "event $id does not list $url, the relay the oracle got it from, as served"
fi
bb "$a" sql "SELECT id, currentUser() AS user FROM bb.event WHERE kind = $kind AND created_at = $created AND id = '$id'" --json > "$a/sql.json" \
  || acc_fail "sql as reader exited $?"
jq -e --arg id "$id" '.format == "bigbrotr.sql/1" and (.items | length) == 1
  and (.items[0] | if type == "object" then .id else .[0] end) == $id' "$a/sql.json" > /dev/null \
  || acc_fail "sql as reader does not return $id from bb.event"
jq -e '.items[0] | (if type == "object" then .user else .[1] end) == "reader"' "$a/sql.json" > /dev/null \
  || acc_fail "bigbrotr sql did not run as the user reader (currentUser() in the same query)"
