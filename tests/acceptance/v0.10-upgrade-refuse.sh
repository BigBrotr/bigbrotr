#!/bin/sh
# v0.10 exit, row 2 of docs/EXIT.md#v0.10: U2 of docs/EXIT.md#upgrades. A database of the v0.9 tag is refused. On a stack
# of its own:
# 1. the release v0.9.0 (its compose.yaml and SHA256SUMS, docs/spec/code.md#artefacts) is installed with
#    `init --yes --relays seeds:20 --since none` and started; its `migrate` exits 0; collect runs for 600 s (the start
#    value of the row) and the record then holds events (the script's own SQL), so the database is not empty;
# 2. every service but the two engines stops; ClickHouse merges stop (SYSTEM STOP MERGES, a setting of the engine, not
#    data), so a background merge cannot change a part between the two snapshots; the snapshot of "nothing written"
#    (lib.sh snapshot): every ClickHouse table with its row count and newest modification_time of its active parts,
#    every PostgreSQL table with its exact row count and n_tup_ins + n_tup_upd + n_tup_del;
# 3. the compose.yaml of the CI artefact `candidate` of the commit under test goes in place, with the secret files it
#    needs (`init --secrets`) and the generated files (`config env`), as the upgrade steps do; then `migrate`:
#    - exit 2;
#    - nothing written: the snapshot taken again equals the first one;
#    - the message names the rebuild with the words BIGBROTR_DATA and delete (docs/spec/deploy.md#upgrade).
# The install folder stays in $ACC_WORK/v0.10-upgrade-refuse to read after a failure; its stack is stopped at the end.
# Tools: docker compose, gh, git, jq, sha256sum.
set -eu
ACC_NAME=v0.10-upgrade-refuse
PREV_TAG=v0.9.0
COLLECT_S=600
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need "docker compose" gh git jq sha256sum
old=$(release_build "$PREV_TAG")
new=$(artefact candidate)
candidate "$old"
trap down_all EXIT

# 1. The tag before, with 600 s of collect.
install v0.10-upgrade-refuse --relays seeds:20 --since none
d=$DIR
(cd "$d" && ./bigbrotr config check > /dev/null && ./bigbrotr config env > /dev/null && docker compose up -d > /dev/null 2>&1) \
  || acc_fail "the stack of $PREV_TAG does not start"
code=$(cd "$d" && docker wait "$(docker compose ps -a -q migrate)") || code=unknown
[ "$code" = 0 ] || acc_fail "migrate of $PREV_TAG exited $code on its empty database"
sleep 10
(cd "$d" && docker compose ps --status running --services) | grep -qx collect || acc_fail "collect of $PREV_TAG does not run"
sleep "$COLLECT_S"
events=$(ch "$d" "SELECT count() FROM bigbrotr.events")
echo "$ACC_NAME: $PREV_TAG collected for $COLLECT_S s: $events events"
[ "$events" -gt 0 ] || acc_fail "the $PREV_TAG install holds no event after $COLLECT_S s of collect: no database to refuse"

# 2. Only the engines run; no merge; the snapshot.
(cd "$d" && docker compose ps --services --status running | grep -vx -e clickhouse -e postgres | xargs -r docker compose stop > /dev/null 2>&1)
ch "$d" "SYSTEM STOP MERGES" > /dev/null || acc_fail "SYSTEM STOP MERGES failed"
i=0
while [ "$(ch "$d" "SELECT count() FROM system.merges")" != 0 ]; do
  i=$((i + 1)); [ "$i" -le 300 ] || acc_fail "ClickHouse merges still run after 300 s"; sleep 1
done
snapshot "$d" > "$d/before.tsv"

# 3. This build's migrate on that database.
candidate "$new"
cp "$CANDIDATE/compose.yaml" "$d/compose.yaml"
docker run --rm --user "$(id -u):$(id -g)" -v "$d:/work" -w /work "$IMAGE" init --secrets > "$d/secrets.out" 2>&1 \
  || { tail -n 20 "$d/secrets.out" >&2; acc_fail "init --secrets of this build failed"; }
bb "$d" config env > "$d/config-env.out" 2>&1 || { tail -n 20 "$d/config-env.out" >&2; acc_fail "config env of this build failed"; }
code=0; bb "$d" migrate > "$d/migrate.out" 2>&1 || code=$?
echo "$ACC_NAME: migrate of $VERSION on the $PREV_TAG database exited $code"
[ "$code" = 2 ] || { tail -n 20 "$d/migrate.out" >&2; acc_fail "migrate exited $code, want 2"; }
snapshot "$d" > "$d/after.tsv"
cmp -s "$d/before.tsv" "$d/after.tsv" \
  || { diff "$d/before.tsv" "$d/after.tsv" | head -n 20 >&2; acc_fail "migrate wrote to the database it refused"; }
{ grep -q 'BIGBROTR_DATA' "$d/migrate.out" && grep -qw 'delete' "$d/migrate.out"; } \
  || { cat "$d/migrate.out" >&2; acc_fail "the message does not name the rebuild with the words BIGBROTR_DATA and delete"; }
echo "$ACC_NAME: exit 2, nothing written, the message names the rebuild (BIGBROTR_DATA, delete)"
