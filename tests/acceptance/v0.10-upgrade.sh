#!/bin/sh
# v0.10 exit, row 1 of docs/EXIT.md#v0.10: U1 of docs/EXIT.md#upgrades. On a stack of its own, the CI artefact `candidate`
# of the commit under test (docs/spec/code.md#artefacts; lib.sh: COMMIT, default the head of origin/dev) is installed
# with `init --yes`, and only the two engines start, on empty data folders. Pass, as the paragraph Upgrades gives it:
# - the database is empty first: no table or view in the user databases of ClickHouse and no relation in the user
#   schemas of PostgreSQL (the script's own SQL);
# - `migrate`, the Compose service `migrate` as `docker compose up -d` runs it (lib.sh run_migrate, at most 1,800 s),
#   applies every migration to that empty database: exit 0;
# - the ledger of each engine equals the migration files of the commit (docs/spec/data.md#migrations): one row per
#   file, version and name from the file name, sha256 the fingerprint of the file, no other row (lib.sh ledger_equal);
# - after the fold (docs/spec/data.md#fold): the commit has one migration file per engine, and the ledger of each
#   engine has one row (the script's own count of the files and of the ledger rows);
# - then, with only the engines running, `doctor --json` exits 0 (docs/spec/cli.md#doctor: a role that is not running
#   is a warning, never a problem) and prints a bigbrotr.doctor/N document.
# The install folder stays in $ACC_WORK/v0.10-upgrade to read after a failure; its stack is stopped at the end.
# Tools: docker compose, gh, git, jq, python3, sha256sum, timeout.
set -eu
ACC_NAME=v0.10-upgrade
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need "docker compose" gh git jq python3 sha256sum timeout
# shellcheck disable=SC2119 # no argument: the CI artefact `candidate` of the commit under test
candidate
trap down_all EXIT
install v0.10-upgrade
d=$DIR
up "$d" clickhouse postgres

# The services of the stack that are not stopped (any state but exited, created or dead), sorted, on one line.
not_stopped() {
  (cd "$1" && docker compose ps -a --format '{{.Service}} {{.State}}') \
    | awk '$2 != "exited" && $2 != "created" && $2 != "dead" { print $1 }' | sort | tr '\n' ' '
}

n=$(ch "$d" "SELECT count() FROM system.tables
             WHERE database NOT IN ('system', 'information_schema', 'INFORMATION_SCHEMA') AND NOT is_temporary") \
  || acc_fail "the ClickHouse tables cannot be read"
check "$n" == 0 "ClickHouse tables and views in the user databases before migrate"
n=$(pg "$d" "SELECT count(*) FROM pg_class AS c JOIN pg_namespace AS n ON n.oid = c.relnamespace
             WHERE n.nspname NOT IN ('pg_catalog', 'information_schema') AND n.nspname NOT LIKE 'pg_toast%'") \
  || acc_fail "the PostgreSQL relations cannot be read"
check "$n" == 0 "PostgreSQL relations in the user schemas before migrate"

code=0; run_migrate "$d" > "$d/migrate.out" || code=$?
[ "$code" = 0 ] || { tail -n 20 "$d/migrate.out" >&2; acc_fail "migrate on an empty database exited $code, want 0 (124: no end in 1,800 s)"; }
ledger_equal "$d"
s=$(sha) || exit 1
for e in clickhouse postgres; do
  n=$(git ls-tree --name-only "$s" "migrations/$e/" | grep -cE '/[0-9]{4}_[^/]*\.sql$' || true)
  check "$n" == 1 "migration files in migrations/$e/ of $s (one file per engine after the fold)"
done
n=$(ch "$d" "SELECT count() FROM bigbrotr.schema_migrations") || acc_fail "the ClickHouse ledger cannot be read"
check "$n" == 1 "rows of the ClickHouse ledger after migrate"
n=$(pg "$d" "SELECT count(*) FROM schema_migrations") || acc_fail "the PostgreSQL ledger cannot be read"
check "$n" == 1 "rows of the PostgreSQL ledger after migrate"

running=$(not_stopped "$d")
[ "$running" = "clickhouse postgres " ] || acc_fail "doctor must run with only the engines running; not stopped: $running"
code=0; bb "$d" doctor --json > "$d/doctor.json" 2> "$d/doctor.err" || code=$?
[ "$code" = 0 ] || { jq -c '.findings' "$d/doctor.json" >&2 2> /dev/null || tail -n 20 "$d/doctor.err" >&2
                     acc_fail "doctor exited $code with only the engines running, want 0"; }
jq -e '.format | test("^bigbrotr\\.doctor/[0-9]+$")' "$d/doctor.json" > /dev/null \
  || acc_fail "doctor --json does not print a bigbrotr.doctor/N document"
echo "$ACC_NAME: empty database, migrate exit 0, both ledgers equal the migration files (one file and one row per engine), doctor exit 0 with only the engines running"
