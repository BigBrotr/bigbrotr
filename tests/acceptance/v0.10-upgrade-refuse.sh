#!/bin/sh
# v0.10 exit, row 2 of docs/EXIT.md#v0.10: U2 of docs/EXIT.md#upgrades. A database of an earlier build of dev is
# refused. On a stack of its own:
# 1. the CI artefact `candidate` of the newest earlier commit of dev that has one and another `0001_record` in at least
#    one engine (PREV names one by hand) is installed with `init --yes --relays seeds:20 --since none` and started; its `migrate` exits 0; collect runs for 600 s (the start
#    value of the row) and the record then holds events (the script's own SQL), so the database is not empty;
# 2. every service but the two engines stops, whatever its state, and only the engines run;
# 3. the compose.yaml of the CI artefact `candidate` of the commit under test goes in place, with the `bigbrotr.toml`
#    that `init --yes` of this build writes (in a temporary folder; the row checks no older `bigbrotr.toml`), the secret
#    files it needs (`init --secrets`) and the generated files (`config env`), as the upgrade steps do; the engines
#    move to the images of this build (`docker compose up -d --wait clickhouse postgres`, upgrade step 4);
# 4. the setup that the row names: the commit has `0001_record` (migrations/<engine>/0001_record.sql) in at least
#    one engine, and for each such engine the ledger has its row (version 1, name record), and for at least one with
#    another sha256 than the file of the commit (docs/spec/deploy.md#upgrade); the script's own SQL;
# 5. nothing written (lib.sh quiesce and snapshot, the definition of the paragraph Upgrades): merges stop and none
#    runs, the snapshot before; `migrate`, the Compose service `migrate` (lib.sh run_migrate, at most 1,800 s):
#    - exit 2;
#    - nothing written: when no session of `migrate` is left in pg_stat_activity (and 2 s more for the statistics),
#      merges stopped again, the snapshot after equals the snapshot before;
#    - one line of the message names the rebuild with the words BIGBROTR_DATA and delete (docs/spec/deploy.md#upgrade).
# Every install gets its own Compose project and edge subnet (lib.sh install): no fixed port or subnet.
# The install folder stays in $ACC_WORK/v0.10-upgrade-refuse to read after a failure; its stack is stopped at the end.
# Tools: docker compose, gh, git, jq, python3, sha256sum, timeout.
set -eu
ACC_NAME=v0.10-upgrade-refuse
COLLECT_S=600
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need "docker compose" gh git jq python3 sha256sum timeout
s=$(sha) || exit 1
new=$(artefact candidate) || exit 1
prev=${PREV:-}
if [ -z "$prev" ]; then
  # The newest first; GitHub keeps an artefact for a limited time, so 20 commits with another schema file are enough.
  gh auth status > /dev/null 2>&1 || acc_fail "gh is not logged in: no artefact can be read"
  for c in $(git rev-list --first-parent "$s" -- migrations/clickhouse/0001_record.sql migrations/postgres/0001_record.sql | head -n 20); do
    c=$(git rev-parse "$c^")  # the commit before that change has another schema file than the commit under test
    git diff --quiet "$c" "$s" -- migrations/clickhouse/0001_record.sql migrations/postgres/0001_record.sql && continue
    (COMMIT=$c; artefact candidate) > /dev/null 2>&1 && { prev=$c; break; }
  done
fi
[ -n "$prev" ] || acc_fail "no earlier commit of dev with another 0001_record has a candidate: name one with PREV"
# shellcheck disable=SC2034 # artefact reads COMMIT
old=$(COMMIT=$prev; artefact candidate) || exit 1
candidate "$old"
trap down_all EXIT

# The services of the stack that are not stopped (any state but exited, created or dead), sorted, on one line.
not_stopped() {
  (cd "$1" && docker compose ps -a --format '{{.Service}} {{.State}}') \
    | awk '$2 != "exited" && $2 != "created" && $2 != "dead" { print $1 }' | sort | tr '\n' ' '
}

# 1. The earlier build, with 600 s of collect.
install v0.10-upgrade-refuse --relays seeds:20 --since none
d=$DIR
(cd "$d" && ./bigbrotr config check > /dev/null && ./bigbrotr config env > /dev/null && docker compose up -d > /dev/null 2>&1) \
  || acc_fail "the stack of $prev does not start"
