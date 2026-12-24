#!/bin/sh
# v1.0 exit, row 9 of docs/EXIT.md#v1.0: the restore drill at size. Backup, verify and restore of the 7-day record of
# staging (after the 7-day run of row 2, run folder /data/staging/run7d) on an empty host with new engine passwords, by
# the steps of docs/spec/deploy.md#restore ("On a new host"). Pass values, as v0.3 row 5:
# - `backup verify` exit 0: the script takes a backup of staging (`backup run --tag drill-<time> --json`, its id from
#   bigbrotr.backup.run/1, docs/spec/api.md) and proves every partition of it (`backup verify <id> --all`,
#   docs/spec/cli.md#backup);
# - BACKUP.json is complete: it names every active partition (`partition` is the partition_id, `all` with no
#   PARTITION BY) of every bigbrotr table of staging, listed before the backup, less the tables a backup does not copy
#   (the locators `id_index`, `tags`, `by_time`, `by_author`, `by_arrival`; `relay_latest`, `relay_health_day`,
#   `derived_state`: neither record nor statistics tables; the working tables `prune_keys`, `day_pairs`, `day_events`,
#   `day_new`, `absence_pairs`, `follows_next`, `day_tags`, `author_month_work`, `holder_groups`: not copied, docs/spec/deploy.md#backup; the ClickHouse ledger
#   `schema_migrations` is copied as a piece), and every PostgreSQL table of the user schemas, its ledger included;
# - `restore --json` exits 0 and prints bigbrotr.restore/1 with `orphans_removed` (docs/spec/cli.md#backup);
# - the rows of each table and partition that BACKUP.json names (`tables[].rows`, count() at backup time) equal the
#   restored rows (count() of that partition, before any role starts); the ClickHouse identity copies `relays` and
#   `hosts` hold at least their rows (reconcile copies missing rows both ways, docs/spec/deploy.md#restore step 6);
#   those of `events` less `orphans_removed`, those of `transitions` less the rows of these events;
#   each PostgreSQL table of `postgres[]` other than `cursor`, `relay`,
#   `host`, `marked_day`, `derived` and `job` equals its `rows`, these five hold at least their `rows`, and `cursor`
#   is not compared (restore's reconcile rebuilds `cursor` from the sessions and copies missing relays and hosts,
#   and restore marks the insert days at and after the cut and writes rows of its own in `derived` and `job`; v0.3
#   row 5); each `derived.tbl`, and each `job.id` with its `name`, that staging had before the backup is on the new install;
# - no merge changes the counts: before the restore the script stops the merges on every volume of the new install
#   (`SYSTEM STOP MERGES ON VOLUME <policy>.<volume>` for each row of system.storage_policies). Measured on
#   26.8.59.11: this stop holds also for the tables that restore creates after it, and a lightweight DELETE still runs
#   under it (the plain table form `SYSTEM STOP MERGES <table>` blocks that DELETE). After the counts the script starts
#   the merges on the same volumes. As a guard, the rows that merges collapsed since the start of the restore
#   (system.part_log, MergeParts: read_rows less rows) are added back for the tables other than `events` and
#   `transitions` (a merge of these two is a failure); they should be 0;
# - `events`, exact: restore hides the orphans with a lightweight DELETE (docs/spec/data.md, "After a restore"), and a
#   hidden row stays on disk while no merge runs. So per `events` partition the rows on disk (count() SETTINGS
#   apply_deleted_mask = 0) equal `tables[].rows`, and no merge of that partition is in system.part_log since the start
#   of the restore; over the table, the distinct events of the hidden rows equal `orphans_removed`. The independent
#   check of the same rule of data.md: 0 visible events with `ins` at or after the cut (the UTC day of the backup id)
#   and no restored sighting with `ins` at or after the cut, and every hidden row matches that rule (read with
#   apply_deleted_mask = 0). data.md applies the rule only to days with provenance `all`, so the script needs
#   provenance `all` from the cut on (restored config_log). The equation needs a backup with no hidden row (count() at
#   backup time counts only visible rows, the backup copies hidden ones too), so staging must have no active part with
#   a lightweight delete before and after the backup (a 7-day run prunes nothing);
# - `doctor` exit 0 on the restored install;
# - the record is the 7-day record: staging's oldest sighting (src 0) is from RUN_START of the 7-day run or before;
# - collect fetches the gap: the restored install's record holds sightings (src 0) of events whose created_at lies
#   between the cut of the backup and the start of the install, by a history method (req or neg, with or without
#   auth, so a live arrival does not count), whose first_seen (the earliest of their key) is after that start. The row
#   gives no time; the script waits at most 86,400 s (24 h: a history window of the gap may wait behind the backlog of
#   the 7-day record) and prints the time it took.
# Staging (project bigbrotr-staging, its install folder from the label com.docker.compose.project.working_dir of its
# collect container) must run the build of the commit under test, so the backup and the restore are of that build:
# the label org.opencontainers.image.revision of its collect image is that commit, or an ancestor of it with no change
# in ACC_BUILD_PATHS since (the rule of `report` in lib.sh, "Early proofs" of docs/EXIT.md). The empty host is the install folder $ACC_WORK/restore-v1.0, made by `install` of lib.sh from staging's
# compose.yaml and image: its own Compose project, no published port, its own `edge` subnet, so it runs beside staging;
# `init --yes` gives new engine passwords (no engine secret of the new install equals the file of staging).
# It reads the backup from staging's target and writes nothing there; before its roles start, its backup target is
# turned off, so its maintain never writes at staging's target. It copies no key of staging: a drill must not act
# under the staging identity. Staging's record is never written; only its backup target gets the new backup. The drill
# reads BACKUP.json from a file:// target. The id of the drill's backup goes to $RUN_LOG/restore-backup.id: row 8
# restores that backup on the target disks (v1.0-disks.sh reads it).
# Tools: docker compose, git, jq, cmp, comm, python3.
set -eu
ACC_NAME=v1.0-restore
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need "docker compose" git jq cmp comm python3
P=bigbrotr-staging
RUN_LOG=/data/staging/run7d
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
s=$(sha) || exit 1
rev=$(docker inspect -f '{{index .Config.Labels "org.opencontainers.image.revision"}}' "$cid" 2> /dev/null)
if [ "$rev" != "$s" ]; then
  git merge-base --is-ancestor "$rev" "$s" 2> /dev/null \
    || fail "staging collect runs the build of '${rev:-no revision label}', not the commit under test $s or an ancestor of it"
  # shellcheck disable=SC2086 # the paths are words
  changed=$(git diff --name-only "$rev" "$s" -- $ACC_BUILD_PATHS | head -n 3 | tr '\n' ' ')
  [ -z "$changed" ] || fail "staging collect runs the build of $rev; the build paths changed since, up to $s ($changed): not the build under test"
  echo "$name: staging runs the build of $rev, an ancestor of $s with no change in the build paths"
