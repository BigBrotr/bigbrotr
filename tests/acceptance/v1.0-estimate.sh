#!/bin/sh
# v1.0 exit, row 4 of docs/EXIT.md#v1.0: the estimate check. In the 7-day run of row 2 (v1.0-run7d.sh, run folder
# /work/staging/run7d) on the staging stack (project bigbrotr-staging), the bytes per event of each kind group whose
# share of the events is over 1%, and the bytes per event in total, measured by the definition of
# docs/spec/data.md#kind-group-ids, are each inside the range that `init` prints, or within +-30% of its middle (start
# value; docs/spec/deploy.md#sizing). The high end is `estimate.bytes_per_event` of `init --yes --json`; the low end is
# that number without the content above 16 KiB, the fourth number of the `# bytes:` line of config/seeds.txt of the
# commit under test. A group with no such content has one number, and its rule is +-30% of it. Run it after the 7-day run.
# The run must count for the commit under test: RUN_COMMIT is an ancestor with the same record path (run_commit).
# What init gives: `init --yes --json` of the build of the commit under test (the image of the CI artefact
# `candidate`), in an empty temporary folder; staging runs the default levels (docs/spec/census.md#seeds), so the
# defaults are its answers: the script checks that the levels of the staging bigbrotr.toml (`[collect] default` and
# the table `[collect.kinds]`, read with Python's tomllib; an absent key is its default) equal those of the
# bigbrotr.toml that `init --yes` wrote. The keys: estimate.bytes_per_event.{encrypted, app, social, other, total}.
# What was stored, by the script's own SQL on the staging ClickHouse (as admin, through the install folder of the
# project bigbrotr-staging: the label com.docker.compose.project.working_dir of its collect container) (docs/spec/data.md#kind-group-ids):
# - the groups: encrypted (the list of docs/spec/config.md#encrypted: 4, 13, 445, 1059, 1234, 7374-7376, 10013,
#   17375, 30024, 31234), app (30078, 1000, 334), social (0, 1, 3, 5, 6, 7, 9735, 10002), other (every other kind);
#   the events of the run are the rows of `events` whose insert day `ins` is a whole UTC day inside the run (the
#   partial first and last days are left out); each group's rows are
#   copied into a scratch table with the DDL of `events` (SHOW CREATE TABLE bigbrotr.events), merged with OPTIMIZE
#   FINAL; its bytes per event = sum(bytes_on_disk) of its active parts / its rows; its share = its rows / the rows
#   of the run;
# - total: sum(bytes_on_disk) of the active parts of every table of the database bigbrotr / the distinct events.
# The script only reads staging: SELECT and SHOW, no CREATE, INSERT or OPTIMIZE there, so no check of a run
# (no_insert_rejected reads system.query_log of staging) sees a query of its own. The scratch table lives in a scratch
# ClickHouse of its own: a container of the image that staging's clickhouse runs (the same engine, so the same bytes
# for the same DDL), with no network (--network none) and no port, removed at the end with its data. The rows go from a
# SELECT on staging to an INSERT in the scratch server through a pipe in the Native format.
# Tools: docker, docker compose, jq, gh, git, python3.
set -eu
ACC_NAME=v1.0-estimate
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need docker "docker compose" jq gh git python3
P=bigbrotr-staging
RUN_LOG=/work/staging/run7d

test -s "$RUN_LOG/RUN_START" || acc_fail "no $RUN_LOG/RUN_START: the 7-day run of row 2 (v1.0-run7d.sh) has not run"
start=$(cat "$RUN_LOG/RUN_START")
cid=$(docker compose -p "$P" ps -q collect 2> /dev/null | head -n 1)
[ -n "$cid" ] || acc_fail "no collect service on the staging stack: the 7-day run did not happen"
DIR=$(docker inspect -f '{{index .Config.Labels "com.docker.compose.project.working_dir"}}' "$cid")
{ [ -d "$DIR" ] && [ -s "$DIR/secrets/ch_admin" ]; } || acc_fail "the install folder '$DIR' of $P has no secrets/ch_admin"
run_commit "$RUN_LOG"
candidate ""
image=$IMAGE

