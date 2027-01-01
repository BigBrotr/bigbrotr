#!/bin/sh
# Does a person with a clean host get an archive that works? About 1 h 30 min. In this order:
# 1. `init --json` gives the bytes per event of the header of config/seeds.txt; `migrate` fills two empty engines with
#    its one file each, and `doctor` ends with 0 while only the engines run;
# 2. on a clean Docker host (a container with an empty image cache), a user that is not root and is in the group
#    `docker` runs `init --yes` and `docker compose up`, and collects for 1 h, while the live oracle listens to the
#    first four relays of the seeds. Then `config check` and `doctor` end with 0, `event` prints an event that the oracle got,
#    with its presence and that relay as `served`, and `sql` returns it as the user `reader`;
# 3. each image of compose.yaml that the hosted job `arm64` does not start has a form for arm64 and starts.
# Tools: docker, docker compose, jq, python3, gh, git, sha256sum, timeout.
set -eu
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need docker "docker compose" jq python3 gh git sha256sum timeout
# shellcheck disable=SC2119 # no argument: the artefact of the commit under test
candidate
c=$(sha) || exit 1
seeds=$(git show "$c:config/seeds.txt" 2> /dev/null) || acc_fail "no config/seeds.txt in $c"
h=acc-cleanhost; arm=acc-arm64
cleanup() {
  down_all
  docker ps -aq --filter "name=^$arm" | xargs -r docker rm -f > /dev/null 2>&1 || true
  docker rm -f "$h" > /dev/null 2>&1 || true; docker volume rm "$h" > /dev/null 2>&1 || true
}
cleanup; trap cleanup EXIT

# 1. The estimate, and the schema on empty engines.
a="$ACC_WORK/install"; rm -rf "$a"; mkdir -p "$a/estimate"
cp "$CANDIDATE/compose.yaml" "$a/estimate/"
docker run --rm --user "$(id -u):$(id -g)" -v "$a/estimate:/run/bigbrotr" -w /run/bigbrotr "$IMAGE" init --yes --json > "$a/init.json" 2> "$a/init.err" \
  || acc_fail "init --yes --json exited $?"
jq -e '.format == "bigbrotr.init/1" and .ok == true' "$a/init.json" > /dev/null || acc_fail "init --yes --json printed no bigbrotr.init/1"
for g in encrypted app social other total; do
  # "# bytes: <group> <share> <bytes per event> <of large contents>" (docs/spec/census.md#seeds)
  line=$(printf '%s\n' "$seeds" | sed -n "s/^# bytes: $g \([0-9.]*\) \([0-9.]*\)\( [0-9]*\)\{0,1\}\$/\1 \2/p")
  [ -n "$line" ] || acc_fail "the header of config/seeds.txt has no line '# bytes: $g'"
  share=$(jq -r --arg g "$g" 'if $g == "total" then 1 else .estimate.event_share[$g] // "null" end' "$a/init.json")
  [ "$share" != null ] || acc_fail "init/1 has no estimate.event_share.$g"
  # A group over 1% of the events by either number is compared, so a wrong share hides none.
  if awk -v s="$share" -v h="${line% *}" 'BEGIN { exit !(s > 0.01 || h > 0.01) }'; then
    check "$(jq -r --arg g "$g" '.estimate.bytes_per_event[$g] // "null"' "$a/init.json")" == "${line#* }" "estimate.bytes_per_event.$g of init/1 against the seeds"
  fi
done

install install-empty
up "$DIR" clickhouse postgres
check "$(ch "$DIR" "SELECT count() FROM system.tables WHERE database NOT IN ('system', 'information_schema', 'INFORMATION_SCHEMA') AND NOT is_temporary")" == 0 \
  "ClickHouse tables before migrate"
check "$(pg "$DIR" "SELECT count(*) FROM pg_class AS c JOIN pg_namespace AS n ON n.oid = c.relnamespace
  WHERE n.nspname NOT IN ('pg_catalog', 'information_schema') AND n.nspname NOT LIKE 'pg_toast%'")" == 0 "PostgreSQL relations before migrate"
code=0; run_migrate "$DIR" > "$DIR/migrate.out" || code=$?
[ "$code" = 0 ] || { tail -n 20 "$DIR/migrate.out" >&2; acc_fail "migrate on empty engines exited $code (124: no end in 1,800 s)"; }
ledger_equal "$DIR"
for e in clickhouse postgres; do
  check "$(git ls-tree --name-only "$c" "migrations/$e/" | grep -cE '/[0-9]{4}_[^/]*\.sql$' || true)" == 1 "files of tables in migrations/$e/"
