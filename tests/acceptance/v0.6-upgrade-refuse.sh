#!/bin/sh
# v0.6 exit, row 2 of docs/EXIT.md#v0.6: U2 of docs/EXIT.md#upgrades. A database of the v0.5 tag is refused: the tag
# before, 10 minutes of collect (start value), then `migrate` of this build on that database: exit 2, nothing written,
# and the message names the rebuild, the data folder to delete (docs/spec/deploy.md#upgrade, docs/spec/cli.md#upgrade).
# The tag before is its GitHub release v0.5.0 (compose.yaml and SHA256SUMS). The build under test is a candidate build
# (docs/spec/cli.md#upgrade): BUILD names the folder of its compose.yaml and SHA256SUMS; without it the script
# downloads the artefacts of the green push run of ci.yml for the commit of HEAD (docs/spec/code.md#ci).
# Under SCRATCH, each install with its own Compose project and a compose.override.yaml (the operator's file,
# docs/spec/deploy.md#compose-override) that removes every host port and, when the stack has the edge network, moves
# its subnet to $EDGE_SUBNET, so that the installs meet nothing of this host (staging included):
# 1. install A of the tag before: `init --yes --relays seeds:20 --since none`, `docker compose up -d`, collect for
#    600 s; the record must then hold sightings written since the start (the script's own SQL), so the database is not
#    empty; then `docker compose down` (the data folder stays).
# 2. install B of this build: `init --yes` in a new folder, then, as an operator moves an installation, B takes the data
#    folder of A (BIGBROTR_DATA in the operator's lines of .env, docs/spec/deploy.md#data-folder) and the engine
#    secrets of A (secrets/), and `config env` runs. A new bigbrotr.toml of this build, so no key of the older stage
#    decides the result (docs/EXIT.md#upgrades: no row before v1.0 checks an older bigbrotr.toml).
# 3. the two engines of B start on that folder; the script takes a snapshot with its own SQL: in ClickHouse every table
#    with its engine and DDL time, the highest block number of each partition of each table (an insert, a delete or a
#    truncate changes it, a background merge does not) and the mutations of each table; in PostgreSQL every relation,
#    the insert, update and delete counters of each table (a row written then deleted still counts) and the value of
#    each sequence. Then `migrate` (the Compose service, as `docker compose up` runs it):
#    - exit code 2;
#    - the snapshot taken again equals the first one: nothing written;
#    - its message (stdout and stderr) names the data folder to delete: the path of BIGBROTR_DATA, or the name
#      BIGBROTR_DATA.
# The installs and their containers are removed at the end (KEEP=1 keeps them). Tools: docker compose 2.24 or newer,
# gh, sha256sum.
set -eu
STAGE=0.6
PREV_TAG=v0.5.0
COLLECT_S=600
EDGE_SUBNET=${EDGE_SUBNET:-172.31.253.0/28}
name=v$STAGE-upgrade-refuse
fail() { echo "$name: $*" >&2; exit 1; }

for e in clickhouse postgres; do
  ls migrations/$e/[0-9]*_*.sql > /dev/null 2>&1 \
    || fail "migrations/$e/ holds no migration yet (lane store-schema): nothing to refuse, so not passed"
done
gh release view "$PREV_TAG" --json tagName > /dev/null 2>&1 \
  || fail "no GitHub release $PREV_TAG: the tag before does not exist yet, so not passed"
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)
scratch=${SCRATCH:-/work/scratch}
work=$(mktemp -d "$scratch/acc-v06-u2.XXXXXX")
base=$(basename "$work" | tr 'A-Z.' 'a-z-')
# dc, bb, ch, pg INSTALL ...: Compose, the CLI wrapper and the engines of install a or b, each its own project.
dc() (cd "$work/$1" && COMPOSE_PROJECT_NAME=$base-$1 && export COMPOSE_PROJECT_NAME && shift && exec docker compose "$@")
bb() (cd "$work/$1" && COMPOSE_PROJECT_NAME=$base-$1 && export COMPOSE_PROJECT_NAME && shift && exec ./bigbrotr "$@")
ch() (cd "$work/$1" && CLICKHOUSE_PASSWORD=$(cat secrets/ch_admin) COMPOSE_PROJECT_NAME=$base-$1 \
  exec docker compose exec -T -e CLICKHOUSE_PASSWORD clickhouse clickhouse-client --user admin --query "$2" < /dev/null)
pg() (cd "$work/$1" && COMPOSE_PROJECT_NAME=$base-$1 \
  exec docker compose exec -T postgres psql -U bigbrotr -d bigbrotr -At -F ' ' -v ON_ERROR_STOP=1 -c "$2" < /dev/null)
cleanup() {
  [ "${KEEP:-}" = 1 ] && { echo "$name: kept $work (Compose projects $base-a, $base-b)" >&2; return; }
  for i in a b; do if [ -f "$work/$i/compose.yaml" ]; then dc $i down --volumes --remove-orphans > /dev/null 2>&1 || true; fi; done
  rm -rf "$work" 2> /dev/null || echo "$name: remove $work by hand" >&2
}
trap cleanup EXIT
# install DIR COMPOSE INIT-FLAGS...: compose.yaml, `init` with the image it names, no host port, `config env`.
install() {
  mkdir "$work/$1" && cp "$2" "$work/$1/compose.yaml"
  img=$(sed -n 's/^ *image: *\(ghcr\.io\/bigbrotr\/bigbrotr[^ ]*\).*/\1/p' "$work/$1/compose.yaml" | head -n 1)
  [ -n "$img" ] || fail "$2 names no bigbrotr image"
  d=$1; shift 2
  (cd "$work/$d" && docker run --rm --user "$(id -u):$(id -g)" -v "$PWD:/work" -w /work "$img" init --yes "$@" > init.log 2>&1) \
    || { tail -n 20 "$work/$d/init.log" >&2; fail "init --yes of $img failed"; }
  {
    echo "services:"
    for s in clickhouse serve proxy; do
      if ! grep -q "^  $s:" "$work/$d/compose.yaml"; then continue; fi
      if [ $s = serve ]; then echo "  serve: {ports: !reset [], environment: {BIGBROTR_EDGE_SUBNET: \"$EDGE_SUBNET\"}}"
      else echo "  $s: {ports: !reset []}"; fi
    done
    if grep -q '^  edge:' "$work/$d/compose.yaml"; then
      echo "networks:"; echo "  edge: {ipam: {config: !override [{subnet: \"$EDGE_SUBNET\"}]}}"
    fi
  } > "$work/$d/compose.override.yaml"
}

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

