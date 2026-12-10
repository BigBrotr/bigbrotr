#!/bin/sh
# v0.4 exit, row 1 of docs/EXIT.md#v0.4: U1 (docs/EXIT.md#upgrades): `migrate` applies every migration of the stage to
# an empty database: exit 0, then `doctor` exit 0.
# A new installation of the build (init --yes, config env), only the two engines started, then `./bigbrotr migrate`.
# Pass:
# - the engines hold no table of bigbrotr or bb before migrate, and the PostgreSQL schema public holds no table;
# - `migrate` exits 0;
# - every migration of the build is applied: the ledger `schema_migrations` of each engine
#   (docs/spec/data.md#migrations) has one row for each file migrations/<engine>/NNNN_<name>.sql of this source tree,
#   with that version and the SHA-256 of the file, and no other row (the script's own SQL and sha256sum);
# - then the roles start (docker compose up -d --wait) and `doctor` exits 0.
set -eu
ACC_NAME=v0.4-upgrade
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
ls migrations/clickhouse/*.sql migrations/postgres/*.sql > /dev/null 2>&1 || acc_fail "no migrations/clickhouse and migrations/postgres in this tree"
candidate
trap down_all EXIT

install u1; a=$DIR
bb "$a" config env > /dev/null || acc_fail "config env failed"
(cd "$a" && docker compose up -d --wait clickhouse postgres > /dev/null 2>&1) || acc_fail "the engines did not start"
n=$(ch "$a" "SELECT count() FROM system.tables WHERE database IN ('bigbrotr', 'bb')")
[ "$n" -eq 0 ] || acc_fail "ClickHouse holds $n tables of bigbrotr or bb before migrate: the database is not empty"
n=$(pg "$a" "SELECT count(*) FROM information_schema.tables WHERE table_schema = 'public'")
[ "$n" -eq 0 ] || acc_fail "PostgreSQL holds $n tables before migrate: the database is not empty"

rc=0; bb "$a" migrate > "$a/migrate.out" 2>&1 || rc=$?
[ "$rc" -eq 0 ] || { tail -n 20 "$a/migrate.out" >&2; acc_fail "migrate on an empty database exited $rc (want 0)"; }

for e in clickhouse postgres; do
  for f in migrations/"$e"/*.sql; do
    echo "$(basename "$f" | cut -d_ -f1) $(sha256sum "$f" | cut -d' ' -f1)" | awk '{ print $1 + 0, $2 }'
  done | sort > "$a/want-$e.txt"
done
ldb=$(ch "$a" "SELECT database FROM system.tables WHERE name = 'schema_migrations' LIMIT 1")
test -n "$ldb" || acc_fail "ClickHouse has no ledger table schema_migrations after migrate"
ch "$a" "SELECT toUInt32(version), if(length(sha256) = 32, lower(hex(sha256)), lower(toString(sha256))) FROM \`$ldb\`.schema_migrations ORDER BY version" | tr '\t' ' ' | sort > "$a/got-clickhouse.txt"
pg "$a" "SELECT version::int, lower(replace(sha256::text, '\\x', '')) FROM schema_migrations ORDER BY version" | sort > "$a/got-postgres.txt"
for e in clickhouse postgres; do
  diff "$a/want-$e.txt" "$a/got-$e.txt" > "$a/diff-$e.txt" \
    || { cat "$a/diff-$e.txt" >&2; acc_fail "the $e ledger differs from the files migrations/$e/*.sql (version and SHA-256)"; }
  echo "$ACC_NAME: $e: $(wc -l < "$a/want-$e.txt") migrations applied, each with the SHA-256 of its file"
done

(cd "$a" && docker compose up -d --wait > /dev/null 2>&1) || acc_fail "docker compose up -d after migrate failed"
bb "$a" doctor > "$a/doctor.out" || acc_fail "doctor after migrate exited $? (want 0)"
