#!/bin/sh
# v0.6 exit, row 2 of docs/EXIT.md#v0.6: U2 of docs/EXIT.md#upgrades. The release of the tag before (v0.5.0), 10 min of
# collect (start value), then, with the roles stopped and the bigbrotr.toml that `init --yes` of this build writes,
# `migrate` of this build on that database: exit 2, nothing written, and one line of its message names the rebuild with
# the words BIGBROTR_DATA and delete (docs/spec/deploy.md#upgrade).
# Install A: `release_build v0.5.0`, `init --yes --relays seeds:20 --since none`, `up` of lib.sh (every service, with
# --wait), then 600 s of collect counted from there, at least one sighting written in them (the script's own SQL), then
# `docker compose down`.
# Install B: the CI artefact `candidate`, `init --yes` (so its bigbrotr.toml is the one of this build), with the data
# folder (BIGBROTR_DATA) and the engine secrets of A, as an operator moves an installation; only its two engines start.
# Before `migrate`: nothing of A runs and only clickhouse and postgres of B run (every other service in any state).
# `migrate` is the Compose service of B (run_migrate of lib.sh, at most 1,800 s).
# Nothing written (docs/EXIT.md#upgrades): `quiesce` of lib.sh (background merges stopped, none running), `snapshot`
# before; after `migrate`, wait until no other PostgreSQL client session is left (the roles are stopped, so it is the
# session of migrate) and 2 s for its counters, `quiesce` again, `snapshot` after; the two are equal.
# migrate runs with --no-deps (lib.sh run_migrate) in B's Compose project, so it uses B's two engines and never
# recreates them: their container ids and start times are the same before and after migrate, else SYSTEM STOP MERGES
# may be lost and the script fails.
# Each install is its own Compose project with no host port and its own edge subnet (lib.sh `install`).
# Tools: docker, docker compose, gh, git, sha256sum.
set -eu
ACC_NAME=v0.6-upgrade-refuse
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need docker "docker compose" gh git sha256sum
PREV_TAG=v0.5.0
COLLECT_S=600

new=$(artefact candidate)
old=$(release_build "$PREV_TAG")
candidate "$old"
trap down_all EXIT
install v06-u2-old --relays seeds:20 --since none; prev_dir=$DIR
up "$prev_dir"
start=$(($(date +%s) * 1000))
sleep "$COLLECT_S"
sightings=$(ch "$prev_dir" "SELECT count() FROM bigbrotr.sightings WHERE first_seen >= fromUnixTimestamp64Milli(toInt64($start))") \
  || acc_fail "cannot read bigbrotr.sightings of the $PREV_TAG install"
[ "$sightings" -gt 0 ] || acc_fail "the $PREV_TAG install wrote no sighting in $COLLECT_S s of collect: no database to refuse"
data=$(sed -n 's/^BIGBROTR_DATA=//p' "$prev_dir/.env" | tail -n 1)
data=$(cd "$prev_dir" && cd "$data" && pwd) || acc_fail "the data folder of the $PREV_TAG install is not found"
(cd "$prev_dir" && docker compose down > /dev/null 2>&1) || acc_fail "docker compose down of the $PREV_TAG install failed"

candidate "$new"
install v06-u2-new; new_dir=$DIR
sed -i "s|^BIGBROTR_DATA=.*|BIGBROTR_DATA=$data|" "$new_dir/.env"
cp -pR "$prev_dir/secrets/." "$new_dir/secrets/" || acc_fail "cannot copy the secrets of the $PREV_TAG install into the new install"
up "$new_dir" clickhouse postgres
ra=$(cd "$prev_dir" && docker compose ps -q --status running)
[ -z "$ra" ] || acc_fail "a container of the $PREV_TAG install still runs"
rb=$(cd "$new_dir" && docker compose ps --services --status running | sort | tr '\n' ' ')
[ "$rb" = "clickhouse postgres " ] || acc_fail "services running before migrate: '$rb', want only clickhouse and postgres"
engines() { (cd "$new_dir" && docker compose ps -q clickhouse postgres | xargs -r docker inspect -f '{{.Id}} {{.State.StartedAt}}' | sort); }
e0=$(engines)
[ "$(printf '%s\n' "$e0" | grep -c .)" = 2 ] || acc_fail "the two engines of the new install are not found in its Compose project"
quiesce "$new_dir"
snapshot "$new_dir" > "$new_dir/before.tsv"
code=0; run_migrate "$new_dir" > "$new_dir/migrate.log" || code=$?
tries=0
while [ "$(pg "$new_dir" "SELECT count(*) FROM pg_stat_activity WHERE backend_type = 'client backend' AND pid <> pg_backend_pid()")" != 0 ]; do
  tries=$((tries + 1)); [ $tries -le 60 ] || acc_fail "a PostgreSQL session of migrate is still open 60 s after it ended"
  sleep 1
done
sleep 2  # PostgreSQL publishes the counters of a session when it ends
[ "$(engines)" = "$e0" ] || acc_fail "an engine of the new install was recreated or restarted during migrate"
quiesce "$new_dir"
snapshot "$new_dir" > "$new_dir/after.tsv"
[ "$code" = 2 ] || { tail -n 20 "$new_dir/migrate.log" >&2; acc_fail "migrate of this build on the $PREV_TAG database exited $code, want 2"; }
cmp -s "$new_dir/before.tsv" "$new_dir/after.tsv" || { diff "$new_dir/before.tsv" "$new_dir/after.tsv" | head -n 10 >&2; acc_fail "migrate wrote to the database it refused"; }
grep -F BIGBROTR_DATA "$new_dir/migrate.log" | grep -q -w delete \
  || { tail -n 20 "$new_dir/migrate.log" >&2; acc_fail "no line of the message of migrate names the rebuild with both words BIGBROTR_DATA and delete"; }
echo "$ACC_NAME: exit 2, nothing written, one line of the message names BIGBROTR_DATA and delete"
