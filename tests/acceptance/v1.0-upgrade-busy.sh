#!/bin/sh
# v1.0 exit, row 12 of docs/EXIT.md#v1.0: upgrade during a backup, at size (docs/spec/deploy.md#upgrade, "Two versions
# never write at the same time"). The upgrade of row 11 (v1.0-upgrade.sh) while `backup run` copies a base of its
# record. Two modes:
#   sh tests/acceptance/v1.0-upgrade-busy.sh start   installs the v0.10 tag as row 11 does, in $RUN_LOG/install, and
#                                                    writes RUN_START (Unix ms)
#   sh tests/acceptance/v1.0-upgrade-busy.sh         the check, at least 24 h (86,400 s) after RUN_START
# The check:
# 1. `upgrade --from` the candidate build of the push run (BUILD, else the artefacts of the green push run of ci.yml
#    for HEAD; its image pinned by digest) takes the pre-upgrade backup and writes compose.yaml; then `config env`;
# 2. `backup run` starts in the running maintain container of v0.10, and the script waits until ClickHouse runs a
#    BACKUP statement of it that copies a base (a `BACKUP TABLE` with no `base_backup` setting, system.processes); a
#    backup that ends before it copies a base fails the check, because the row needs a base in progress;
# 3. one `docker compose up -d`, while that base copy runs:
#    - the migrations apply in this one `docker compose up -d`: the migrate service exits 0 (an exit 1, migrate gave
#      up after its wait, fails the row), and the ledger schema_migrations of each engine holds exactly the files of
#      migrations/ (the script's own SQL);
#    - collect resumes within 300 s (start value) of the `docker compose up -d`: a sighting first seen after it;
#    - the next backup (`backup run`) and `backup verify` exit 0.
# INIT_FLAGS and BACKUP_URL (BACKUP_CREDENTIALS for s3://) as in v1.0-upgrade.sh. The install is removed after a
# passing check. Tools: docker compose, gh, jq, sha256sum.
set -eu
PREV_TAG=v0.10.0
COLLECT_S=86400
RESUME_S=300
RUN_LOG=${RUN_LOG:-/work/staging/upgrade-busy-v1.0}
INIT_FLAGS=${INIT_FLAGS:---relays seeds:100 --since 30d}
name=v1.0-upgrade-busy
fail() { echo "$name: $*" >&2; exit 1; }
migrated() {  # the exit code of the one-shot migrate service that `docker compose up -d` started (at most 600 s)
  i=0
  while [ $i -lt 120 ]; do
    s=$(docker inspect -f '{{.State.Status}} {{.State.ExitCode}}' "$(docker compose ps -a -q migrate)" 2> /dev/null || true)
    case "$s" in exited*) echo "${s#exited }"; return 0 ;; esac
    i=$((i + 1)); sleep 5
  done
  echo "still running after 600 s"
}
image_of() { sed -n 's/^ *image: *\(ghcr\.io\/bigbrotr\/bigbrotr[^ ]*\).*/\1/p' "$1" | head -n 1; }
now_ms() { python3 -c 'import time; print(int(time.time() * 1000))'; }

{ [ -d migrations/clickhouse ] && [ -d migrations/postgres ]; } \
  || fail "migrations/ does not exist yet (lane store-schema): nothing to upgrade, so not passed"
gh release view "$PREV_TAG" --json tagName > /dev/null 2>&1 \
  || fail "no GitHub release $PREV_TAG: the tag to upgrade from does not exist yet, so not passed"
folder=$RUN_LOG/install