fi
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
masked() {  # the active parts of staging with a lightweight delete: their hidden rows break the equation of events
  n=$(ch "$STAGING" "SELECT count() FROM system.parts WHERE database = 'bigbrotr' AND active AND has_lightweight_delete") \
    || fail "system.parts of staging cannot be read"
  [ "$n" = 0 ] || fail "staging has $n active parts with a lightweight delete $1 ($(ch "$STAGING" "SELECT arrayStringConcat(groupUniqArray(10)(concat(table, ' ', partition_id)), ', ') FROM system.parts WHERE database = 'bigbrotr' AND active AND has_lightweight_delete")): count() of BACKUP.json leaves their hidden rows out and the backup copies them, so the restored rows cannot be compared; let maintain compact them, then run again"
}
masked "before the backup"
# What the backup must hold (docs/spec/deploy.md#backup): every active partition of every bigbrotr table on staging,
# less the tables a backup does not copy (the locators; the derived tables that are neither record nor statistics;
# the working tables; the ClickHouse ledger schema_migrations is copied as a piece, so it stays), and every PostgreSQL
# table of the user schemas, its ledger included. Listed before the backup: a 7-day run prunes nothing.
NOT_COPIED="'id_index', 'tags', 'by_time', 'by_author', 'by_arrival', 'relay_latest', 'relay_health_day', 'derived_state',
            'prune_keys', 'day_pairs', 'day_events', 'day_new', 'absence_pairs', 'follows_next',
            'day_tags', 'author_month_work', 'holder_groups'"
mkdir -p "$ACC_WORK"
need_parts="$ACC_WORK/restore-v1.0.need-parts"; need_pg="$ACC_WORK/restore-v1.0.need-pg"
ch "$STAGING" "SELECT DISTINCT table, partition_id FROM system.parts WHERE database = 'bigbrotr' AND active
               AND table NOT IN ($NOT_COPIED) ORDER BY 1, 2 FORMAT TSV" > "$need_parts" \
  || fail "the active partitions of staging cannot be listed"