# 1. Install A, the tag before, with 600 s of collect.
mkdir "$work/old"
gh release download "$PREV_TAG" -p compose.yaml -p SHA256SUMS -D "$work/old" > /dev/null 2>&1 \
  || fail "the release $PREV_TAG has no compose.yaml and SHA256SUMS"
(cd "$work/old" && grep ' compose.yaml$' SHA256SUMS | sha256sum -c --status -) || fail "compose.yaml of $PREV_TAG does not match its SHA256SUMS"
install a "$work/old/compose.yaml" --relays seeds:20 --since none
bb a config env > "$work/a/config-env.log" 2>&1 || { tail -n 20 "$work/a/config-env.log" >&2; fail "config env of $PREV_TAG failed"; }
dc a up -d > "$work/a/up.log" 2>&1 || { tail -n 20 "$work/a/up.log" >&2; fail "the stack of $PREV_TAG does not start"; }
start=$(($(date +%s) * 1000))
sleep "$COLLECT_S"
n=$(ch a "SELECT count() FROM bigbrotr.sightings WHERE first_seen >= fromUnixTimestamp64Milli(toInt64($start))") \
  || fail "cannot read bigbrotr.sightings of install A"
echo "$name: $PREV_TAG collected for $COLLECT_S s: $n sightings since the start"
[ "$n" -gt 0 ] || fail "the $PREV_TAG install wrote no sighting in $COLLECT_S s of collect: no database to refuse"
data=$(sed -n 's/^BIGBROTR_DATA=//p' "$work/a/.env" | tail -n 1)
data=$(cd "$work/a" && cd "$data" && pwd) || fail "the data folder of install A is not found"
dc a down > /dev/null 2>&1 || fail "docker compose down of install A failed"

# 2. Install B, this build, on the data folder and the engine secrets of A.
install b "$build/compose.yaml"
sed "s|^BIGBROTR_DATA=.*|BIGBROTR_DATA=$data|" "$work/b/.env" > "$work/b/.env.new" && mv "$work/b/.env.new" "$work/b/.env"
cp -p "$work/a/secrets/"* "$work/b/secrets/"
bb b config env > "$work/b/config-env.log" 2>&1 || { tail -n 20 "$work/b/config-env.log" >&2; fail "config env of this build failed"; }
dc b up -d --wait clickhouse postgres > /dev/null 2>&1 || fail "the engines of this build do not start on the data folder of $PREV_TAG"

# 3. The snapshot, migrate of this build, the snapshot again.
snapshot() {
  ch b "SELECT database, name, engine, toString(metadata_modification_time) FROM system.tables
        WHERE database NOT IN ('system', 'INFORMATION_SCHEMA', 'information_schema') ORDER BY database, name FORMAT TSV"
  ch b "SELECT database, table, partition_id, max(max_block_number) FROM system.parts
        WHERE active AND database NOT IN ('system', 'INFORMATION_SCHEMA', 'information_schema')
        GROUP BY database, table, partition_id ORDER BY database, table, partition_id FORMAT TSV"
  ch b "SELECT database, table, count() FROM system.mutations
        WHERE database NOT IN ('system', 'INFORMATION_SCHEMA', 'information_schema') GROUP BY database, table ORDER BY database, table FORMAT TSV"
  pg b "SELECT n.nspname, c.relname, c.relkind FROM pg_class AS c JOIN pg_namespace AS n ON n.oid = c.relnamespace
        WHERE n.nspname NOT IN ('pg_catalog', 'information_schema') AND n.nspname NOT LIKE 'pg_toast%' ORDER BY 1, 2"
  pg b "SELECT schemaname, relname, n_tup_ins, n_tup_upd, n_tup_del FROM pg_stat_user_tables ORDER BY 1, 2"
  pg b "SELECT schemaname, sequencename, coalesce(last_value, 0) FROM pg_sequences ORDER BY 1, 2"
}
snapshot > "$work/before.tsv" || fail "the snapshot of the $PREV_TAG database failed"
code=0; dc b run --rm migrate > "$work/migrate.log" 2>&1 || code=$?
echo "$name: migrate of $version on the $PREV_TAG database exited $code"
sleep 2  # PostgreSQL publishes the counters of a session when it ends
snapshot > "$work/after.tsv" || fail "the snapshot after migrate failed"
[ "$code" = 2 ] || { tail -n 20 "$work/migrate.log" >&2; fail "migrate exited $code, not 2"; }
cmp -s "$work/before.tsv" "$work/after.tsv" || { diff "$work/before.tsv" "$work/after.tsv" | head -n 20 >&2; fail "migrate wrote to the database it refused"; }
grep -q -F -e "$data" -e BIGBROTR_DATA "$work/migrate.log" \
  || { tail -n 20 "$work/migrate.log" >&2; fail "the message of migrate does not name the data folder to delete ($data)"; }
echo "$name: exit 2, nothing written, the message names the data folder"
