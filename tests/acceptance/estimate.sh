#!/bin/sh
# Is the size that `init` names the size that the record has? The bytes of an event, by the definition of
# docs/spec/data.md#kind-group-ids, for each kind group with over 1% of the events of a run and for the whole record:
# inside the range that `init --yes --json` prints, or within 30% of its middle (docs/spec/deploy.md#sizing).
#   sh tests/acceptance/estimate.sh [LENGTH] [FOLDER]   after that run of run.sh (default 7d)
# A run shorter than 7 days is reported, not judged: its day is not a whole one.
# Staging is only read. The events of the run go into a ClickHouse of the same image with no network, one group at a
# time, and are merged there: ACC_WORK needs no space, the data folder of Docker that of the largest group, twice.
# Tools: docker, docker compose, jq, gh, git, python3.
set -eu
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need docker "docker compose" jq gh git python3
length=${1:-7d}
staging "${2:-}"; ran "$length"
# shellcheck disable=SC2119 # the artefact of the commit under test
candidate

w="$ACC_WORK/estimate"; x=acc-estimate-ch
cleanup() { docker rm -f -v "$x" > /dev/null 2>&1 || true; }
cleanup; trap cleanup EXIT
rm -rf "$w"; mkdir -p "$w"
docker run --rm --user "$(id -u):$(id -g)" -v "$w:/run/bigbrotr" -w /run/bigbrotr "$IMAGE" init --yes --json > "$w/init.json" 2> "$w/init.err" \
  || { tail -n 5 "$w/init.err" >&2; acc_fail "init --yes --json failed"; }
jq -e '.format == "bigbrotr.init/1" and (.estimate | [.bytes_per_event_low, .bytes_per_event]
  | map([.encrypted, .app, .social, .other, .total]) | transpose
  | all((map(type) == ["number", "number"]) and .[0] > 0 and .[0] <= .[1]))' "$w/init.json" > /dev/null \
  || acc_fail "init/1 has no range of bytes per event for each of encrypted, app, social, other and total: $(jq -c .estimate "$w/init.json")"
# The defaults are the answers of staging only when staging keeps what they keep.
python3 -c 'import sys, tomllib
def levels(p):
    c = tomllib.load(open(p, "rb")).get("collect", {})
    return c.get("default", "full"), c.get("kinds", {}), c.get("content_max", "none")
a, b = levels(sys.argv[1]), levels(sys.argv[2])
sys.exit(None if a == b else "the levels are %s, those of init --yes %s" % (a, b))' "$DIR/bigbrotr.toml" "$w/bigbrotr.toml" \
  || acc_fail "the stack does not keep what init --yes keeps, so the estimate is of another record"

if [ "$length" = 7d ]; then days="insert_day > $((START / 86400000)) AND insert_day < $(((START + 604800000) / 86400000))"   # the whole UTC days
else days="insert_day BETWEEN $((START / 86400000)) AND $(($(tail -n 1 "$RUN/status.jsonl" | jq .t) / 86400))"; fi
events=$(ch "$DIR" "SELECT count() FROM bigbrotr.events FINAL WHERE $days")
check "$events" ">" 0 "events of the days of the run"

docker run -d --name "$x" --network none --memory 8g --ulimit nofile=262144:262144 \
  "$(docker inspect -f '{{.Config.Image}}' "$(cid "$DIR" clickhouse)")" > /dev/null \
  || acc_fail "the second ClickHouse does not start"