code=$(cd "$d" && timeout 1800 docker wait "$(docker compose ps -a -q migrate)") || code=unknown
[ "$code" = 0 ] || acc_fail "migrate of $prev exited $code on its empty database"
sleep 10
(cd "$d" && docker compose ps --status running --services) | grep -qx collect || acc_fail "collect of $prev does not run"
sleep "$COLLECT_S"
events=$(ch "$d" "SELECT count() FROM bigbrotr.events") || acc_fail "bigbrotr.events of $prev cannot be read"
echo "$ACC_NAME: $prev collected for $COLLECT_S s: $events events"
# A precondition of the script, not a pass value of the row: an empty database proves no refusal.
check "$events" ">" 0 "precondition, not in the row: events of the $prev install after $COLLECT_S s of collect (an empty database proves no refusal; the seed relays sent nothing, so run again)"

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
docker run --rm --user "$(id -u):$(id -g)" -v "$tmp:/run/bigbrotr" -w /run/bigbrotr "$IMAGE" init --yes > "$d/init-new.out" 2>&1 \
  || { tail -n 20 "$d/init-new.out" >&2; acc_fail "init --yes of this build in $tmp failed"; }
test -s "$tmp/bigbrotr.toml" || acc_fail "init --yes of this build wrote no bigbrotr.toml in $tmp"
cp "$tmp/bigbrotr.toml" "$d/bigbrotr.toml"
rm -rf "$tmp"
docker run --rm --user "$(id -u):$(id -g)" -v "$d:/run/bigbrotr" -w /run/bigbrotr "$IMAGE" init --secrets > "$d/secrets.out" 2>&1 \
  || { tail -n 20 "$d/secrets.out" >&2; acc_fail "init --secrets of this build failed"; }
bb "$d" config env > "$d/config-env.out" 2>&1 || { tail -n 20 "$d/config-env.out" >&2; acc_fail "config env of this build failed"; }
(cd "$d" && docker compose up -d --wait clickhouse postgres > "$d/engines.out" 2>&1) \
  || { tail -n 20 "$d/engines.out" >&2; acc_fail "the engines of this build do not start"; }
running=$(not_stopped "$d")
[ "$running" = "clickhouse postgres " ] || acc_fail "only the engines must run before migrate; not stopped: $running"

# 4. The ledger differs from this build in the fingerprint of 0001_record, in at least one engine.
found=0 differs=0
for e in clickhouse postgres; do
  f="migrations/$e/0001_record.sql"
  git cat-file -e "$s:$f" 2> /dev/null || continue
  found=1
  want=$(git show "$s:$f" | fingerprint)
  if [ "$e" = clickhouse ]; then
    got=$(ch "$d" "SELECT sha256 FROM bigbrotr.schema_migrations WHERE version = 1 AND name = 'record'") || acc_fail "the ClickHouse ledger of $prev cannot be read"
  else
    got=$(pg "$d" "SELECT sha256 FROM schema_migrations WHERE version = 1 AND name = 'record'") || acc_fail "the PostgreSQL ledger of $prev cannot be read"
  fi
  [ -n "$got" ] || acc_fail "the $e ledger of $prev has no row 0001_record"
  [ "$got" = "$want" ] || differs=1
  echo "$ACC_NAME: $e 0001_record: $prev ledger ${got%"${got#????????????}"}..., this build ${want%"${want#????????????}"}..."
done
[ "$differs" = 1 ] || acc_fail "both ledgers of $prev have the fingerprints of this build: nothing to refuse"
[ "$found" = 1 ] || acc_fail "the commit $s has no migrations/<engine>/0001_record.sql"

# 5. migrate of this build on that database: exit 2, nothing written, the message.
quiesce "$d"
snapshot "$d" > "$d/before.tsv"
code=0; run_migrate "$d" > "$d/migrate.out" || code=$?
echo "$ACC_NAME: migrate of $VERSION on the $prev database exited $code"
[ "$code" = 2 ] || { tail -n 20 "$d/migrate.out" >&2; acc_fail "migrate exited $code, want 2 (124: no end in 1,800 s)"; }
# Only the engines run, so every other client session is one of migrate.
i=0
while [ "$(pg "$d" "SELECT count(*) FROM pg_stat_activity WHERE backend_type = 'client backend' AND pid <> pg_backend_pid()")" != 0 ]; do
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
