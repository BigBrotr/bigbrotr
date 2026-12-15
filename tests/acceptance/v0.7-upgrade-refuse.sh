#!/bin/sh
# v0.7 exit, row 2 of docs/EXIT.md#v0.7: U2 of docs/EXIT.md#upgrades. The release of the tag before (v0.6.0), 10 min of
# collect (start value), then, with the roles stopped and the bigbrotr.toml that `init --yes` of this build writes,
# `migrate` of this build on that database: exit 2, nothing written, and one line of its message names the rebuild with
# the words BIGBROTR_DATA and delete (docs/spec/deploy.md#upgrade).
# Install A: `release_build v0.6.0`, `init --yes --relays seeds:20 --since none`, `up` of lib.sh (every service, with
# --wait), then 600 s of collect counted from there: the same collect container runs at the end with the same
# raw StartedAt as at the start, and at least one sighting is written in them (the script's own SQL); then
# `docker compose down`.
# Install B: the CI artefact `candidate`, `init --yes` (so its bigbrotr.toml is the one of this build), with the data
# folder (BIGBROTR_DATA) and the engine secrets of A, as an operator moves an installation; only its two engines start.
# Before `migrate`: nothing of A runs and only clickhouse and postgres of B run (every other service in any state).
# `migrate` is the Compose service of B (run_migrate of lib.sh, at most 1,800 s); it never recreates an engine: the
# container ids of clickhouse and postgres are the same before and after it.
# Nothing written (docs/EXIT.md#upgrades): `quiesce` of lib.sh (background merges stopped, none running), `snapshot`
# before; after `migrate`, wait until no other PostgreSQL client session is left (the roles are stopped, so it is the
# session of migrate) and 2 s for its counters, then `quiesce` again, which also waits until no other ClickHouse query
# runs (a query of migrate over HTTP can run on after its client ends), then `snapshot` after; the two are equal.
# Each install is its own Compose project with no host port and its own edge subnet (lib.sh `install`).
# Tools: docker, docker compose, gh, git, sha256sum.
set -eu
ACC_NAME=v0.7-upgrade-refuse
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need docker "docker compose" gh git sha256sum
PREV_TAG=v0.6.0
COLLECT_S=600

new=$(artefact candidate)
old=$(release_build "$PREV_TAG")
candidate "$old"
trap down_all EXIT
install v07-u2-old --relays seeds:20 --since none; a=$DIR
up "$a"
start=$(($(date +%s) * 1000))
# collect_state DIR: the container id and raw StartedAt of its running collect, or nothing when collect does not run.
# A restart gives a new StartedAt (with its fraction of a second); RestartCount is no mark (Docker sets it to 0 on
# `docker restart` and on a stop and start).
collect_state() {
  c=$(cd "$1" && docker compose ps -q --status running collect)
  [ -z "$c" ] || docker inspect -f '{{.Id}} {{.State.StartedAt}}' "$c"
}
c0=$(collect_state "$a")
[ -n "$c0" ] || acc_fail "collect of the $PREV_TAG install does not run after up"
sleep "$COLLECT_S"
c1=$(collect_state "$a")
[ "$c1" = "$c0" ] || acc_fail "collect of the $PREV_TAG install did not run for $COLLECT_S s without a restart: '$c0' at start, '$c1' at end"
n=$(ch "$a" "SELECT count() FROM bigbrotr.sightings WHERE first_seen >= fromUnixTimestamp64Milli(toInt64($start))") \
  || acc_fail "cannot read bigbrotr.sightings of the $PREV_TAG install"
[ "$n" -gt 0 ] || acc_fail "the $PREV_TAG install wrote no sighting in $COLLECT_S s of collect: no database to refuse"
data=$(sed -n 's/^BIGBROTR_DATA=//p' "$a/.env" | tail -n 1)
data=$(cd "$a" && cd "$data" && pwd) || acc_fail "the data folder of the $PREV_TAG install is not found"
(cd "$a" && docker compose down > /dev/null 2>&1) || acc_fail "docker compose down of the $PREV_TAG install failed"

candidate "$new"
install v07-u2-new; b=$DIR
sed -i "s|^BIGBROTR_DATA=.*|BIGBROTR_DATA=$data|" "$b/.env"
cp -p "$a/secrets/"* "$b/secrets/"
up "$b" clickhouse postgres
ra=$(cd "$a" && docker compose ps -q --status running)
[ -z "$ra" ] || acc_fail "a container of the $PREV_TAG install still runs"
rb=$(cd "$b" && docker compose ps --services --status running | sort | tr '\n' ' ')
[ "$rb" = "clickhouse postgres " ] || acc_fail "services running before migrate: '$rb', want only clickhouse and postgres"
engines() { (cd "$1" && docker compose ps -q clickhouse && docker compose ps -q postgres) | tr '\n' ' '; }
e0=$(engines "$b")
quiesce "$b"
snapshot "$b" > "$b/before.tsv"
code=0; run_migrate "$b" > "$b/migrate.log" || code=$?
e1=$(engines "$b")
[ "$e1" = "$e0" ] || acc_fail "the engine containers changed during migrate: '$e0' before, '$e1' after"
i=0
while :; do
  n=$(pg "$b" "SELECT count(*) FROM pg_stat_activity WHERE backend_type = 'client backend' AND pid <> pg_backend_pid()") \
    || acc_fail "pg_stat_activity cannot be read after migrate"
  [ "$n" != 0 ] || break
  i=$((i + 1)); [ $i -le 60 ] || acc_fail "a PostgreSQL session of migrate is still open 60 s after it ended"
  sleep 1
done
sleep 2  # PostgreSQL publishes the counters of a session when it ends
quiesce "$b"
snapshot "$b" > "$b/after.tsv"
[ "$code" = 2 ] || { tail -n 20 "$b/migrate.log" >&2; acc_fail "migrate of this build on the $PREV_TAG database exited $code, want 2"; }
cmp -s "$b/before.tsv" "$b/after.tsv" || { diff "$b/before.tsv" "$b/after.tsv" | head -n 10 >&2; acc_fail "migrate wrote to the database it refused"; }
grep -F BIGBROTR_DATA "$b/migrate.log" | grep -q -w delete \
  || { tail -n 20 "$b/migrate.log" >&2; acc_fail "no line of the message of migrate names the rebuild with both words BIGBROTR_DATA and delete"; }
echo "$ACC_NAME: exit 2, nothing written, one line of the message names BIGBROTR_DATA and delete"
