#!/bin/sh
# Does it hold on the disks it is made for: two mirrored SATA SSDs? On a host of the owner, never on the development
# host: it drops the page cache, and it fills the disks, so it ends at once when another
# installation runs on this one. The checkout is at the commit under test.
#   sh tests/acceptance/disks.sh BACKUPS ID   BACKUPS a copy of the backup folder of the 7-day run, ID the backup that
#                                              restore.sh proved (restore-backup.id in the folder of the run)
#   ACC_WORK    a folder on the mirror; the data folder of Docker is on the mirror too
#   BB_CORPUS   a copy of the test corpus, for the load test
# 1. rows 0 to 4 of docs/EXIT.md#load-test, then crash.sh;
# 2. a new installation with the record of that backup: an event by its id, with cold disks, p95 at most 200 ms over
#    1,000 random ids: ClickHouse stopped and the page cache dropped before each 100;
# 3. reported, for the release notes: the time of the restore, of one OPTIMIZE FINAL of the largest month, and the
#    longest fsync of 4 KiB while 34 GB are written (docs/spec/flow.md#epoch, "Disk stall").
# Tools: docker, docker compose, gh, git, jq, curl, sudo, fio, awk; cargo for the load test.
set -eu
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need docker "docker compose" gh git jq curl sudo fio awk
{ [ $# = 2 ] && [ -s "$1/backups/$2/BACKUP.json" ]; } || acc_fail "usage: disks.sh BACKUPS ID, with BACKUPS/backups/ID/BACKUP.json"
other=$(docker ps --filter label=com.docker.compose.service=clickhouse --format '{{.Label "com.docker.compose.project.working_dir"}}' | head -n 1)
[ -z "$other" ] || acc_fail "the installation in $other runs on this host: this script drops the page cache and fills the disks"
backups=$(cd "$1" && pwd); id=$2
# shellcheck disable=SC2119 # no argument: the artefact of the commit under test
candidate
mkdir -p "$ACC_WORK"
root=$(docker info -f '{{.DockerRootDir}}')
[ "$(sudo stat -c %d "$root")" = "$(stat -c %d "$ACC_WORK")" ] || acc_fail "the data folder of Docker, $root, is not on the file system of $ACC_WORK: the load test would run on another disk"
echo "$ACC_NAME: the disks of $ACC_WORK: $(df --output=source,fstype "$ACC_WORK" | tail -n 1); $(lsblk -dn -o NAME,MODEL,ROTA,SIZE | paste -sd ';' -)"

sh tests/acceptance/load.sh disks
sh tests/acceptance/crash.sh

cleanup() { down_all; rm -f "$ACC_WORK/fio/bulk.0.0" "$ACC_WORK/fio/fsync4k.0.0"; }
trap cleanup EXIT
install disks
hold "$DIR" collect census
sed -i "s|^BIGBROTR_BACKUP_URL=.*|BIGBROTR_BACKUP_URL=file://$backups|" "$DIR/.env"
up "$DIR" clickhouse postgres
t0=$(date +%s)
bb "$DIR" restore "$id" --confirm="$id" > "$ACC_WORK/disks-restore.log" 2>&1 || { tail -n 20 "$ACC_WORK/disks-restore.log" >&2; acc_fail "restore $id failed"; }
restore_s=$(($(date +%s) - t0))
sed -i "s|^BIGBROTR_BACKUP_URL=.*|BIGBROTR_BACKUP_URL=|" "$DIR/.env"   # it never writes into the copy
up "$DIR"
# No backup holds the locators: maintain makes them again, and an event is read by its id only then.
until [ "$(pg "$DIR" "SELECT count(*) FROM derived WHERE tbl = 'id_index' AND state = 'ok'")" = 1 ]; do
  [ $(($(date +%s) - t0)) -lt 86400 ] || acc_fail "id_index is not whole a day after the restore began"; sleep 30
done
(cd "$DIR" && docker compose stop maintain) > /dev/null 2>&1

sc=$(cid "$DIR" serve); ep=$(docker inspect -f '{{index .Config.Entrypoint 0}}' "$sc")
token=$(awk '$1 == "ops" { print $2; exit }' "$DIR/secrets/serve_tokens")
[ -n "$token" ] || acc_fail "no token ops in $DIR/secrets/serve_tokens"
ch "$DIR" "SELECT lower(hex(id)) FROM bigbrotr.events ORDER BY rand() LIMIT 1000 FORMAT TSV" > "$ACC_WORK/disks-ids.txt"
check "$(grep -c . "$ACC_WORK/disks-ids.txt")" == 1000 "random ids of the record"
cold="$ACC_WORK/disks-cold.tsv"; : > "$cold"; n=0
while read -r e; do
  if [ $((n % 100)) = 0 ]; then
    (cd "$DIR" && docker compose stop clickhouse) > /dev/null 2>&1
    sync; echo 3 | sudo tee /proc/sys/vm/drop_caches > /dev/null
    (cd "$DIR" && docker compose up -d --wait clickhouse) > /dev/null 2>&1 < /dev/null || acc_fail "ClickHouse does not start again"
    # Its health check reads no record, so the disks stay cold, and no dead connection of serve is timed.
    i=0; until docker exec "$sc" "$ep" health serve > /dev/null 2>&1 < /dev/null; do
      i=$((i + 1)); [ $i -le 120 ] || acc_fail "serve is not ready 120 s after ClickHouse started again"; sleep 1
    done
    ip=$(docker inspect -f '{{range .NetworkSettings.Networks}}{{.IPAddress}} {{end}}' "$sc" | awk '{ print $1 }')
  fi
  printf 'header = "authorization: Bearer %s"\n' "$token" \
    | curl -s -o /dev/null -K - -w '%{time_total} %{http_code}\n' "http://$ip:7070/v1/events/$e" >> "$cold" || true
  n=$((n + 1))
done < "$ACC_WORK/disks-ids.txt"
check "$(awk '$2 == 200' "$cold" | grep -c .)" == 1000 "ids answered with 200, cold"
p95=$(awk '{ print $1 * 1000 }' "$cold" | sort -g | sed -n 950p)   # the nearest rank of 1,000
check "$p95" "<=" 200 "event by id with cold disks, p95 in ms"

month=$(ch "$DIR" "SELECT partition_id FROM system.parts WHERE database = 'bigbrotr' AND table = 'events' AND active GROUP BY partition_id ORDER BY sum(bytes_on_disk) DESC LIMIT 1")
t0=$(date +%s)
ch "$DIR" "OPTIMIZE TABLE bigbrotr.events PARTITION ID '$month' FINAL" || acc_fail "OPTIMIZE FINAL of the month $month failed"
merge_s=$(($(date +%s) - t0))
down_all

mkdir -p "$ACC_WORK/fio"
fio --output-format=json --output="$ACC_WORK/disks-fio.json" --directory="$ACC_WORK/fio" --ioengine=psync \
  --name=bulk --rw=write --bs=1M --size=34G --end_fsync=1 \
  --name=fsync4k --rw=write --bs=4k --size=1G --fsync=1 --time_based --runtime=900 || acc_fail "fio failed"
stall=$(jq -e '[.jobs[] | select(.jobname == "fsync4k") | .sync.lat_ns.max / 1e9] | if length == 1 then .[0] else error("no job") end' "$ACC_WORK/disks-fio.json") \
  || acc_fail "$ACC_WORK/disks-fio.json has no job fsync4k"
echo "$ACC_NAME: event by id with cold disks: p95 $p95 ms over 1,000 ids"
echo "$ACC_NAME: reported, for the release notes: restore of $id $restore_s s; OPTIMIZE FINAL of events $month $merge_s s; longest 4 KiB fsync $stall s"