grep -q . "$need_parts" || fail "staging has no active partition"
pg "$STAGING" "SELECT relname FROM pg_stat_user_tables ORDER BY 1" > "$need_pg" || fail "the PostgreSQL tables of staging cannot be listed"
# Restore adds rows of its own to `derived` and `job`, and can give them the ids of lost rows, so the counts and the ids
# alone cannot show a loss: the keys do, with the name of each job.
KEYS="SELECT 'derived ' || tbl FROM derived UNION ALL SELECT 'job ' || id || ' ' || name FROM job"
need_keys="$ACC_WORK/restore-v1.0.need-keys"
pg "$STAGING" "$KEYS" > "$need_keys.out" || fail "the rows of derived and job of staging cannot be listed"
LC_ALL=C sort "$need_keys.out" > "$need_keys"
for t in derived job; do grep -q "^$t " "$need_keys" || fail "staging has no row in $t"; done
tag="drill-$(date -u +%Y%m%dT%H%M)"
run_out=$(sbb backup run --tag "$tag" --json) || fail "backup run on staging failed"
masked "after the backup"
id=$(printf '%s\n' "$run_out" | jq -r 'select(.format == "bigbrotr.backup.run/1") | .id // empty' 2> /dev/null) || id=""
[ -n "$id" ] || fail "backup run --json printed no bigbrotr.backup.run/1 with an id"
code=0; sbb backup verify "$id" --all || code=$?
[ "$code" = 0 ] || fail "backup verify $id --all exited $code, not 0"
echo "$id" > "$RUN_LOG/restore-backup.id"
manifest="$root/backups/$id/BACKUP.json"
jq -e '.format == "bigbrotr.backup/1"' "$manifest" > /dev/null 2>&1 || fail "no bigbrotr.backup/1 manifest at $manifest"
jq -e '(.tables | length) > 0 and ([.tables[].table] | index("events")) != null and (.postgres | length) > 0' "$manifest" > /dev/null \
  || fail "BACKUP.json names no partition of events, or no PostgreSQL table"
# Each partition (its partition_id, `all` with no PARTITION BY) and each PostgreSQL table must be in BACKUP.json.
miss=$(jq -r '.tables[] | "\(.table)\t\(.partition)"' "$manifest" | awk -F '\t' 'NR == FNR { m[$0] = 1; next } !($0 in m)' - "$need_parts" | head -n 5 | tr '\t\n' ' ;')
[ -z "$miss" ] || fail "BACKUP.json leaves out active partitions of staging (table partition): $miss"
miss=$(jq -r '.postgres[].table' "$manifest" | awk 'NR == FNR { m[$0] = 1; next } !($0 in m)' - "$need_pg" | head -n 5 | tr '\n' ' ')
[ -z "$miss" ] || fail "BACKUP.json leaves out PostgreSQL tables of staging: $miss"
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
for s in ch_admin ch_collect ch_census ch_reader ch_reader_public pg_bigbrotr pg_reader; do
  [ -f "secrets/$s" ] || fail "init wrote no secrets/$s"
  ! cmp -s "$STAGING/secrets/$s" "secrets/$s" || fail "secrets/$s equals staging's: not a new engine password"
done
sed -i "s|^BIGBROTR_BACKUP_URL=.*|BIGBROTR_BACKUP_URL=$target|" .env
./bigbrotr config env > config-env.log 2>&1 || { tail -n 20 config-env.log >&2; fail "config env failed"; }
docker compose up -d --wait clickhouse postgres > /dev/null 2>&1 || fail "the engines of the new install do not start"
./bigbrotr backup list | grep -q -F "$id" || fail "backup list does not name the backup $id"
# The merges stop on every volume, so they stay stopped for the tables that restore creates.
vols=$(ch "$dir" "SELECT DISTINCT concat(policy_name, '.', volume_name) FROM system.storage_policies ORDER BY 1") \
  || fail "system.storage_policies of the new install cannot be read"
[ -n "$vols" ] || fail "the new install has no storage volume"
for v in $vols; do
  ch "$dir" "SYSTEM STOP MERGES ON VOLUME $v" > /dev/null || fail "SYSTEM STOP MERGES ON VOLUME $v on the new install failed"
done
rs_ms=$(python3 -c 'import time; print(int(time.time() * 1000))')
code=0; ./bigbrotr restore "$id" --confirm="$id" --json > restore.json 2> restore.err || code=$?
[ "$code" = 0 ] || { tail -n 20 restore.err >&2; fail "restore $id --json exited $code, not 0"; }
removed=$(jq -r 'select(.format == "bigbrotr.restore/1") | .orphans_removed // empty' restore.json)
echo "$removed" | grep -qxE '[0-9]+' || fail "restore --json printed no bigbrotr.restore/1 with orphans_removed"
echo "$name: restore of $id removed $removed events without a restored sighting"

