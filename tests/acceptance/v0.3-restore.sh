#!/bin/sh
# v0.3 exit, row 5 of docs/EXIT.md#v0.3: backup, verify and restore on an empty host with new engine passwords, of
# 10 minutes of collect (docs/spec/deploy.md#restore). Installation A: init --yes, a file:// backup target, 10 minutes
# of collect, `backup run` while collect runs, `backup verify <id> --all`, then A stops (the failed host). Installation
# B, the new host: a new folder with `init --yes` (new engine passwords), the same target, the kept identity key, the
# documented steps 3 to 9. Pass:
# - `backup verify` exits 0;
# - B's engine passwords differ from A's;
# - `restore --json` exits 0 and prints bigbrotr.restore/1 with `orphans_removed` (docs/spec/cli.md#backup);
# - BACKUP.json leaves out no table: before A stops, the script lists, by its own SQL, the active partitions
#   (system.parts, `partition_id`) of every table of the database `bigbrotr` on A, once before `backup run` and once
#   after it; each partition in both lists existed at backup time, so BACKUP.json names it (`partition` is the
#   `partition_id`, `all` for a table with no PARTITION BY; docs/spec/deploy.md#backup). Left out: the tables that
#   deploy.md#backup does not back up: the locators `id_index`, `tags`, `by_time`, `by_author`, `by_arrival`
#   ("not copied; rebuilt from the record"), and the derived tables that are neither record nor statistics tables
#   (docs/spec/data.md#tables): `relay_latest`, `relay_health_day`, `derived_state`, and the working tables
#   `prune_keys`, `day_pairs`, `day_events`, `day_new`, `absence_pairs`, `follows_next`,
#   `day_tags`, `author_month_work`, `holder_groups`. The ClickHouse ledger
#   `schema_migrations` is copied as a piece, so it is not left out. Every table of the user schemas of A's
#   PostgreSQL, its ledger included, is in `postgres[]` ("the binary copies every table");
# - the rows of each table and partition that BACKUP.json names (`tables[].rows`, count() at backup time) equal the
#   restored rows (count() of that partition on B, before any role starts), and the ClickHouse identity copies
#   `relays` and `hosts` hold at least their rows; each PostgreSQL table of `postgres[]` other than `cursor`,
#   `relay`, `host`, `marked_day`, `derived` and `job` equals its `rows`, and these five hold at least their `rows` (restore marks
#   the insert days at and after the cut for the locators, docs/spec/data.md "After a restore", and writes rows of its
#   own in `derived` and `job`); each `derived.tbl`, and each `job.id` with its `name`, that A had before the
#   backup is on B
#   (docs/spec/deploy.md#backup; restore's reconcile rebuilds the cursors from the sessions and copies missing rows
#   between the engines both ways, docs/spec/deploy.md#restore step 6 and docs/spec/data.md#relays, so those may
#   differ);
#   `rows` is count() at backup time, and a merge collapses rows of one key (sightings aggregates, events replaces),
#   so the merges of B must not change the count. Before the restore the script stops the merges on every volume of
#   every storage policy of B (SYSTEM STOP MERGES ON VOLUME, one per row of system.storage_policies: an engine
#   setting, no data). Measured on 26.8.59.11: it holds for tables created after it, as restore creates them (12
#   parts of each table stayed unmerged), and a lightweight DELETE still runs (it masks rows and rewrites no row).
#   After the counts it starts them again (SYSTEM START MERGES ON VOLUME; a plain SYSTEM START MERGES does not undo
#   it, measured). The rows that a merge of B still collapsed since the restore start (system.part_log, MergeParts:
#   read_rows less rows) are added back to their table and partition, as the row says. `events` is exact: in each
#   partition the rows on disk (count() with `apply_deleted_mask = 0`, the rows that the orphan DELETE masked
#   included) equal `rows`, and over the table `orphans_removed` equals the distinct events of the masked rows;
#   `transitions` too: the rows on disk equal `rows`, and the masked ones are exactly those of the masked events;
# - the removed rows are the orphans of docs/spec/data.md "After a restore", by the script's own SQL on B: no visible
#   event with `ins` at or after the cut (BACKUP.json `epoch.insert_day`) lacks a restored sighting with `ins` at or after
#   the cut, and every masked row (`_row_exists` 0, read with `apply_deleted_mask = 0`) has `ins` at or after the cut
#   and no restored sighting; the cleanup acts on the insert days with provenance `all`, so every `config_log` row of
#   B must say `all` (the default of init --yes);
# - `doctor` exits 0 on B;
# - collect fetches the gap: 10 minutes after B starts, B holds sightings of this installation (src 0) of events with
#   created_at between the end of the backup and the start of the restore, of a history method (`req` or `neg`, or
#   their `_auth` forms: the gap comes back through history; live delivers only new events, so a back-dated or
#   re-broadcast live copy is no proof), written after the restore (their insert day `ins` at or after the restore day
#   and their first_seen after the restore start).
# ACC_BACKUP: the backup folder, on another file system than ACC_WORK (docs/spec/deploy.md#backup).
# Tools: docker, docker compose, jq, gh, git, sha256sum, comm.
set -eu
ACC_NAME=v0.3-restore
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need docker "docker compose" jq gh git sha256sum comm
ACC_BACKUP=${ACC_BACKUP:-/var/tmp/bigbrotr-acceptance/restore}
candidate ""
trap down_all EXIT