done
check "$(ch "$DIR" "SELECT count() FROM bigbrotr.schema_migrations")" == 1 "rows of the ClickHouse ledger"
check "$(pg "$DIR" "SELECT count(*) FROM schema_migrations")" == 1 "rows of the PostgreSQL ledger"
running=$(cd "$DIR" && docker compose ps -a --format '{{.Service}} {{.State}}' | awk '$2 != "exited" && $2 != "created" && $2 != "dead" { print $1 }' | sort | paste -sd' ' -)
[ "$running" = "clickhouse postgres" ] || acc_fail "doctor must run with only the engines up; up: $running"
code=0; bb "$DIR" doctor --json > "$DIR/doctor.json" 2> "$DIR/doctor.err" || code=$?
{ [ "$code" = 0 ] && jq -e '.format | startswith("bigbrotr.doctor/")' "$DIR/doctor.json" > /dev/null; } \
  || { tail -n 20 "$DIR/doctor.err" >&2; acc_fail "doctor exited $code with only the engines up: $(jq -c .findings "$DIR/doctor.json")"; }
down_all
echo "$ACC_NAME: the estimate, the schema on empty engines and doctor pass"

# 2. A clean host.
docker run -d --privileged --name "$h" -e DOCKER_TLS_CERTDIR= -v "$h:/var/lib/docker" --entrypoint sh docker:28-dind \
  -c 'addgroup -S docker 2> /dev/null; adduser -D -u 1000 op; addgroup op docker; exec dockerd-entrypoint.sh' > /dev/null \
  || acc_fail "the clean host (docker:28-dind) did not start"
on() { docker exec -u op -w /srv/bb "$h" "$@"; }   # a command as op in the install folder of the clean host
for _ in $(seq 60); do docker exec -u op "$h" docker info > /dev/null 2>&1 && break; sleep 2; done
docker exec -u op "$h" sh -c 'id -u; id -Gn' | tr '\n' ' ' | grep -qE '^[1-9][0-9]* .*\bdocker\b' \
  || acc_fail "op on the clean host is root or not in the group docker, or its Docker does not answer"
[ -z "$(docker exec -u op "$h" docker image ls -q)" ] || acc_fail "the image cache of the clean host is not empty"
docker exec "$h" sh -c "mkdir -p /srv/bb && chown op /srv/bb"
docker cp "$CANDIDATE/compose.yaml" "$h:/srv/bb/compose.yaml" && docker exec "$h" chown op /srv/bb/compose.yaml
on sh -c "docker run --rm --user \"\$(id -u):\$(id -g)\" -v \"\$PWD:/run/bigbrotr\" -w /run/bigbrotr '$IMAGE' init --yes" > "$a/init.out" 2>&1 \
  || { tail -n 20 "$a/init.out" >&2; acc_fail "init --yes on the clean host failed"; }
[ "$(on docker image ls -q | sort -u)" = "$(on docker image inspect -f '{{.Id}}' "$IMAGE" | cut -c8-19)" ] \
  || acc_fail "before docker compose up the clean host holds other images than the one of init: $(on docker image ls --format '{{.Repository}}:{{.Tag}}' | paste -sd' ' -)"
{ on ./bigbrotr config check > /dev/null && on docker compose up -d --wait > /dev/null 2>&1; } \
  || acc_fail "the stack on the clean host did not start (config check, docker compose up -d --wait)"
data=$(on sed -n 's/^BIGBROTR_DATA=//p' .env | tail -n 1)
[ -n "$data" ] || acc_fail ".env on the clean host names no BIGBROTR_DATA"
for d in clickhouse postgres; do
  [ "$(on stat -c %u "$data/$d")" = 1000 ] || acc_fail "the data folder $data/$d does not belong to op"
done
printf '%s\n' "$seeds" | sed -n 's/^\(wss\{0,1\}:\/\/[^ #]*\).*/\1/p' | head -n 4 > "$a/oracle-relays.txt"
python3 "$ORACLE/oracle.py" listen --relays "$a/oracle-relays.txt" --count 4 --seconds 3300 --out "$a/oracle" > "$a/oracle.out" 2>&1 &
sleep 3600
wait
on ./bigbrotr config check > /dev/null || acc_fail "config check exited $? after 1 h of collect"
on ./bigbrotr doctor > "$a/doctor.out" || acc_fail "doctor exited $? after 1 h of collect"

