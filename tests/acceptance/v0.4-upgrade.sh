#!/bin/sh
# v0.4 exit, row 1 of docs/EXIT.md#v0.4: U1 (docs/EXIT.md#upgrades). The CI artefact `candidate` of the commit under test
# (docs/spec/code.md#artefacts) installed in a new folder (init --yes, config env), only the two engines started, then
# `migrate` as the Compose service (lib.sh run_migrate, at most 1,800 s) on that empty database. Pass:
# - before migrate the database is empty: no table or view in a user database of ClickHouse (every database but
#   system, information_schema, INFORMATION_SCHEMA) and none in a user schema (every schema but pg_catalog,
#   information_schema and pg_toast*) of any user database of PostgreSQL (every database that is not a template);
# - `migrate` exits 0;
# - the ledger of each engine equals the migration files of the commit (docs/spec/data.md#migrations): one row per
#   file, version and name from NNNN_name.sql, sha256 of the file, no other row (lib.sh ledger_equal, own SQL);
# - then `doctor` exits 0 with only the engines running (a stopped role is a warning: docs/spec/cli.md#doctor).
# Tools: docker compose, gh, git, sha256sum, timeout.
set -eu
ACC_NAME=v0.4-upgrade
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need "docker compose" gh git sha256sum timeout
candidate ""  # the CI artefact `candidate` of the commit under test
trap down_all EXIT

install u1; a=$DIR
bb "$a" config env > /dev/null || acc_fail "config env failed"
(cd "$a" && docker compose up -d --wait clickhouse postgres > /dev/null 2>&1) || acc_fail "the engines did not start"
n=$(ch "$a" "SELECT count() FROM system.tables WHERE database NOT IN ('system', 'information_schema', 'INFORMATION_SCHEMA')
             AND NOT is_temporary") || acc_fail "cannot read system.tables"
[ "$n" -eq 0 ] || acc_fail "ClickHouse holds $n tables or views in user databases before migrate: the database is not empty"
dbs=$(pg "$a" "SELECT datname FROM pg_database WHERE NOT datistemplate ORDER BY datname") || acc_fail "cannot read pg_database"
[ -n "$dbs" ] || acc_fail "PostgreSQL lists no user database"
for db in $dbs; do
  # pg reads only the database bigbrotr, so each user database is read here with the same psql call.
  n=$(cd "$a" && docker compose exec -T postgres psql -U bigbrotr -d "$db" -At -v ON_ERROR_STOP=1 -c \
        "SELECT count(*) FROM pg_class AS c JOIN pg_namespace AS s ON s.oid = c.relnamespace
         WHERE c.relkind IN ('r', 'p', 'v', 'm', 'f')
           AND s.nspname NOT IN ('pg_catalog', 'information_schema') AND s.nspname NOT LIKE 'pg_toast%'" < /dev/null) \
    || acc_fail "cannot read pg_class of the database $db"
  [ "$n" -eq 0 ] || acc_fail "PostgreSQL holds $n tables or views in user schemas of the database $db before migrate: not empty"
done

rc=0; run_migrate "$a" > "$a/migrate.out" || rc=$?
[ "$rc" -eq 0 ] || { tail -n 20 "$a/migrate.out" >&2; acc_fail "migrate on an empty database exited $rc (want 0; 124: timeout)"; }
ledger_equal "$a"
running=$(cd "$a" && docker compose ps --status running --services | sort | paste -sd ' ' -)
[ "$running" = "clickhouse postgres" ] || acc_fail "before doctor the running services are '$running', want only clickhouse postgres"
rc=0; bb "$a" doctor > "$a/doctor.out" 2>&1 || rc=$?
[ "$rc" -eq 0 ] || { tail -n 20 "$a/doctor.out" >&2; acc_fail "doctor with only the engines running exited $rc (want 0)"; }
echo "$ACC_NAME: migrate exit 0 on an empty database, both ledgers equal migrations/, doctor exit 0"
