#!/bin/sh
# v0.3 exit, row 6 of docs/EXIT.md#v0.3: the estimate of `init` (docs/spec/cli.md#init, docs/spec/config.md#init-files).
# Pass: `init --yes --json` (bigbrotr.init/1) gives in `estimate.bytes_per_event` the bytes per event of each kind
# group whose share of the events is over 1% (0.01), and `total`, each equal to the number of its `# bytes:` line of
# the header of the shipped config/seeds.txt, read from the commit under test (COMMIT, lib.sh sha), not from the
# working tree (docs/spec/census.md#seeds: `# bytes: <group> <share> <bytes per event> <of large contents>`).
# The share is `estimate.event_share` (the row's words) or the share of the header line: a group over 1% in either is
# compared, so a share that init reports wrongly cannot hide a group.
# Reported, no pass value, but the row is not complete without it: the bytes per event of the row 1 run (RUN_START in
# $RUN_LOG, default /data/staging/run-v0.3) by the definition of docs/spec/data.md#kind-group-ids, measured by the
# script's own SQL on the staging ClickHouse (STAGING: see v0.3-run.sh). When the run or its measure is absent, the
# script fails with one line. The script only reads staging (SELECT): it writes nothing there.
# For each group the events first stored on the UTC days of the run (`ins`) are read from staging (FORMAT Native) into
# a scratch ClickHouse of the same image, a container of its own with its data in $ACC_WORK/estimate/ch (removed
# after, also by a trap when the script stops early), in a table with the DDL of bigbrotr.events of staging (SHOW
# CREATE TABLE, without its storage_policy), merged with OPTIMIZE FINAL there, and measured there; only when the file
# system of $ACC_WORK has 4 times their bytes free. The total is that of the whole staging record (SELECT of
# system.parts and bigbrotr.events).
# Tools: docker, jq, awk, df, gh, git, sha256sum.
set -eu
ACC_NAME=v0.3-estimate
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need docker jq awk df gh git sha256sum
if [ -z "${STAGING:-}" ]; then
  STAGING=/data/staging; [ -e /data/staging/current/compose.yaml ] && STAGING=/data/staging/current
fi
RUN_LOG=${RUN_LOG:-/data/staging/run-v0.3}
c=$(sha) || exit 1
seeds=$(git show "$c:config/seeds.txt" 2> /dev/null) || seeds=""
[ -n "$seeds" ] || acc_fail "no config/seeds.txt in $c: the seed list is not shipped yet"
seeds=$(printf '%s\n' "$seeds" | awk '/^#/ { print; next } { exit }' | sed -n 's/^# bytes: \([a-z]*\) \([0-9.]*\) \([0-9.]*\)\( [0-9]*\)\{0,1\}$/\1 \2 \3/p')
echo "$seeds" | grep -q '^total ' || acc_fail "the header of config/seeds.txt has no '# bytes: total' line"
candidate ""
dir="$ACC_WORK/estimate"
rm -rf "$dir"; mkdir -p "$dir"
cp "$CANDIDATE/compose.yaml" "$dir/compose.yaml"
docker run --rm --user "$(id -u):$(id -g)" -v "$dir:/run/bigbrotr" -w /run/bigbrotr "$IMAGE" init --yes --json > "$dir/init.json" 2> "$dir/init.err" \
  || acc_fail "init --yes --json exited $?"
jq -e '.format == "bigbrotr.init/1" and .ok == true' "$dir/init.json" > /dev/null || acc_fail "init --yes --json printed no bigbrotr.init/1 document"
n=0
for g in encrypted app social other total; do
  got=$(jq -r --arg g "$g" '.estimate.bytes_per_event[$g] // "null"' "$dir/init.json")
  share=$(jq -r --arg g "$g" 'if $g == "total" then 1 else .estimate.event_share[$g] // "null" end' "$dir/init.json")
  [ "$share" != null ] || acc_fail "init/1 has no estimate.event_share.$g"
  hshare=$(echo "$seeds" | awk -v g="$g" '$1 == g { print $2 }')
  want=$(echo "$seeds" | awk -v g="$g" '$1 == g { print $3 }')
  [ -n "$want" ] || acc_fail "the header of config/seeds.txt has no '# bytes: $g' line"
  awk -v s="$share" -v h="$hshare" 'BEGIN { exit !(s > 0.01 || h > 0.01) }' \
    || { echo "$ACC_NAME: $g holds $share of the events in init/1 and $hshare in the header, not over 1%: not compared"; continue; }
  check "$got" == "$want" "init/1 estimate.bytes_per_event.$g against the seeds header ($want)"
  n=$((n + 1))
done
echo "$ACC_NAME: $n values of estimate.bytes_per_event equal the seeds header"

echo "$ACC_NAME: reported, the row 1 run by docs/spec/data.md#kind-group-ids: bytes per event of each group, and the total of the record"
start=$(cat "$RUN_LOG/RUN_START" 2> /dev/null) || start=""
end=$(cat "$RUN_LOG/RUN_END" 2> /dev/null) || end=""
incomplete="the row is not complete without the bytes per event of the row 1 run beside them"
if [ -z "$start" ] || [ ! -s "$STAGING/secrets/ch_admin" ]; then
  acc_fail "no row 1 run ($RUN_LOG/RUN_START) or no staging stack in $STAGING: $incomplete"
