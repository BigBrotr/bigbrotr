#!/bin/sh
# Does a restore bring everything back on an empty host? Backup, `verify --all`, and a restore by the steps of
# docs/spec/deploy.md#restore into a new installation with new engine passwords. Every count is by the script's own SQL.
#   sh tests/acceptance/restore.sh            a record of 10 minutes, of an installation that this script makes and stops
#   sh tests/acceptance/restore.sh FOLDER [LENGTH]   the record of the run of that length (run.sh, default 7d), of the
#                                             staging stack in FOLDER, which goes on: nothing is written there but the new
#                                             backup, and the id of this goes to restore-backup.id in the folder of the
#                                             run, for disks.sh
# Tools: docker, docker compose, gh, git, jq, comm, cmp, sha256sum, python3.
set -eu
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need docker "docker compose" gh git jq comm cmp sha256sum python3
# shellcheck disable=SC2119 # no argument: the artefact of the commit under test
candidate
if [ -n "${1:-}" ]; then
  length=${2:-7d}; len=$(seconds "$length") || exit 1
  staging "$1"; a=$DIR; run=$RUNS/run-$length; gap_s=86400
  [ -s "$run/RUN_START" ] || acc_fail "no $run/RUN_START: the run of $length (run.sh) comes first"
  start=$(cat "$run/RUN_START")
  [ $(($(date +%s) - start / 1000)) -ge "$len" ] || acc_fail "the run of $length is not over"
  same_build "$a" collect maintain
  check "$(ch "$a" "SELECT toUnixTimestamp64Milli(min(first_seen)) FROM bigbrotr.sightings WHERE src = 0")" "<=" "$start" \
    "the oldest sighting of $a (Unix ms): the record of the run must still be there"
  target=$(sed -n 's/^BIGBROTR_BACKUP_URL=//p' "$a/.env" | tail -n 1)
  case $target in file://*) ;; *) acc_fail "the backup target of $a is '$target': the script reads BACKUP.json from a file:// target" ;; esac
  # At most the whole record, when no base can be used again.
  bytes=$(ch "$a" "SELECT sum(bytes_on_disk) FROM system.parts WHERE database = 'bigbrotr' AND active AND table IN
                     (SELECT name FROM system.tables WHERE database = 'bigbrotr' AND storage_policy = 'record')") || acc_fail "the size of the record of $a cannot be read"
  room "${target#file://}" $((bytes / 1000000000 + 1))
else
  run=""; gap_s=600
  backup_folder 5; target=file://$BACKUP
  trap down_all EXIT
  install restore-a; a=$DIR
  sed -i "s|^BIGBROTR_BACKUP_URL=.*|BIGBROTR_BACKUP_URL=$target|" "$a/.env"
  up "$a"
  sleep 600
fi
w=$ACC_WORK/restore; rm -rf "$w"; mkdir -p "$w"

# 1. What a backup must hold: each partition of the record and of the ledger that is there before and after it, and each
# table of PostgreSQL but the two that hold facts of this disk (docs/spec/deploy.md#backup).
parts() {
  ch "$a" "SELECT DISTINCT table, partition_id FROM system.parts WHERE database = 'bigbrotr' AND active AND table IN
             (SELECT name FROM system.tables WHERE database = 'bigbrotr' AND (storage_policy = 'record' OR name = 'schema_migrations')
                AND NOT endsWith(name, '_next')) FORMAT TSV" > "$w/parts" || acc_fail "system.parts of $a cannot be read"
  tr '\t' ' ' < "$w/parts" | LC_ALL=C sort -u > "$1"
  # A hidden row is on disk and in the backup, but not in the count of BACKUP.json.
  n=$(ch "$a" "SELECT count() FROM system.parts AS p JOIN system.tables AS t ON t.database = p.database AND t.name = p.table
               WHERE p.database = 'bigbrotr' AND t.storage_policy = 'record' AND p.active AND p.has_lightweight_delete")
  [ "$n" = 0 ] || acc_fail "$n parts of the record of $a hold hidden rows (a lightweight delete): the restored rows cannot be compared until maintain has compacted them"
}
# Restore writes rows of its own in `derived` and `job`, so there a count shows no loss: the keys do.
keys() { pg "$1" "SELECT 'derived ' || tbl FROM derived UNION ALL SELECT 'job ' || id || ' ' || name FROM job" > "$2.raw" && LC_ALL=C sort "$2.raw" > "$2"; }
parts "$w/parts.before"
keys "$a" "$w/keys.want" || acc_fail "derived and job of $a cannot be read"
for t in derived job; do grep -q "^$t " "$w/keys.want" || acc_fail "$a has no row in $t"; done
pg "$a" "SELECT tablename FROM pg_tables WHERE schemaname NOT IN ('pg_catalog', 'information_schema') AND tablename NOT IN ('part_snapshot', 'live_journal')" \
  > "$w/pg.raw" || acc_fail "the PostgreSQL tables of $a cannot be read"
LC_ALL=C sort -u "$w/pg.raw" > "$w/pg.want"
own() { pg "$1" "SELECT 'own_events ' || count(*) FROM own_events WHERE publication = '$2' UNION ALL SELECT 'own_event_send ' || count(*) FROM own_event_send WHERE publication = '$2' ORDER BY 1"; }
own "$a" nip85 > "$w/own.nip85"; own "$a" nip66 > "$w/own.nip66"
test -s "$w/pg.want" || acc_fail "$a has no PostgreSQL table"
bb "$a" backup run --tag "drill-$(date -u +%Y%m%dT%H%M)" --json > "$w/backup.json" || acc_fail "backup run --json exited $?"
backup_end=$(date +%s)
parts "$w/parts.after"
LC_ALL=C comm -12 "$w/parts.before" "$w/parts.after" > "$w/parts.want"
grep -q '^events ' "$w/parts.want" || acc_fail "$a has no partition of events"
id=$(jq -r 'select(.format == "bigbrotr.backup.run/1" and .ok == true) | .id // empty' "$w/backup.json")
[ -n "$id" ] || acc_fail "backup run --json printed no bigbrotr.backup.run/1 with ok true and an id"
bb "$a" backup verify "$id" --all > "$w/verify.out" || acc_fail "backup verify $id --all exited $?"
[ -z "$run" ] || echo "$id" > "$run/restore-backup.id"
manifest="${target#file://}/backups/$id/BACKUP.json"
jq -e '.format == "bigbrotr.backup/1" and (.tables | length) > 0 and (.postgres | length) > 0' "$manifest" > /dev/null \
  || acc_fail "$manifest is no bigbrotr.backup/1 with tables of both engines"
jq -r '.tables[] | "\(.table) \(.partition) \(.rows)"' "$manifest" > "$w/rows.ch"
jq -r '.postgres[] | "\(.table | sub("^[^.]*[.]"; "")) \(.rows)"' "$manifest" > "$w/rows.pg"
miss=$(cut -d' ' -f1,2 "$w/rows.ch" | LC_ALL=C sort -u | LC_ALL=C comm -23 "$w/parts.want" - | head -n 5 | paste -sd, -)
[ -z "$miss" ] || acc_fail "BACKUP.json leaves out partitions of the source: $miss"
miss=$(cut -d' ' -f1 "$w/rows.pg" | LC_ALL=C sort -u | LC_ALL=C comm -23 "$w/pg.want" - | head -n 5 | paste -sd, -)
[ -z "$miss" ] || acc_fail "BACKUP.json leaves out PostgreSQL tables of the source: $miss"
cut=$(jq -r '.epoch.insert_day // empty' "$manifest")
echo "$cut" | grep -qxE '[0-9]{4}-[0-9]{2}-[0-9]{2}' || acc_fail "BACKUP.json names no epoch.insert_day"
cut=$(($(date -u -d "$cut" +%s) / 86400))   # the raw tables hold the day as a number
echo "$ACC_NAME: backup $id holds the $(grep -c . "$w/parts.want") partitions and $(grep -c . "$w/pg.want") PostgreSQL tables of the source; verify --all 0"
[ -n "$run" ] || (cd "$a" && docker compose down > /dev/null 2>&1)

# 2. The new host. The merges stop on every volume first, which holds for the tables that restore makes too, so no merge
# joins rows before the counts.
install restore-b; b=$DIR
cleanup() { down_all; [ -z "$run" ] || rm -rf "$b" 2> /dev/null || echo "$ACC_NAME: remove $b by hand" >&2; }
trap cleanup EXIT
for s in ch_admin ch_collect ch_census ch_reader ch_reader_public pg_bigbrotr pg_reader; do
  { [ -s "$a/secrets/$s" ] && [ -s "$b/secrets/$s" ]; } || acc_fail "secrets/$s is missing or empty"
  ! cmp -s "$a/secrets/$s" "$b/secrets/$s" || acc_fail "secrets/$s of the new host is that of the old one"
done
if [ -z "$run" ]; then cp "$a/secrets/identity_key" "$b/secrets/identity_key"; chmod 600 "$b/secrets/identity_key"; fi   # a drill beside staging gets no key of it
sed -i "s|^BIGBROTR_BACKUP_URL=.*|BIGBROTR_BACKUP_URL=$target|" "$b/.env"
bb "$b" config env > /dev/null || acc_fail "config env on the new host failed"
(cd "$b" && docker compose up -d --wait clickhouse postgres > /dev/null 2>&1) || acc_fail "the engines of the new host did not start"
bb "$b" backup list | grep -qF "$id" || acc_fail "backup list on the new host does not name $id"
merges() {  # merges STOP|START
  vols=$(ch "$b" "SELECT DISTINCT policy_name || '.' || volume_name FROM system.storage_policies ORDER BY 1")
  [ -n "$vols" ] || acc_fail "the new host has no storage volume"
  for v in $vols; do ch "$b" "SYSTEM $1 MERGES ON VOLUME $v" > /dev/null || acc_fail "SYSTEM $1 MERGES ON VOLUME $v failed"; done
}
merges STOP
t0=$(date +%s)
code=0; bb "$b" restore "$id" --confirm="$id" --json > "$w/restore.json" 2> "$w/restore.err" || code=$?
[ "$code" = 0 ] || { tail -n 20 "$w/restore.err" >&2; acc_fail "restore $id exited $code"; }
removed=$(jq -r 'select(.format == "bigbrotr.restore/1") | .orphans_removed // empty' "$w/restore.json")
echo "$removed" | grep -qxE '[0-9]+' || acc_fail "restore --json printed no bigbrotr.restore/1 with orphans_removed"
i=0
while [ "$(ch "$b" "SELECT count() FROM system.mutations WHERE database = 'bigbrotr' AND NOT is_done")" != 0 ]; do
  i=$((i + 1)); [ $i -le 120 ] || acc_fail "a mutation on the new host still runs after 600 s"
  sleep 5
done
quiesce "$b"
ch "$b" "SYSTEM FLUSH LOGS" > /dev/null

# 3. The rows of each partition, before a role starts. Restore hides the rows of the events that came back without a
# sighting, so for events and transitions the rows on disk count, and the hidden ones are judged below.
joined=$(ch "$b" "SELECT count() FROM system.part_log WHERE database = 'bigbrotr' AND table IN ('events', 'transitions') AND event_type = 'MergeParts' AND event_time >= toDateTime($t0)")
[ "$joined" = 0 ] || acc_fail "$joined merges of events or transitions ran on the new host with the merges stopped"
while read -r t p want; do
  { [ -n "$p" ] && [ -n "$want" ]; } || acc_fail "BACKUP.json names $t with no partition or no rows"
  case $t in
    events|transitions) more="" mask="SETTINGS apply_deleted_mask = 0" ;;
    # A merge that ran in spite of the stop joined rows of one key: they are added back.
    *) more="+ (SELECT toInt64(sum(read_rows)) - toInt64(sum(rows)) FROM system.part_log WHERE database = 'bigbrotr' AND table = '$t'
                  AND partition_id = '$p' AND event_type = 'MergeParts' AND event_time >= toDateTime($t0))" mask="" ;;
  esac
  got=$(ch "$b" "SELECT toInt64(count()) $more FROM bigbrotr.\`$t\` WHERE _partition_id = '$p' $mask") || acc_fail "$t partition $p on the new host cannot be counted"
  case $t in
    relays|hosts) check "$got" ">=" "$want" "rows of $t partition $p after the restore" ;;   # restore copies missing ones between the engines
    *) check "$got" == "$want" "rows of $t partition $p after the restore" ;;
  esac
