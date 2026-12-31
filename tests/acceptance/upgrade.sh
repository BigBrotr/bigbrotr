#!/bin/sh
# Does an upgrade keep the record, also during a backup, and does the way back work? The upgrade is from the artefact
# `candidate` to `candidate-next`, the same build with one more migration (docs/spec/code.md#artefacts).
#   sh tests/acceptance/upgrade.sh [LENGTH]   the time of collect before it: 10m (default), 12h, 24h
# 1. with collect and census stopped, so that nothing adds a row: a backup; the documented upgrade, the rollback from
#    the `pre-` backup, and the upgrade again: each time `doctor` ends with 0, each service runs the right image, the
#    ledger is right, and each view of `bb` has the rows of the backup;
# 2. from 6 h: the upgrade by one `docker compose up -d` while `backup run` copies a base: migrate ends with 0, both
#    ledgers are right, the new collect writes within 300 s, and the next backup proves whole. A shorter record
#    is no test of this: the copy ends before migrate starts;
# 3. migrate refuses a database whose ledger names another file: exit 2, nothing written, and the message says how to
#    start again (BIGBROTR_DATA, delete).
# The backups (ACC_BACKUP, lib.sh) take about 5 GB for each hour of collect: every base is copied twice.
# Tools: docker, docker compose, gh, git, jq, sha256sum, python3, timeout.
set -eu
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need docker "docker compose" gh git jq sha256sum python3 timeout
length=${1:-10m}
collect=$(seconds "$length") || exit 1
backup_folder $((5 + collect / 720))
nx=$(artefact candidate-next) || exit 1
candidate "$nx"; next=$CANDIDATE; new=$VERSION; new_image=$IMAGE
# shellcheck disable=SC2119 # no argument: the artefact of the commit under test
candidate; old=$VERSION; old_image=$IMAGE
[ "$new" != "$old" ] || acc_fail "candidate-next has the version of the candidate ($old)"
echo "$new_image" | grep -q '@sha256:[0-9a-f]\{64\}$' || acc_fail "the image of candidate-next is not pinned by digest: $new_image"
COMMIT=$(sha) || exit 1
probe=$(git show "$COMMIT:tests/upgrade/probe.sql" 2> /dev/null | fingerprint)
git cat-file -e "$COMMIT:tests/upgrade/probe.sql" || acc_fail "$COMMIT has no tests/upgrade/probe.sql"
trap down_all EXIT
install upgrade; a=$DIR
sed -i "s|^BIGBROTR_BACKUP_URL=.*|BIGBROTR_BACKUP_URL=file://$BACKUP|" "$a/.env"
up "$a"
dc() { (cd "$a" && docker compose "$@"); }
probes() { ch "$a" "SELECT count() FROM bigbrotr.schema_migrations WHERE sha256 = '$probe'"; }
start=$(date +%s%3N)
sleep "$collect"
span=$(ch "$a" "SELECT intDiv(toUnixTimestamp64Milli(max(first_seen)) - toUnixTimestamp64Milli(min(first_seen)), 1000)
                FROM bigbrotr.sightings WHERE src = 0 AND first_seen >= fromUnixTimestamp64Milli(toInt64($start))") || acc_fail "the sightings cannot be read"
check "$span" ">=" $((collect - 300)) "seconds from the first to the last sighting: collect ran for $length"

# 1. Upgrade, rollback, upgrade.
dc stop collect census > /dev/null 2>&1 || acc_fail "collect and census do not stop"
hold "$a" collect census
bb "$a" backup run > "$a/backup.out" || acc_fail "backup run exited $?"
bid=$(bb "$a" backup list --json | jq -r '.items | sort_by(.id) | last | .id // empty')
cut=$(jq -r 'select(.format == "bigbrotr.backup/1") | .epoch.insert_day // empty' "$BACKUP/backups/$bid/BACKUP.json" 2> /dev/null) || cut=""
echo "$cut" | grep -qxE '[0-9]{4}-[0-9]{2}-[0-9]{2}' || acc_fail "BACKUP.json of $bid names no epoch.insert_day"
counts "$a" "insert_day <= '$cut'" > "$a/counts.backup"
grep -q ' [1-9][0-9]*$' "$a/counts.backup" || acc_fail "every view of bb is empty after $length of collect"

same() {  # same STEP VERSION IMAGE: doctor 0, the counts of the backup, every service on IMAGE
  bb "$a" doctor > "$a/doctor-$1.out" || acc_fail "$1: doctor exited $?"
  counts "$a" "insert_day <= '$cut'" > "$a/counts.$1"
  cmp -s "$a/counts.backup" "$a/counts.$1" || { diff "$a/counts.backup" "$a/counts.$1" >&2; acc_fail "$1: the views of bb have other rows than at the backup"; }
  [ "$(sed -n '1s/.*[Bb]ig[Bb]rotr \([0-9][0-9a-z.-]*\).*/\1/p' "$a/compose.yaml")" = "$2" ] || acc_fail "$1: compose.yaml is not of $2"
  want=$(docker image inspect -f '{{.Id}}' "$3" 2> /dev/null) || acc_fail "$1: $3 is not on this host"
  [ -n "$(cid "$a" maintain)" ] || acc_fail "$1: maintain does not run"
  for c in $(dc ps -q); do
    case $(docker inspect -f '{{.Config.Image}}' "$c") in *clickhouse*|*postgres*|*caddy*|*prometheus*) continue ;; esac
    [ "$(docker inspect -f '{{.Image}}' "$c")" = "$want" ] || acc_fail "$1: $(docker inspect -f '{{.Name}}' "$c") does not run $3"
  done
  bb "$a" --version | grep -qF "$2" || acc_fail "$1: bigbrotr --version does not print $2"
  echo "$ACC_NAME: $1: doctor 0, equal counts of $(grep -c . "$a/counts.backup") views, every service on $2"
}
prepare() {  # prepare STEP: the documented upgrade up to `docker compose up -d`
  rm -rf "$a/next" && mkdir -p "$a/next" && cp "$next/compose.yaml" "$next/SHA256SUMS" "$a/next/"
  bb "$a" upgrade --from next > "$a/upgrade-$1.out" 2>&1 || { tail -n 20 "$a/upgrade-$1.out" >&2; acc_fail "$1: upgrade --from failed"; }
  test -s "$a/compose.yaml.$old" || acc_fail "$1: upgrade kept no compose.yaml.$old"
  bb "$a" config env > /dev/null || acc_fail "$1: config env failed"
  bb "$a" migrate --dry-run > "$a/plan-$1.out" || acc_fail "$1: migrate --dry-run failed"
  pending=$(grep -E '^ +(ch|pg) +[0-9]+_[A-Za-z0-9_]+ ' "$a/plan-$1.out" || true)
  { [ "$(echo "$pending" | grep -c .)" = 1 ] && echo "$pending" | grep -qE '^ +ch .* online( |$)'; } \
    || { cat "$a/plan-$1.out" >&2; acc_fail "$1: migrate --dry-run does not list one pending migration, that of ClickHouse, online"; }
  check "$(probes)" == 0 "$1: the new migration in the ledger before docker compose up -d"
}
rollback() {  # rollback N: the documented way back, into a new data folder
  pre=pre-${new%-next}
  id=$(bb "$a" backup list --json | jq -r --arg t "$pre" '[.items[] | select(.tag == $t)] | sort_by(.id) | last | .id // empty')
  [ -n "$id" ] || acc_fail "no backup tagged $pre: upgrade took none"
  dc down > /dev/null 2>&1
  mv "$a/compose.yaml.$old" "$a/compose.yaml"
  sed -i "s|^BIGBROTR_DATA=.*|BIGBROTR_DATA=./data-rollback-$1|" "$a/.env"
  bb "$a" config env > /dev/null || acc_fail "config env for the rollback failed"
  dc up -d --wait clickhouse postgres > /dev/null 2>&1 || acc_fail "the engines of the rollback did not start"
  from=$pre; [ "$1" = 1 ] || from=$id   # the second time two backups have the tag
  bb "$a" restore "$from" --confirm="$id" > "$a/restore-$1.out" || acc_fail "restore $from exited $?"
  dc up -d --wait > /dev/null 2>&1 || acc_fail "docker compose up -d after the rollback failed"
  ledger_equal "$a"
}
for step in first again; do
  [ $step = first ] || { rollback 1; same rollback "$old" "$old_image"; }
  prepare $step
  dc up -d --wait > /dev/null 2>&1 || acc_fail "$step: docker compose up -d failed"
  ledger_equal "$a" "$probe"
  same $step "$new" "$new_image"