# The counts against the manifest, per table and partition, before any role starts. The DELETE of restore ends first.
i=0
while [ "$(ch "$dir" "SELECT count() FROM system.mutations WHERE database = 'bigbrotr' AND NOT is_done")" != 0 ]; do
  i=$((i + 1)); [ $i -le 120 ] || fail "a mutation of the new install still runs after 600 s"
  sleep 5
done
quiesce "$dir"
ch "$dir" "SYSTEM FLUSH LOGS" > /dev/null || fail "SYSTEM FLUSH LOGS on the new install failed"
RS="fromUnixTimestamp64Milli(toInt64($rs_ms))"
# One line per table and partition: "<table> <partition id> <rows that merges collapsed since the restore started>".
ch "$dir" "SELECT table, partition_id, toInt64(sum(read_rows)) - toInt64(sum(rows)), count() FROM system.part_log
           WHERE database = 'bigbrotr' AND event_type = 'MergeParts' AND event_time_microseconds >= $RS
           GROUP BY table, partition_id FORMAT TSV" > merged.txt || fail "system.part_log of the new install cannot be read"
# merged T P: the rows that merges collapsed in table T, partition P (every partition when P is empty).
merged() { awk -F '\t' -v t="$1" -v p="$2" '$1 == t && (p == "" || $2 == p) { n += $3 } END { print n + 0 }' merged.txt; }
# merges T P: the count of merges in table T, partition P.
merges() { awk -F '\t' -v t="$1" -v p="$2" '$1 == t && (p == "" || $2 == p) { n += $4 } END { print n + 0 }' merged.txt; }
jq -r '.tables[] | "\(.table) \(.partition) \(.rows)"' "$manifest" > manifest-rows.txt
ev_want=0; ev_vis=0; ev_phys=0; tr_vis=0; tr_phys=0
while read -r t p want; do
  if [ -n "$p" ]; then where="WHERE _partition_id = '$p'"; else where=""; fi
  got=$(ch "$dir" "SELECT count() FROM bigbrotr.\`$t\` $where") || fail "count of $t partition $p failed"
  if [ "$t" = events ] || [ "$t" = transitions ]; then  # restore hides rows of these two
    n=$(merges "$t" "$p")
    [ "$n" = 0 ] || fail "$n merges of $t partition '$p' ran after the merges were stopped on every volume: the hidden rows cannot be counted"
    phys=$(ch "$dir" "SELECT count() FROM bigbrotr.$t $where SETTINGS apply_deleted_mask = 0") \
      || fail "count of $t partition $p with the hidden rows failed"
    [ "$phys" = "$got" ] || echo "$name: $t partition '$p': $got visible, $phys on disk"
    [ "$phys" = "$want" ] \
      || fail "restored $t partition '$p': $phys rows on disk (hidden rows included), BACKUP.json $want"
    if [ "$t" = events ]; then ev_want=$((ev_want + want)); ev_vis=$((ev_vis + got)); ev_phys=$((ev_phys + phys))
    else tr_vis=$((tr_vis + got)); tr_phys=$((tr_phys + phys)); fi
    continue
  fi
  m=$(merged "$t" "$p")
  [ "$m" = 0 ] || echo "$name: merges collapsed $m rows of $t partition '$p' before the counts"
  got=$((got + m))
  case $t in
    relays|hosts) [ "$got" -ge "$want" ] || fail "restored $t partition '$p' has $got rows (merges added back), fewer than the $want of BACKUP.json" ;;
    *) [ "$got" = "$want" ] || fail "restored $t partition '$p' has $got rows (merges added back), BACKUP.json $want" ;;
  esac