done < "$w/rows.ch"
while read -r t want; do
  got=$(pg "$b" "SELECT count(*) FROM \"$t\"") || acc_fail "PostgreSQL $t on the new host cannot be counted"
  case $t in
    cursor) ;;   # made again from the sessions
    # Restore takes out the signed events of NIP-66: a source that publishes them has the others back.
    own_events|own_event_send)
      [ "$(awk -v t="$t" '$1 == t { print $2 }' "$w/own.nip66")" = 0 ] || want=$(awk -v t="$t" '$1 == t { print $2 }' "$w/own.nip85")
      check "$got" == "$want" "rows of PostgreSQL $t after the restore" ;;
    relay|host|derived|job) check "$got" ">=" "$want" "rows of PostgreSQL $t after the restore" ;;
    *) check "$got" == "$want" "rows of PostgreSQL $t after the restore" ;;
  esac
done < "$w/rows.pg"
keys "$b" "$w/keys.have" || acc_fail "derived and job of the new host cannot be read"
miss=$(LC_ALL=C comm -23 "$w/keys.want" "$w/keys.have" | head -n 5 | paste -sd, -)
[ -z "$miss" ] || acc_fail "the restore lost rows of derived or job: $miss"
for t in samples transitions; do
  echo "$ACC_NAME: rows of $t in the backup, compared: $(awk -v t=$t '$1 == t { n += $3 } END { print n + 0 }' "$w/rows.ch")"
