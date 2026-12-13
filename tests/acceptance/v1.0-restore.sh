#!/bin/sh
# v1.0 exit, row 9 of docs/EXIT.md#v1.0: the restore drill at size. Backup, verify and restore of the 7-day record of
# staging (after the 7-day run of row 2, run folder /work/staging/run7d) on an empty host with new engine passwords, by
# the steps of docs/spec/deploy.md#restore ("On a new host"). Pass values, as v0.3 row 5:
# - `backup verify` exit 0: the script takes a backup of staging (`backup run --tag drill-<time>`) and proves every
#   partition of it (`backup verify <id> --all`, docs/spec/cli.md#backup);
# - `restore --json` exits 0 and prints bigbrotr.restore/1 with `orphans_removed` (docs/spec/cli.md#backup);
# - the rows of each table and partition that BACKUP.json names (`tables[].rows`, count() at backup time) equal the
#   restored rows (count() of that partition, before any role starts), those of `events` less `orphans_removed` in
#   total (each `events` partition at most its manifest rows); each PostgreSQL table of `postgres[]` other than `cursor`
#   and `relay` equals its `rows`, `relay` holds at least its `rows`, and `cursor` is not compared (restore's reconcile
#   rebuilds `cursor` from the sessions and copies missing relays, docs/spec/deploy.md#restore; v0.3 row 5);
# - `doctor` exit 0 on the restored install;
# - the record is the 7-day record: staging's oldest sighting (src 0) is from RUN_START of the 7-day run or before;
# - collect fetches the gap: within 3,600 s of the start of the restored install, its record holds events whose
#   created_at lies between the cut of the backup and that start, first seen after that start by a history method
#   (req or neg, with or without auth), so a live arrival does not count.
# Staging (project bigbrotr-staging, its install folder from the label com.docker.compose.project.working_dir of its
# collect container) must run the build of the commit under test (same_build), so the backup and the restore are of
# that build. The empty host is the install folder $ACC_WORK/restore-v1.0, made by `install` of lib.sh from staging's
# compose.yaml and image: its own Compose project, no published port, its own `edge` subnet, so it runs beside staging;
# `init --yes` gives new engine passwords (no engine secret of the new install equals the file of staging).
# It reads the backup from staging's target and writes nothing there; before its roles start, its backup target is
# turned off, so its maintain never writes at staging's target. It copies no key of staging: a drill must not act
# under the staging identity. Staging's record is never written; only its backup target gets the new backup. The drill
# reads BACKUP.json from a file:// target. The id of the drill's backup goes to $RUN_LOG/restore-backup.id: row 8
# restores that backup on the target disks (v1.0-disks.sh reads it).
# Tools: docker compose, jq, cmp.
set -eu
ACC_NAME=v1.0-restore
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need "docker compose" jq cmp
P=bigbrotr-staging
RUN_LOG=/work/staging/run7d
GAP_WAIT_S=3600
name=$ACC_NAME
fail() { acc_fail "$@"; }

test -s "$RUN_LOG/RUN_START" || fail "no $RUN_LOG/RUN_START: the 7-day run of row 2 has not run, so there is no 7-day record"
start=$(cat "$RUN_LOG/RUN_START")
[ $(($(date +%s) - start / 1000)) -ge 604800 ] || fail "the 7-day run started under 7 days ago: no 7-day record yet"
cid=$(docker compose -p "$P" ps -q collect 2> /dev/null | head -n 1)
[ -n "$cid" ] || fail "no collect service on the staging stack (project $P): nothing to back up, so not passed"
STAGING=$(docker inspect -f '{{index .Config.Labels "com.docker.compose.project.working_dir"}}' "$cid")
{ [ -x "$STAGING/bigbrotr" ] && [ -f "$STAGING/compose.yaml" ]; } || fail "no staging install folder at '$STAGING' (bigbrotr, compose.yaml)"
same_build "$STAGING" collect
# The 7-day record is still on staging: its oldest sighting is from before RUN_START (a schema rebuild would drop it).
first=$(ch "$STAGING" "SELECT toUnixTimestamp64Milli(min(first_seen)) FROM bigbrotr.sightings WHERE src = 0") \
  || fail "the staging sightings cannot be read"