fi
[ -n "$end" ] || acc_fail "no $RUN_LOG/RUN_END: the row 1 run did not finish, and $incomplete"
d0=$((start / 86400000)); d1=$((end / 86400000))
ch "$STAGING" "SELECT 'total of the record', round(((SELECT sum(bytes_on_disk) FROM system.parts WHERE database = 'bigbrotr' AND active AND $RECORD_TABLES)
                                   - (SELECT sum(data_compressed_bytes) FROM system.data_skipping_indices WHERE database = 'bigbrotr' AND name = 'search_text')
                                   - (SELECT sum(data_compressed_bytes) FROM system.columns WHERE database = 'bigbrotr' AND name = 'search_text'))
                                   / (SELECT uniqExact(id) FROM bigbrotr.events))" || acc_fail "the total of the staging record cannot be read: $incomplete"
need_b=$(ch "$STAGING" "SELECT toUInt64(4 * (SELECT sum(bytes_on_disk) FROM system.parts WHERE database = 'bigbrotr' AND table = 'events' AND active)
  * (SELECT count() FROM bigbrotr.events WHERE ins BETWEEN $d0 AND $d1) / greatest((SELECT count() FROM bigbrotr.events), 1))") || need_b=""
free_b=$(df -B1 --output=avail "$ACC_WORK" | tail -n 1 | tr -d ' ')
if [ -z "$need_b" ] || [ -z "$free_b" ] || [ "$free_b" -le "$need_b" ]; then
  acc_fail "$ACC_WORK has not 4 times the bytes of the run's events free, so the groups are not measured: $incomplete"
fi
img=$(docker inspect -f '{{.Config.Image}}' "$(cd "$STAGING" && docker compose ps -q clickhouse | head -n 1)" 2> /dev/null) || img=""
ddl=$(ch "$STAGING" "SHOW CREATE TABLE bigbrotr.events FORMAT TSVRaw") || ddl=""
if [ -z "$img" ] || [ -z "$ddl" ]; then acc_fail "the ClickHouse image or the events DDL of staging cannot be read: $incomplete"; fi
# The DDL on the scratch server: table est.events, no storage_policy (the scratch server has only its default disk).
ddl=$(printf '%s\n' "$ddl" | sed "s/^CREATE TABLE [^ (]*events\b/CREATE TABLE est.events/; s/storage_policy = '[^']*', //; s/, storage_policy = '[^']*'//; s/SETTINGS storage_policy = '[^']*'//")
x=acc-estimate-ch
mkdir -p "$dir/ch"
trap 'docker rm -f "$x" > /dev/null 2>&1 || true; rm -rf "$dir/ch" || true' EXIT
docker rm -f "$x" > /dev/null 2>&1 || true
docker run -d --name "$x" --user "$(id -u):$(id -g)" --network none -v "$dir/ch:/var/lib/clickhouse" "$img" > /dev/null || acc_fail "the scratch ClickHouse did not start: $incomplete"
est() { docker exec -i "$x" clickhouse-client --query "$1"; }
for _ in $(seq 60); do est "SELECT 1" > /dev/null 2>&1 && break; sleep 1; done
grp="multiIf(kind IN (4, 13, 445, 1059, 1234, 7374, 7375, 7376, 10013, 17375, 30024, 31234), 'encrypted',
             kind IN (30078, 1000, 334), 'app', kind IN (0, 1, 3, 5, 6, 7, 9735, 10002), 'social', 'other')"
{ est "CREATE DATABASE est" && est "$ddl" && est "ALTER TABLE est.events DROP INDEX IF EXISTS search_text" \
  && est "ALTER TABLE est.events DROP COLUMN IF EXISTS search_text"; } || acc_fail "the events DDL of staging does not load on the scratch ClickHouse: $incomplete"
for g in encrypted app social other; do
  est "TRUNCATE TABLE est.events" || acc_fail "the scratch table cannot be emptied: $incomplete"
  ch "$STAGING" "SELECT * FROM bigbrotr.events WHERE ins BETWEEN $d0 AND $d1 AND $grp = '$g' FORMAT Native" > "$dir/ch/$g.native" \
    || acc_fail "the $g events of the run cannot be read from staging: $incomplete"
  est "INSERT INTO est.events FORMAT Native" < "$dir/ch/$g.native" || acc_fail "the $g events of the run do not load: $incomplete"
  rm -f "$dir/ch/$g.native"
  { est "OPTIMIZE TABLE est.events FINAL" && est "SELECT '$g', (SELECT count() FROM est.events) AS n,
      round((SELECT sum(bytes_on_disk) FROM system.parts WHERE database = 'est' AND table = 'events' AND active) / n)"; } \
    || acc_fail "the $g group of the run cannot be measured: $incomplete"
done