done < manifest-rows.txt
hidden=$((ev_phys - ev_vis))
echo "$name: events: $ev_vis visible, $ev_phys on disk, $hidden hidden, BACKUP.json $ev_want, orphans_removed $removed"
echo "$name: transitions: $tr_vis visible, $tr_phys on disk, $((tr_phys - tr_vis)) hidden"
[ "$tr_phys" -gt 0 ] || echo "$name: BACKUP.json holds no transitions row: nothing of that table was compared"
# orphans_removed counts events: two rows of one key that no merge has joined yet are one event.
keys=$(ch "$dir" "SELECT count() FROM (SELECT 1 FROM bigbrotr.events WHERE NOT _row_exists GROUP BY kind, pubkey, created_at, id)
                    SETTINGS apply_deleted_mask = 0") || fail "the hidden events cannot be counted"
[ "$keys" = "$removed" ] \
  || fail "restored events: $keys hidden events ($hidden rows: $ev_phys on disk less $ev_vis visible), orphans_removed $removed: not equal"
# The independent check of the rule of data.md "After a restore", with the cut day of the backup id.
cut_day=$((cut_s / 86400))
off=$(ch "$dir" "SELECT count() FROM bigbrotr.config_log WHERE provenance != 'all'
                 AND at >= (SELECT max(at) FROM bigbrotr.config_log WHERE at <= toDateTime64($((cut_day * 86400)), 3, 'UTC'))") \
  || fail "the restored config_log cannot be read"
[ "$off" = 0 ] || fail "provenance was not 'all' on every day from the cut (day $cut_day) on ($off config_log rows): the rule of data.md does not apply to all of them, so the check needs provenance 'all'"
ORPH="SELECT count() FROM bigbrotr.events WHERE ins >= $cut_day
        AND (created_at, id) NOT IN (SELECT created_at, id FROM bigbrotr.sightings WHERE ins >= $cut_day)"
left=$(ch "$dir" "$ORPH") || fail "the visible events without a restored sighting cannot be counted"
[ "$left" = 0 ] || fail "$left visible events have ins >= $cut_day (the cut) and no restored sighting: restore left orphans"
orph=$(ch "$dir" "$ORPH SETTINGS apply_deleted_mask = 0") || fail "the hidden events without a restored sighting cannot be counted"
[ "$orph" = "$hidden" ] \
  || fail "of the $hidden hidden events, $orph match the rule of data.md (ins >= $cut_day, no restored sighting): restore hid other rows"
tr=$(ch "$dir" "SELECT countIf(NOT _row_exists AND NOT o), countIf(_row_exists AND o)
                  FROM (SELECT _row_exists, (created_at, id) IN (SELECT created_at, id FROM bigbrotr.events WHERE NOT _row_exists) AS o
                        FROM bigbrotr.transitions) SETTINGS apply_deleted_mask = 0") || fail "the hidden transitions cannot be read"
[ "$tr" = "$(printf '0\t0')" ] || fail "transitions (hidden with an event that stays, left with a removed event): $tr, want 0 and 0"
jq -r '.postgres[] | "\(.table) \(.rows)"' "$manifest" > manifest-pg.txt
while read -r t want; do
  [ "$t" != cursor ] || continue   # rebuilt by reconcile from the sessions (deploy.md#restore)
  got=$(pg "$dir" "SELECT count(*) FROM \"$t\"") || fail "count of PostgreSQL $t failed"
  case $t in  # reconcile copies missing relays and hosts; restore marks days and writes rows of its own
    relay|host|marked_day|derived|job) check "$got" ">=" "$want" "restored PostgreSQL $t rows, against BACKUP.json" ;;
    *) [ "$got" = "$want" ] || fail "restored PostgreSQL $t has $got rows, BACKUP.json $want" ;;
  esac
done < manifest-pg.txt
pg "$dir" "$KEYS" > keys.out || fail "the restored rows of derived and job cannot be listed"
LC_ALL=C sort keys.out > keys.have
miss=$(LC_ALL=C comm -23 "$need_keys" keys.have | head -n 5 | tr '\n' ',')
[ -z "$miss" ] || fail "restore lost rows that staging had before the backup (table key): $miss"
echo "$name: every table and partition of BACKUP.json restored ($(grep -c . manifest-rows.txt) partitions), events $ev_want less $removed"
ch "$dir" "SYSTEM START MERGES" > /dev/null || fail "SYSTEM START MERGES on the new install failed"
for v in $vols; do
  ch "$dir" "SYSTEM START MERGES ON VOLUME $v" > /dev/null || fail "SYSTEM START MERGES ON VOLUME $v on the new install failed"
done

# The restored install starts with no backup target, then doctor and the gap.
mv bigbrotr.toml.restored bigbrotr.toml
sed -i 's|^BIGBROTR_BACKUP_URL=.*|BIGBROTR_BACKUP_URL=|' .env
./bigbrotr config env > config-env.log 2>&1 || { tail -n 20 config-env.log >&2; fail "config env failed"; }
./bigbrotr config check > /dev/null || fail "config check of the restored bigbrotr.toml failed"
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
