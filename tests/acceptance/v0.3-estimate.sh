#!/bin/sh
# v0.3 exit, row 6 of docs/EXIT.md#v0.3: the estimate of `init` (docs/spec/cli.md#init, docs/spec/config.md#init-files).
# Pass: `init --yes --json` (bigbrotr.init/1) gives in `estimate.bytes_per_event` the bytes per event of each kind
# group whose share of the events is over 1% (0.01), and `total`, each equal to the number of its `# bytes:` line of
# the header of the shipped config/seeds.txt, read from the commit under test (COMMIT, lib.sh sha), not from the
# working tree (docs/spec/census.md#seeds: `# bytes: <group> <share> <bytes per event>`).
# The share is `estimate.event_share` (the row's words) or the share of the header line: a group over 1% in either is
# compared, so a share that init reports wrongly cannot hide a group.
# Reported, no pass value: the bytes per event of the row 1 run (RUN_START in $RUN_LOG, default
# /work/staging/run-v0.3) by the definition of docs/spec/data.md#kind-group-ids, measured by the script's own SQL on
# the staging ClickHouse (STAGING: see v0.3-run.sh): for each group the events first stored on the UTC days of the run
# (`ins`) are copied into a scratch database that the script drops after, only when the ClickHouse disk has 4 times
# their bytes free above the history guard of status/1; the total is that of the whole staging record. A trap drops
# the scratch database when the script stops early.
# Tools: docker, jq, awk, git.
set -eu
ACC_NAME=v0.3-estimate
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need docker jq awk git
if [ -z "${STAGING:-}" ]; then
  STAGING=/work/staging; [ -e /work/staging/current/compose.yaml ] && STAGING=/work/staging/current
fi
RUN_LOG=${RUN_LOG:-/work/staging/run-v0.3}
c=$(sha) || exit 1
seeds=$(git show "$c:config/seeds.txt" 2> /dev/null) || seeds=""
[ -n "$seeds" ] || acc_fail "no config/seeds.txt in $c: the seed list is not shipped yet"
seeds=$(printf '%s\n' "$seeds" | awk '/^#/ { print; next } { exit }' | sed -n 's/^# bytes: \([a-z]*\) \([0-9.]*\) \([0-9.]*\)$/\1 \2 \3/p')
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
if [ -z "$start" ] || [ ! -s "$STAGING/secrets/ch_admin" ]; then
  echo "$ACC_NAME: no row 1 run ($RUN_LOG/RUN_START) or no staging stack in $STAGING: nothing reported"; exit 0
fi
d0=$((start / 86400000)); d1=$(((start + 3900000) / 86400000))
guard=$( (cd "$STAGING" && docker compose exec -T collect bigbrotr status --json) 2> /dev/null | jq -r '.disk.history_stop_bytes // empty') || guard=""
need_b=$(ch "$STAGING" "SELECT toUInt64(4 * (SELECT sum(bytes_on_disk) FROM system.parts WHERE database = 'bigbrotr' AND table = 'events' AND active)
  * (SELECT count() FROM bigbrotr.events WHERE ins BETWEEN $d0 AND $d1) / greatest((SELECT count() FROM bigbrotr.events), 1))") || need_b=""
free_b=$(ch "$STAGING" "SELECT min(free_space) FROM system.disks") || free_b=""
if [ -z "$guard" ] || [ -z "$need_b" ] || [ -z "$free_b" ] || [ "$free_b" -le $((guard + need_b)) ]; then
  echo "$ACC_NAME: the staging disk has not 4 times the bytes of the run's events free above the history guard: not measured"; exit 0
fi
s="t_estimate_$(date +%s)"
trap 'ch "$STAGING" "DROP DATABASE IF EXISTS $s" > /dev/null 2>&1 || true' EXIT
grp="multiIf(kind IN (4, 13, 445, 1059, 1234, 7374, 7375, 7376, 10013, 17375, 30024, 31234), 'encrypted',
             kind IN (30078, 1000, 334), 'app', kind IN (0, 1, 3, 5, 6, 7, 9735, 10002), 'social', 'other')"
{
  ch "$STAGING" "CREATE DATABASE $s"
  for g in encrypted app social other; do
    ch "$STAGING" "CREATE TABLE $s.$g AS bigbrotr.events"
    ch "$STAGING" "INSERT INTO $s.$g SELECT * FROM bigbrotr.events WHERE ins BETWEEN $d0 AND $d1 AND $grp = '$g'"
    ch "$STAGING" "OPTIMIZE TABLE $s.$g FINAL"
    ch "$STAGING" "SELECT '$g', (SELECT count() FROM $s.$g) AS n,
                        round((SELECT sum(bytes_on_disk) FROM system.parts WHERE database = '$s' AND table = '$g' AND active) / n)"
  done
  ch "$STAGING" "SELECT 'total of the record', round((SELECT sum(bytes_on_disk) FROM system.parts WHERE database = 'bigbrotr' AND active)
                                     / (SELECT uniqExact(id) FROM bigbrotr.events))"
} || echo "$ACC_NAME: the staging record cannot be read"
