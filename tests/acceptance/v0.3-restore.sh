#!/bin/sh
# v0.3 exit, row 5 of docs/EXIT.md#v0.3: backup, verify and restore on an empty host with new engine passwords, of
# 10 minutes of collect (docs/spec/deploy.md#restore). Installation A: init --yes, a file:// backup target, 10 minutes
# of collect, `backup run` while collect runs, `backup verify <id> --all`, then A stops (the failed host). Installation
# B, the new host: a new folder with `init --yes` (new engine passwords), the same target, the kept identity key, the
# documented steps 3 to 9. Pass:
# - `backup verify` exits 0;
# - B's engine passwords differ from A's;
# - `restore --json` exits 0 and prints bigbrotr.restore/1 with `orphans_removed` (docs/spec/cli.md#backup);
# - the rows of each table and partition that BACKUP.json names (`tables[].rows`, count() at backup time) equal the
#   restored rows (count() of that partition on B, before any role starts), those of `events` as below with
#   `orphans_removed` (over the table: the removed events lie in any partition), and the ClickHouse identity copies
#   `relays` and `hosts` hold at least their rows; each PostgreSQL table of `postgres[]` other than `cursor` and
#   `relay` equals its `rows`, and `relay` holds at least its `rows`
#   (docs/spec/deploy.md#backup; restore's reconcile rebuilds the cursors from the sessions and copies missing rows
#   between the engines both ways, docs/spec/deploy.md#restore step 6 and docs/spec/data.md#relays, so those may
#   differ);
#   `rows` is count() at backup time, and a merge collapses rows of one key (sightings aggregates, events replaces),
#   so the background merges of B must not change the count: the script stops them (SYSTEM STOP MERGES, an engine
#   setting, no data) before the restore and again after it, before the counts, and starts them before the roles start.
#   SYSTEM STOP MERGES holds only for tables that exist when it runs (measured on 26.8.59.11), and restore creates the
#   tables; so the rows that a merge on B collapsed between the restore start and the second stop (system.part_log,
#   MergeParts: read_rows less rows) are added back as restored rows of their table and partition, so a merge of
#   restored parts is not a loss (docs/EXIT.md#v0.3 row 5; from the restore start: the parts restore attaches can
#   merge before it ends). For `events`, the orphan DELETE of restore may be a lightweight DELETE (it masks rows; a
#   later merge drops them) or a mutation (MutatePart drops them). Measured on 26.8.59.11: count() with
#   `apply_deleted_mask = 0` counts the physical rows, masked ones too; MergeParts read_rows counts the masked rows it
#   drops; MutatePart read_rows less rows is the rows a mutation removed, and 0 for a lightweight DELETE. So each
#   partition of `events` is exact: physical rows + (read_rows less rows of every MergeParts and MutatePart of it since
#   the restore start) = its `rows`. Then `orphans_removed`, over the table: masked = physical less visible rows,
#   mutated = the MutatePart sum, late = read_rows less rows of the merges that ended at or after the start of the
#   DELETE (the earliest DELETE of bigbrotr.events in system.query_log of B since the restore start; only these can
#   drop masked rows): masked + mutated <= removed <= masked + mutated + late, so removed = masked + mutated when no
#   merge ended after the DELETE start. With `orphans_removed` above 0, query_log of B must hold that DELETE;
# - `doctor` exits 0 on B;
# - collect fetches the gap: 10 minutes after B starts, B holds sightings of this installation (src 0) of events with
#   created_at between the end of the backup and the start of the restore, of a history method (`req` or `neg`, or
#   their `_auth` forms: the gap comes back through history; live delivers only new events, so a back-dated or
#   re-broadcast live copy is no proof), written after the restore (their insert day `ins` at or after the restore day
#   and their first_seen after the restore start).
# ACC_BACKUP: the backup folder, on another file system than ACC_WORK (docs/spec/deploy.md#backup).
# Tools: docker, docker compose, jq, gh, git, sha256sum.
set -eu
ACC_NAME=v0.3-restore
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need docker "docker compose" jq
ACC_BACKUP=${ACC_BACKUP:-/var/tmp/bigbrotr-acceptance/restore}
candidate ""
trap down_all EXIT

install restore-a; a=$DIR
rm -rf "$ACC_BACKUP"; mkdir -p "$ACC_BACKUP"
sed -i "s|^BIGBROTR_BACKUP_URL=.*|BIGBROTR_BACKUP_URL=file://$ACC_BACKUP|" "$a/.env"
up "$a"
sleep 600
# The backup this script made: its id from `backup run --json` (bigbrotr.backup.run/1, docs/spec/cli.md#json-contract; the id
# key as in the items of bigbrotr.backup.list/1, docs/spec/cli.md#backup), never the newest of the list, which can be
# a daily backup of maintain that ended later.
bb "$a" backup run --json > "$a/backup.json" || acc_fail "backup run --json exited $?"
backup_end=$(date +%s)
id=$(jq -r 'select(.format == "bigbrotr.backup.run/1" and .ok == true) | .id // empty' "$a/backup.json")
test -n "$id" || acc_fail "backup run --json printed no bigbrotr.backup.run/1 with ok true and an id"
bb "$a" backup list --json | jq -e --arg id "$id" 'any(.items[]; .id == $id)' > /dev/null \
  || acc_fail "backup list does not name the backup $id that backup run made"
