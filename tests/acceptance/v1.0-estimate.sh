#!/bin/sh
# v1.0 exit, row 4 of docs/EXIT.md#v1.0: the estimate check (docs/spec/data.md#kind-groups, config.md#init-files,
# deploy.md#sizing). In the 7-day run of row 2 (v1.0-run7d.sh; RUN_LOG names its folder), the bytes per event of each
# kind group that holds over 1% of the events, and the bytes per event in total, are each within +-30% of what `init`
# printed (start value). Run it after the 7-day run, on the staging stack (project bigbrotr-staging).
# What init printed: `init --yes --json` of the staging build, with the answers of the staging install (the line
# "# same file: bigbrotr init --yes ..." of its bigbrotr.toml, TOML), run in a temporary folder. The document
# bigbrotr.init/1 has no field list in docs/spec/cli.md#init: this script reads the total from .estimate.bytes_per_event
# and the groups from .estimate.kind_groups[] (.name, .bytes_per_event), and fails with one line when they are absent.
# What was stored, by the script's own SQL on the staging ClickHouse:
# - groups (the rows of the table of data.md#kind-groups): encrypted (the list of config.md#encrypted), dm-giftwrap
#   (4, 1059), application (30078, 1000, 334), social (0, 1, 3, 5, 6, 7, 9735, 10002), reactions (7), ephemeral
#   (20000-29999). The events of the run are the rows of `events` whose insert day `ins` is a day of the run. Each
#   group's rows are copied into a table of the same definition in a scratch database (bb_estimate, dropped at the end;
#   no product table changes), merged with OPTIMIZE FINAL; its bytes per event = bytes on disk of its active parts /
#   its rows; its share = its rows / the rows of the run;
# - total: the bytes on disk of every active part of the database bigbrotr (record, locators, statistics) / the events
#   of the record.
set -eu
P=${P:-bigbrotr-staging}
CH=${CH:-docker compose -p $P exec -T clickhouse clickhouse-client --user bigbrotr --password bigbrotr}
TOML=${TOML:-/work/staging/current/bigbrotr.toml}
RUN_LOG=${RUN_LOG:-/work/staging/run7d}
fail() { echo "v1.0-estimate: $*" >&2; exit 1; }

test -s "$RUN_LOG/RUN_START" || fail "no $RUN_LOG/RUN_START: the 7-day run of row 2 (v1.0-run7d.sh) has not run"
start=$(cat "$RUN_LOG/RUN_START")
cid=$(docker compose -p "$P" ps -q collect 2> /dev/null || true)
[ -n "$cid" ] || fail "no collect service on the staging stack: the 7-day run did not happen"
image=$(docker inspect --format '{{.Config.Image}}' "$cid")
test -s "$TOML" || fail "no staging bigbrotr.toml at $TOML"
flags=$(sed -n 's/^# same file: bigbrotr init --yes *//p' "$TOML" | head -n 1)
grep -q '^# same file: bigbrotr init --yes' "$TOML" || fail "$TOML has no line '# same file: bigbrotr init --yes': init did not write it"

dir=$(mktemp -d)
cleanup() { $CH --query "DROP DATABASE IF EXISTS bb_estimate" < /dev/null > /dev/null 2>&1 || true; rm -rf "$dir"; }
trap cleanup EXIT
# shellcheck disable=SC2086 # the answers are separate flags
docker run --rm --user "$(id -u):$(id -g)" -v "$dir:/work" -w /work "$image" init --yes --force --json $flags \
  > "$dir/init.json" 2> "$dir/init.err" || { tail -n 5 "$dir/init.err" >&2; fail "init --yes --json $flags failed"; }
jq -e '.format == "bigbrotr.init/1" and (.estimate.bytes_per_event | type) == "number"
  and (.estimate.kind_groups | type) == "array"' "$dir/init.json" > /dev/null \
  || fail "bigbrotr.init/1 has no .estimate.bytes_per_event and .estimate.kind_groups: what init printed cannot be read"
jq -r '.estimate.kind_groups[] | "\(.name) \(.bytes_per_event)"' "$dir/init.json" > "$dir/init-groups.txt"
init_total=$(jq -r '.estimate.bytes_per_event' "$dir/init.json")

d0=$((start / 86400000)); d1=$((d0 + 7))
run_rows=$($CH --query "SELECT count() FROM bigbrotr.events FINAL WHERE ins >= $d0 AND ins < $d1" < /dev/null)
[ "$run_rows" -gt 0 ] || fail "no event with an insert day in the 7 days of the run"
$CH --query "DROP DATABASE IF EXISTS bb_estimate SYNC" < /dev/null
$CH --query "CREATE DATABASE bb_estimate" < /dev/null
measure() {  # measure NAME KINDS-CONDITION: prints "NAME rows bytes"
  $CH --query "CREATE TABLE bb_estimate.g AS bigbrotr.events" < /dev/null
  $CH --query "INSERT INTO bb_estimate.g SELECT * FROM bigbrotr.events FINAL WHERE ins >= $d0 AND ins < $d1 AND ($2)" < /dev/null
  $CH --query "OPTIMIZE TABLE bb_estimate.g FINAL" < /dev/null
  echo "$1 $($CH --query "SELECT sum(rows), sum(bytes_on_disk) FROM system.parts
    WHERE database = 'bb_estimate' AND table = 'g' AND active FORMAT TSV" < /dev/null)"
  $CH --query "DROP TABLE bb_estimate.g SYNC" < /dev/null
}
{
  measure encrypted "kind IN (4, 13, 445, 1059, 1234, 7374, 7375, 7376, 10013, 17375, 30024, 31234)"
  measure dm-giftwrap "kind IN (4, 1059)"
  measure application "kind IN (30078, 1000, 334)"
  measure social "kind IN (0, 1, 3, 5, 6, 7, 9735, 10002)"
  measure reactions "kind = 7"
  measure ephemeral "kind BETWEEN 20000 AND 29999"
} > "$dir/stored.txt"
total=$($CH --query "SELECT (SELECT sum(bytes_on_disk) FROM system.parts WHERE database = 'bigbrotr' AND active)
  / (SELECT count() FROM bigbrotr.events FINAL)" < /dev/null)

echo "estimate check, the events of the run: $run_rows"
awk -v run="$run_rows" -v total="$total" -v init_total="$init_total" '
  FNR == NR { init[$1] = $2; next }
  { name = $1; rows = $2; bytes = $3; share = rows / run
    if (share <= 0.01) { printf "  %-12s %5.2f%% of the events: not checked (1%% or less)\n", name, 100 * share; next }
    if (!(name in init)) { printf "  %-12s %5.2f%% of the events: init printed no value for it\n", name, 100 * share; bad = 1; next }
    per = bytes / rows; r = per / init[name]
    printf "  %-12s %5.2f%% of the events: %.0f B per event stored, %.0f B printed by init (%.2f)\n", name, 100 * share, per, init[name], r
    if (r < 0.7 || r > 1.3) bad = 1 }
  END { r = total / init_total
        printf "  %-12s %.0f B per event stored, %.0f B printed by init (%.2f)\n", "total", total, init_total, r
        if (r < 0.7 || r > 1.3) bad = 1
        exit bad }' "$dir/init-groups.txt" "$dir/stored.txt" \
  || fail "a kind group over 1% of the events, or the total, is outside +-30% of what init printed"
