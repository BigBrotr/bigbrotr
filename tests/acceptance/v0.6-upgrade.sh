#!/bin/sh
# v0.6 exit, row 1 of docs/EXIT.md#v0.6: U1 of docs/EXIT.md#upgrades. `migrate` of this build applies every migration
# of the stage to an empty database: exit 0, then `doctor` exit 0 (docs/spec/deploy.md#upgrade).
# The build under test is a candidate build (docs/spec/cli.md#upgrade): a folder with its compose.yaml (the image pinned
# by digest) and SHA256SUMS. BUILD names that folder; without it the script downloads the artefacts of the green push
# run of ci.yml for the commit of HEAD (docs/spec/code.md#ci). The script makes a new install folder under SCRATCH with
# that compose.yaml, `init --yes` and its own Compose project; a compose.override.yaml removes every host port, so the
# install never meets the ports of staging. Then it starts the two engines and checks:
# - before migrate, neither engine has a table schema_migrations: the database is empty;
# - `migrate` (the Compose service, as `docker compose up` runs it) exits 0;
# - the ledger schema_migrations of each engine (docs/spec/data.md#migrations), read with the script's own SQL, holds
#   one row for each file migrations/<engine>/NNNN_<name>.sql of this commit, by number and name, and no other row;
# - `./bigbrotr doctor` exits 0.
# The install and its containers are removed at the end (KEEP=1 keeps them). Tools: docker compose 2.24 or newer, gh,
# sha256sum.
set -eu
STAGE=0.6
name=v$STAGE-upgrade
fail() { echo "$name: $*" >&2; exit 1; }

for e in clickhouse postgres; do
  ls migrations/$e/[0-9]*_*.sql > /dev/null 2>&1 \
    || fail "migrations/$e/ holds no migration yet (lane store-schema): nothing to apply, so not passed"
done
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)
repo=$(pwd)
scratch=${SCRATCH:-/work/scratch}
work=$(mktemp -d "$scratch/acc-v06-u1.XXXXXX")
proj=$(basename "$work" | tr 'A-Z.' 'a-z-')
dc() (cd "$work/install" && COMPOSE_PROJECT_NAME=$proj exec docker compose "$@")
ch() (cd "$work/install" && CLICKHOUSE_PASSWORD=$(cat secrets/ch_admin) COMPOSE_PROJECT_NAME=$proj \
  exec docker compose exec -T -e CLICKHOUSE_PASSWORD clickhouse clickhouse-client --user admin --query "$1" < /dev/null)
pg() (cd "$work/install" && COMPOSE_PROJECT_NAME=$proj \
  exec docker compose exec -T postgres psql -U bigbrotr -d bigbrotr -At -v ON_ERROR_STOP=1 -c "$1" < /dev/null)
cleanup() {
  [ "${KEEP:-}" = 1 ] && { echo "$name: kept $work (Compose project $proj)" >&2; return; }
  [ -f "$work/install/compose.yaml" ] && { dc down --volumes --remove-orphans > /dev/null 2>&1 || true; }
  rm -rf "$work" 2> /dev/null || echo "$name: remove $work by hand" >&2
}
trap cleanup EXIT

# The candidate build of this commit.
build=${BUILD:-}
if [ -z "$build" ]; then
  sha=$(git rev-parse HEAD)
  run=$(gh run list --workflow ci.yml --event push --status success --commit "$sha" --limit 1 \
    --json databaseId --jq '.[0].databaseId // empty' 2> /dev/null || true)
  [ -n "$run" ] || fail "no green push run of ci.yml for $sha: the candidate build of this commit does not exist (BUILD names a folder)"
  gh run download "$run" -D "$work/artefacts" > /dev/null 2>&1 || fail "cannot download the artefacts of run $run"
  f=$(find "$work/artefacts" -name compose.yaml | head -n 1)
  [ -n "$f" ] || fail "run $run has no compose.yaml artefact: the candidate build does not exist yet"
  build=$(dirname "$f")