bb "$a" backup verify "$id" --all > "$a/verify.out" || acc_fail "backup verify $id --all exited $? (want 0)"
manifest="$ACC_BACKUP/backups/$id/BACKUP.json"
jq -e '.format == "bigbrotr.backup/1"' "$manifest" > /dev/null || acc_fail "no bigbrotr.backup/1 manifest at $manifest"
(cd "$a" && docker compose down > /dev/null 2>&1)

install restore-b; b=$DIR
for s in ch_admin ch_collect ch_census ch_reader pg_bigbrotr; do
  { test -s "$a/secrets/$s" && test -s "$b/secrets/$s"; } || acc_fail "secrets/$s is missing or empty on the old or the new host"
  cmp -s "$a/secrets/$s" "$b/secrets/$s" && acc_fail "secrets/$s of the new host equals the old one"
done
sed -i "s|^BIGBROTR_BACKUP_URL=.*|BIGBROTR_BACKUP_URL=file://$ACC_BACKUP|" "$b/.env"
cp "$a/secrets/identity_key" "$b/secrets/identity_key" && chmod 600 "$b/secrets/identity_key"
bb "$b" config env > /dev/null || acc_fail "config env on the new host failed"
{ (cd "$b" && docker compose up -d --wait clickhouse postgres > /dev/null 2>&1); } || acc_fail "the engines of the new host did not start"
ch "$b" "SYSTEM STOP MERGES" > /dev/null || acc_fail "SYSTEM STOP MERGES on the new host failed"
bb "$b" restore --list > /dev/null || acc_fail "restore --list exited $?"
restore_start=$(date +%s)
rc=0; bb "$b" restore "$id" --confirm="$id" --json > "$b/restore.json" 2> "$b/restore.err" || rc=$?
[ "$rc" -eq 0 ] || { tail -n 20 "$b/restore.err" >&2; acc_fail "restore $id --json exited $rc (want 0)"; }
removed=$(jq -r 'select(.format == "bigbrotr.restore/1") | .orphans_removed // empty' "$b/restore.json")
echo "$removed" | grep -qxE '[0-9]+' || acc_fail "restore --json printed no bigbrotr.restore/1 with orphans_removed"
echo "$ACC_NAME: restore of $id removed $removed events without a restored sighting"
quiesce "$b"
ch "$b" "SYSTEM FLUSH LOGS" > /dev/null || acc_fail "SYSTEM FLUSH LOGS on the new host failed"
# The orphan DELETE of restore: the earliest start (Unix microseconds) of a DELETE of bigbrotr.events since the restore
# start (a lightweight DELETE has query_kind Delete, an ALTER TABLE ... DELETE has Alter).
del=$(ch "$b" "SELECT count(), toString(toUnixTimestamp64Micro(min(query_start_time_microseconds))) FROM system.query_log
               WHERE event_time >= toDateTime($restore_start) AND query_kind IN ('Delete', 'Alter')
                 AND has(tables, 'bigbrotr.events') AND positionCaseInsensitive(query, 'DELETE') > 0") \
  || acc_fail "system.query_log of the new host cannot be read"
del_n=$(echo "$del" | cut -f1); del_t=$(echo "$del" | cut -f2)
if [ "$del_n" = 0 ]; then
  [ "$removed" = 0 ] || acc_fail "restore removed $removed orphan events, but system.query_log of B holds no DELETE of bigbrotr.events since the restore start"
  del_t=9000000000000000000
else
  echo "$ACC_NAME: the orphan DELETE of restore started at $del_t (Unix us, system.query_log of B)"
fi
# merged.txt: table, partition, then read_rows less rows since the restore start: of the merges that ended before the
# DELETE start, of the merges that ended at or after it, and of the mutations (MutatePart).
ch "$b" "SELECT table, partition_id,
                sumIf(toInt64(read_rows) - toInt64(rows), event_type = 'MergeParts' AND toUnixTimestamp64Micro(event_time_microseconds) < $del_t),
                sumIf(toInt64(read_rows) - toInt64(rows), event_type = 'MergeParts' AND toUnixTimestamp64Micro(event_time_microseconds) >= $del_t),
                sumIf(toInt64(read_rows) - toInt64(rows), event_type = 'MutatePart')
          FROM system.part_log
          WHERE database = 'bigbrotr' AND event_type IN ('MergeParts', 'MutatePart') AND event_time >= toDateTime($restore_start)
          GROUP BY table, partition_id" > "$b/merged.txt" || acc_fail "system.part_log of the new host cannot be read"
# merged T P [WHICH]: read_rows less rows on B in table T, partition P (every partition when P is empty); WHICH:
# merges (default: every merge), late (the merges that ended at or after the DELETE start) or mutated (MutatePart).
merged() {
  awk -v t="$1" -v p="$2" -v w="${3:-merges}" '$1 == t && (p == "" || $2 == p) {
      n += (w == "merges" ? $3 + $4 : w == "late" ? $4 : $5) }
    END { print n + 0 }' "$b/merged.txt"
}

