#!/bin/sh
# v1.0 exit, row 9 of docs/EXIT.md#v1.0: the restore drill at size. Backup, verify and restore of the 7-day record of
# staging (after the 7-day run of row 2, run folder /work/staging/run7d) on an empty host with new engine passwords, by
# the steps of docs/spec/deploy.md#restore ("On a new host"). Pass values, as v0.3 row 5:
# - `backup verify` exit 0: the script takes a backup of staging (`backup run --tag drill-<time>`) and proves every
#   partition of it (`backup verify <id> --all`, docs/spec/cli.md#backup);
# - `restore --json` exits 0 and prints bigbrotr.restore/1 with `orphans_removed` (docs/spec/cli.md#backup);
# - the rows of each table and partition that BACKUP.json names (`tables[].rows`, count() at backup time) equal the
#   restored rows (count() of that partition, before any role starts); the ClickHouse identity copies `relays` and
#   `hosts` hold at least their rows (reconcile copies missing rows both ways, docs/spec/deploy.md#restore step 6);
#   those of `events` less `orphans_removed`; each PostgreSQL table of `postgres[]` other than `cursor` and `relay`
#   equals its `rows`, `relay` holds at least its `rows`, and `cursor` is not compared (restore's reconcile rebuilds
#   `cursor` from the sessions and copies missing relays; v0.3 row 5);
# - the rows that the merges of the new install collapsed since the start of the restore are added back, from its
#   system.part_log (MergeParts: read_rows less rows, per table and partition), so a merge of restored parts is not a
#   loss (v0.3 row 5). The script stops the merges (SYSTEM STOP MERGES) before the restore and again after it
#   (quiesce of lib.sh), before the counts; the first stop holds only for tables that exist then (measured on
#   26.8.59.11, see v0.3-restore.sh), and restore creates them, so merges run while it restores. `events`: restore
#   hides the orphans with a lightweight DELETE (docs/spec/data.md, "After a restore"), and a merge after it also drops
#   the hidden rows, so read_rows less rows of such a merge counts orphans again. So the merges of `events` that ended
#   before that DELETE started (its start from system.query_log) are added back; those after it are a bound: with
#   got = the restored rows plus the rows added back, each partition holds at most its manifest rows, and
#   want - removed - merged <= got <= want - removed over the table (want: the manifest rows, removed:
#   `orphans_removed`, merged: what the merges after the DELETE collapsed); the script prints the bound;
# - `doctor` exit 0 on the restored install;
# - the record is the 7-day record: staging's oldest sighting (src 0) is from RUN_START of the 7-day run or before;
# - collect fetches the gap: the restored install's record holds sightings (src 0) of events whose created_at lies
#   between the cut of the backup and the start of the install, by a history method (req or neg, with or without
#   auth, so a live arrival does not count), whose first_seen (the earliest of their key) is after that start. The row
#   gives no time; the script waits at most 86,400 s (24 h: a history window of the gap may wait behind the backlog of
#   the 7-day record) and prints the time it took.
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
# Tools: docker compose, jq, cmp, python3.
set -eu
ACC_NAME=v1.0-restore
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need "docker compose" jq cmp python3
P=bigbrotr-staging
RUN_LOG=/work/staging/run7d
GAP_WAIT_S=86400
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
ch "$dir" "SYSTEM STOP MERGES" > /dev/null || fail "SYSTEM STOP MERGES on the new install failed"
rs_ms=$(python3 -c 'import time; print(int(time.time() * 1000))')
code=0; ./bigbrotr restore "$id" --confirm="$id" --json > restore.json 2> restore.err || code=$?
[ "$code" = 0 ] || { tail -n 20 restore.err >&2; fail "restore $id --json exited $code, not 0"; }
removed=$(jq -r 'select(.format == "bigbrotr.restore/1") | .orphans_removed // empty' restore.json)
echo "$removed" | grep -qxE '[0-9]+' || fail "restore --json printed no bigbrotr.restore/1 with orphans_removed"
echo "$name: restore of $id removed $removed events without a restored sighting"

