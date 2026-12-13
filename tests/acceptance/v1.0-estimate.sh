#!/bin/sh
# v1.0 exit, row 4 of docs/EXIT.md#v1.0: the estimate check. In the 7-day run of row 2 (v1.0-run7d.sh, run folder
# /work/staging/run7d) on the staging stack (project bigbrotr-staging), the bytes per event of each kind group whose
# share of the events is over 1%, and the bytes per event in total, measured by the definition of
# docs/spec/data.md#kind-group-ids, are each within +-30% of `estimate.bytes_per_event` of `init --yes --json`
# (start value; docs/spec/cli.md#init). Run it after the 7-day run.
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
#   copied into a scratch table with the DDL of `events` (database bb_estimate, dropped at the end; no product table
#   changes), merged with OPTIMIZE FINAL; its bytes per event = sum(bytes_on_disk) of its active parts / its rows; its
#   share = its rows / the rows of the run;
# - total: sum(bytes_on_disk) of the active parts of every table of the database bigbrotr / the distinct events.
# Tools: docker compose, jq, gh, git, python3.
set -eu
ACC_NAME=v1.0-estimate
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need "docker compose" jq gh git python3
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
cleanup() { ch "$DIR" "DROP DATABASE IF EXISTS bb_estimate" > /dev/null 2>&1 || true; rm -rf "$dir"; }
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
ch "$DIR" "DROP DATABASE IF EXISTS bb_estimate SYNC"
ch "$DIR" "CREATE DATABASE bb_estimate"
group() {  # group NAME KINDS-CONDITION: prints "NAME rows bytes"
  ch "$DIR" "CREATE TABLE bb_estimate.g AS bigbrotr.events"
  ch "$DIR" "INSERT INTO bb_estimate.g SELECT * FROM bigbrotr.events FINAL WHERE ins >= $d0 AND ins < $d1 AND ($2)"
  ch "$DIR" "OPTIMIZE TABLE bb_estimate.g FINAL"
  echo "$1 $(ch "$DIR" "SELECT sum(rows), sum(bytes_on_disk) FROM system.parts
    WHERE database = 'bb_estimate' AND table = 'g' AND active FORMAT TSV")"
  ch "$DIR" "DROP TABLE bb_estimate.g SYNC"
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

echo "$ACC_NAME: init of $image; the events of the whole days of the run ($((d1 - d0)) days): $run_rows"
bad=0
while read -r g rows bytes; do
  init=$(jq -r --arg g "$g" '.estimate.bytes_per_event[$g]' "$dir/init.json")
  if [ "${rows:-0}" -eq 0 ] || [ $((rows * 100)) -le "$run_rows" ]; then
    echo "  $g: ${rows:-0} events, 1% of the run or less: not checked"; continue
  fi
  r=$(awk -v b="$bytes" -v n="$rows" -v i="$init" 'BEGIN { printf "%.3f", b / n / i }')
  echo "  $g: $rows events, $(awk -v b="$bytes" -v n="$rows" 'BEGIN { printf "%.0f", b / n }') B per event stored, $init B by init (ratio $r)"
  awk -v r="$r" 'BEGIN { exit !(r >= 0.7 && r <= 1.3) }' || bad=1
done < "$dir/stored.txt"
init=$(jq -r '.estimate.bytes_per_event.total' "$dir/init.json")
r=$(awk -v t="$total" -v i="$init" 'BEGIN { printf "%.3f", t / i }')
echo "  total: $(awk -v t="$total" 'BEGIN { printf "%.0f", t }') B per event stored, $init B by init (ratio $r)"
awk -v r="$r" 'BEGIN { exit !(r >= 0.7 && r <= 1.3) }' || bad=1
[ "$bad" = 0 ] || acc_fail "a kind group over 1% of the events, or the total, is outside +-30% of estimate.bytes_per_event"
echo "$ACC_NAME: every kind group over 1% and the total are within +-30% of init"
