#!/bin/sh
# v0.5 exit, row 2 of docs/EXIT.md#v0.5: U2 (docs/EXIT.md#upgrades): a database of the v0.4 tag is refused.
# The release v0.4.0 (release_build: its compose.yaml and SHA256SUMS) installed in a new folder, 10 minutes of collect
# (start value). Then every service other than the two engines stops (any state), the compose.yaml of the CI artefact
# `candidate` of the commit under test (docs/spec/code.md#artefacts) and the bigbrotr.toml that `init --yes` of this
# build writes (in a temp folder) are copied in, `config env`, the two engines run the new definition
# (`docker compose up -d --wait clickhouse postgres`: the new compose.yaml pins the engine images and .env their
# memory; after it again only the two engines run), and `migrate` of this build runs as the Compose service (lib.sh run_migrate, --no-deps) on that database.
# The container id of each engine is recorded before the first quiesce and must be the same after migrate (an engine
# recreated would start the merges again). Pass:
# - collect wrote sightings in the 10 minutes (else there is nothing to refuse);
# - `migrate` exits 2;
# - nothing written: lib.sh snapshot before and after is equal (docs/EXIT.md#upgrades: every ClickHouse table and view
#   with engine, metadata_modification_time, rows, newest modification_time of its active parts and number of
#   mutations; every PostgreSQL relation with kind and columns, every table with exact rows and
#   n_tup_ins + n_tup_upd + n_tup_del). Both snapshots are taken after lib.sh quiesce (merges stopped, none running);
#   the second one when no session of migrate is left in pg_stat_activity, and 2 s later, so its statistics are in;
# - one line of the message of migrate names the rebuild with both words BIGBROTR_DATA and delete
#   (docs/spec/deploy.md#upgrade).
# Install ports and subnets: lib.sh install gives the stack its own (no fixed values).
# Tools: docker compose, docker, gh, git, sha256sum, timeout.
set -eu
ACC_NAME=v0.5-upgrade-refuse
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need "docker compose" docker gh git sha256sum timeout
candidate ""; new=$CANDIDATE
old=$(release_build v0.4.0)
candidate "$old"
trap down_all EXIT

install u2; a=$DIR
up "$a"
sleep 600
n=$(ch "$a" "SELECT count() FROM bigbrotr.sightings")
[ "$n" -gt 0 ] || acc_fail "10 minutes of collect on the v0.4.0 build wrote no sighting"
others=$(cd "$a" && docker compose config --services | grep -vx -e clickhouse -e postgres | paste -sd ' ' -)
# shellcheck disable=SC2086 # the service names are words
(cd "$a" && docker compose stop $others > /dev/null 2>&1) || acc_fail "docker compose stop $others failed"
running=$(cd "$a" && docker compose ps --status running --services | sort | paste -sd ' ' -)
[ "$running" = "clickhouse postgres" ] || acc_fail "after the stop the running services are '$running', want only clickhouse postgres"

candidate "$new"
cp "$CANDIDATE/compose.yaml" "$a/compose.yaml"
t="$ACC_WORK/u2-init"; rm -rf "$t"; mkdir -p "$t"
docker run --rm --user "$(id -u):$(id -g)" -v "$t:/work" -w /work "$IMAGE" init --yes > "$t/init.out" 2>&1 \
  || { tail -n 20 "$t/init.out" >&2; acc_fail "init --yes of this build in $t failed"; }
cp "$t/bigbrotr.toml" "$a/bigbrotr.toml" || acc_fail "init --yes of this build wrote no bigbrotr.toml"
rm -rf "$t"
bb "$a" config env > /dev/null || acc_fail "config env of this build on its own bigbrotr.toml failed"
(cd "$a" && docker compose up -d --wait clickhouse postgres > /dev/null 2>&1) \
  || acc_fail "the engines of the new compose.yaml did not start (docker compose up -d --wait clickhouse postgres)"
# A depends_on of the new definition may start a role with the engines: again only the two engines run.
running=$(cd "$a" && docker compose ps --status running --services | sort | paste -sd ' ' -)
[ "$running" = "clickhouse postgres" ] || acc_fail "after docker compose up -d --wait clickhouse postgres of the new compose.yaml the running services are '$running', want only clickhouse postgres"
engines() { for e in clickhouse postgres; do echo "$e $(cd "$a" && docker compose ps -q "$e" | head -n 1)"; done; }
ids0=$(engines)
! printf '%s\n' "$ids0" | grep -q ' $' || acc_fail "an engine does not run after docker compose up -d --wait clickhouse postgres"
quiesce "$a"
snapshot "$a" > "$a/before.txt"
rc=0; run_migrate "$a" > "$a/migrate.out" || rc=$?
[ "$rc" -eq 2 ] || { tail -n 20 "$a/migrate.out" >&2; acc_fail "migrate of this build on a v0.4.0 database exited $rc (want 2; 124: timeout)"; }
ids1=$(engines)
[ "$ids1" = "$ids0" ] || acc_fail "an engine container changed during migrate (before: $(echo "$ids0" | tr '\n' ' '); after: $(echo "$ids1" | tr '\n' ' '))"
i=0
while [ "$(pg "$a" "SELECT count(*) FROM pg_stat_activity WHERE backend_type = 'client backend' AND pid != pg_backend_pid()")" != 0 ]; do
  i=$((i + 1)); [ $i -le 60 ] || acc_fail "a session of migrate is still in pg_stat_activity 60 s after it exited"
  sleep 1
done
sleep 2
quiesce "$a"
snapshot "$a" > "$a/after.txt"
diff "$a/before.txt" "$a/after.txt" > "$a/diff.txt" || { head -n 10 "$a/diff.txt" >&2; acc_fail "migrate wrote to the database (snapshots differ)"; }
grep -F BIGBROTR_DATA "$a/migrate.out" | grep -qw delete \
  || acc_fail "no line of the message of migrate names both BIGBROTR_DATA and delete"
echo "$ACC_NAME: migrate exit 2, nothing written ($(wc -l < "$a/before.txt") objects), the message names BIGBROTR_DATA to delete"
