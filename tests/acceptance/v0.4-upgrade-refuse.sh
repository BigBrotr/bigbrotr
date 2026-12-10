#!/bin/sh
# v0.4 exit, row 2 of docs/EXIT.md#v0.4: U2 (docs/EXIT.md#upgrades): a database of the v0.3 tag is refused.
# The release v0.3.0 (release_build: its compose.yaml and SHA256SUMS) installed in a new folder, 10 minutes of collect
# (start value), then the roles stop and `migrate` of the CI artefact `candidate` of the commit under test
# (docs/spec/code.md#artefacts) runs on that database. Pass:
# - collect wrote sightings in the 10 minutes (else there is nothing to refuse);
# - `migrate` exits 2;
# - nothing written: lib.sh snapshot before and after is equal (every ClickHouse table: rows and newest
#   modification_time of its active parts; every PostgreSQL table: exact rows and n_tup_ins + n_tup_upd + n_tup_del);
#   merges are stopped between the two snapshots, so a background merge does not change a part;
# - the message names the rebuild with the words BIGBROTR_DATA and delete (docs/spec/deploy.md#upgrade).
# Tools: docker compose, gh, git, sha256sum.
set -eu
ACC_NAME=v0.4-upgrade-refuse
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need "docker compose" gh git sha256sum
candidate ""; new=$CANDIDATE
old=$(release_build v0.3.0)
candidate "$old"
trap down_all EXIT

install u2; a=$DIR
up "$a"
sleep 600
n=$(ch "$a" "SELECT count() FROM bigbrotr.sightings")
[ "$n" -gt 0 ] || acc_fail "10 minutes of collect on the v0.3.0 build wrote no sighting"
(cd "$a" && docker compose stop collect census serve maintain > /dev/null 2>&1) || true
ch "$a" "SYSTEM STOP MERGES" > /dev/null
snapshot "$a" > "$a/before.txt"

candidate "$new"
cp "$CANDIDATE/compose.yaml" "$a/compose.yaml"
bb "$a" config env > /dev/null || acc_fail "config env of this build failed"
rc=0; bb "$a" migrate > "$a/migrate.out" 2>&1 || rc=$?
[ "$rc" -eq 2 ] || { tail -n 20 "$a/migrate.out" >&2; acc_fail "migrate of this build on a v0.3.0 database exited $rc (want 2)"; }
snapshot "$a" > "$a/after.txt"
ch "$a" "SYSTEM START MERGES" > /dev/null
diff "$a/before.txt" "$a/after.txt" > "$a/diff.txt" || { head -n 10 "$a/diff.txt" >&2; acc_fail "migrate wrote to the database (snapshots differ)"; }
grep -qF BIGBROTR_DATA "$a/migrate.out" || acc_fail "the message of migrate does not name BIGBROTR_DATA"
grep -qw delete "$a/migrate.out" || acc_fail "the message of migrate does not say delete"
echo "$ACC_NAME: migrate exit 2, nothing written ($(wc -l < "$a/before.txt") tables), the message names BIGBROTR_DATA to delete"