install restore-a; a=$DIR
rm -rf "$ACC_BACKUP"; mkdir -p "$ACC_BACKUP"
sed -i "s|^BIGBROTR_BACKUP_URL=.*|BIGBROTR_BACKUP_URL=file://$ACC_BACKUP|" "$a/.env"
up "$a"
sleep 600
# parts FILE: to FILE one line "<table> <partition_id>" per active partition of each table of `bigbrotr` on A that a
# backup holds (docs/spec/deploy.md#backup), sorted.
parts() {
  ch "$a" "SELECT DISTINCT table, partition_id FROM system.parts WHERE database = 'bigbrotr' AND active
             AND table NOT IN ('id_index', 'tags', 'by_time', 'by_author', 'by_arrival', 'relay_latest', 'relay_health_day',
                               'derived_state', 'prune_keys', 'day_pairs', 'day_events', 'day_new', 'absence_pairs',
                               'follows_next', 'day_tags', 'author_month_work', 'holder_groups')
             AND NOT startsWith(table, '.inner') FORMAT TSV" > "$1.tsv" || acc_fail "system.parts of the old host cannot be read"
  tr '\t' ' ' < "$1.tsv" | LC_ALL=C sort -u > "$1"
  # A masked row is on disk and in the backup but not in count(): the counts of events and transitions on B need none on A.
  n=$(ch "$a" "SELECT count() FROM system.parts WHERE database = 'bigbrotr' AND table IN ('events', 'transitions') AND active AND has_lightweight_delete") \
    || acc_fail "system.parts of the old host cannot be read"
  [ "$n" = 0 ] || acc_fail "the old host has $n active parts of events or transitions with masked rows: count() of BACKUP.json leaves them out, so the restored rows cannot be compared"
}
parts "$a/parts.before"
# Restore adds rows of its own to `derived` and `job`, and can give them the ids of lost rows, so the counts and the ids
# alone cannot show a loss: the keys do, with the name of each job.
keys() { pg "$1" "SELECT 'derived ' || tbl FROM derived UNION ALL SELECT 'job ' || id || ' ' || name FROM job" > "$1/keys.out" && LC_ALL=C sort "$1/keys.out"; }
keys "$a" > "$a/keys.want" || acc_fail "the rows of derived and job of the old host cannot be read"
echo "$ACC_NAME: the old host has $(grep -c '^derived ' "$a/keys.want") rows in derived and $(grep -c '^job ' "$a/keys.want") in job before the backup"
bb "$a" backup run --json > "$a/backup.json" || acc_fail "backup run --json exited $?"
backup_end=$(date +%s)
parts "$a/parts.after"
LC_ALL=C comm -12 "$a/parts.before" "$a/parts.after" > "$a/parts.want"
grep -q '^events ' "$a/parts.want" || acc_fail "the old host has no partition of events before and after the backup"
pg "$a" "SELECT tablename FROM pg_tables WHERE schemaname NOT IN ('pg_catalog', 'information_schema')" > "$a/pg.tables" \
  || acc_fail "the PostgreSQL tables of the old host cannot be read"
LC_ALL=C sort -u "$a/pg.tables" > "$a/pg.want"
test -s "$a/pg.want" || acc_fail "the old host has no PostgreSQL table"
# The backup this script made: its id from `backup run --json` (bigbrotr.backup.run/1, docs/spec/cli.md#json-contract; the id
# key as in the items of bigbrotr.backups/1, docs/spec/cli.md#backup), never the newest of the list, which can be
# a daily backup of maintain that ended later.
id=$(jq -r 'select(.format == "bigbrotr.backup.run/1" and .ok == true) | .id // empty' "$a/backup.json")
test -n "$id" || acc_fail "backup run --json printed no bigbrotr.backup.run/1 with ok true and an id"
bb "$a" backup list --json | jq -e --arg id "$id" 'any(.items[]; .id == $id)' > /dev/null \
  || acc_fail "backup list does not name the backup $id that backup run made"