done

# 2. The upgrade while a base is copied, with collect and census back.
if [ "$collect" -ge 21600 ]; then
  rollback 2
  sed -i '/{profiles: \[held\]}/d' "$a/compose.override.yaml"
  dc up -d --wait > /dev/null 2>&1 || acc_fail "the stack did not start before the upgrade during a backup"
  prepare busy
  dc pull --quiet > /dev/null 2>&1 || acc_fail "docker compose pull failed"   # so that no pull takes the time of the copy
  # A chain that is bad makes the next backup copy bases (docs/spec/deploy.md#backup).
  parts=$(ch "$a" "SELECT DISTINCT partition_id FROM system.parts WHERE database = 'bigbrotr' AND table = 'events' AND active ORDER BY 1")
  [ -n "$parts" ] || acc_fail "events has no partition"
  for p in $parts; do
    pg "$a" "INSERT INTO backup_proof (tbl, partition, backup, piece, cycle, proven_at, result, chain_bad) VALUES ('events', '$p', '', '', 0, now(), 'fail', true)
             ON CONFLICT (tbl, partition) DO UPDATE SET chain_bad = true" > /dev/null || acc_fail "chain_bad cannot be set for events $p"
  done
  # In the running container of the old build; the image has no shell, so its entrypoint is the command.
  maintain=$(cid "$a" maintain)
  docker exec "$maintain" "$(docker inspect -f '{{index .Config.Entrypoint 0}}' "$maintain")" backup run > "$a/busy.out" 2>&1 &
  busy=$!
  qid=""; i=0
  while [ -z "$qid" ] && [ $i -lt 600 ] && kill -0 "$busy" 2> /dev/null; do
    qid=$(ch "$a" "SELECT query_id FROM system.processes WHERE query ILIKE 'BACKUP TABLE bigbrotr.events %' AND query NOT ILIKE '%base_backup%' LIMIT 1")
    [ -n "$qid" ] || sleep 1
    i=$((i + 1))
  done
  [ -n "$qid" ] || acc_fail "backup run copied no base of events: $(tail -n 3 "$a/busy.out")"
  was="$(dc ps -a -q migrate) $(cid "$a" collect)"
  t0=$(date +%s%3N)
  dc up -d > "$a/up.out" 2>&1 || { tail -n 20 "$a/up.out" >&2; acc_fail "docker compose up -d during the backup failed: migrate gave up, or a role did not start"; }
  born() { date -d "$(docker inspect -f '{{.State.StartedAt}}' "$1")" +%s%3N; }
  mig=$(dc ps -a -q migrate); new_collect=$(cid "$a" collect)
  for c in "$mig" "$new_collect"; do case " $was " in *" ${c:-none} "*) acc_fail "docker compose up -d made no new container of migrate or of collect" ;; esac; done
  [ "$(docker inspect -f '{{.State.Status}} {{.State.ExitCode}}' "$mig")" = "exited 0" ] || acc_fail "migrate did not end with 0"
  ledger_equal "$a" "$probe"
  c0=$(born "$new_collect"); n=0
  # The old collect writes its last epoch as it stops, so only a sighting after the start of the new one counts.
  while [ "$n" = 0 ]; do
    [ $(($(date +%s%3N) - t0)) -le 300000 ] || acc_fail "the new collect wrote no sighting within 300 s of docker compose up -d"
    n=$(ch "$a" "SELECT count() FROM bigbrotr.sightings WHERE src = 0 AND first_seen > fromUnixTimestamp64Milli(toInt64($c0))")
    [ "$n" != 0 ] || sleep 5
  done
  echo "$ACC_NAME: busy: the new collect wrote within $((($(date +%s%3N) - t0) / 1000)) s"
  wait "$busy" 2> /dev/null || true
  # The copy still ran when migrate started: it runs now (a cancelled one ends with its file), or it ended after that.
  running=$(ch "$a" "SELECT count() FROM system.processes WHERE query_id = '$qid'")
  ch "$a" "SYSTEM FLUSH LOGS" > /dev/null
  qend=$(ch "$a" "SELECT toUnixTimestamp64Milli(max(event_time_microseconds)) FROM system.query_log WHERE query_id = '$qid' AND type IN ('QueryFinish', 'ExceptionWhileProcessing')")
  [ "$running" = 1 ] || [ "$qend" -ge "$(born "$mig")" ] || acc_fail "the copy of the base ended before migrate started: this was no upgrade during a backup"
  bb "$a" backup run --json > "$a/next.json" || acc_fail "the backup after the upgrade failed"
  id=$(jq -r 'select(.format == "bigbrotr.backup.run/1") | .id // empty' "$a/next.json")
  [ -n "$id" ] || acc_fail "backup run --json printed no id"
  bb "$a" backup verify "$id" --all > "$a/verify.out" 2>&1 || { tail -n 20 "$a/verify.out" >&2; acc_fail "backup verify $id --all failed"; }
  echo "$ACC_NAME: busy: migrate 0 while a base was copied, and the next backup proves whole"
