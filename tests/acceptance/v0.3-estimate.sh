#!/bin/sh
# v0.3 exit, row 6 of docs/EXIT.md#v0.3: the estimate of `init` (docs/spec/cli.md#init, docs/spec/config.md#init-files).
# Pass: `init --yes --json` (bigbrotr.init/1) gives in `estimate.bytes_per_event` the bytes per event of each kind
# group whose `estimate.event_share` is over 1% (0.01), and `total`, each equal to the number of its `# bytes:` line of
# the header of the shipped config/seeds.txt (docs/spec/census.md#seeds: `# bytes: <group> <share> <bytes per event>`).
# Reported, no pass value: the bytes per event of the staging record (the row 1 run) by the definition of
# docs/spec/data.md#kind-group-ids, measured by the script's own SQL in a scratch database on staging that it drops.
# Tools: docker, jq, awk.
set -eu
ACC_NAME=v0.3-estimate
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need docker jq awk
CH="docker compose -p bigbrotr-staging exec -T clickhouse clickhouse-client --user bigbrotr --password bigbrotr"
test -s config/seeds.txt || acc_fail "no config/seeds.txt: the seed list is not shipped yet"
seeds=$(awk '/^#/ { print; next } { exit }' config/seeds.txt | sed -n 's/^# bytes: \([a-z]*\) \([0-9.]*\) \([0-9.]*\)$/\1 \2 \3/p')
echo "$seeds" | grep -q '^total ' || acc_fail "the header of config/seeds.txt has no '# bytes: total' line"
candidate ""
dir="$ACC_WORK/estimate"
rm -rf "$dir"; mkdir -p "$dir"
cp "$CANDIDATE/compose.yaml" "$dir/compose.yaml"
docker run --rm --user "$(id -u):$(id -g)" -v "$dir:/work" -w /work "$IMAGE" init --yes --json > "$dir/init.json" 2> "$dir/init.err" \
  || acc_fail "init --yes --json exited $?"
jq -e '.format == "bigbrotr.init/1" and .ok == true' "$dir/init.json" > /dev/null || acc_fail "init --yes --json printed no bigbrotr.init/1 document"
n=0
for g in encrypted app social other total; do
  got=$(jq -r --arg g "$g" '.estimate.bytes_per_event[$g] // "null"' "$dir/init.json")
  share=$(jq -r --arg g "$g" 'if $g == "total" then 1 else .estimate.event_share[$g] // "null" end' "$dir/init.json")
  [ "$share" != null ] || acc_fail "init/1 has no estimate.event_share.$g"
  awk -v s="$share" 'BEGIN { exit !(s > 0.01) }' || { echo "$ACC_NAME: $g holds $share of the events, not over 1%: not compared"; continue; }
  want=$(echo "$seeds" | awk -v g="$g" '$1 == g { print $3 }')
  [ -n "$want" ] || acc_fail "the header of config/seeds.txt has no '# bytes: $g' line"
  check "$got" == "$want" "init/1 estimate.bytes_per_event.$g against the seeds header ($want)"
  n=$((n + 1))
done
echo "$ACC_NAME: $n values of estimate.bytes_per_event equal the seeds header"

echo "$ACC_NAME: reported, the staging record by docs/spec/data.md#kind-group-ids: bytes per event of each group and in total"
s="t_estimate_$(date +%s)"
grp="multiIf(kind IN (4, 13, 445, 1059, 1234, 7374, 7375, 7376, 10013, 17375, 30024, 31234), 'encrypted',
             kind IN (30078, 1000, 334), 'app', kind IN (0, 1, 3, 5, 6, 7, 9735, 10002), 'social', 'other')"
{
  $CH --query "CREATE DATABASE $s" < /dev/null
  for g in encrypted app social other; do
    $CH --query "CREATE TABLE $s.$g AS bigbrotr.events" < /dev/null
    $CH --query "INSERT INTO $s.$g SELECT * FROM bigbrotr.events WHERE $grp = '$g'" < /dev/null
    $CH --query "OPTIMIZE TABLE $s.$g FINAL" < /dev/null
    $CH --query "SELECT '$g', (SELECT count() FROM $s.$g) AS n,
                        round((SELECT sum(bytes_on_disk) FROM system.parts WHERE database = '$s' AND table = '$g' AND active) / n)" < /dev/null
  done
  $CH --query "SELECT 'total', round((SELECT sum(bytes_on_disk) FROM system.parts WHERE database = 'bigbrotr' AND active)
                                     / (SELECT uniqExact(id) FROM bigbrotr.events))" < /dev/null
} || echo "$ACC_NAME: the staging record cannot be read"
$CH --query "DROP DATABASE IF EXISTS $s" < /dev/null || true