bb "$a" backup verify "$id" --all > "$a/verify.out" || acc_fail "backup verify $id --all exited $? (want 0)"
manifest="$ACC_BACKUP/backups/$id/BACKUP.json"
jq -e '.format == "bigbrotr.backup/1"' "$manifest" > /dev/null || acc_fail "no bigbrotr.backup/1 manifest at $manifest"
# Every partition and PostgreSQL table that existed at backup time is in BACKUP.json.
jq -r '.tables[] | "\(.table) \(.partition)"' "$manifest" | LC_ALL=C sort -u > "$a/parts.manifest"
miss=$(LC_ALL=C comm -23 "$a/parts.want" "$a/parts.manifest" | head -n 5 | tr '\n' ',')
[ -z "$miss" ] || acc_fail "BACKUP.json leaves out partitions that existed on the old host before and after the backup (table partition_id): $miss"
jq -r '.postgres[].table | sub("^[^.]*[.]"; "")' "$manifest" | LC_ALL=C sort -u > "$a/pg.manifest"
miss=$(LC_ALL=C comm -23 "$a/pg.want" "$a/pg.manifest" | head -n 5 | tr '\n' ',')
[ -z "$miss" ] || acc_fail "BACKUP.json leaves out PostgreSQL tables of the old host: $miss"
# Row 18 relies on this drill for the `samples` rows. A spot check writes them only when a session ends with a claim
# to test (a walk's empty page, a NIP-77 session; docs/spec/data.md#samples, docs/spec/collect.md#spot-checks), which 10
# minutes of collect may not reach: the script prints what BACKUP.json holds, and compares it with the rest.
sr=$(jq '[.tables[] | select(.table == "samples") | .rows] | add // 0' "$manifest")
if [ "$sr" -gt 0 ] 2> /dev/null; then echo "$ACC_NAME: BACKUP.json holds $sr samples rows (row 18): compared below, partition by partition"
else echo "$ACC_NAME: BACKUP.json holds no samples row: no spot check ran in the 10 minutes, so this run does not show row 18's samples clause"; fi
echo "$ACC_NAME: BACKUP.json names the $(grep -c . "$a/parts.want") partitions and $(grep -c . "$a/pg.want") PostgreSQL tables of the old host"
cut=$(jq -r '.epoch.insert_day // empty' "$manifest")
echo "$cut" | grep -qxE '[0-9]{4}-[0-9]{2}-[0-9]{2}' || acc_fail "BACKUP.json has no epoch.insert_day (the insert day of the cut)"
cut=$(($(date -u -d "$cut" +%s) / 86400))  # the raw tables hold the day as a number
(cd "$a" && docker compose down > /dev/null 2>&1)

install restore-b; b=$DIR
for s in ch_admin ch_collect ch_census ch_reader ch_reader_public pg_bigbrotr pg_reader; do
  { test -s "$a/secrets/$s" && test -s "$b/secrets/$s"; } || acc_fail "secrets/$s is missing or empty on the old or the new host"
  cmp -s "$a/secrets/$s" "$b/secrets/$s" && acc_fail "secrets/$s of the new host equals the old one"
done
sed -i "s|^BIGBROTR_BACKUP_URL=.*|BIGBROTR_BACKUP_URL=file://$ACC_BACKUP|" "$b/.env"
cp "$a/secrets/identity_key" "$b/secrets/identity_key" && chmod 600 "$b/secrets/identity_key"
bb "$b" config env > /dev/null || acc_fail "config env on the new host failed"
{ (cd "$b" && docker compose up -d --wait clickhouse postgres > /dev/null 2>&1); } || acc_fail "the engines of the new host did not start"
# volumes WORD: SYSTEM WORD MERGES ON VOLUME of each volume of each storage policy of B.
volumes() {
  { ch "$b" "SELECT policy_name, volume_name FROM system.storage_policies FORMAT TSV" > "$b/volumes.tsv" \
      && test -s "$b/volumes.tsv"; } || acc_fail "system.storage_policies of the new host cannot be read"
  while IFS="$(printf '\t')" read -r pol vol; do
    ch "$b" "SYSTEM $1 MERGES ON VOLUME \`$pol\`.\`$vol\`" > /dev/null || acc_fail "SYSTEM $1 MERGES ON VOLUME $pol.$vol on the new host failed"
  done < "$b/volumes.tsv"
}
volumes STOP
bb "$b" backup list > /dev/null || acc_fail "backup list exited $?"
restore_start=$(date +%s)
rc=0; bb "$b" restore "$id" --confirm="$id" --json > "$b/restore.json" 2> "$b/restore.err" || rc=$?
[ "$rc" -eq 0 ] || { tail -n 20 "$b/restore.err" >&2; acc_fail "restore $id --json exited $rc (want 0)"; }
removed=$(jq -r 'select(.format == "bigbrotr.restore/1") | .orphans_removed // empty' "$b/restore.json")
echo "$removed" | grep -qxE '[0-9]+' || acc_fail "restore --json printed no bigbrotr.restore/1 with orphans_removed"
echo "$ACC_NAME: restore of $id removed $removed events without a restored sighting"
# The orphan DELETE masks rows by a mutation; wait until it is done (quiesce stops every merge and mutation after).
i=0
while [ "$(ch "$b" "SELECT count() FROM system.mutations WHERE database = 'bigbrotr' AND NOT is_done")" != 0 ]; do
  i=$((i + 1)); [ $i -le 120 ] || acc_fail "a mutation on the new host still runs after 600 s"
  sleep 5
