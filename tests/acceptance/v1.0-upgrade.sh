#!/bin/sh
# v1.0 exit, row 11 of docs/EXIT.md#v1.0: upgrade and rollback with data kept, from the v0.10 tag
# (docs/spec/deploy.md#upgrade, the rollback steps of docs/spec/deploy.md#restore). Two modes:
#   sh tests/acceptance/v1.0-upgrade.sh start   installs the v0.10 tag (the compose.yaml and SHA256SUMS of the GitHub
#                                               release v0.10.0) in $RUN_LOG/install with its own Compose project, the
#                                               backup target BACKUP_URL and `init --yes $INIT_FLAGS`, starts it with
#                                               `docker compose up -d --wait` and writes RUN_START (Unix ms)
#   sh tests/acceptance/v1.0-upgrade.sh         the check, at least 24 h (86,400 s) after RUN_START
# The check:
# 1. a backup (`backup run`, exit 0); then collect and census stop, at T0, so that the record before T0 is fixed;
# 2. the documented upgrade to the candidate build, its image pinned by digest (`@sha256:` on the image line of its
#    compose.yaml), with `upgrade --from` the files of its push run (BUILD, else the artefacts of the green push run of
#    ci.yml for HEAD): `upgrade --from`, `config env`, `migrate --plan`, `docker compose up -d`; then `doctor` exit 0
#    and equal bb.* counts;
# 3. the documented rollback from the `pre-<version>` backup: `docker compose down`, the kept compose.yaml.<old>,
#    BIGBROTR_DATA=./data-rollback, `config env`, the engines, `restore pre-<version>`, `docker compose up -d`: `doctor`
#    exit 0 and equal bb.* counts;
# 4. the upgrade again, as in 2: `doctor` exit 0 and equal bb.* counts.
# The bb.* counts are the script's own SQL over the rows written before T0, so the collect that restarts after each
# step adds nothing to them: bb.event (the events with a sighting first seen before T0), bb.sighting (first_seen
# before T0), bb.session (started before T0), bb.relay (discovered before T0), bb.sample (asked before T0). Each
# step's counts equal the counts taken at T0.
# INIT_FLAGS (default "--relays seeds:100 --since 30d") keeps the 24 h of collect at the size of a small install;
# BACKUP_URL must name a target on another file system than the data folder (file:// or s3://, with BACKUP_CREDENTIALS
# the file of secrets/backup_credentials for s3://). The install is removed after a passing check.
# Tools: docker compose, gh, jq, sha256sum.
set -eu
PREV_TAG=v0.10.0
COLLECT_S=86400
RUN_LOG=${RUN_LOG:-/work/staging/upgrade-v1.0}
INIT_FLAGS=${INIT_FLAGS:---relays seeds:100 --since 30d}
name=v1.0-upgrade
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
  echo "bbacc-v10-upgrade-$$" > "$RUN_LOG/PROJECT"
  COMPOSE_PROJECT_NAME=$(cat "$RUN_LOG/PROJECT")
  export COMPOSE_PROJECT_NAME
  docker compose up -d > up.log 2>&1 || { tail -n 20 up.log >&2; fail "the $PREV_TAG install does not start"; }
  m=$(migrated); [ "$m" = 0 ] || fail "migrate of $PREV_TAG: $m"
  python3 -c 'import time; print(int(time.time() * 1000))' > "$RUN_LOG/RUN_START"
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
old_version=$(head -n 1 "$RUN_LOG/old/compose.yaml" | sed -n 's/.*BigBrotr \([0-9][0-9.]*\) .*/\1/p')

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

