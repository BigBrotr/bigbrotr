#!/bin/sh
# v0.5 exit, row 1 of docs/EXIT.md#v0.5: U1 (docs/EXIT.md#upgrades). The CI artefact `candidate` of the commit under test
# (docs/spec/code.md#artefacts) installed in a new folder (init --yes, config env), only the two engines started, then
# `./bigbrotr migrate` on that empty database. Pass:
# - the engines hold no table of bigbrotr or bb, and PostgreSQL no table in public, before migrate (the database is empty);
# - `migrate` exits 0;
# - the ledger of each engine equals the migration files of the commit (docs/spec/data.md#migrations): one row per
#   file, version and name from NNNN_name.sql, sha256 of the file, no other row (lib.sh ledger_equal, own SQL);
# - then `doctor` exits 0 with only the engines running (a stopped role is a warning: docs/spec/cli.md#doctor).
# Tools: docker compose, gh, git, sha256sum.
set -eu
ACC_NAME=v0.5-upgrade
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need "docker compose" gh git sha256sum
candidate ""  # the CI artefact `candidate` of the commit under test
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
ledger_equal "$a"
rc=0; bb "$a" doctor > "$a/doctor.out" 2>&1 || rc=$?
[ "$rc" -eq 0 ] || { tail -n 20 "$a/doctor.out" >&2; acc_fail "doctor with only the engines running exited $rc (want 0)"; }
echo "$ACC_NAME: migrate exit 0 on an empty database, both ledgers equal migrations/, doctor exit 0"