# The merges since the start of the restore, then the counts against the manifest, per table and partition, before
# any role starts.
quiesce "$dir"
ch "$dir" "SYSTEM FLUSH LOGS" > /dev/null || fail "SYSTEM FLUSH LOGS on the new install failed"
RS="fromUnixTimestamp64Milli(toInt64($rs_ms))"
del=$(ch "$dir" "SELECT count(), toUnixTimestamp64Micro(min(query_start_time_microseconds)) FROM system.query_log
                 WHERE query_kind = 'Delete' AND has(tables, 'bigbrotr.events') AND type IN ('QueryStart', 'QueryFinish')
                   AND event_time_microseconds >= $RS FORMAT TSV") || fail "system.query_log of the new install cannot be read"
read -r n_del cut_us <<EOF2
$del
EOF2
if [ "${n_del:-0}" = 0 ]; then
  [ "$removed" = 0 ] || fail "restore removed $removed orphans, but system.query_log holds no DELETE on bigbrotr.events since the restore started: the merges of events cannot be split at it"
  cut_us=$((rs_ms * 1000 + 1000000000000000))   # no DELETE: every merge of events ended before one
  echo "$name: no DELETE on events in the restore; every merge since its start is added back"
else
  echo "$name: the orphan DELETE on events started at $cut_us us; merges of events after it are a bound"
fi
# One line per table and partition: "<table> <partition id> <collapsed before the DELETE> <collapsed after it>".
ch "$dir" "SELECT table, partition_id, toInt64(sumIf(read_rows, b)) - toInt64(sumIf(rows, b)),
                  toInt64(sumIf(read_rows, NOT b)) - toInt64(sumIf(rows, NOT b))
           FROM (SELECT table, partition_id, read_rows, rows, toUnixTimestamp64Micro(event_time_microseconds) < $cut_us AS b
                 FROM system.part_log WHERE database = 'bigbrotr' AND event_type = 'MergeParts' AND event_time_microseconds >= $RS)
           GROUP BY table, partition_id FORMAT TSV" > merged.txt || fail "system.part_log of the new install cannot be read"
# merged T P COLUMN: the rows that merges collapsed in table T, partition P (every partition when P is empty); COLUMN
# 3 before the DELETE, 4 after it.
merged() { awk -F '\t' -v t="$1" -v p="$2" -v c="$3" '$1 == t && (p == "" || $2 == p) { n += $c } END { print n + 0 }' merged.txt; }
jq -r '.tables[] | "\(.table) \(.partition) \(.rows)"' "$manifest" > manifest-rows.txt
ev_want=0; ev_got=0; ev_after=0
while read -r t p want; do
  if [ -n "$p" ]; then where="WHERE _partition_id = '$p'"; else where=""; fi
  got=$(ch "$dir" "SELECT count() FROM bigbrotr.\`$t\` $where") || fail "count of $t partition $p failed"
  if [ "$t" = events ]; then
    m=$(merged events "$p" 3); a=$(merged events "$p" 4)
    [ "$m" = 0 ] && [ "$a" = 0 ] || echo "$name: merges collapsed $m rows of events partition '$p' before the DELETE and $a after it"
    got=$((got + m))
    ev_want=$((ev_want + want)); ev_got=$((ev_got + got)); ev_after=$((ev_after + a))
    [ "$got" -le "$want" ] || fail "restored events partition $p has $got rows (merges added back), more than the $want of BACKUP.json"
    continue
  fi
  m=$(merged "$t" "$p" 3); m=$((m + $(merged "$t" "$p" 4)))
  [ "$m" = 0 ] || echo "$name: merges collapsed $m rows of $t partition '$p' before the counts"
  got=$((got + m))
  case $t in
    relays|hosts) [ "$got" -ge "$want" ] || fail "restored $t partition '$p' has $got rows (merges added back), fewer than the $want of BACKUP.json" ;;
    *) [ "$got" = "$want" ] || fail "restored $t partition '$p' has $got rows (merges added back), BACKUP.json $want" ;;
  esac
done < manifest-rows.txt
lo=$((ev_want - removed - ev_after)); hi=$((ev_want - removed))
echo "$name: events: $lo <= $ev_got <= $hi (BACKUP.json $ev_want, orphans_removed $removed, collapsed by merges after the DELETE $ev_after)"
{ [ "$ev_got" -ge "$lo" ] && [ "$ev_got" -le "$hi" ]; } \
  || fail "restored events: $ev_got rows (merges before the DELETE added back), not within $lo..$hi: BACKUP.json $ev_want less orphans_removed $removed, less up to $ev_after rows of merges after the DELETE"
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
ch "$dir" "SYSTEM START MERGES" > /dev/null || fail "SYSTEM START MERGES on the new install failed"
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
  gap=$(ch "$dir" "SELECT uniqExact(id) FROM (SELECT created_at, id, relay, method, min(first_seen) AS fs FROM bigbrotr.sightings
              WHERE src = 0 AND created_at >= $cut_s AND created_at < $up AND method IN ('req', 'neg', 'req_auth', 'neg_auth')
              GROUP BY created_at, id, relay, method) WHERE fs >= fromUnixTimestamp64Milli(toInt64($up * 1000))") \
    || fail "the sightings of the restored install cannot be read"
  [ "$gap" -gt 0 ] && break
  sleep 60
done
[ "$gap" -gt 0 ] || fail "in $GAP_WAIT_S s collect fetched no event of the gap ($cut to the start) by req or neg"
echo "$name: collect fetched $gap events of the gap, $(($(date +%s) - up)) s after the start (the script waits at most $GAP_WAIT_S s)"
