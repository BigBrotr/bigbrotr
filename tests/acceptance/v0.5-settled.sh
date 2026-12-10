#!/bin/sh
# v0.5 exit, row 9 of docs/EXIT.md#v0.5: the census tables, `transitions` and `retention` are settled
# (docs/spec/data.md#freeze); they freeze at v1.0.
# Pass: the tests of bigbrotr-store pass:
# - schema::tables_match_data_md, with these tables: the tables the migrations build equal the DDL of
#   docs/spec/data.md, and that DDL holds the census record tables (rounds, checks, docs, certs, ip_info, alias_tests),
#   transitions and retention;
# - schema::frozen_ddl_hash, with their hash: the census tables, transitions and retention equal the third pinned hash,
#   pinned at the v0.5 close (a later change of a settled item updates the pin in its plan PR).
# No study gates this row: the studies run beside the build (ROADMAP.md, Studies).
# Tools: cargo, grep.
set -eu
ACC_NAME=v0.5-settled
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need cargo grep
for t in rounds checks docs certs ip_info alias_tests transitions retention; do
  grep -q "^CREATE TABLE bigbrotr\.$t " docs/spec/data.md || acc_fail "docs/spec/data.md has no DDL of bigbrotr.$t: the row cannot be judged"
done
for t in tables_match_data_md frozen_ddl_hash; do
  grep -rqs "fn $t" crates/store/ || acc_fail "the test schema::$t does not exist yet (lane store): not built, so not passed"
  out=$(cargo test --locked -q -p bigbrotr-store "$t" 2>&1) || { echo "$out" | tail -n 20 >&2; acc_fail "schema::$t failed"; }
  echo "$out" | grep -q 'test result: ok. [1-9]' || acc_fail "schema::$t did not run"
done
echo "$ACC_NAME: schema::tables_match_data_md and schema::frozen_ddl_hash pass"