check "${first:-none}" "<=" "$start" "the oldest sighting of staging (Unix ms), against RUN_START of the 7-day run: the record of the run must still be there"
migrated() {  # the exit code of the one-shot migrate service that `docker compose up -d` started (at most 600 s)
  i=0
  while [ $i -lt 120 ]; do
    s=$(docker inspect -f '{{.State.Status}} {{.State.ExitCode}}' "$(docker compose ps -a -q migrate | head -n 1)" 2> /dev/null || true)
    case "$s" in exited*) echo "${s#exited }"; return 0 ;; esac
    i=$((i + 1)); sleep 5
  done
  echo "still running after 600 s"
}
sbb() { bb "$STAGING" "$@"; }
sbb --version > /dev/null 2>&1 || fail "the staging bigbrotr does not run"
image=$(docker inspect --format '{{.Config.Image}}' "$cid")
echo "$name: staging build $(sbb --version) · $image · commit $(docker inspect --format '{{index .Config.Labels "org.opencontainers.image.revision"}}' "$cid")"
target=$(sed -n 's/^BIGBROTR_BACKUP_URL=//p' "$STAGING/.env" | tail -n 1)
case "$target" in
  file://*) root=${target#file://} ;;
  *) fail "staging's backup target is '$target', not file://: the drill reads BACKUP.json from a file:// target" ;;
esac

# Backup and verify, on staging.
tag="drill-$(date -u +%Y%m%dT%H%M)"
sbb backup run --tag "$tag" || fail "backup run on staging failed"
id=$(sbb backup list --json | jq -r --arg t "$tag" '[.items[] | select(.tag == $t)] | last | .id // empty')
[ -n "$id" ] || fail "backup list names no backup with the tag $tag"
code=0; sbb backup verify "$id" --all || code=$?
[ "$code" = 0 ] || fail "backup verify $id --all exited $code, not 0"
echo "$id" > "$RUN_LOG/restore-backup.id"
manifest="$root/backups/$id/BACKUP.json"
jq -e '.format == "bigbrotr.backup/1"' "$manifest" > /dev/null 2>&1 || fail "no bigbrotr.backup/1 manifest at $manifest"
jq -e '(.tables | length) > 0 and ([.tables[].table] | index("events")) != null and (.postgres | length) > 0' "$manifest" > /dev/null \
  || fail "BACKUP.json names no partition of events, or no PostgreSQL table"
cut=$(echo "$id" | sed 's/^\(....-..-..\)T\(..\)\(..\)Z$/\1 \2:\3Z/')
cut_s=$(date -u -d "$cut" +%s) || fail "the backup id $id is not a UTC time to the minute"

# The empty host: staging's compose.yaml and image, through install (own project, no port, own edge subnet).
CANDIDATE=$STAGING IMAGE=$image
install restore-v1.0
dir=$DIR
cleanup() {
  (cd "$dir" && docker compose down --volumes --remove-orphans > /dev/null 2>&1) || true
  rm -rf "$dir" 2> /dev/null || echo "$name: remove $dir by hand" >&2
}
trap cleanup EXIT
cd "$dir"
for s in ch_admin ch_collect ch_census ch_reader pg_bigbrotr; do
  [ -f "secrets/$s" ] || fail "init wrote no secrets/$s"
  ! cmp -s "$STAGING/secrets/$s" "secrets/$s" || fail "secrets/$s equals staging's: not a new engine password"
done
sed -i "s|^BIGBROTR_BACKUP_URL=.*|BIGBROTR_BACKUP_URL=$target|" .env
./bigbrotr config env > config-env.log 2>&1 || { tail -n 20 config-env.log >&2; fail "config env failed"; }
docker compose up -d --wait clickhouse postgres > /dev/null 2>&1 || fail "the engines of the new install do not start"
./bigbrotr restore --list | grep -q -F "$id" || fail "restore --list does not name the backup $id"
code=0; ./bigbrotr restore "$id" --confirm="$id" --json > restore.json 2> restore.err || code=$?
[ "$code" = 0 ] || { tail -n 20 restore.err >&2; fail "restore $id --json exited $code, not 0"; }
removed=$(jq -r 'select(.format == "bigbrotr.restore/1") | .orphans_removed // empty' restore.json)
echo "$removed" | grep -qxE '[0-9]+' || fail "restore --json printed no bigbrotr.restore/1 with orphans_removed"
echo "$name: restore of $id removed $removed events without a restored sighting"