jq -e '(.tables | length) > 0 and ([.tables[].table] | index("events")) != null and (.postgres | length) > 0' "$manifest" > /dev/null \
  || acc_fail "BACKUP.json names no partition of events, or no PostgreSQL table"
jq -r '.tables[] | "\(.table) \(.partition) \(.rows)"' "$manifest" > "$b/manifest-rows.txt"
masked=0
while read -r t p want; do
  if [ -n "$p" ]; then where="WHERE _partition_id = '$p'"; else where=""; fi
  got=$(ch "$b" "SELECT count() FROM bigbrotr.\`$t\` $where") || acc_fail "count of $t partition $p on B failed"
  if [ "$t" = events ]; then
    phys=$(ch "$b" "SELECT count() FROM bigbrotr.events $where SETTINGS apply_deleted_mask = 0") \
      || acc_fail "physical count of events partition $p on B failed"
    m=$(merged events "$p"); x=$(merged events "$p" mutated)
    [ $((phys + m + x)) = "$want" ] \
      || acc_fail "restored events partition '$p': $phys physical rows + $m collapsed by merges + $x removed by mutations = $((phys + m + x)), BACKUP.json $want"
    masked=$((masked + phys - got))
    continue
  fi
  m=$(merged "$t" "$p")
  [ "$m" = 0 ] || echo "$ACC_NAME: merges on B collapsed $m rows of $t partition '$p' before the counts"
  got=$((got + m))
  case $t in
    relays|hosts) [ "$got" -ge "$want" ] || acc_fail "restored $t partition '$p' has $got rows, fewer than the $want of BACKUP.json" ;;
    *) [ "$got" = "$want" ] || acc_fail "restored $t partition '$p' has $got rows, BACKUP.json $want" ;;
  esac
done < "$b/manifest-rows.txt"
late=$(merged events "" late); mutated=$(merged events "" mutated); lo=$((masked + mutated))
echo "$ACC_NAME: events: $masked rows masked by a DELETE, $mutated removed by mutations, $late collapsed by merges after the DELETE start; orphans_removed $removed"
if [ "$late" = 0 ]; then
  [ "$removed" = "$lo" ] || acc_fail "orphans_removed $removed, but $lo events rows were masked or removed on B (no merge after the DELETE start)"
else
  { [ "$removed" -ge "$lo" ] && [ "$removed" -le $((lo + late)) ]; } \
    || acc_fail "orphans_removed $removed outside $lo to $((lo + late)) (masked $masked + mutated $mutated, plus $late of the merges after the DELETE start)"
fi
jq -r '.postgres[] | "\(.table) \(.rows)"' "$manifest" > "$b/manifest-pg.txt"
while read -r t want; do
  got=$(pg "$b" "SELECT count(*) FROM \"$t\"") || acc_fail "count of PostgreSQL $t on B failed"
  case $t in
    cursor) echo "$ACC_NAME: PostgreSQL cursor has $got rows, BACKUP.json $want (rebuilt by reconcile, not compared)" ;;
    relay) [ "$got" -ge "$want" ] || acc_fail "restored PostgreSQL relay has $got rows, fewer than the $want of BACKUP.json" ;;
    *) [ "$got" = "$want" ] || acc_fail "restored PostgreSQL $t has $got rows, BACKUP.json $want" ;;
  esac
done < "$b/manifest-pg.txt"
echo "$ACC_NAME: every table and partition of BACKUP.json restored ($(wc -l < "$b/manifest-rows.txt") partitions), orphans_removed $removed"
mv "$b/bigbrotr.toml.restored" "$b/bigbrotr.toml"
{ bb "$b" config check > /dev/null && bb "$b" config env > /dev/null; } || acc_fail "config check or config env with the restored bigbrotr.toml failed"

ch "$b" "SYSTEM START MERGES" > /dev/null || acc_fail "SYSTEM START MERGES on the new host failed"
{ (cd "$b" && docker compose up -d --wait > /dev/null 2>&1); } || acc_fail "docker compose up -d after the restore failed"
bb "$b" doctor > "$b/doctor.out" || acc_fail "doctor on the new host exited $? (want 0)"
sleep 600
gap=$(ch "$b" "SELECT count() FROM (SELECT created_at, id, relay, method, min(first_seen) AS fs, min(ins) AS i
                 FROM bigbrotr.sightings WHERE src = 0 AND created_at >= $backup_end AND created_at < $restore_start
                   AND method IN ('req', 'neg', 'req_auth', 'neg_auth')
                 GROUP BY created_at, id, relay, method, src)
               WHERE fs >= fromUnixTimestamp64Milli(toInt64($restore_start * 1000)) AND i >= toUInt16(intDiv($restore_start, 86400))")
echo "$ACC_NAME: history sightings of the gap ($backup_end to $restore_start) written after the restore: $gap"
[ "$gap" -gt 0 ] || acc_fail "collect did not fetch the gap between the backup and the restore"
