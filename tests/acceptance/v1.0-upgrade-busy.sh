#!/bin/sh
# v1.0 exit, row 12 of docs/EXIT.md#v1.0: upgrade during a backup, at size (docs/spec/deploy.md#upgrade, "Two versions
# never write at the same time"). The upgrade of row 11 (v1.0-upgrade.sh) while `backup run` copies a base of its
# record. Two modes:
#   sh tests/acceptance/v1.0-upgrade-busy.sh start   installs the CI artefact `candidate` of the commit under
#                                                    test as row 11 does, in $ACC_WORK/upgrade-busy-v1.0, and
#                                                    writes RUN_COMMIT and RUN_START (Unix ms); the check judges
#                                                    that commit, by the rule of lib.sh run_build
#   sh tests/acceptance/v1.0-upgrade-busy.sh         the check, at least 24 h (86,400 s) after RUN_START
# The check:
# 0. 24 h of collect: the sightings of this installation (src 0) first seen since RUN_START span at least 86,400 s less
#    300 s of slack, by the script's own SQL (the time since RUN_START alone does not show that collect ran);
# 1. `upgrade --from` the CI artefact `candidate-next` of the commit under test (this build with the test migration
#    tests/upgrade/probe.sql added as the next ClickHouse migration, `online`, docs/spec/code.md#artefacts; its image
#    pinned by digest), so a migration is pending even when the stage adds none (the row), takes the pre-upgrade backup
#    and writes compose.yaml; then `config env`; then `docker compose pull` of the new compose.yaml, so the later
#    `docker compose up -d` does not spend the base copy on a pull; the probe is still pending: the ClickHouse ledger
#    has no row with its sha256;
# 2. the script sets `chain_bad` in `backup_proof` for each partition of `events` (the active partitions of
#    system.parts) with its own SQL, so the next backup copies bases (docs/spec/deploy.md#backup);
# 3. `backup run` starts in the running maintain container of the installed build (its image entrypoint, the binary, by the absolute
#    name that the container gives), and the script waits until ClickHouse runs a
#    BACKUP statement of it that copies a base of `events` (a `BACKUP TABLE bigbrotr.events` with no `base_backup`
#    setting, system.processes; the partitions of events are the ones that step 2 marks chain_bad); a
#    backup that ends before it copies a base fails the check, because the row needs a base in progress;
# 4. one `docker compose up -d`, while that base copy runs:
#    - `docker compose up -d` exits 0;
#    - the migrations apply in this one `docker compose up -d`: the migrate container that it started (not one of
#      before it: another container id, started after the command began) exits 0, and the base copy still ran when it
#      started: that BACKUP query still runs after the upgrade (system.processes: a cancel ends it only between two
#      files), or its end in system.query_log (QueryFinish or an exception, event_time_microseconds) is at or after the
#      StartedAt of that migrate container (an exit 1, migrate gave up after its wait, fails the row), and the ledger
#      of each engine equals the migration files of the commit under test, with the test migration added in
#      ClickHouse (the row), by the script's own SQL (docs/spec/data.md#migrations): the PostgreSQL ledger equals the
#      files of migrations/postgres/; the ClickHouse ledger has exactly one row with the sha256 of
#      tests/upgrade/probe.sql of the commit, its version above every file of migrations/clickhouse/, and without
#      that row it equals the files of migrations/clickhouse/;
#    - collect resumes within 300 s (start value) of the `docker compose up -d`: the collect container is a new one,
#      and a sighting is first seen after its StartedAt (the old collect flushes its last epoch when it stops, so a
#      sighting after the command alone is no proof);
#    - the next backup (`backup run --json`) and `backup verify` exit 0: the script takes the id of that backup from
#      bigbrotr.backup.run/1 (docs/spec/api.md) and proves every partition of it
#      (`backup verify <id> --all`, docs/spec/cli.md#backup), so the chain after the upgrade is proven.
# Tools: docker, docker compose, gh, git, jq, sha256sum, python3.
set -eu
ACC_NAME=v1.0-upgrade-busy
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need docker "docker compose" gh git jq sha256sum python3
COLLECT_S=86400
RESUME_S=300
BACKUP_DIR=/var/tmp/bigbrotr-acceptance/upgrade-busy-v1.0
a=$ACC_WORK/upgrade-busy-v1.0
now_ms() { python3 -c 'import time; print(int(time.time() * 1000))'; }

