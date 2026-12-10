#!/bin/sh
# v1.0 exit, row 9 of docs/EXIT.md#v1.0: the restore drill at size. Backup, verify and restore of the 7-day record of
# staging (after the 7-day run of row 2, RUN_LOG of v1.0-run7d.sh) on an empty host with new engine passwords, by the
# steps of docs/spec/deploy.md#restore ("On a new host"). Pass values:
# - `backup verify` exit 0: the script takes a backup of staging (`backup run --tag drill-<time>`) and proves every
#   partition of it (`backup verify <id> --all`, the bounded-space proof of docs/spec/cli.md#backup);
# - `doctor` exit 0 on the restored install, with the events that have no restored sighting removed and counted:
#   restore prints "<n> events without a restored sighting", and n equals the events of the manifest less the events
#   restored (the script's own SQL);
# - the counts equal the manifest less that count: for each ClickHouse table that BACKUP.json names, the rows of the
#   restored table equal the rows of the manifest, and `events` that less n; the bb.event, bb.sighting and bb.session
#   counts are printed beside them;
# - collect fetches the gap: within GAP_WAIT_S (3,600 s) of the start of the restored install, its record holds events
#   whose created_at lies between the cut of the backup and that start, first seen after that start.
# The empty host is a new install folder under RESTORE_TMP (default /work/staging) with its own Compose project, made
# with `init --yes` (new engine passwords: no secret file of the new install equals the file of staging). It reads the
# backup from staging's target and writes nothing there; before its roles start, its backup target is turned off, so
# its maintain never writes at staging's target. It copies no key of staging: a drill must not act under the staging
# identity. Staging's record is never written; only its backup target gets the new backup. The drill reads BACKUP.json
# from a file:// target. Tools: docker compose, jq, sha256sum.
set -eu
STAGING=${STAGING:-/work/staging/current}
RUN_LOG=${RUN_LOG:-/work/staging/run7d}
GAP_WAIT_S=3600
name=v1.0-restore
fail() { echo "$name: $*" >&2; exit 1; }

{ [ -x "$STAGING/bigbrotr" ] && [ -f "$STAGING/compose.yaml" ]; } \
  || fail "no staging install at $STAGING (bigbrotr, compose.yaml): nothing to back up, so not passed"