# The event to look up: the first one that both sockets of the oracle got within 2 s, from minute 10 on, valid, not
# over the limits of size, of a kind that every installation stores whole, inside a live session of its relay, and in
# the record of that relay by the script's own SQL.
CH="docker exec -i -u op -w /srv/bb $h sh -c 'CLICKHOUSE_PASSWORD=\$(cat secrets/ch_admin) exec docker compose exec -T -e CLICKHOUSE_PASSWORD clickhouse clickhouse-client --user admin \"\$@\"' sh"
pick=$(CH=$CH python3 - "$a/oracle" <<'EOF'
import json, os, sys, time
sys.path.insert(0, "tests/acceptance/oracle")
from oracle import valid, canonical_size, norm, quote, sql, load_log, pairs_of, MAX_EVENT, MAX_MESSAGE, NOTHING, RELAYS, DB
log = sys.argv[1]
done = load_log(log)[0]
events = {}
for line in open(os.path.join(log, "events.jsonl")):
    e = json.loads(line)["event"]
    events[e.get("id")] = e
skip = {4, 13, 445, 1059, 1234, 7374, 7375, 7376, 10013, 17375, 30024, 31234, 78, 30078}
cands = []
for p in sorted(pairs_of(log), key=lambda p: p.time):
    url, eid, t, created, k = p.url, p.id, p.time, p.created, p.kind
    if not p.agreed or not done["start_ms"] + 600000 <= t <= done["start_ms"] + 3300000 or k in skip \
            or 20000 <= k < 30000 or p.size > MAX_MESSAGE or eid not in events or not valid(events[eid]) \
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
on ./bigbrotr event "$id" --json > "$a/event.json" || acc_fail "event $id --json exited $?"
jq -e --arg id "$id" --arg pk "$pubkey" --argjson k "$kind" --argjson c "$created" --arg sig "$sig" \
  '.format == "bigbrotr.event/1" and .event.id == $id and .event.pubkey == $pk and .event.kind == $k
   and .event.created_at == $c and .event.sig == $sig
   and (.presence | .served + .announced + .absent + .unknown == .relays and .served >= 1)' "$a/event.json" > /dev/null \
  || acc_fail "event $id --json is not that event with its presence"
# The relay that gave the event to the oracle is `served`: on the first page of `event`, or, when that page is full, in
# bb.sightings_of as reader (a row with the method neg is `announced`).
on ./bigbrotr event "$id" > "$a/event.txt" || acc_fail "event $id exited $?"
if ! awk -v u="$url" '{ r = tolower($1); sub(/\/+$/, "", r) } r == u && $2 == "served" { f = 1 } END { exit !f }' "$a/event.txt"; then
  [ "$(awk '$1 ~ /^wss?:\/\// && ($2 == "served" || $2 == "announced")' "$a/event.txt" | wc -l)" -ge 100 ] \
    || acc_fail "event $id does not list $url, where the oracle got it, as served"
  on ./bigbrotr sql "SELECT relay, method, import_id FROM bb.sightings_of(id = '$id')" --json > "$a/sightings-of.json" || acc_fail "sql exited $?"
  jq -e --arg u "$url" '.format == "bigbrotr.sql/1" and any(.items[]; (if type == "object" then [.relay, .method, .import_id] else . end)
      | (.[0] | ascii_downcase | sub("/+$"; "")) == $u and .[1] != "neg" and .[2] == null)' "$a/sightings-of.json" > /dev/null \
    || acc_fail "neither event nor bb.sightings_of lists $url, where the oracle got $id, as served"
fi
on ./bigbrotr sql "SELECT id, currentUser() AS user FROM bb.events WHERE kind = $kind AND created_at = $created AND id = '$id'" --json > "$a/sql.json" \
  || acc_fail "sql exited $?"
jq -e --arg id "$id" '.format == "bigbrotr.sql/1" and (.items | length) == 1
  and (.items[0] | if type == "object" then [.id, .user] else . end) == [$id, "reader"]' "$a/sql.json" > /dev/null \
  || acc_fail "sql does not return $id from bb.events as the user reader: $(head -c 300 "$a/sql.json")"
echo "$ACC_NAME: a person who is not root has an archive that works after 1 h"

# 3. The images beside BigBrotr and the engines, on arm64.
[ -e /proc/sys/fs/binfmt_misc/qemu-aarch64 ] \
  || acc_fail "no arm64 emulation on this host (docker run --privileged --rm tonistiigi/binfmt --install arm64)"
images=$(sed -n 's/^ *image: *\([^ #]*\).*/\1/p' "$CANDIDATE/compose.yaml" | sort -u)
[ -n "$images" ] || acc_fail "the compose.yaml of the build names no image"
for img in $images; do
  docker pull -q --platform linux/arm64 "$img" > /dev/null 2>&1 || acc_fail "$img has no form for arm64"
  [ "$(docker image inspect --platform linux/arm64 --format '{{.Os}}/{{.Architecture}}' "$img" 2> /dev/null)" = linux/arm64 ] \
    || acc_fail "the pull of $img gave no linux/arm64"
  case $img in "$IMAGE"|clickhouse/*|postgres:*) continue ;; esac   # the hosted job starts these on arm64
  n="$arm-$(echo "$img" | cksum | cut -d' ' -f1)"
  docker run -d --platform linux/arm64 --name "$n" "$img" > /dev/null || acc_fail "$img does not start on arm64"
  sleep 15
  st=$(docker inspect --format '{{.State.Status}} {{.State.ExitCode}}' "$n")
  case $st in "running "*|"exited 0") ;; *) docker logs --tail 5 "$n" >&2 || true; acc_fail "$img is '$st' on arm64 after 15 s" ;; esac
done
echo "$ACC_NAME: each image has a form for arm64 that starts"