done

# 4. The events that restore removed are those of docs/spec/data.md#after-a-restore: written from the insert day of the cut
# on, with no restored sighting; the rule holds for days with the provenance `all`.
check "$(ch "$b" "SELECT count() FROM bigbrotr.config_log")" ">" 0 "rows of config_log"
check "$(ch "$b" "SELECT count() FROM bigbrotr.config_log WHERE toString(provenance) != 'all'
                  AND at >= (SELECT max(at) FROM bigbrotr.config_log WHERE at <= toDateTime64($cut * 86400, 3, 'UTC'))")" == 0 \
  "settings from the cut on with another provenance than all"
orphan="insert_day >= $cut AND (created_at, id) NOT IN (SELECT created_at, id FROM bigbrotr.sightings WHERE insert_day >= $cut)"
check "$(ch "$b" "SELECT count() FROM bigbrotr.events WHERE $orphan")" == 0 "visible events from the cut on with no sighting"
check "$(ch "$b" "SELECT count() FROM bigbrotr.events WHERE NOT _row_exists AND NOT ($orphan) SETTINGS apply_deleted_mask = 0")" == 0 "hidden events that have a sighting or are older than the cut"
# Two rows of one key that no merge has joined yet are one event.
check "$(ch "$b" "SELECT count() FROM (SELECT 1 FROM bigbrotr.events WHERE NOT _row_exists GROUP BY kind, pubkey, created_at, id) SETTINGS apply_deleted_mask = 0")" == "$removed" \
  "hidden events against orphans_removed"