done
quiesce "$b"
ch "$b" "SYSTEM FLUSH LOGS" > /dev/null || acc_fail "SYSTEM FLUSH LOGS on the new host failed"
# merged.txt: table, partition, read_rows less rows of the merges on B since the restore start.
ch "$b" "SELECT table, partition_id, sum(toInt64(read_rows) - toInt64(rows)) FROM system.part_log
          WHERE database = 'bigbrotr' AND event_type = 'MergeParts' AND event_time >= toDateTime($restore_start)
          GROUP BY table, partition_id FORMAT TSV" > "$b/merged.txt" || acc_fail "system.part_log of the new host cannot be read"
merged() { awk -F '\t' -v t="$1" -v p="$2" '$1 == t && $2 == p { n += $3 } END { print n + 0 }' "$b/merged.txt"; }

jq -e '(.tables | length) > 0 and (.postgres | length) > 0' "$manifest" > /dev/null \
  || acc_fail "BACKUP.json names no ClickHouse partition, or no PostgreSQL table"
jq -r '.tables[] | "\(.table) \(.partition) \(.rows)"' "$manifest" > "$b/manifest-rows.txt"
vis=0; phys=0; tvis=0; tphys=0
while read -r t p want; do
  { [ -n "$p" ] && [ -n "$want" ]; } || acc_fail "BACKUP.json has a tables[] item of $t with no partition or no rows"
  got=$(ch "$b" "SELECT count() FROM bigbrotr.\`$t\` WHERE _partition_id = '$p'") || acc_fail "count of $t partition $p on B failed"
  m=$(merged "$t" "$p")
  if [ "$t" = events ] || [ "$t" = transitions ]; then  # restore masks rows of these two
    # Merges are stopped on every volume of B, so none collapsed rows of them; if one did, the masked rows on disk
    # cannot be compared, and the failure says so.
    [ "$m" = 0 ] || acc_fail "a merge of $t ran on B (partition '$p', $m rows collapsed) although merges were stopped: the rows on disk cannot be compared"
    ph=$(ch "$b" "SELECT count() FROM bigbrotr.$t WHERE _partition_id = '$p' SETTINGS apply_deleted_mask = 0") \
      || acc_fail "count of $t partition $p with the masked rows on B failed"
    [ "$ph" = "$want" ] \
      || acc_fail "restored $t partition '$p': $ph rows on disk (masked rows included; merges since the restore start collapsed $m), BACKUP.json $want"
    if [ "$t" = events ]; then vis=$((vis + got)); phys=$((phys + ph)); else tvis=$((tvis + got)); tphys=$((tphys + ph)); fi
    continue
  fi
  [ "$m" = 0 ] || echo "$ACC_NAME: merges on B collapsed $m rows of $t partition '$p' before the counts"
  got=$((got + m))
  case $t in
    relays|hosts) [ "$got" -ge "$want" ] || acc_fail "restored $t partition '$p' has $got rows, fewer than the $want of BACKUP.json" ;;
    *) [ "$got" = "$want" ] || acc_fail "restored $t partition '$p' has $got rows, BACKUP.json $want" ;;
  esac
