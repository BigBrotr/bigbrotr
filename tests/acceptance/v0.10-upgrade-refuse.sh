#!/bin/sh
# v0.10 exit, row 2 of docs/EXIT.md#v0.10: U2 of docs/EXIT.md#upgrades. A database of the v0.9 tag is refused: the tag
# before, 10 minutes of collect (start value), then `migrate` of this build on that database: exit 2, nothing written,
# and the message names the rebuild (the data folder to delete; docs/spec/deploy.md#upgrade).
# The tag before is its release: compose.yaml and SHA256SUMS of the GitHub release v0.9.0. The build under test is a
# candidate build (docs/spec/cli.md#upgrade): BUILD names the folder of its compose.yaml and SHA256SUMS; without it the
# script downloads the artefacts of the green push run of ci.yml for the commit of HEAD (docs/spec/code.md#ci).
# In a temporary folder (TMPDIR), with its own Compose project, the script:
# 1. installs the tag before with `init --yes --relays seeds:20 --since none`, runs `docker compose up -d`, waits for its
#    `migrate` to exit 0 and lets collect run for 600 s; the record must then hold events (its own SQL), so the database is not empty;
# 2. stops every service but the two engines and takes a snapshot with its own SQL: in ClickHouse each table and view
#    of the databases bigbrotr and bb with its engine, row count and DDL hash; in PostgreSQL each table of the schema
#    public with its exact row count, and every column with its type (the ledgers schema_migrations included);
# 3. puts the compose.yaml of this build in place, writes the secret files it needs that are missing
#    (`init --secrets`) and the generated files (`config env`), as the upgrade steps do, then runs
#    `./bigbrotr migrate --json`:
#    - exit code 2;
#    - the snapshot taken again equals the first one, and migration_announce holds no row: nothing written;
#    - the message (the text on stderr or the bigbrotr.problem/1 document on stdout) names the data folder: the
#      BIGBROTR_DATA of .env, as written or as an absolute path.
# The temporary installs and their containers are removed at the end. Tools: docker compose, gh, jq, sha256sum.
set -eu
STAGE=v0.10
PREV_TAG=v0.9.0
COLLECT_S=600
name=$STAGE-upgrade-refuse
fail() { echo "$name: $*" >&2; exit 1; }

{ [ -d migrations/clickhouse ] && [ -d migrations/postgres ]; } \
  || fail "migrations/clickhouse and migrations/postgres do not exist yet (lane store-schema): nothing to refuse, so not passed"
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)
gh release view "$PREV_TAG" --json tagName > /dev/null 2>&1 \
  || fail "no GitHub release $PREV_TAG: the tag before does not exist yet, so not passed"
dir=$(mktemp -d "${TMPDIR:-/tmp}/bb-$name.XXXXXX")
COMPOSE_PROJECT_NAME="bbacc-$(echo "$STAGE" | tr -d .)-u2-$$"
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

# 1. The tag before, installed, with 600 s of collect.
mkdir "$dir/old" "$dir/install"
gh release download "$PREV_TAG" -p compose.yaml -p SHA256SUMS -D "$dir/old" || fail "cannot download the release files of $PREV_TAG"
(cd "$dir/old" && grep ' compose.yaml$' SHA256SUMS | sha256sum -c --quiet -) || fail "compose.yaml of $PREV_TAG does not match its SHA256SUMS"
old_image=$(sed -n 's/^ *image: *\(ghcr\.io\/bigbrotr\/bigbrotr[^ ]*\).*/\1/p' "$dir/old/compose.yaml" | head -n 1)
cp "$dir/old/compose.yaml" "$dir/install/"
cd "$dir/install"
docker run --rm --user "$(id -u):$(id -g)" -v "$PWD:/work" -w /work "$old_image" init --yes --relays seeds:20 --since none \
  > init.log 2>&1 || { tail -n 20 init.log >&2; fail "init --yes of $PREV_TAG failed"; }
docker compose up -d > /dev/null 2>&1 || fail "the stack of $PREV_TAG does not start"
code=$(docker wait "$(docker compose ps -a -q migrate)") || code=unknown
[ "$code" = 0 ] || fail "migrate of $PREV_TAG exited $code on its empty database"
sleep 10; docker compose ps --status running --services | grep -qx collect || fail "collect of $PREV_TAG does not run"
ch() { docker compose exec -T -e CLICKHOUSE_PASSWORD="$(cat secrets/ch_admin)" clickhouse clickhouse-client --user admin --query "$1" < /dev/null; }
pg() { docker compose exec -T postgres psql -U bigbrotr -d bigbrotr -At -v ON_ERROR_STOP=1 -c "$1" < /dev/null; }
sleep "$COLLECT_S"
events=$(ch "SELECT count() FROM bigbrotr.events")
echo "$name: $PREV_TAG collected for $COLLECT_S s: $events events"
[ "$events" -gt 0 ] || fail "the $PREV_TAG install holds no event after $COLLECT_S s of collect: no database to refuse"

# 2. Only the engines run; the snapshot.
docker compose ps --services --status running | grep -vx -e clickhouse -e postgres | xargs -r docker compose stop > /dev/null 2>&1
snapshot() {
  ch "SELECT database, name, engine, total_rows, cityHash64(create_table_query) FROM system.tables
      WHERE database IN ('bigbrotr', 'bb') ORDER BY database, name FORMAT TSV"
  pg "SELECT table_name, (xpath('/row/c/text()', query_to_xml(format('SELECT count(*) AS c FROM public.%I', table_name), false, true, '')))[1]::text
      FROM information_schema.tables WHERE table_schema = 'public' AND table_type = 'BASE TABLE' ORDER BY table_name"
  pg "SELECT table_name, column_name, data_type FROM information_schema.columns WHERE table_schema = 'public'
      ORDER BY table_name, ordinal_position"
}
snapshot > before.tsv || fail "the snapshot of the $PREV_TAG database failed"

# 3. This build's migrate on that database.
cp "$build/compose.yaml" compose.yaml
data=$(sed -n 's/^BIGBROTR_DATA=//p' .env | tail -n 1)
docker run --rm --user "$(id -u):$(id -g)" -v "$PWD:/work" -w /work "$image" init --secrets > secrets.log 2>&1 \
  || { tail -n 20 secrets.log >&2; fail "init --secrets of this build failed"; }
docker compose run --rm --no-deps cli config env > config-env.log 2>&1 \
  || { tail -n 20 config-env.log >&2; fail "config env of this build failed"; }
code=0; docker compose run --rm --no-deps cli migrate --json > migrate.json 2> migrate.err || code=$?
echo "$name: migrate of $version on the $PREV_TAG database exited $code"
[ "$code" = 2 ] || { tail -n 20 migrate.err >&2; fail "migrate exited $code, not 2"; }
snapshot > after.tsv || fail "the snapshot after migrate failed"
cmp -s before.tsv after.tsv || { diff before.tsv after.tsv | head -n 20 >&2; fail "migrate wrote to the database it refused"; }
[ "$(pg "SELECT count(*) FROM migration_announce")" = 0 ] || fail "migrate left a row in migration_announce"
abs=$(cd "$data" 2> /dev/null && pwd || echo "$data")
{ [ -n "$data" ] && cat migrate.err migrate.json | grep -q -F -e "$data" -e "$abs"; } \
  || { cat migrate.err >&2; fail "the message does not name the data folder to delete ($data)"; }
echo "$name: exit 2, nothing written, the message names the data folder $data"