# The counts against the manifest, per table and partition, before any role starts.
jq -r '.tables[] | "\(.table) \(.partition) \(.rows)"' "$manifest" > manifest-rows.txt
ev_want=0; ev_got=0
while read -r t p want; do
  if [ -n "$p" ]; then where="WHERE _partition_id = '$p'"; else where=""; fi
  got=$(ch "$dir" "SELECT count() FROM bigbrotr.\`$t\` $where") || fail "count of $t partition $p failed"
  if [ "$t" = events ]; then
    ev_want=$((ev_want + want)); ev_got=$((ev_got + got))
    [ "$got" -le "$want" ] || fail "restored events partition $p has $got rows, more than the $want of BACKUP.json"
  else
    [ "$got" = "$want" ] || fail "restored $t partition '$p' has $got rows, BACKUP.json $want"
  fi
done < manifest-rows.txt
[ "$ev_got" = $((ev_want - removed)) ] || fail "restored events: $ev_got rows, BACKUP.json $ev_want less orphans_removed $removed"
jq -r '.postgres[] | "\(.table) \(.rows)"' "$manifest" > manifest-pg.txt
while read -r t want; do
  [ "$t" != cursor ] || continue   # rebuilt by reconcile from the sessions (deploy.md#restore)
  got=$(pg "$dir" "SELECT count(*) FROM \"$t\"") || fail "count of PostgreSQL $t failed"
  if [ "$t" = relay ]; then        # reconcile copies the relays missing in PostgreSQL
    check "$got" ">=" "$want" "restored PostgreSQL relay rows, against BACKUP.json"
  else
    [ "$got" = "$want" ] || fail "restored PostgreSQL $t has $got rows, BACKUP.json $want"
  fi
done < manifest-pg.txt
echo "$name: every table and partition of BACKUP.json restored ($(grep -c . manifest-rows.txt) partitions), events $ev_want less $removed"

# The restored install starts with no backup target, then doctor and the gap.
mv bigbrotr.toml.restored bigbrotr.toml
sed -i 's|^BIGBROTR_BACKUP_URL=.*|BIGBROTR_BACKUP_URL=|' .env
./bigbrotr config check > /dev/null || fail "config check of the restored bigbrotr.toml failed"
./bigbrotr config env > config-env.log 2>&1 || { tail -n 20 config-env.log >&2; fail "config env failed"; }
up=$(date +%s)
docker compose up -d > up.log 2>&1 || { tail -n 20 up.log >&2; fail "the restored install does not start"; }
m=$(migrated); [ "$m" = 0 ] || fail "migrate of the restored install: $m"
code=0; ./bigbrotr doctor --json > doctor.json 2> doctor.err || code=$?
[ "$code" = 0 ] || { jq -c '.findings' doctor.json >&2 2> /dev/null || tail -n 20 doctor.err >&2; fail "doctor exited $code, not 0"; }
echo "$name: doctor exit 0"
gap=0; end=$((up + GAP_WAIT_S))
while [ "$(date +%s)" -lt "$end" ]; do
  gap=$(ch "$dir" "SELECT uniqExact(id) FROM bigbrotr.sightings WHERE src = 0 AND created_at >= $cut_s AND created_at < $up
            AND method IN ('req', 'neg', 'req_auth', 'neg_auth') AND first_seen >= fromUnixTimestamp64Milli(toInt64($up * 1000))")
  [ "$gap" -gt 0 ] && break
  sleep 60
done
[ "$gap" -gt 0 ] || fail "in $GAP_WAIT_S s collect fetched no event of the gap ($cut to the start) by req or neg"
echo "$name: collect fetched $gap events of the gap since the start"
