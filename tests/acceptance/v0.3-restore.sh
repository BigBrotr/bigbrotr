#!/bin/sh
# v0.3 exit, row 5 of docs/EXIT.md#v0.3: backup, verify and restore on an empty host with new engine passwords, of
# 10 minutes of collect (docs/spec/deploy.md#restore). Installation A: init --yes, a file:// backup target, 10 minutes
# of collect, `backup run` while collect runs, `backup verify <id> --all`, then A stops (the failed host). Installation
# B, the new host: a new folder with `init --yes` (new engine passwords), the same target, the kept identity key, the
# documented steps 3 to 9. Pass:
# - `backup verify` exits 0;
# - B's engine passwords differ from A's;
# - `restore` exits 0 and prints how many events without a restored sighting it removed;
# - `doctor` exits 0 on B;
# - the restored rows equal the manifest less that count: for each record table that BACKUP.json names, the rows of
#   the table on B (the script's own count, the measure of the manifest: rows of active parts) equal the rows that
#   the manifest names, and events equal them less the removed count;
# - collect fetches the gap: 10 minutes after B starts, B holds events with created_at between the backup and the
#   restore, fetched again by req or neg.
# ACC_BACKUP: the backup folder, on another file system than ACC_WORK (docs/spec/deploy.md#backup).
set -eu
ACC_NAME=v0.3-restore
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
ACC_BACKUP=${ACC_BACKUP:-/var/tmp/bigbrotr-acceptance/restore}
candidate
trap down_all EXIT

install restore-a; a=$DIR
rm -rf "$ACC_BACKUP"; mkdir -p "$ACC_BACKUP"
sed -i "s|^BIGBROTR_BACKUP_URL=.*|BIGBROTR_BACKUP_URL=file://$ACC_BACKUP|" "$a/.env"
up "$a"
sleep 600
bb "$a" backup run > "$a/backup.out" || acc_fail "backup run exited $?"
backup_end=$(date +%s)
id=$(bb "$a" backup list --json | jq -r '.items | sort_by(.id) | last | .id // empty')
test -n "$id" || acc_fail "backup list names no backup"
bb "$a" backup verify "$id" --all > "$a/verify.out" || acc_fail "backup verify $id --all exited $? (want 0)"
manifest="$ACC_BACKUP/backups/$id/BACKUP.json"
jq -e '.format == "bigbrotr.backup/1"' "$manifest" > /dev/null || acc_fail "no bigbrotr.backup/1 manifest at $manifest"
(cd "$a" && docker compose down > /dev/null 2>&1)

install restore-b; b=$DIR
for s in ch_admin ch_collect ch_census ch_reader pg_bigbrotr; do
  cmp -s "$a/secrets/$s" "$b/secrets/$s" && acc_fail "secrets/$s of the new host equals the old one"
done
sed -i "s|^BIGBROTR_BACKUP_URL=.*|BIGBROTR_BACKUP_URL=file://$ACC_BACKUP|" "$b/.env"
cp "$a/secrets/identity_key" "$b/secrets/identity_key" && chmod 600 "$b/secrets/identity_key"
bb "$b" config env > /dev/null || acc_fail "config env on the new host failed"
{ (cd "$b" && docker compose up -d --wait clickhouse postgres > /dev/null 2>&1); } || acc_fail "the engines of the new host did not start"
bb "$b" restore --list > /dev/null || acc_fail "restore --list exited $?"
restore_start=$(date +%s)
rc=0; bb "$b" restore "$id" --confirm="$id" > "$b/restore.out" 2>&1 || rc=$?
[ "$rc" -eq 0 ] || { tail -n 20 "$b/restore.out" >&2; acc_fail "restore $id exited $rc (want 0)"; }
removed=$(sed -n 's/.*[^0-9,]\([0-9][0-9,]*\) events without a restored sighting.*/\1/p' "$b/restore.out" | tr -d , | head -n 1)
test -n "$removed" || acc_fail "restore does not print how many events without a restored sighting it removed"
echo "$ACC_NAME: restore of $id removed $removed events without a restored sighting"
mv "$b/bigbrotr.toml.restored" "$b/bigbrotr.toml"
{ bb "$b" config check > /dev/null && bb "$b" config env > /dev/null; } || acc_fail "config check or config env with the restored bigbrotr.toml failed"

for t in $(jq -r '[.. | objects | select(has("table") and has("partition") and has("rows")) | .table] | unique | .[]' "$manifest"); do
  want=$(jq --arg t "$t" '[.. | objects | select(has("table") and has("partition") and has("rows") and .table == $t) | .rows] | add' "$manifest")
  [ "$t" = events ] && want=$((want - removed))
  got=$(ch "$b" "SELECT count() FROM bigbrotr.\`$t\`")
  [ "$got" = "$want" ] || acc_fail "restored $t has $got rows, the manifest less the removed events $want"
done
jq -e '[.. | objects | select(has("table") and has("partition") and has("rows")) | .table] | index("events") != null' "$manifest" > /dev/null \
  || acc_fail "the manifest names no partition of events with its rows"

{ (cd "$b" && docker compose up -d --wait > /dev/null 2>&1); } || acc_fail "docker compose up -d after the restore failed"
bb "$b" doctor > "$b/doctor.out" || acc_fail "doctor on the new host exited $? (want 0)"
sleep 600
gap=$(ch "$b" "SELECT uniqExact(id) FROM bigbrotr.sightings WHERE src = 0 AND method IN ('req', 'neg', 'req_auth', 'neg_auth')
                 AND created_at >= $backup_end AND created_at < $restore_start
                 AND first_seen >= fromUnixTimestamp64Milli(toInt64($restore_start * 1000))")
echo "$ACC_NAME: events of the gap ($backup_end to $restore_start) fetched again by req or neg: $gap"
[ "$gap" -gt 0 ] || acc_fail "collect did not fetch the gap between the backup and the restore"