test -s "$RUN_LOG/RUN_START" || fail "no $RUN_LOG/RUN_START: the 7-day run of row 2 has not run, so there is no 7-day record"
start=$(cat "$RUN_LOG/RUN_START")
[ $(($(date +%s) - start / 1000)) -ge 604800 ] || fail "the 7-day run started under 7 days ago: no 7-day record yet"
migrated() {  # the exit code of the one-shot migrate service that `docker compose up -d` started (at most 600 s)
  i=0
  while [ $i -lt 120 ]; do
    s=$(docker inspect -f '{{.State.Status}} {{.State.ExitCode}}' "$(docker compose ps -a -q migrate)" 2> /dev/null || true)
    case "$s" in exited*) echo "${s#exited }"; return 0 ;; esac
    i=$((i + 1)); sleep 5
  done
  echo "still running after 600 s"
}
sbb() { (cd "$STAGING" && ./bigbrotr "$@"); }
sbb --version > /dev/null 2>&1 || fail "the staging bigbrotr does not run"
echo "$name: staging build $(sbb --version) · $(sed -n 's/^ *image: *\(ghcr\.io\/bigbrotr\/bigbrotr[^ ]*\).*/\1/p' "$STAGING/compose.yaml" | head -n 1)"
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
manifest="$root/backups/$id/BACKUP.json"
[ -f "$manifest" ] || fail "no $manifest: the backup is not complete"
# Rows per table: the objects of the manifest that name a table, a partition and its rows (bigbrotr.backup/1).
mrows=$(jq -r '[.. | objects | select(has("table") and has("partition") and (.rows | type) == "number")]
  | group_by(.table) | .[] | "\(.[0].table)\t\(map(.rows) | add)"' "$manifest")
echo "$mrows" | grep -q "^events	" || fail "BACKUP.json names no rows of events per partition (table, partition, rows)"
cut=$(echo "$id" | sed 's/^\(....-..-..\)T\(..\)\(..\)Z$/\1 \2:\3Z/')
cut_s=$(date -u -d "$cut" +%s) || fail "the backup id $id is not a UTC time to the minute"

# The empty host.
dir=$(mktemp -d "${RESTORE_TMP:-/work/staging}/restore-drill.XXXXXX")
COMPOSE_PROJECT_NAME="bbacc-v10-restore-$$"
export COMPOSE_PROJECT_NAME
cleanup() {
  (cd "$dir" && docker compose down --volumes --remove-orphans > /dev/null 2>&1) || true
  rm -rf "$dir" 2> /dev/null || echo "$name: remove $dir by hand" >&2
}
trap cleanup EXIT
cp "$STAGING/compose.yaml" "$dir/"
cd "$dir"
image=$(sed -n 's/^ *image: *\(ghcr\.io\/bigbrotr\/bigbrotr[^ ]*\).*/\1/p' compose.yaml | head -n 1)
docker run --rm --user "$(id -u):$(id -g)" -v "$PWD:/work" -w /work "$image" init --yes > init.log 2>&1 \
  || { tail -n 20 init.log >&2; fail "init --yes failed"; }
for s in "$STAGING"/secrets/ch_* "$STAGING/secrets/pg_bigbrotr"; do
  [ -f "secrets/$(basename "$s")" ] || continue
  [ "$(sha256sum < "$s")" != "$(sha256sum < "secrets/$(basename "$s")")" ] || fail "secrets/$(basename "$s") equals staging's: not a new engine password"
done
sed -i "s|^BIGBROTR_BACKUP_URL=.*|BIGBROTR_BACKUP_URL=$target|" .env
./bigbrotr config env > config-env.log 2>&1 || { tail -n 20 config-env.log >&2; fail "config env failed"; }
docker compose up -d --wait clickhouse postgres > /dev/null 2>&1 || fail "the engines of the new install do not start"
ch() { docker compose exec -T -e CLICKHOUSE_PASSWORD="$(cat secrets/ch_admin)" clickhouse clickhouse-client --user admin --query "$1" < /dev/null; }
./bigbrotr restore --list | grep -q -F "$id" || fail "restore --list does not name the backup $id"
code=0; ./bigbrotr restore "$id" --confirm="$id" > restore.log 2>&1 || code=$?
[ "$code" = 0 ] || { tail -n 20 restore.log >&2; fail "restore $id exited $code, not 0"; }
removed=$(grep -o '[0-9][0-9,]* events without a restored sighting' restore.log | head -n 1 | sed 's/ .*//' | tr -d ,)
[ -n "$removed" ] || fail "restore does not print the count of events without a restored sighting"

# The counts against the manifest.
echo "$mrows" | while IFS="	" read -r t rows; do
  got=$(ch "SELECT count() FROM bigbrotr.\`$t\`")
  want=$rows; [ "$t" = events ] && want=$((rows - removed))
  echo "$name: $t: restored $got, manifest $rows$( [ "$t" = events ] && echo " less $removed removed")"
  [ "$got" = "$want" ] || { echo "$name: $t: restored rows $got are not $want" >&2; exit 1; }
done || fail "a restored table does not equal the manifest"
echo "$name: bb.event $(ch "SELECT count() FROM bb.event"), bb.sighting $(ch "SELECT count() FROM bb.sighting"), bb.session $(ch "SELECT count() FROM bb.session")"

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
echo "$name: doctor exit 0; $removed events without a restored sighting removed"
gap=0; end=$((up + GAP_WAIT_S))
while [ "$(date +%s)" -lt "$end" ]; do
  gap=$(ch "SELECT uniqExact(id) FROM bigbrotr.sightings WHERE src = 0 AND created_at >= $cut_s AND created_at < $up
            AND first_seen >= fromUnixTimestamp64Milli(toInt64($up * 1000))")
  [ "$gap" -gt 0 ] && break
  sleep 60
done
[ "$gap" -gt 0 ] || fail "in $GAP_WAIT_S s collect fetched no event of the gap ($cut to the start)"
echo "$name: collect fetched $gap events of the gap since the start"
