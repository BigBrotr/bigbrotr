#!/bin/sh
# v0.10 exit, row 1 of docs/EXIT.md#v0.10: U1 of docs/EXIT.md#upgrades. On a stack of its own, the CI artefact `candidate`
# of the commit under test (docs/spec/code.md#artefacts; lib.sh: COMMIT, default the head of origin/dev) is installed
# with `init --yes`, and only the two engines start, on empty data folders. Pass, as the paragraph Upgrades gives it:
# - `migrate` applies every migration to the empty database: exit 0;
# - the ledger of each engine equals the migration files of the commit (docs/spec/data.md#migrations): one row per
#   file, version and name from the file name, sha256 of the file bytes, no other row (lib.sh ledger_equal);
# - then, with only the engines running, `doctor --json` exits 0 and prints bigbrotr.doctor/1 (docs/spec/cli.md#doctor:
#   a role that is not running is a warning, never a problem).
# The install folder stays in $ACC_WORK/v0.10-upgrade to read after a failure; its stack is stopped at the end.
# Tools: docker compose, gh, git, jq, sha256sum.
set -eu
ACC_NAME=v0.10-upgrade
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need "docker compose" gh git jq sha256sum
# shellcheck disable=SC2119 # no argument: the CI artefact `candidate` of the commit under test
candidate
trap down_all EXIT
install v0.10-upgrade
d=$DIR
up "$d" clickhouse postgres

code=0; bb "$d" migrate > "$d/migrate.out" 2>&1 || code=$?
[ "$code" = 0 ] || { tail -n 20 "$d/migrate.out" >&2; acc_fail "migrate on an empty database exited $code, want 0"; }
ledger_equal "$d"

running=$(cd "$d" && docker compose ps --status running --services | sort | tr '\n' ' ')
[ "$running" = "clickhouse postgres " ] || acc_fail "doctor must run with only the engines running; running: $running"
code=0; bb "$d" doctor --json > "$d/doctor.json" 2> "$d/doctor.err" || code=$?
[ "$code" = 0 ] || { jq -c '.findings' "$d/doctor.json" >&2 2> /dev/null || tail -n 20 "$d/doctor.err" >&2
                     acc_fail "doctor exited $code with only the engines running, want 0"; }
jq -e '.format == "bigbrotr.doctor/1"' "$d/doctor.json" > /dev/null || acc_fail "doctor --json does not print bigbrotr.doctor/1"
echo "$ACC_NAME: migrate exit 0 on an empty database, both ledgers equal the migration files, doctor exit 0 with only the engines running"
