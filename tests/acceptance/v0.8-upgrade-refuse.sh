#!/bin/sh
# v0.8 exit, row 2 of docs/EXIT.md#v0.8: U2 of docs/EXIT.md#upgrades. A database of the v0.7 tag is refused. On a stack
# of its own:
# 1. the release v0.7.0 (its compose.yaml and SHA256SUMS, docs/spec/code.md#artefacts) is installed with
#    `init --yes --relays seeds:20 --since none` and started; its `migrate` exits 0; collect runs for 600 s (the start
#    value of the row: the same collect container, with the same raw StartedAt, at the start and at the end) and the
#    record then holds events (the script's own SQL), so the database is not empty;
# 2. every service but the two engines stops, whatever its state, and only the engines run;
# 3. the compose.yaml of the CI artefact `candidate` of the commit under test goes in place, with the `bigbrotr.toml`
#    that `init --yes` of this build writes (in a temporary folder; the row checks no older `bigbrotr.toml`), the secret
#    files it needs (`init --secrets`) and the generated files (`config env`), as the upgrade steps do; the engines
#    move to the images of this build (`docker compose up -d --wait clickhouse postgres`, upgrade step 4);
# 4. nothing written (lib.sh quiesce and snapshot, the definition of the paragraph Upgrades): merges stop and none
#    runs, the snapshot before; `migrate`, the Compose service `migrate` (lib.sh run_migrate, at most 1,800 s):
#    - it never recreates an engine: the container ids of clickhouse and postgres are the same before and after it;
#    - exit 2;
#    - nothing written: when no session of `migrate` is left in pg_stat_activity (and 2 s more for the statistics),
#      merges stopped again, the snapshot after equals the snapshot before;
#    - one line of the message names the rebuild with the words BIGBROTR_DATA and delete (docs/spec/deploy.md#upgrade).
# Every install gets its own Compose project and edge subnet (lib.sh install): no fixed port or subnet.
# The install folder stays in $ACC_WORK/v0.8-upgrade-refuse to read after a failure; its stack is stopped at the end.
# Tools: docker compose, gh, git, jq, sha256sum, timeout.
set -eu
ACC_NAME=v0.8-upgrade-refuse
PREV_TAG=v0.7.0
COLLECT_S=600
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need "docker compose" gh git jq sha256sum timeout
old=$(release_build "$PREV_TAG")
new=$(artefact candidate)
candidate "$old"
trap down_all EXIT

# The services of the stack that are not stopped (any state but exited, created or dead), sorted, on one line.
not_stopped() {
  (cd "$1" && docker compose ps -a --format '{{.Service}} {{.State}}') \
    | awk '$2 != "exited" && $2 != "created" && $2 != "dead" { print $1 }' | sort | tr '\n' ' '
}

# 1. The tag before, with 600 s of collect.
install v0.8-upgrade-refuse --relays seeds:20 --since none
d=$DIR
(cd "$d" && ./bigbrotr config check > /dev/null && ./bigbrotr config env > /dev/null && docker compose up -d > /dev/null 2>&1) \
  || acc_fail "the stack of $PREV_TAG does not start"
code=$(cd "$d" && timeout 1800 docker wait "$(docker compose ps -a -q migrate)") || code=unknown
[ "$code" = 0 ] || acc_fail "migrate of $PREV_TAG exited $code on its empty database"
# collect_state DIR: the container id and raw StartedAt of its running collect, or nothing when collect does not run.
# A restart gives a new StartedAt (with its fraction of a second); RestartCount is no mark (Docker sets it to 0 on
# `docker restart` and on a stop and start).
collect_state() {
  c=$(cd "$1" && docker compose ps -q --status running collect)
  [ -z "$c" ] || docker inspect -f '{{.Id}} {{.State.StartedAt}}' "$c"
}
sleep 10
c0=$(collect_state "$d")
[ -n "$c0" ] || acc_fail "collect of $PREV_TAG does not run"
sleep "$COLLECT_S"
c1=$(collect_state "$d")
[ "$c1" = "$c0" ] || acc_fail "collect of $PREV_TAG did not run for $COLLECT_S s without a restart: '$c0' at start, '$c1' at end"
events=$(ch "$d" "SELECT count() FROM bigbrotr.events") || acc_fail "bigbrotr.events of $PREV_TAG cannot be read"
echo "$ACC_NAME: $PREV_TAG collected for $COLLECT_S s: $events events"
check "$events" ">" 0 "events of the $PREV_TAG install after $COLLECT_S s of collect (no database to refuse)"