if [ "${1:-}" = start ]; then
  [ -n "${BACKUP_URL:-}" ] || fail "BACKUP_URL is not set: name a backup target on another file system than $RUN_LOG"
  [ ! -e "$folder" ] || fail "$folder exists: remove it, or run the check"
  mkdir -p "$RUN_LOG/old" "$folder"
  gh release download "$PREV_TAG" -p compose.yaml -p SHA256SUMS -D "$RUN_LOG/old" --clobber || fail "cannot download the files of $PREV_TAG"
  (cd "$RUN_LOG/old" && grep ' compose.yaml$' SHA256SUMS | sha256sum -c --quiet -) || fail "compose.yaml of $PREV_TAG does not match SHA256SUMS"
  cp "$RUN_LOG/old/compose.yaml" "$folder/"
  cd "$folder"
  # shellcheck disable=SC2086  # INIT_FLAGS is a list of flags
  docker run --rm --user "$(id -u):$(id -g)" -v "$PWD:/work" -w /work "$(image_of compose.yaml)" init --yes $INIT_FLAGS \
    > init.log 2>&1 || { tail -n 20 init.log >&2; fail "init --yes of $PREV_TAG failed"; }
  sed -i "s|^BIGBROTR_BACKUP_URL=.*|BIGBROTR_BACKUP_URL=$BACKUP_URL|" .env
  if [ -n "${BACKUP_CREDENTIALS:-}" ]; then install -m 0600 "$BACKUP_CREDENTIALS" secrets/backup_credentials; fi
  ./bigbrotr config env > config-env.log 2>&1 || { tail -n 20 config-env.log >&2; fail "config env of $PREV_TAG failed"; }
  echo "bbacc-v10-busy-$$" > "$RUN_LOG/PROJECT"
  COMPOSE_PROJECT_NAME=$(cat "$RUN_LOG/PROJECT")
  export COMPOSE_PROJECT_NAME
  docker compose up -d > up.log 2>&1 || { tail -n 20 up.log >&2; fail "the $PREV_TAG install does not start"; }
  m=$(migrated); [ "$m" = 0 ] || fail "migrate of $PREV_TAG: $m"
  now_ms > "$RUN_LOG/RUN_START"
  echo "$name: $PREV_TAG installed in $folder; RUN_START $(cat "$RUN_LOG/RUN_START"); run the check after 24 h"
  exit 0
fi

test -s "$RUN_LOG/RUN_START" || fail "no $RUN_LOG/RUN_START: run the start mode first"
age=$(($(date +%s) - $(cat "$RUN_LOG/RUN_START") / 1000))
[ "$age" -ge "$COLLECT_S" ] || fail "$PREV_TAG collected for $age s, under the 86,400 s (24 h) of the row"
COMPOSE_PROJECT_NAME=$(cat "$RUN_LOG/PROJECT")
export COMPOSE_PROJECT_NAME
repo=$(pwd)
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)

# The candidate build of this commit, from its push run.
build=${BUILD:-}
if [ -z "$build" ]; then
  sha=$(git rev-parse HEAD)
  run=$(gh run list --workflow ci.yml --branch dev --event push --status success --commit "$sha" --limit 1 \
    --json databaseId --jq '.[0].databaseId // empty')
  [ -n "$run" ] || fail "no green push run of ci.yml for $sha: the candidate build of this commit does not exist (set BUILD)"
  rm -rf "$RUN_LOG/artefacts"; gh run download "$run" -D "$RUN_LOG/artefacts" > /dev/null || fail "cannot download the artefacts of run $run"
  build=$(dirname "$(find "$RUN_LOG/artefacts" -name compose.yaml | head -n 1)")
  [ -f "$build/compose.yaml" ] || fail "run $run has no compose.yaml artefact: the candidate build does not exist yet"
fi
{ [ -f "$build/compose.yaml" ] && [ -f "$build/SHA256SUMS" ]; } || fail "$build does not hold compose.yaml and SHA256SUMS"
head -n 1 "$build/compose.yaml" | grep -q "BigBrotr $version " || fail "compose.yaml of $build is not of BigBrotr $version"
image_of "$build/compose.yaml" | grep -q '@sha256:[0-9a-f]\{64\}$' || fail "the candidate image is not pinned by digest"
echo "$name: judged build $(image_of "$build/compose.yaml") (commit $(git rev-parse HEAD))"
if git rev-parse -q --verify "refs/tags/$PREV_TAG" > /dev/null; then
  echo "$name: migrations added since $PREV_TAG: $(git diff --name-only --diff-filter=A "$PREV_TAG" HEAD -- migrations/ | tr '\n' ' ')"
