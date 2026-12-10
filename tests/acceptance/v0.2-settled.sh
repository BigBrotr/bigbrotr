#!/bin/sh
# v0.2 exit, row 7 of docs/EXIT.md#v0.2: the logical model is settled (docs/spec/data.md#freeze); it freezes at v1.0.
# Pass: the tests of bigbrotr-store pass:
# - schema::tables_match_data_md: the tables the migrations build equal the DDL of docs/spec/data.md;
# - schema::frozen_ddl_hash: the logical DDL items equal the hash pinned at the v0.2 close (a later change of a settled
#   item updates the pin in its plan PR);
# - schema::src_rows_stay_apart: rows with src 0 and N on one key stay apart, min(first_seen) is per src, and one
#   DELETE ... WHERE src = N removes only N;
# - schema::canon_map_equals_merged: dictGetOrDefault over address rows equals the merged count on a fixture.
# No study gates this row: the studies run beside the build (ROADMAP.md, Studies).
set -eu
for t in tables_match_data_md frozen_ddl_hash src_rows_stay_apart canon_map_equals_merged; do
  if ! grep -rqs "fn $t" crates/store/; then
    echo "v0.2-settled: the test schema::$t does not exist yet (lane store): not built, so not passed" >&2
    exit 1
  fi
  out=$(cargo test --locked -q -p bigbrotr-store "$t" 2>&1) || { echo "$out" | tail -n 20; exit 1; }
  echo "$out" | grep -q 'test result: ok. [1-9]' || { echo "v0.2-settled: schema::$t did not run" >&2; exit 1; }
done
