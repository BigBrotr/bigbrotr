#!/bin/sh
# v0.3 exit, row 8 of docs/EXIT.md#v0.3: the physical layout is settled (docs/spec/data.md#freeze); it freezes at v1.0.
# Pass: the tests of bigbrotr-store pass:
# - schema::tables_match_data_md: the tables the migrations build equal the DDL of docs/spec/data.md (columns, types,
#   keys, enum values, partition expressions);
# - schema::frozen_ddl_hash: with both pinned values, the logical one of the v0.2 close and the physical one pinned at
#   this close; the script checks that the test source holds at least two pinned SHA-256 values.
set -eu
for t in tables_match_data_md frozen_ddl_hash; do
  if ! grep -rqs "fn $t" crates/store/; then
    echo "v0.3-settled: the test schema::$t does not exist yet (lane store-schema): not built, so not passed" >&2
    exit 1
  fi
done
src=$(grep -rls "fn frozen_ddl_hash" crates/store/ | head -n 1)
pins=$(grep -oE '"[0-9a-f]{64}"' "$src" | sort -u | wc -l)
[ "$pins" -ge 2 ] || { echo "v0.3-settled: $src holds $pins pinned SHA-256 values: the physical hash is not pinned yet" >&2; exit 1; }
for t in tables_match_data_md frozen_ddl_hash; do
  out=$(cargo test --locked -q -p bigbrotr-store "$t" 2>&1) || { echo "$out" | tail -n 20; exit 1; }
  echo "$out" | grep -q 'test result: ok. [1-9]' || { echo "v0.3-settled: schema::$t did not run" >&2; exit 1; }
done