else
  echo "$ACC_NAME: the upgrade during a backup is not asked under 6 h of record"
fi

# 3. A ledger that names another file, in each engine.
# shellcheck disable=SC2046 # the services are words
dc stop $(dc ps -a --services | grep -vx -e clickhouse -e postgres) > /dev/null 2>&1 || acc_fail "the roles do not stop"
other=0000000000000000000000000000000000000000000000000000000000000000
for e in postgres clickhouse; do
  if [ "$e" = postgres ]; then
    was=$(pg "$a" "SELECT sha256 FROM schema_migrations WHERE version = 1")
    pg "$a" "UPDATE schema_migrations SET sha256 = '$other' WHERE version = 1" > /dev/null
  else
    ch "$a" "ALTER TABLE bigbrotr.schema_migrations UPDATE sha256 = '$other' WHERE version = 1 SETTINGS mutations_sync = 2"
  fi
  quiesce "$a"
  snapshot "$a" > "$a/before-$e.tsv"
  code=0; run_migrate "$a" > "$a/refuse-$e.out" || code=$?
  [ "$code" = 2 ] || { tail -n 20 "$a/refuse-$e.out" >&2; acc_fail "migrate on a ledger of another $e file exited $code, want 2"; }
  i=0
  while [ "$(pg "$a" "SELECT count(*) FROM pg_stat_activity WHERE backend_type = 'client backend' AND pid <> pg_backend_pid()")" != 0 ]; do
    i=$((i + 1)); [ $i -le 60 ] || acc_fail "a session of migrate is still open in PostgreSQL after 60 s"
    sleep 1
  done
  sleep 2   # the counters of PostgreSQL come a moment later
  quiesce "$a"
  snapshot "$a" > "$a/after-$e.tsv"
  cmp -s "$a/before-$e.tsv" "$a/after-$e.tsv" || { diff "$a/before-$e.tsv" "$a/after-$e.tsv" | head -n 20 >&2; acc_fail "migrate wrote to the database that it refused"; }
  grep BIGBROTR_DATA "$a/refuse-$e.out" | grep -qw delete || { cat "$a/refuse-$e.out" >&2; acc_fail "no line of the refusal names BIGBROTR_DATA and delete"; }
  if [ "$e" = postgres ]; then pg "$a" "UPDATE schema_migrations SET sha256 = '$was' WHERE version = 1" > /dev/null; ch "$a" "SYSTEM START MERGES"; fi
done
echo "$ACC_NAME: migrate refuses a ledger of another file: exit 2, nothing written, the message says how to start again"