dir=$(mktemp -d)
scratch="acc-estimate-$$"
cleanup() { docker rm -f -v "$scratch" > /dev/null 2>&1 || true; rm -rf "$dir"; }
trap cleanup EXIT
docker run --rm --user "$(id -u):$(id -g)" -v "$dir:/work" -w /work "$image" init --yes --json \
  > "$dir/init.json" 2> "$dir/init.err" || { tail -n 5 "$dir/init.err" >&2; acc_fail "init --yes --json failed"; }
jq -e '.format == "bigbrotr.init/1" and ([.estimate.bytes_per_event | (.encrypted, .app, .social, .other, .total)
  | type == "number"] | all)' "$dir/init.json" > /dev/null \
  || acc_fail "bigbrotr.init/1 has no number in estimate.bytes_per_event for each of encrypted, app, social, other, total"
test -s "$dir/bigbrotr.toml" || acc_fail "init --yes --json wrote no bigbrotr.toml"
test -s "$DIR/bigbrotr.toml" || acc_fail "no bigbrotr.toml of the staging stack at $DIR/bigbrotr.toml"
python3 -c 'import sys, tomllib
def levels(p):
    c = tomllib.load(open(p, "rb")).get("collect", {})
    return {"default": c.get("default", "full"), "kinds": c.get("kinds", {})}
a, b = levels(sys.argv[1]), levels(sys.argv[2])
print("levels of staging: %s; of init --yes: %s" % (a, b))
sys.exit(0 if a == b else 1)' "$DIR/bigbrotr.toml" "$dir/bigbrotr.toml" \
  || acc_fail "the staging bigbrotr.toml does not run the default levels of init --yes: the estimate is of other answers"

d0=$((start / 86400000 + 1)); d1=$(((start + 7 * 86400000) / 86400000))  # whole days: d0 <= ins < d1
run_rows=$(ch "$DIR" "SELECT count() FROM bigbrotr.events FINAL WHERE ins >= $d0 AND ins < $d1")
[ "$run_rows" -gt 0 ] || acc_fail "no event with an insert day in the 7 days of the run"
# The scratch server: the ClickHouse image of staging, its own container and data, no network.
ch_image=$(docker inspect -f '{{.Config.Image}}' "$(docker compose -p "$P" ps -q clickhouse | head -n 1)" 2> /dev/null) \
  || acc_fail "no clickhouse service on the staging stack"
docker run -d --name "$scratch" --network none --ulimit nofile=262144:262144 "$ch_image" > /dev/null || acc_fail "the scratch ClickHouse ($ch_image) does not start"
sch() { docker exec "$scratch" clickhouse-client --query "$1" < /dev/null; }       # a statement in the scratch server
sin() { docker exec -i "$scratch" clickhouse-client --query "$1"; }               # an INSERT that reads stdin
i=0
until sch "SELECT 1" > /dev/null 2>&1; do i=$((i + 1)); [ $i -le 60 ] || acc_fail "the scratch ClickHouse does not answer after 60 s"; sleep 1; done
# The DDL of events on staging, in the scratch database bb_estimate; a storage policy of staging is not in the scratch
# server, and it changes where the parts are, not their bytes.
ch "$DIR" "SHOW CREATE TABLE bigbrotr.events FORMAT TSVRaw" > "$dir/events.sql" || acc_fail "SHOW CREATE TABLE bigbrotr.events failed"
sed -i -e '1s/^CREATE TABLE bigbrotr\.events\b/CREATE TABLE bb_estimate.g/' -e "s/storage_policy = '[^']*', *//" \
  -e "s/, *storage_policy = '[^']*'//" -e "s/SETTINGS *storage_policy = '[^']*'//" "$dir/events.sql"
