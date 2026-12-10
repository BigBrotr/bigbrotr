#!/bin/sh
# v0.7 exit, row 1 of docs/EXIT.md#v0.7: U1 of docs/EXIT.md#upgrades. `migrate` of this build applies every migration
# of the stage to an empty database: exit 0; the ledger of each engine equals the migration files
# (docs/spec/data.md#migrations); then `doctor` exit 0 with only the engines running (docs/spec/cli.md#doctor).
# The build is the CI artefact `candidate` of the commit under test (docs/spec/code.md#artefacts), installed with
# `init --yes` in a new folder that is its own Compose project and publishes no port (lib.sh).
# Tools: docker, docker compose, gh, git, sha256sum.
set -eu
ACC_NAME=v0.7-upgrade
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need docker "docker compose" gh git sha256sum
# shellcheck disable=SC2119 # no argument: the CI artefact `candidate`
candidate
trap down_all EXIT
install v07-u1
up "$DIR" clickhouse postgres
c=$(ch "$DIR" "SELECT count() FROM system.tables WHERE name = 'schema_migrations'") || acc_fail "cannot read the ClickHouse of the new install"
p=$(pg "$DIR" "SELECT count(*) FROM pg_tables WHERE tablename = 'schema_migrations'") || acc_fail "cannot read the PostgreSQL of the new install"
{ [ "$c" = 0 ] && [ "$p" = 0 ]; } || acc_fail "the new install is not empty before migrate: a schema_migrations table exists"
code=0; (cd "$DIR" && docker compose run --rm migrate > migrate.log 2>&1) || code=$?
[ "$code" = 0 ] || { tail -n 20 "$DIR/migrate.log" >&2; acc_fail "migrate on an empty database exited $code, want 0"; }
ledger_equal "$DIR"
running=$(cd "$DIR" && docker compose ps --services --status running | sort | tr '\n' ' ')
[ "$running" = "clickhouse postgres " ] || acc_fail "services running at doctor: '$running', want only clickhouse and postgres"
code=0; bb "$DIR" doctor > "$DIR/doctor.log" 2>&1 || code=$?
[ "$code" = 0 ] || { tail -n 20 "$DIR/doctor.log" >&2; acc_fail "doctor with only the engines exited $code, want 0"; }
echo "$ACC_NAME: migrate exit 0 on an empty database, both ledgers equal migrations/, doctor exit 0"
