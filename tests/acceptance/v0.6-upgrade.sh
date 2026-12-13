#!/bin/sh
# v0.6 exit, row 1 of docs/EXIT.md#v0.6: U1 of docs/EXIT.md#upgrades. `migrate` of this build, as the Compose service
# `migrate` (run_migrate of lib.sh, at most 1,800 s), applies every migration of the stage to an empty database: no
# table or view in the user databases and schemas of either engine before it (the script's own SQL). Then exit 0; the
# ledger of each engine equals the migration files (ledger_equal, docs/spec/data.md#migrations); then `doctor` exit 0
# with only the engines running (docs/spec/cli.md#doctor).
# The build is the CI artefact `candidate` of the commit under test (docs/spec/code.md#artefacts), installed with
# `init --yes` in a new folder that is its own Compose project and publishes no port (lib.sh).
# Tools: docker, docker compose, gh, git, sha256sum.
set -eu
ACC_NAME=v0.6-upgrade
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need docker "docker compose" gh git sha256sum
# shellcheck disable=SC2119 # no argument: the CI artefact `candidate`
candidate
trap down_all EXIT
install v06-u1
up "$DIR" clickhouse postgres
ch_n=$(ch "$DIR" "SELECT count() FROM system.tables
               WHERE database NOT IN ('system', 'information_schema', 'INFORMATION_SCHEMA') AND NOT is_temporary") \
  || acc_fail "cannot read the ClickHouse of the new install"
pg_n=$(pg "$DIR" "SELECT count(*) FROM pg_class AS c JOIN pg_namespace AS n ON n.oid = c.relnamespace
               WHERE n.nspname NOT IN ('pg_catalog', 'information_schema') AND n.nspname NOT LIKE 'pg_toast%'
                 AND c.relkind IN ('r', 'p', 'v', 'm', 'f')") || acc_fail "cannot read the PostgreSQL of the new install"
{ [ "$ch_n" = 0 ] && [ "$pg_n" = 0 ]; } || acc_fail "the new install is not empty before migrate: $ch_n ClickHouse and $pg_n PostgreSQL tables or views"
code=0; run_migrate "$DIR" > "$DIR/migrate.log" || code=$?
[ "$code" = 0 ] || { tail -n 20 "$DIR/migrate.log" >&2; acc_fail "migrate on an empty database exited $code, want 0"; }
ledger_equal "$DIR"
running=$(cd "$DIR" && docker compose ps --services --status running | sort | tr '\n' ' ')
[ "$running" = "clickhouse postgres " ] || acc_fail "services running at doctor: '$running', want only clickhouse and postgres"
code=0; bb "$DIR" doctor > "$DIR/doctor.log" 2>&1 || code=$?
[ "$code" = 0 ] || { tail -n 20 "$DIR/doctor.log" >&2; acc_fail "doctor with only the engines exited $code, want 0"; }
echo "$ACC_NAME: migrate exit 0 on an empty database, both ledgers equal migrations/, doctor exit 0"