# 2. Every role stops, whatever its state; only the engines run.
roles=$(cd "$d" && docker compose ps -a --services | grep -vx -e clickhouse -e postgres | tr '\n' ' ') || roles=""
if [ -n "$roles" ]; then
  # shellcheck disable=SC2086 # the services are words
  (cd "$d" && docker compose stop $roles > "$d/stop.out" 2>&1) || { tail -n 20 "$d/stop.out" >&2; acc_fail "docker compose stop $roles failed"; }
fi
running=$(not_stopped "$d")
[ "$running" = "clickhouse postgres " ] || acc_fail "only the engines must run before migrate; not stopped: $running"

# 3. This build: compose.yaml, the bigbrotr.toml of its init --yes, secrets, generated files, its engines.
candidate "$new"
cp "$CANDIDATE/compose.yaml" "$d/compose.yaml"
tmp="$ACC_WORK/$ACC_NAME.init"
rm -rf "$tmp" && mkdir -p "$tmp"
docker run --rm --user "$(id -u):$(id -g)" -v "$tmp:/work" -w /work "$IMAGE" init --yes > "$d/init-new.out" 2>&1 \
  || { tail -n 20 "$d/init-new.out" >&2; acc_fail "init --yes of this build in $tmp failed"; }
test -s "$tmp/bigbrotr.toml" || acc_fail "init --yes of this build wrote no bigbrotr.toml in $tmp"
cp "$tmp/bigbrotr.toml" "$d/bigbrotr.toml"
rm -rf "$tmp"
docker run --rm --user "$(id -u):$(id -g)" -v "$d:/work" -w /work "$IMAGE" init --secrets > "$d/secrets.out" 2>&1 \
  || { tail -n 20 "$d/secrets.out" >&2; acc_fail "init --secrets of this build failed"; }
bb "$d" config env > "$d/config-env.out" 2>&1 || { tail -n 20 "$d/config-env.out" >&2; acc_fail "config env of this build failed"; }
(cd "$d" && docker compose up -d --wait clickhouse postgres > "$d/engines.out" 2>&1) \
  || { tail -n 20 "$d/engines.out" >&2; acc_fail "the engines of this build do not start"; }
running=$(not_stopped "$d")
[ "$running" = "clickhouse postgres " ] || acc_fail "only the engines must run before migrate; not stopped: $running"

# 4. migrate of this build on that database: the same engines, exit 2, nothing written, the message.
engines() { (cd "$1" && docker compose ps -q clickhouse && docker compose ps -q postgres) | tr '\n' ' '; }
e0=$(engines "$d")
quiesce "$d"
snapshot "$d" > "$d/before.tsv"
code=0; run_migrate "$d" > "$d/migrate.out" || code=$?
e1=$(engines "$d")
[ "$e1" = "$e0" ] || acc_fail "the engine containers changed during migrate: '$e0' before, '$e1' after"
echo "$ACC_NAME: migrate of $VERSION on the $PREV_TAG database exited $code"
[ "$code" = 2 ] || { tail -n 20 "$d/migrate.out" >&2; acc_fail "migrate exited $code, want 2 (124: no end in 1,800 s)"; }
# Only the engines run, so every other client session is one of migrate.
i=0
while :; do
  n=$(pg "$d" "SELECT count(*) FROM pg_stat_activity WHERE backend_type = 'client backend' AND pid <> pg_backend_pid()") \
    || acc_fail "pg_stat_activity cannot be read after migrate"
  [ "$n" != 0 ] || break
  i=$((i + 1)); [ $i -le 60 ] || acc_fail "a session of migrate is still open in PostgreSQL 60 s after its exit"
  sleep 1
done
sleep 2
quiesce "$d"
snapshot "$d" > "$d/after.tsv"
cmp -s "$d/before.tsv" "$d/after.tsv" \
  || { diff "$d/before.tsv" "$d/after.tsv" | head -n 20 >&2; acc_fail "migrate wrote to the database it refused"; }
grep 'BIGBROTR_DATA' "$d/migrate.out" | grep -qw 'delete' \
  || { cat "$d/migrate.out" >&2; acc_fail "no line of the message names the rebuild with the words BIGBROTR_DATA and delete"; }
echo "$ACC_NAME: exit 2, nothing written, the message names the rebuild (BIGBROTR_DATA, delete)"