fi

cd "$folder"
rm -rf candidate && mkdir candidate && cp "$build/compose.yaml" "$build/SHA256SUMS" candidate/
ch() { docker compose exec -T -e CLICKHOUSE_PASSWORD="$(cat secrets/ch_admin)" clickhouse clickhouse-client --user admin --query "$1" < /dev/null; }
pg() { docker compose exec -T postgres psql -U bigbrotr -d bigbrotr -At -v ON_ERROR_STOP=1 -c "$1" < /dev/null; }
step() { log=$1; shift; "$@" > "$log" 2>&1 || { tail -n 20 "$log" >&2; fail "$* failed (log $folder/$log)"; }; }

# 1. The upgrade up to the start of the new stack.
maintain=$(docker compose ps -q maintain)
[ -n "$maintain" ] || fail "no running maintain container of $PREV_TAG"
step upgrade.log ./bigbrotr upgrade --from candidate
step config-env.log ./bigbrotr config env

# 2. A backup of the old maintain, copying a base.
docker exec "$maintain" bigbrotr backup run > busy-backup.log 2>&1 &
busy=$!
base=0; i=0
while [ $i -lt 600 ] && kill -0 "$busy" 2> /dev/null; do
  base=$(ch "SELECT count() FROM system.processes WHERE query ILIKE 'BACKUP TABLE%' AND query NOT ILIKE '%base_backup%'")
  [ "$base" -gt 0 ] && break
  i=$((i + 1)); sleep 1
done
[ "$base" -gt 0 ] || fail "backup run copied no base while it ran: the row needs an upgrade while a base is copied"
echo "$name: backup run copies a base; docker compose up -d now"

# 3. One docker compose up -d.
up=$(now_ms)
docker compose up -d > up.log 2>&1 || true
m=$(migrated)
[ "$m" = 0 ] || { tail -n 20 up.log >&2; fail "migrate exited $m in the one docker compose up -d: it gave up, so the row fails"; }
for engine in clickhouse postgres; do
  want=$(cd "$repo" && for f in "migrations/$engine/"[0-9]*.sql; do basename "$f" | sed 's/^0*\([0-9][0-9]*\)_.*/\1/'; done | sort -n)
  if [ $engine = clickhouse ]; then got=$(ch "SELECT toUInt32(version) FROM bigbrotr.schema_migrations ORDER BY 1 FORMAT TSV")
  else got=$(pg "SELECT version::integer FROM schema_migrations ORDER BY 1"); fi
  [ "$got" = "$want" ] || fail "after the one docker compose up -d the $engine ledger does not hold exactly the files of migrations/$engine/"
done
echo "$name: the migrations applied in one docker compose up -d"
resumed=0
while [ $(($(now_ms) - up)) -le $((RESUME_S * 1000)) ]; do
  n=$(ch "SELECT count() FROM bigbrotr.sightings WHERE src = 0 AND first_seen > fromUnixTimestamp64Milli(toInt64($up))")
  if [ "$n" -gt 0 ]; then resumed=$(($(now_ms) - up)); break; fi
  sleep 10
done
[ "$resumed" -gt 0 ] || fail "collect wrote no sighting within $RESUME_S s of the docker compose up -d"
echo "$name: collect resumed after $((resumed / 1000)) s (at most $RESUME_S s)"
wait "$busy" 2> /dev/null || true
step backup-next.log ./bigbrotr backup run
step verify.log ./bigbrotr backup verify
cd "$repo"
(cd "$folder" && docker compose down --volumes --remove-orphans > /dev/null 2>&1) || true
rm -rf "$folder" || echo "$name: remove $folder by hand" >&2
echo "$name: migrations in one docker compose up -d, collect resumed, the next backup and backup verify exit 0"