if [ "${1:-}" = start ]; then
  COMMIT=$(sha) || exit 1
  artefact candidate-next > /dev/null || exit 1  # now: GitHub keeps an artefact for a limited time
  candidate ""
  mkdir -p "$BACKUP_DIR" "$ACC_WORK"
  [ "$(stat -c %d "$BACKUP_DIR")" != "$(stat -c %d "$ACC_WORK")" ] \
    || acc_fail "$BACKUP_DIR is on the file system of $ACC_WORK: the backup target must be on another one"
  rm -rf "${BACKUP_DIR:?}"/*
  install upgrade-busy-v1.0
  sed -i "s|^BIGBROTR_BACKUP_URL=.*|BIGBROTR_BACKUP_URL=file://$BACKUP_DIR|" "$a/.env"
  up "$a"
  echo "$COMMIT" > "$a/RUN_COMMIT"
  now_ms > "$a/RUN_START"
  echo "$ACC_NAME: $VERSION ($COMMIT) installed in $a; RUN_START $(cat "$a/RUN_START"); run the check after 24 h"
  exit 0
fi

test -s "$a/RUN_START" || acc_fail "no $a/RUN_START: run 'sh tests/acceptance/v1.0-upgrade-busy.sh start' first"
start=$(cat "$a/RUN_START")
age=$(($(date +%s) - start / 1000))
[ "$age" -ge "$COLLECT_S" ] || acc_fail "the installation collected for $age s, under the 86,400 s (24 h) of the row"
run_build "$a"
under=$(sha) || exit 1
git cat-file -e "$under:tests/upgrade/probe.sql" 2> /dev/null || acc_fail "the commit under test has no tests/upgrade/probe.sql (docs/spec/code.md#artefacts)"
probe=$(git show "$under:tests/upgrade/probe.sql" | sha256sum | cut -c1-64)
nx=$(artefact candidate-next) || exit 1
candidate "$nx"
echo "$IMAGE" | grep -q '@sha256:[0-9a-f]\{64\}$' || acc_fail "the candidate-next image $IMAGE is not pinned by digest"
echo "$ACC_NAME: candidate-next $VERSION, $IMAGE (commit $under, probe $probe)"
ACC_DIRS=$a
trap down_all EXIT
repo=$(pwd)
cd "$a"
files() {  # files ENGINE: "<version> <name> <sha256>" of each migration file of the commit under test, as ledger_equal
  git -C "$repo" ls-tree --name-only "$under" "migrations/$1/" | while read -r f; do
    b=$(basename "$f" .sql)
    case $b in [0-9][0-9][0-9][0-9]_*) ;; *) continue ;; esac
    printf '%d %s %s\n' "$(echo "${b%%_*}" | sed 's/^0*//; s/^$/0/')" "${b#*_}" "$(git -C "$repo" show "$under:$f" | sha256sum | cut -c1-64)"
  done | sort -n
}
ch_probe() { ch "$a" "SELECT count() FROM bigbrotr.schema_migrations WHERE sha256 = '$probe'"; }

# 0. 24 h of collect, from the record.
span=$(ch "$a" "SELECT intDiv(toUnixTimestamp64Milli(max(first_seen)) - toUnixTimestamp64Milli(min(first_seen)), 1000)
                FROM bigbrotr.sightings WHERE src = 0 AND first_seen >= fromUnixTimestamp64Milli(toInt64($start))") \
  || acc_fail "the sightings since RUN_START cannot be read"
check "$span" ">=" $((COLLECT_S - 300)) "span of the sightings (src 0) since RUN_START, s: 24 h of collect less 300 s"
started_ms() {  # started_ms CONTAINER: its State.StartedAt in Unix ms
  python3 -c 'import sys, datetime as d; t = sys.argv[1]; b, _, f = t.rstrip("Z").partition("."); f = (f + "000000")[:6]
print(int(d.datetime.strptime(b, "%Y-%m-%dT%H:%M:%S").replace(tzinfo=d.timezone.utc).timestamp() * 1000) + int(f) // 1000)' \
    "$(docker inspect -f '{{.State.StartedAt}}' "$1")"
}
new_migrate() {  # the migrate container that the `docker compose up -d` at $up started: not one of before, started after
  for c in $(docker compose ps -a -q migrate); do
    case " $migrate_before " in *" $c "*) continue ;; esac
    [ "$(started_ms "$c")" -ge "$up" ] || continue
    echo "$c"; return 0
  done
}
migrated() {  # the exit code of that migrate container (at most 600 s)
  i=0
  while [ $i -lt 120 ]; do
    c=$(new_migrate)
    if [ -n "$c" ]; then
      s=$(docker inspect -f '{{.State.Status}} {{.State.ExitCode}}' "$c" 2> /dev/null || true)
      case "$s" in exited*) echo "${s#exited }"; return 0 ;; esac
    fi
    i=$((i + 1)); sleep 5
  done
  echo "not started or still running after 600 s"
}