cd "$folder"
rm -rf candidate && mkdir candidate && cp "$build/compose.yaml" "$build/SHA256SUMS" candidate/
ch() { docker compose exec -T -e CLICKHOUSE_PASSWORD="$(cat secrets/ch_admin)" clickhouse clickhouse-client --user admin --query "$1" < /dev/null; }
step() { log=$1; shift; "$@" > "$log" 2>&1 || { tail -n 20 "$log" >&2; fail "$* failed (log $folder/$log)"; }; }
counts() {
  t="fromUnixTimestamp64Milli(toInt64($T0))"
  ch "SELECT 'bb.event', count() FROM bb.event WHERE id IN (SELECT id FROM bb.sighting WHERE first_seen < $t)
      UNION ALL SELECT 'bb.sighting', count() FROM bb.sighting WHERE first_seen < $t
      UNION ALL SELECT 'bb.session', count() FROM bb.session WHERE started < $t
      UNION ALL SELECT 'bb.relay', count() FROM bb.relay WHERE discovered_at < $t
      UNION ALL SELECT 'bb.sample', count() FROM bb.sample WHERE asked_at < $t
      ORDER BY 1 FORMAT TSV"
}
judge() {  # judge STEP: doctor exit 0 and the counts of T0
  code=0; ./bigbrotr doctor --json > "doctor-$1.json" 2> "doctor-$1.err" || code=$?
  [ "$code" = 0 ] || { jq -c '.findings' "doctor-$1.json" >&2 2> /dev/null || tail -n 20 "doctor-$1.err" >&2; fail "$1: doctor exited $code, not 0"; }
  counts > "counts-$1.tsv"
  cmp -s counts-T0.tsv "counts-$1.tsv" || { paste counts-T0.tsv "counts-$1.tsv" >&2; fail "$1: the bb.* counts differ from those of T0"; }
  echo "$name: $1: doctor exit 0, bb.* counts equal: $(tr '\t\n' '= ' < "counts-$1.tsv")"
}
upgrade() {
  step "upgrade-$1.log" ./bigbrotr upgrade --from candidate
  step "config-env-$1.log" ./bigbrotr config env
  step "plan-$1.log" ./bigbrotr migrate --plan
  step "up-$1.log" docker compose up -d
  m=$(migrated); [ "$m" = 0 ] || fail "$1: migrate exited $m, not 0"
}

# 1. A backup; collect and census stop at T0.
step backup.log ./bigbrotr backup run
docker compose stop collect census > /dev/null 2>&1 || fail "cannot stop collect and census"
T0=$(python3 -c 'import time; print(int(time.time() * 1000))')
counts > counts-T0.tsv || fail "the bb.* counts at T0 failed"
echo "$name: T0 $T0: $(tr '\t\n' '= ' < counts-T0.tsv)"
awk '$2 > 0 { n++ } END { exit n < 2 }' counts-T0.tsv || fail "the record before T0 is nearly empty: 24 h of collect wrote no data"

# 2. The upgrade.
upgrade first
[ -f "compose.yaml.$old_version" ] || fail "upgrade kept no compose.yaml.$old_version"
judge upgrade

# 3. The rollback from the pre- backup (docs/spec/deploy.md#restore, "Rollback on the same host").
id=$(./bigbrotr backup list --json | jq -r --arg t "pre-$version" '[.items[] | select(.tag == $t)] | first | .id // empty')
[ -n "$id" ] || fail "no backup with the tag pre-$version: upgrade took no pre-upgrade backup"
step down.log docker compose down
mv "compose.yaml.$old_version" compose.yaml
sed -i 's|^BIGBROTR_DATA=.*|BIGBROTR_DATA=./data-rollback|' .env
step config-env-rollback.log ./bigbrotr config env
step engines-rollback.log docker compose up -d --wait clickhouse postgres
step restore.log ./bigbrotr restore "pre-$version" --confirm="$id"
step up-rollback.log docker compose up -d
m=$(migrated); [ "$m" = 0 ] || fail "rollback: migrate exited $m, not 0"
judge rollback

# 4. The upgrade again.
upgrade again
judge again
cd "$repo"
(cd "$folder" && docker compose down --volumes --remove-orphans > /dev/null 2>&1) || true
rm -rf "$folder" || echo "$name: remove $folder by hand" >&2
echo "$name: upgrade, rollback and upgrade again: doctor exit 0 and equal bb.* counts each time"
