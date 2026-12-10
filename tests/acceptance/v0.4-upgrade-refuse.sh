#!/bin/sh
# v0.4 exit, row 2 of docs/EXIT.md#v0.4: U2 (docs/EXIT.md#upgrades): a database of the v0.3 tag is refused.
# The tag before (PREVIOUS: the folder of the v0.3 tag build, its compose.yaml and SHA256SUMS) installed, 10 minutes
# of collect, then the roles stop and `migrate` of this build (CANDIDATE) runs on that database. Pass:
# - `migrate` exits 2;
# - nothing written: the script's own snapshot of both engines is the same before and after: in ClickHouse every table
#   of the databases bigbrotr and bb with its definition, and every active part with its rows; in PostgreSQL every
#   column of the schema public and the row count of every table;
# - the message names the rebuild: it names the data folder (BIGBROTR_DATA of .env) and says to delete it.
# The snapshot proves that no row and no table changed; ClickHouse system tables (logs) are not record data.
set -eu
ACC_NAME=v0.4-upgrade-refuse
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
test -s "${PREVIOUS:-}/compose.yaml" || acc_fail "no PREVIOUS/compose.yaml: set PREVIOUS to the folder of the v0.3 tag build (compose.yaml and SHA256SUMS)"
candidate
new=$CANDIDATE
CANDIDATE=$PREVIOUS
candidate
trap down_all EXIT

install u2; a=$DIR
up "$a"
sleep 600
n=$(ch "$a" "SELECT count() FROM bigbrotr.sightings")
[ "$n" -gt 0 ] || acc_fail "10 minutes of collect on the v0.3 build wrote no sighting"
(cd "$a" && docker compose stop collect census serve maintain > /dev/null 2>&1) || true

snapshot() {
  ch "$a" "SELECT database, name, cityHash64(create_table_query) FROM system.tables WHERE database IN ('bigbrotr', 'bb') ORDER BY database, name"
  ch "$a" "SELECT database, table, name, rows FROM system.parts WHERE active AND database IN ('bigbrotr', 'bb') ORDER BY database, table, name"
  pg "$a" "SELECT table_name, column_name, data_type FROM information_schema.columns WHERE table_schema = 'public' ORDER BY 1, 2"
  pg "$a" "SELECT table_name, (xpath('/row/c/text()', query_to_xml(format('SELECT count(*) AS c FROM public.%I', table_name), false, true, '')))[1]::text
           FROM information_schema.tables WHERE table_schema = 'public' AND table_type = 'BASE TABLE' ORDER BY 1"
}
ch "$a" "SYSTEM STOP MERGES" > /dev/null  # so a background merge does not change the part list between the snapshots
snapshot > "$a/before.txt"

CANDIDATE=$new
candidate
cp "$CANDIDATE/compose.yaml" "$a/compose.yaml"
bb "$a" config env > /dev/null || acc_fail "config env of this build failed"
rc=0; bb "$a" migrate > "$a/migrate.out" 2>&1 || rc=$?
cat "$a/migrate.out"
[ "$rc" -eq 2 ] || acc_fail "migrate of this build on a v0.3 database exited $rc (want 2)"
snapshot > "$a/after.txt"
ch "$a" "SYSTEM START MERGES" > /dev/null
diff "$a/before.txt" "$a/after.txt" > "$a/diff.txt" || { head -n 20 "$a/diff.txt" >&2; acc_fail "migrate wrote to the database"; }
data=$(sed -n 's/^BIGBROTR_DATA=//p' "$a/.env" | tail -n 1)
data=${data:-./data}
{ grep -qF "${data#./}" "$a/migrate.out" && grep -qi 'delete' "$a/migrate.out"; } \
  || acc_fail "the message does not name the rebuild: the data folder $data to delete"
echo "$ACC_NAME: migrate exit 2, nothing written, the message names $data to delete"