# 1. The upgrade up to the start of the new stack.
maintain=$(docker compose ps -q maintain)
[ -n "$maintain" ] || acc_fail "no running maintain container of the installed build"
rm -rf next && mkdir next && cp "$CANDIDATE/compose.yaml" "$CANDIDATE/SHA256SUMS" next/
./bigbrotr upgrade --from next > upgrade.out 2>&1 || { tail -n 20 upgrade.out >&2; acc_fail "upgrade --from exited non-zero"; }
./bigbrotr config env > config-env.out 2>&1 || { tail -n 20 config-env.out >&2; acc_fail "config env after the upgrade failed"; }
docker compose pull --quiet > pull.out 2>&1 || { tail -n 20 pull.out >&2; acc_fail "docker compose pull of the new compose.yaml failed"; }
# The probe is pending: no row of it in the ClickHouse ledger before the docker compose up -d.
check "$(ch_probe)" == 0 "rows of tests/upgrade/probe.sql in the ClickHouse ledger before the docker compose up -d"

# 2. chain_bad for each partition of events, so the next backup copies bases.
parts=$(ch "$a" "SELECT DISTINCT partition_id FROM system.parts WHERE database = 'bigbrotr' AND table = 'events' AND active ORDER BY 1")
[ -n "$parts" ] || acc_fail "events has no active partition after 24 h of collect"
for p in $parts; do
  pg "$a" "INSERT INTO backup_proof (tbl, partition, backup, piece, cycle, proven_at, result, chain_bad)
           VALUES ('events', '$p', '', '', 0, now(), 'fail', true)
           ON CONFLICT (tbl, partition) DO UPDATE SET chain_bad = true" > /dev/null || acc_fail "cannot set chain_bad for events $p"
done
check "$(pg "$a" "SELECT count(*) FROM backup_proof WHERE tbl = 'events' AND chain_bad")" ">=" "$(echo "$parts" | grep -c .)" \
  "events partitions with chain_bad"

# 3. A backup of the old maintain, copying a base.
# The image has the static binary and CA certificates only (docs/spec/security.md, deploy.md#hardening): no shell and
# no PATH lookup to rely on. The services run the image entrypoint, the binary, with their role as the command
# (deploy.md#compose-yaml), so the backup runs that entrypoint as the container names it (docker exec finds it as the
# start of the container did).
ep=$(docker inspect -f '{{if .Config.Entrypoint}}{{index .Config.Entrypoint 0}}{{end}}' "$maintain")
[ -n "$ep" ] || acc_fail "the maintain container has no entrypoint: cannot run backup run in it"
docker exec "$maintain" "$ep" backup run > busy-backup.out 2>&1 &
busy=$!
qid=""; i=0
while [ $i -lt 600 ] && kill -0 "$busy" 2> /dev/null; do
  qid=$(ch "$a" "SELECT query_id FROM system.processes WHERE query ILIKE 'BACKUP TABLE bigbrotr.events %' AND query NOT ILIKE '%base_backup%' LIMIT 1")
  [ -n "$qid" ] && break
  i=$((i + 1)); sleep 1
done
[ -n "$qid" ] || acc_fail "backup run copied no base while it ran: the row needs an upgrade while a base is copied"
echo "$ACC_NAME: backup run copies a base (query $qid); docker compose up -d now"

# 4. One docker compose up -d.
migrate_before=$(docker compose ps -a -q migrate | tr '\n' ' ')
collect_before=$(docker compose ps -q collect)
up=$(now_ms)
code=0; docker compose up -d > up.out 2>&1 || code=$?
m=$(migrated)
[ "$m" = 0 ] || { tail -n 20 up.out >&2; acc_fail "migrate exited $m in the one docker compose up -d: it gave up, so the row fails"; }
[ "$code" = 0 ] || { tail -n 20 up.out >&2; acc_fail "docker compose up -d exited $code"; }
mig=$(new_migrate); mig_ms=$(started_ms "$mig")
# Each ledger equals the migration files of the commit, with the test migration added in ClickHouse.
want=$(files postgres)
[ -n "$want" ] || acc_fail "the commit $under has no file in migrations/postgres/"
[ "$(pg "$a" "SELECT version, name, sha256 FROM schema_migrations ORDER BY version")" = "$want" ] \
  || acc_fail "the PostgreSQL ledger differs from migrations/postgres/ of $under"