[ "$(ch "$b" "SELECT countIf(NOT _row_exists AND NOT gone), countIf(_row_exists AND gone)
              FROM (SELECT _row_exists, (created_at, id) IN (SELECT created_at, id FROM bigbrotr.events WHERE NOT _row_exists) AS gone
                    FROM bigbrotr.transitions) SETTINGS apply_deleted_mask = 0")" = "$(printf '0\t0')" ] || acc_fail "the hidden transitions are not exactly those of the hidden events"
echo "$ACC_NAME: restore of $id: $(grep -c . "$w/rows.ch") partitions and $(grep -c . "$w/rows.pg") PostgreSQL tables equal, $removed events without a sighting removed"

# 5. The new host starts with the restored settings, and collect fetches the gap from the history of the relays: a live
# copy is no proof. With a source that goes on, the new host gets no target, so it never writes there.
ch "$b" "SYSTEM START MERGES" > /dev/null; merges START
mv "$b/bigbrotr.toml.restored" "$b/bigbrotr.toml" || acc_fail "restore wrote no bigbrotr.toml.restored"
[ -z "$run" ] || sed -i 's|^BIGBROTR_BACKUP_URL=.*|BIGBROTR_BACKUP_URL=|' "$b/.env"
{ bb "$b" config env > /dev/null && bb "$b" config check > /dev/null; } || acc_fail "config env or config check with the restored settings failed"
t1=$(date +%s)
(cd "$b" && docker compose up -d --wait > "$w/up.out" 2>&1) || { tail -n 20 "$w/up.out" >&2; acc_fail "the restored stack did not start (docker compose up -d --wait)"; }
bb "$b" doctor > "$w/doctor.out" || acc_fail "doctor on the new host exited $?"
gap=0
while [ "$gap" = 0 ]; do
  [ $(($(date +%s) - t1)) -le "$gap_s" ] || acc_fail "collect fetched no event of the gap by req or neg in $gap_s s"
  sleep 15
  gap=$(ch "$b" "SELECT count() FROM (SELECT created_at, id, relay, method, min(first_seen) AS fs FROM bigbrotr.sightings
                   WHERE src = 0 AND created_at >= $backup_end AND created_at < $t0 AND method IN ('req', 'neg', 'req_auth', 'neg_auth')
                   GROUP BY created_at, id, relay, method) WHERE fs >= toDateTime64($t1, 3)") || acc_fail "the sightings of the new host cannot be read"
done
echo "$ACC_NAME: doctor 0, and collect fetched $gap sightings of the gap within $(($(date +%s) - t1)) s"
