#!/bin/sh
# v0.3 exit, row 8 of docs/EXIT.md#v0.3: the physical layout is settled (docs/spec/data.md#freeze); it freezes at v1.0.
# Pass, on the source of the commit under test (COMMIT, not the working tree): `schema::tables_match_data_md` and
# `schema::frozen_ddl_hash` pass, with the physical hash pinned at this close: the test source holds a 64-hex value on
# a line that names the physical items ("phys", any case) or on the two lines after it, and that value is not in the
# same file at the v0.2 close (tag v0.2.0), where only the logical hash was pinned. The tests run in a temporary git
# worktree of COMMIT under $ACC_WORK (removed after), with their own target folder there.
# Tools: cargo, git, grep, awk.
set -eu
ACC_NAME=v0.3-settled
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need cargo git grep awk
s=$(sha)
for t in tables_match_data_md frozen_ddl_hash; do
  git grep -q "fn $t" "$s" -- crates/store/ || acc_fail "the test schema::$t does not exist yet in $s (lane store-schema): not built, so not passed"
done
src=$(git grep -l "fn frozen_ddl_hash" "$s" -- crates/store/ | head -n 1); src=${src#"$s":}
# pins REV: the 64-hex values of the test source at REV on a line that names "phys" or on the two lines after it.
pins() { git show "$1:$src" 2> /dev/null | awk 'tolower($0) ~ /phys/ { p = 3 } p > 0 { print; p-- }' | grep -oE '[0-9a-f]{64}' | sort -u; }
git rev-parse --verify --quiet "v0.2.0^{commit}" > /dev/null || acc_fail "no tag v0.2.0: the v0.2 close is the base of the physical pin"
new=$(pins "$s" | grep -vxF -e "$(git show "v0.2.0:$src" 2> /dev/null | grep -oE '[0-9a-f]{64}' | sort -u)" -e '' || true)
[ -n "$new" ] || acc_fail "$src at $s pins no physical hash that is new since v0.2.0: the physical hash is not pinned yet"
w="$ACC_WORK/settled-src"
git worktree remove --force "$w" > /dev/null 2>&1 || rm -rf "$w"
mkdir -p "$ACC_WORK"
git worktree add --detach "$w" "$s" > /dev/null 2>&1 || acc_fail "git worktree add of $s failed"
trap 'git worktree remove --force "$w" > /dev/null 2>&1 || true' EXIT
for t in tables_match_data_md frozen_ddl_hash; do
  out=$(cd "$w" && CARGO_TARGET_DIR="$ACC_WORK/settled-target" cargo test --locked -q -p bigbrotr-store "$t" 2>&1) \
    || { echo "$out" | tail -n 20 >&2; acc_fail "schema::$t failed"; }
  echo "$out" | grep -q 'test result: ok. [1-9]' || acc_fail "schema::$t did not run"
done
echo "$ACC_NAME: schema::tables_match_data_md and schema::frozen_ddl_hash pass at $s, physical pin $(echo "$new" | head -n 1)"