fi
{ [ -f "$build/compose.yaml" ] && [ -f "$build/SHA256SUMS" ]; } || fail "$build does not hold compose.yaml and SHA256SUMS"
(cd "$build" && grep ' compose.yaml$' SHA256SUMS | sha256sum -c --status -) || fail "compose.yaml of $build does not match its SHA256SUMS"
head -n 1 "$build/compose.yaml" | grep -q "BigBrotr $version " || fail "compose.yaml of $build is not of BigBrotr $version"
image=$(sed -n 's/^ *image: *\(ghcr\.io\/bigbrotr\/bigbrotr[^ ]*\).*/\1/p' "$build/compose.yaml" | head -n 1)
[ -n "$image" ] || fail "compose.yaml of $build names no bigbrotr image"

# A new install folder, no host port, the two engines on empty data folders.
mkdir "$work/install" && cp "$build/compose.yaml" "$work/install/"
(cd "$work/install" && docker run --rm --user "$(id -u):$(id -g)" -v "$PWD:/work" -w /work "$image" init --yes \
  > init.log 2>&1) || { tail -n 20 "$work/install/init.log" >&2; fail "init --yes failed"; }
{
  echo "services:"
  for s in clickhouse serve proxy; do
    if grep -q "^  $s:" "$work/install/compose.yaml"; then echo "  $s: {ports: !reset []}"; fi
  done
} > "$work/install/compose.override.yaml"
(cd "$work/install" && COMPOSE_PROJECT_NAME=$proj ./bigbrotr config env > config-env.log 2>&1) \
  || { tail -n 20 "$work/install/config-env.log" >&2; fail "config env failed"; }
dc up -d --wait clickhouse postgres > /dev/null 2>&1 || fail "the two engines of the new install do not start"
c=$(ch "SELECT count() FROM system.tables WHERE name = 'schema_migrations'") || fail "cannot read the ClickHouse of the new install"
p=$(pg "SELECT count(*) FROM pg_tables WHERE tablename = 'schema_migrations'") || fail "cannot read the PostgreSQL of the new install"
{ [ "$c" = 0 ] && [ "$p" = 0 ]; } || fail "the new install is not empty before migrate: a schema_migrations table exists"

code=0; dc run --rm migrate > "$work/migrate.log" 2>&1 || code=$?
[ "$code" = 0 ] || { tail -n 20 "$work/migrate.log" >&2; fail "migrate on an empty database exited $code, not 0"; }

# Every migration file of this commit has its ledger row, by number and name, and the ledger holds no other row.
for e in clickhouse postgres; do
  want=$(for f in "$repo/migrations/$e/"[0-9]*_*.sql; do basename "$f" .sql; done | awk '{ n = $0; sub(/^[0-9]+_/, "", n); printf "%d %s\n", $0, n }' | sort -n)
  if [ $e = clickhouse ]; then got=$(ch "SELECT version, name FROM bigbrotr.schema_migrations FORMAT TSV" || true)
  else got=$(pg "SELECT version, name FROM schema_migrations" | tr '|' '\t' || true); fi
  [ -n "$got" ] || fail "cannot read the $e ledger schema_migrations"
  got=$(echo "$got" | awk -F '\t' 'NF { n = $2; sub(/^[0-9]+_/, "", n); printf "%d %s\n", $1, n }' | sort -n)
  echo "$name: $e: $(echo "$want" | grep -c .) migration files, $(echo "$got" | grep -c .) ledger rows"
  [ "$got" = "$want" ] || fail "the $e ledger does not hold exactly the files of migrations/$e/ (files: $(echo "$want" | tr '\n' ','); ledger: $(echo "$got" | tr '\n' ','))"
done

code=0; (cd "$work/install" && COMPOSE_PROJECT_NAME=$proj ./bigbrotr doctor > doctor.log 2>&1) || code=$?
[ "$code" = 0 ] || { tail -n 20 "$work/install/doctor.log" >&2; fail "doctor exited $code, not 0"; }
echo "$name: migrate exit 0 on an empty database, every migration in both ledgers, doctor exit 0"