grep -q '^CREATE TABLE bb_estimate.g' "$dir/events.sql" || acc_fail "SHOW CREATE TABLE bigbrotr.events gave no CREATE TABLE bigbrotr.events"
sch "CREATE DATABASE bb_estimate" || acc_fail "CREATE DATABASE in the scratch ClickHouse failed"
group() {  # group NAME KINDS-CONDITION: prints "NAME rows bytes"
  sch "$(cat "$dir/events.sql")" || acc_fail "the DDL of events does not run in the scratch ClickHouse"
  rm -f "$dir/select.failed"
  { ch "$DIR" "SELECT * FROM bigbrotr.events FINAL WHERE ins >= $d0 AND ins < $d1 AND ($2) FORMAT Native" || : > "$dir/select.failed"; } \
    | sin "INSERT INTO bb_estimate.g FORMAT Native" || acc_fail "the copy of the $1 events into the scratch ClickHouse failed"
  [ ! -e "$dir/select.failed" ] || acc_fail "the SELECT of the $1 events on staging failed"
  sch "OPTIMIZE TABLE bb_estimate.g FINAL" || acc_fail "OPTIMIZE FINAL in the scratch ClickHouse failed"
  echo "$1 $(sch "SELECT sum(rows), sum(bytes_on_disk) FROM system.parts
    WHERE database = 'bb_estimate' AND table = 'g' AND active FORMAT TSV")"
  sch "DROP TABLE bb_estimate.g SYNC"
}
enc="kind IN (4, 13, 445, 1059, 1234, 7374, 7375, 7376, 10013, 17375, 30024, 31234)"
app="kind IN (30078, 1000, 334)"
soc="kind IN (0, 1, 3, 5, 6, 7, 9735, 10002)"
{
  group encrypted "$enc"
  group app "$app"
  group social "$soc"
  group other "NOT ($enc) AND NOT ($app) AND NOT ($soc)"
} > "$dir/stored.txt"
total=$(ch "$DIR" "SELECT (SELECT sum(bytes_on_disk) FROM system.parts WHERE database = 'bigbrotr' AND active)
  / (SELECT uniqExact(id) FROM bigbrotr.events)")

commit=$(sha) || exit 1
seeds=$(git show "$commit:config/seeds.txt" 2> /dev/null | awk '/^# bytes: / { print $3, $4, $5, $6 + 0; next } !/^#/ { exit }') || seeds=""
[ "$(echo "$seeds" | wc -l)" -eq 5 ] || acc_fail "config/seeds.txt of $commit has not five '# bytes:' lines"
large() {  # large NAME: the bytes per event of large contents of a group; of the total, by the shares of the groups
  echo "$seeds" | awk -v g="$1" '$1 != "total" { sum += $2 * $4 } $1 == g { own = $4 } END { printf "%.1f", g == "total" ? sum : own }'
}
judge() {  # judge NAME STORED INIT: prints the numbers; false when STORED is outside
  awk -v g="$1" -v b="$2" -v high="$3" -v large="$(large "$1")" 'BEGIN {
    low = high - large; middle = (low + high) / 2
    printf "  %s: %.0f B per event stored, %.0f to %.0f B by init (%.3f of the middle)\n", g, b, low, high, b / middle
    exit !((b >= low && b <= high) || (b >= 0.7 * middle && b <= 1.3 * middle)) }'
}
echo "$ACC_NAME: init of $image; the events of the whole days of the run ($((d1 - d0)) days): $run_rows"
bad=0
while read -r g rows bytes; do
  init=$(jq -r --arg g "$g" '.estimate.bytes_per_event[$g]' "$dir/init.json")
  if [ "${rows:-0}" -eq 0 ] || [ $((rows * 100)) -le "$run_rows" ]; then
    echo "  $g: ${rows:-0} events, 1% of the run or less: not checked"; continue
  fi
  echo "  $g: $rows events"
  judge "$g" "$(awk -v b="$bytes" -v n="$rows" 'BEGIN { print b / n }')" "$init" || bad=1
done < "$dir/stored.txt"
init=$(jq -r '.estimate.bytes_per_event.total' "$dir/init.json")
judge total "$total" "$init" || bad=1
[ "$bad" = 0 ] || acc_fail "a kind group over 1% of the events, or the total, is outside the range of init and more than 30% from its middle"
echo "$ACC_NAME: every kind group over 1% and the total are in the range of init, or within 30% of its middle"