check "$(ch_probe)" == 1 "rows of tests/upgrade/probe.sql in the ClickHouse ledger after the docker compose up -d"
want=$(files clickhouse)
[ -n "$want" ] || acc_fail "the commit $under has no file in migrations/clickhouse/"
check "$(ch "$a" "SELECT version FROM bigbrotr.schema_migrations WHERE sha256 = '$probe'")" ">" \
  "$(printf '%s\n' "$want" | tail -n 1 | cut -d ' ' -f 1)" "version of the probe row, against the last file of migrations/clickhouse/"
got=$(ch "$a" "SELECT version, name, sha256 FROM bigbrotr.schema_migrations WHERE sha256 != '$probe' ORDER BY version FORMAT TSV" | tr '\t' ' ')
[ "$got" = "$want" ] || acc_fail "the ClickHouse ledger without the probe row differs from migrations/clickhouse/ of $under"
echo "$ACC_NAME: the migrations applied in one docker compose up -d: both ledgers equal the files of $under, the probe added once in ClickHouse"
collect=$(docker compose ps -q collect)
{ [ -n "$collect" ] && [ "$collect" != "$collect_before" ]; } || acc_fail "docker compose up -d started no new collect container"
cs=$(started_ms "$collect")
resumed=0
while [ $(($(now_ms) - up)) -le $((RESUME_S * 1000)) ]; do
  n=$(ch "$a" "SELECT count() FROM bigbrotr.sightings WHERE src = 0 AND first_seen > fromUnixTimestamp64Milli(toInt64($cs))")
  if [ "$n" -gt 0 ]; then resumed=$(($(now_ms) - up)); break; fi
  sleep 10
done
[ "$resumed" -gt 0 ] || acc_fail "the new collect wrote no sighting within $RESUME_S s of the docker compose up -d"
echo "$ACC_NAME: collect resumed after $((resumed / 1000)) s (at most $RESUME_S s)"
wait "$busy" 2> /dev/null || true
# The base copy ran when the new migrate started: its BACKUP query ended at or after that start, or it still runs. Nothing
# waits for a cancelled BACKUP: ClickHouse ends it only between two files. Ask for the running one first: one that ends
# between the two questions is then in the log.
running=$(ch "$a" "SELECT count() FROM system.processes WHERE query_id = '$qid'") || acc_fail "system.processes cannot be read"
ch "$a" "SYSTEM FLUSH LOGS" > /dev/null || acc_fail "SYSTEM FLUSH LOGS failed"
qend=$(ch "$a" "SELECT count(), toUnixTimestamp64Milli(max(event_time_microseconds)) FROM system.query_log
                WHERE query_id = '$qid' AND type IN ('QueryFinish', 'ExceptionWhileProcessing')") \
  || acc_fail "system.query_log cannot be read"
qn=$(printf '%s\n' "$qend" | cut -f 1); qe=$(printf '%s\n' "$qend" | cut -f 2)
if [ "${qn:-0}" -gt 0 ]; then
  [ "$qe" -ge "$mig_ms" ] || acc_fail "the base copy ended before migrate started: not an upgrade during a backup (BACKUP end $qe ms, migrate start $mig_ms ms)"
  echo "$ACC_NAME: the base copy ended $((qe - mig_ms)) ms after the new migrate started"
else
  [ "$running" = 1 ] || acc_fail "the base BACKUP query $qid neither ran after the upgrade nor has an end in system.query_log"
  echo "$ACC_NAME: the base copy still runs after the upgrade: it ends with the file that it copies"
fi
./bigbrotr backup run --json > backup-next.json 2> backup-next.err || { tail -n 20 backup-next.err >&2; acc_fail "the next backup run exited non-zero"; }
next=$(jq -r 'select(.format == "bigbrotr.backup.run/1") | .id // empty' backup-next.json 2> /dev/null) || next=""
[ -n "$next" ] || acc_fail "the next backup run --json printed no bigbrotr.backup.run/1 with an id"
./bigbrotr backup verify "$next" --all > verify.out 2>&1 || { tail -n 20 verify.out >&2; acc_fail "backup verify $next --all exited non-zero"; }
echo "$ACC_NAME: migrations in one docker compose up -d, collect resumed, the next backup and backup verify exit 0"