done < "$b/manifest-rows.txt"
# orphans_removed counts events: two rows of one key that no merge has joined yet are one event.
orph=$(ch "$b" "SELECT count() FROM (SELECT 1 FROM bigbrotr.events WHERE NOT _row_exists GROUP BY kind, pubkey, created_at, id)
                  SETTINGS apply_deleted_mask = 0") || acc_fail "the masked events on B cannot be counted"
echo "$ACC_NAME: events: $phys rows on disk, $vis visible, $((phys - vis)) masked ($orph events); orphans_removed $removed"
echo "$ACC_NAME: transitions: $tphys rows on disk, $tvis visible, $((tphys - tvis)) masked"
[ "$tphys" -gt 0 ] || echo "$ACC_NAME: BACKUP.json holds no transitions row: nothing of that table was compared"
[ "$removed" = "$orph" ] || acc_fail "orphans_removed $removed, but $orph events are masked on B ($phys rows on disk, $vis visible)"
# The orphans of docs/spec/data.md "After a restore", by the script's own SQL.
prov=$(ch "$b" "SELECT count(), countIf(toString(provenance) != 'all') FROM bigbrotr.config_log") || acc_fail "config_log on B cannot be read"
{ [ "$(echo "$prov" | cut -f1)" -gt 0 ] && [ "$(echo "$prov" | cut -f2)" = 0 ]; } \
  || acc_fail "config_log on B has $(echo "$prov" | cut -f1) rows, $(echo "$prov" | cut -f2) of them not provenance all: the orphans cannot be judged"
left=$(ch "$b" "SELECT count() FROM bigbrotr.events WHERE ins >= $cut
                  AND (created_at, id) NOT IN (SELECT created_at, id FROM bigbrotr.sightings WHERE ins >= $cut)") \
  || acc_fail "the visible orphans on B cannot be counted"
[ "$left" = 0 ] || acc_fail "$left visible events on B with ins at or after the cut $cut have no restored sighting: restore left orphans"
odd=$(ch "$b" "SELECT count(), countIf(ins < $cut OR (created_at, id) IN (SELECT created_at, id FROM bigbrotr.sightings))
                 FROM bigbrotr.events WHERE NOT _row_exists SETTINGS apply_deleted_mask = 0") \
  || acc_fail "the masked events on B cannot be read"
[ "$(echo "$odd" | cut -f1)" = $((phys - vis)) ] || acc_fail "masked events on B: $(echo "$odd" | cut -f1) with _row_exists 0, $((phys - vis)) by the counts"
[ "$(echo "$odd" | cut -f2)" = 0 ] \
  || acc_fail "$(echo "$odd" | cut -f2) masked events on B are no orphans (ins before the cut $cut, or a restored sighting)"
tr=$(ch "$b" "SELECT countIf(NOT _row_exists AND NOT o), countIf(_row_exists AND o)
                FROM (SELECT _row_exists, (created_at, id) IN (SELECT created_at, id FROM bigbrotr.events WHERE NOT _row_exists) AS o
                      FROM bigbrotr.transitions) SETTINGS apply_deleted_mask = 0") || acc_fail "the masked transitions on B cannot be read"
[ "$tr" = "$(printf '0\t0')" ] || acc_fail "transitions on B (masked with an event that stays, left with a removed event): $tr, want 0 and 0"
jq -r '.postgres[] | "\(.table | sub("^[^.]*[.]"; "")) \(.rows)"' "$manifest" > "$b/manifest-pg.txt"
while read -r t want; do
  got=$(pg "$b" "SELECT count(*) FROM \"$t\"") || acc_fail "count of PostgreSQL $t on B failed"
  case $t in
    cursor) echo "$ACC_NAME: PostgreSQL cursor has $got rows, BACKUP.json $want (rebuilt by reconcile, not compared)" ;;
    relay|host|marked_day|derived|job) [ "$got" -ge "$want" ] || acc_fail "restored PostgreSQL $t has $got rows, fewer than the $want of BACKUP.json" ;;
    *) [ "$got" = "$want" ] || acc_fail "restored PostgreSQL $t has $got rows, BACKUP.json $want" ;;
  esac
done < "$b/manifest-pg.txt"
keys "$b" > "$b/keys.have" || acc_fail "the rows of derived and job on B cannot be read"
miss=$(LC_ALL=C comm -23 "$a/keys.want" "$b/keys.have" | head -n 5 | tr '\n' ',')
[ -z "$miss" ] || acc_fail "restore lost rows that the old host had before the backup (table key): $miss"
echo "$ACC_NAME: every table and partition of BACKUP.json restored ($(wc -l < "$b/manifest-rows.txt") partitions), orphans_removed $removed"
mv "$b/bigbrotr.toml.restored" "$b/bigbrotr.toml"
{ bb "$b" config check > /dev/null && bb "$b" config env > /dev/null; } || acc_fail "config check or config env with the restored bigbrotr.toml failed"

ch "$b" "SYSTEM START MERGES" > /dev/null || acc_fail "SYSTEM START MERGES on the new host failed"
volumes START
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