est() { docker exec -i "$x" clickhouse-client --query "$1"; }
i=0; until est "SELECT 1" < /dev/null > /dev/null 2>&1; do i=$((i + 1)); [ $i -le 60 ] || acc_fail "the second ClickHouse does not answer after 60 s"; sleep 1; done
# The table of staging, on the one disk of this server. The search text and its index are not in the bytes of an event:
# init counts them by themselves (docs/spec/config.md#search-cost).
ch "$DIR" "SHOW CREATE TABLE bigbrotr.events FORMAT TSVRaw" | sed -e '1s/^CREATE TABLE bigbrotr\.events\b/CREATE TABLE est.events/' \
  -e "s/storage_policy = '[^']*', *//; s/, *storage_policy = '[^']*'//; s/SETTINGS *storage_policy = '[^']*'//" > "$w/events.sql"
{ est "CREATE DATABASE est" < /dev/null && est "$(cat "$w/events.sql")" < /dev/null && est "ALTER TABLE est.events DROP INDEX IF EXISTS search_text" < /dev/null \
  && est "ALTER TABLE est.events DROP COLUMN IF EXISTS search_text" < /dev/null; } || acc_fail "the table events of staging cannot be made in the second ClickHouse"

judge() {  # judge GROUP BYTES EVENTS
  jq -r --arg g "$1" '.estimate | "\(.bytes_per_event_low[$g]) \(.bytes_per_event[$g])"' "$w/init.json" | awk -v g="$1" -v b="$2" -v n="$3" '{
    v = b / n; m = ($1 + $2) / 2
    printf "  %s: %.0f bytes for each of %d events; init says %.0f to %.0f (%.3f of the middle)\n", g, v, n, $1, $2, v / m
    exit !((v >= $1 && v <= $2) || (v >= 0.7 * m && v <= 1.3 * m)) }' || bad="$bad $1"
}
bad=""
while IFS='|' read -r g kinds; do
  est "TRUNCATE TABLE est.events" < /dev/null || acc_fail "the second ClickHouse cannot empty its table"
  rm -f "$w/failed"
  { ch "$DIR" "SELECT * FROM bigbrotr.events FINAL WHERE $days AND $kinds FORMAT Native" || : > "$w/failed"; } | est "INSERT INTO est.events FORMAT Native" \
    || acc_fail "the events of the group $g do not go into the second ClickHouse"
  [ ! -e "$w/failed" ] || acc_fail "the events of the group $g cannot be read"
  est "OPTIMIZE TABLE est.events FINAL" < /dev/null || acc_fail "OPTIMIZE FINAL failed for the group $g"
  est "SELECT sum(rows), sum(bytes_on_disk) FROM system.parts WHERE database = 'est' AND table = 'events' AND active FORMAT TSV" < /dev/null > "$w/$g.tsv"
  read -r rows bytes < "$w/$g.tsv"
  if [ $((rows * 100)) -le "$events" ]; then echo "  $g: $rows events, 1% or less: not judged"; else judge "$g" "$bytes" "$rows"; fi
done <<'END'
encrypted|kind IN (4, 13, 445, 1059, 1234, 7374, 7375, 7376, 10013, 17375, 30024, 31234)
app|kind IN (30078, 1000, 334)
social|kind IN (0, 1, 3, 5, 6, 7, 9735, 10002)
other|kind NOT IN (4, 13, 445, 1059, 1234, 7374, 7375, 7376, 10013, 17375, 30024, 31234, 30078, 1000, 334, 0, 1, 3, 5, 6, 7, 9735, 10002)
END
ch "$DIR" "SELECT (SELECT sum(bytes_on_disk) FROM system.parts WHERE database = 'bigbrotr' AND active AND NOT match(table, '$WORKING_TABLES'))
    - (SELECT sum(data_compressed_bytes) FROM system.data_skipping_indices WHERE database = 'bigbrotr' AND name = 'search_text')
    - (SELECT sum(data_compressed_bytes) FROM system.columns WHERE database = 'bigbrotr' AND name = 'search_text'),
    (SELECT uniqExact(id) FROM bigbrotr.events) FORMAT TSV" > "$w/total.tsv" || acc_fail "the bytes of the record cannot be read"
read -r bytes rows < "$w/total.tsv"
judge total "$bytes" "$rows"
if [ "$length" != 7d ]; then echo "$ACC_NAME: reported, not judged: the run is of $length"; exit 0; fi
[ -z "$bad" ] || acc_fail "outside the range of init, and over 30% from its middle:$bad"
echo "$ACC_NAME: the estimate of init holds for $events events"
