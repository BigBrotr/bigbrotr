#!/bin/sh
# v0.3 exit, row 8 of docs/EXIT.md#v0.3: the physical layout is settled (docs/spec/data.md#freeze); it freezes at v1.0.
# Pass: `schema::tables_match_data_md` and `schema::frozen_ddl_hash` pass, with the physical hash pinned at this close:
# the test source holds at least two pinned SHA-256 values (the logical one of v0.2 and the physical one of v0.3).
# Tools: cargo, grep.
set -eu
ACC_NAME=v0.3-settled
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need cargo grep
for t in tables_match_data_md frozen_ddl_hash; do
  grep -rqs "fn $t" crates/store/ || acc_fail "the test schema::$t does not exist yet (lane store-schema): not built, so not passed"
done
src=$(grep -rls "fn frozen_ddl_hash" crates/store/ | head -n 1)
pins=$(grep -oE '"[0-9a-f]{64}"' "$src" | sort -u | wc -l)
[ "$pins" -ge 2 ] || acc_fail "$src holds $pins pinned SHA-256 values: the physical hash is not pinned yet"
for t in tables_match_data_md frozen_ddl_hash; do
  out=$(cargo test --locked -q -p bigbrotr-store "$t" 2>&1) || { echo "$out" | tail -n 20 >&2; acc_fail "schema::$t failed"; }
  echo "$out" | grep -q 'test result: ok. [1-9]' || acc_fail "schema::$t did not run"
done
echo "$ACC_NAME: schema::tables_match_data_md and schema::frozen_ddl_hash pass with $pins pins"
