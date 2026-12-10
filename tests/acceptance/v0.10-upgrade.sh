#!/bin/sh
# v0.10 exit, row 1 of docs/EXIT.md#v0.10: U1 of docs/EXIT.md#upgrades. `migrate` of this build applies every migration
# of the stage to an empty database: exit 0, then `doctor` exit 0.
# The build under test is a candidate build (docs/spec/cli.md#upgrade): a folder with its compose.yaml (the image pinned
# by digest) and SHA256SUMS. BUILD names that folder; without it the script downloads the artefacts of the green push run
# of ci.yml for the commit of HEAD (docs/spec/code.md#ci). The script makes a new install folder in a temporary folder
# (TMPDIR) with that compose.yaml, its own Compose project and `init --yes`, starts the two engines empty, then:
# - `./bigbrotr migrate` exits 0;
# - the ledger `schema_migrations` of each engine (docs/spec/data.md#migrations), read with the script's own SQL, holds
#   one row for each file of migrations/clickhouse/ and migrations/postgres/ of this commit, and no other row;
# - `./bigbrotr doctor --json` exits 0 and prints bigbrotr.doctor/1.
# The temporary install and its containers are removed at the end. Tools: docker compose, gh, jq, sha256sum.
set -eu
STAGE=v0.10
PREV_TAG=v0.9.0
name=$STAGE-upgrade
fail() { echo "$name: $*" >&2; exit 1; }

{ [ -d migrations/clickhouse ] && [ -d migrations/postgres ]; } \
  || fail "migrations/clickhouse and migrations/postgres do not exist yet (lane store-schema): nothing to apply, so not passed"
repo=$(pwd)
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)
dir=$(mktemp -d "${TMPDIR:-/tmp}/bb-$name.XXXXXX")
COMPOSE_PROJECT_NAME="bbacc-$(echo "$STAGE" | tr -d .)-u1-$$"
export COMPOSE_PROJECT_NAME
cleanup() {
  if [ -f "$dir/install/compose.yaml" ]; then (cd "$dir/install" && docker compose down --volumes --remove-orphans > /dev/null 2>&1) || true; fi
  rm -rf "$dir" 2> /dev/null || echo "$name: remove $dir by hand" >&2
}
trap cleanup EXIT

# The candidate build of this commit.
build=${BUILD:-}
if [ -z "$build" ]; then
  sha=$(git rev-parse HEAD)
  run=$(gh run list --workflow ci.yml --branch dev --event push --status success --commit "$sha" --limit 1 \
    --json databaseId --jq '.[0].databaseId // empty')
  [ -n "$run" ] || fail "no green push run of ci.yml for $sha: the candidate build of this commit does not exist (set BUILD)"
  gh run download "$run" -D "$dir/artefacts" > /dev/null || fail "cannot download the artefacts of run $run"
  build=$(dirname "$(find "$dir/artefacts" -name compose.yaml | head -n 1)")
  [ -f "$build/compose.yaml" ] || fail "run $run has no compose.yaml artefact: the candidate build does not exist yet"
fi
{ [ -f "$build/compose.yaml" ] && [ -f "$build/SHA256SUMS" ]; } || fail "$build does not hold compose.yaml and SHA256SUMS"
(cd "$build" && grep ' compose.yaml$' SHA256SUMS | sha256sum -c --quiet -) || fail "compose.yaml does not match SHA256SUMS"
head -n 1 "$build/compose.yaml" | grep -q "BigBrotr $version " || fail "compose.yaml of $build is not of BigBrotr $version"
image=$(sed -n 's/^ *image: *\(ghcr\.io\/bigbrotr\/bigbrotr[^ ]*\).*/\1/p' "$build/compose.yaml" | head -n 1)
[ -n "$image" ] || fail "compose.yaml names no bigbrotr image"

# A new install folder; the engines start on empty data folders.
mkdir "$dir/install" && cp "$build/compose.yaml" "$dir/install/"
cd "$dir/install"
docker run --rm --user "$(id -u):$(id -g)" -v "$PWD:/work" -w /work "$image" init --yes --relays seeds:20 --since none \
  > init.log 2>&1 || { tail -n 20 init.log >&2; fail "init --yes failed"; }
docker compose up -d --wait clickhouse postgres > /dev/null 2>&1 || fail "the two engines of the new install do not start"
ch() { docker compose exec -T -e CLICKHOUSE_PASSWORD="$(cat secrets/ch_admin)" clickhouse clickhouse-client --user admin --query "$1" < /dev/null; }
pg() { docker compose exec -T postgres psql -U bigbrotr -d bigbrotr -At -v ON_ERROR_STOP=1 -c "$1" < /dev/null; }

code=0; docker compose run --rm --no-deps cli migrate > migrate.log 2>&1 || code=$?
[ "$code" = 0 ] || { tail -n 20 migrate.log >&2; fail "migrate on an empty database exited $code, not 0"; }

# Every migration file of this commit has its ledger row, and the ledger holds no other row.
if git -C "$repo" rev-parse -q --verify "refs/tags/$PREV_TAG" > /dev/null; then
  echo "$name: migrations of the stage (added since $PREV_TAG): $(git -C "$repo" diff --name-only --diff-filter=A "$PREV_TAG" HEAD -- migrations/ | tr '\n' ' ')"
fi
for engine in clickhouse postgres; do
  want=$(cd "$repo" && for f in "migrations/$engine/"[0-9]*.sql; do basename "$f" | sed 's/^0*\([0-9][0-9]*\)_.*/\1/'; done | sort -n)
  if [ $engine = clickhouse ]; then got=$(ch "SELECT toUInt32(version) FROM bigbrotr.schema_migrations ORDER BY 1 FORMAT TSV")
  else got=$(pg "SELECT version::integer FROM schema_migrations ORDER BY 1"); fi
  echo "$name: $engine ledger: $(echo "$got" | grep -c .) rows, migration files: $(echo "$want" | grep -c .)"
  [ "$got" = "$want" ] || fail "the $engine ledger does not hold exactly the migrations of migrations/$engine/ (files: $(echo "$want" | tr '\n' ' '); ledger: $(echo "$got" | tr '\n' ' '))"
done

code=0; docker compose run --rm --no-deps cli doctor --json > doctor.json 2> doctor.err || code=$?
[ "$code" = 0 ] || { jq -c '.findings' doctor.json >&2 2> /dev/null || tail -n 20 doctor.err >&2; fail "doctor exited $code, not 0"; }
jq -e '.format == "bigbrotr.doctor/1"' doctor.json > /dev/null || fail "doctor --json does not print bigbrotr.doctor/1"
echo "$name: migrate exit 0 on an empty database, every migration in both ledgers, doctor exit 0"
