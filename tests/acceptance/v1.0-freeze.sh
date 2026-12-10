#!/bin/sh
# v1.0 exit, row 16 of docs/EXIT.md#v1.0: the freeze (docs/spec/data.md#freeze). Pass:
# - the tests schema::tables_match_data_md and schema::frozen_ddl_hash of bigbrotr-store pass on the tag: HEAD is the
#   commit of TAG (default v1.0.0); while the tag does not exist, HEAD is judged as the commit to tag, and the script
#   says so;
# - the three pinned SHA-256 values (logical, physical, census) were pinned at the v0.2, v0.3 and v0.5 closes or by a
#   later plan PR: the file that holds `fn frozen_ddl_hash` holds at least 1, 2 and 3 values of 64 hex digits at the
#   tags v0.2.0, v0.3.0 and v0.5.0, exactly 3 at the tag, and every commit after v0.2.0 that removes a pinned value
#   from that file also changes DECISIONS.md (a plan PR has its DECISIONS.md row, docs/spec/data.md#freeze);
# - rows 1 to 8 ran on that DDL: each run or report of rows 1 to 8 prints the commit of the build it judged, and the
#   operator gives these commits in ROW_COMMITS ("1=<sha> 2=<sha> ... 8=<sha>"); for each row, no file of migrations/
#   changed between its commit and the tag (`git diff --stat <commit>..<tag> -- migrations/` empty).
# Tools: cargo, git.
set -eu
TAG=${TAG:-v1.0.0}
ROW_COMMITS=${ROW_COMMITS:-}
name=v1.0-freeze
fail() { echo "$name: $*" >&2; exit 1; }

for t in tables_match_data_md frozen_ddl_hash; do
  grep -rqs "fn $t" crates/store/ || fail "the test schema::$t does not exist yet (lane store): not built, so not passed"
done
[ -d migrations ] || fail "migrations/ does not exist yet (lane store-schema): no DDL to freeze, so not passed"
if git rev-parse -q --verify "refs/tags/$TAG^{commit}" > /dev/null; then
  ref=$TAG
  [ "$(git rev-parse HEAD)" = "$(git rev-parse "$TAG^{commit}")" ] || fail "HEAD is not the commit of $TAG: check out the tag"
else
  ref=$(git rev-parse HEAD); echo "$name: the tag $TAG does not exist yet: HEAD $ref is judged as the commit to tag"
fi
echo "$name: judged commit $(git rev-parse "$ref^{commit}")"

# The tests, on this checkout.
for t in tables_match_data_md frozen_ddl_hash; do
  out=$(cargo test --locked -q -p bigbrotr-store "$t" 2>&1) || { echo "$out" | tail -n 20; fail "schema::$t fails"; }
  echo "$out" | grep -q 'test result: ok. [1-9]' || fail "schema::$t did not run"
done

# The pinned values: when each was pinned, and every later change by a plan PR.
pins() { git show "$1:$2" 2> /dev/null | grep -oE '\b[0-9a-f]{64}\b' | sort -u; }
pinfile() { git grep -l 'fn frozen_ddl_hash' "$1" -- crates/store/ 2> /dev/null | head -n 1 | sed "s/^$1://"; }
for pair in v0.2.0:1 v0.3.0:2 v0.5.0:3; do
  t=${pair%:*} want=${pair#*:}
  git rev-parse -q --verify "refs/tags/$t^{commit}" > /dev/null || fail "no tag $t: the pin of its close cannot be read"
  f=$(pinfile "$t"); [ -n "$f" ] || fail "no file with fn frozen_ddl_hash at $t: nothing was pinned at that close"
  n=$(pins "$t" "$f" | grep -c . || true)
  [ "$n" -ge "$want" ] || fail "the file $f holds $n pinned values at $t, under $want"
done
f=$(pinfile "$ref"); n=$(pins "$ref" "$f" | grep -c . || true)
[ "$n" = 3 ] || fail "the file $f holds $n pinned values at $ref, not 3 (logical, physical, census)"
tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
for c in $(git rev-list v0.2.0.."$ref" -- "$f"); do
  pins "$c^" "$f" > "$tmp/before"; pins "$c" "$f" > "$tmp/after"
  gone=$(comm -23 "$tmp/before" "$tmp/after")
  [ -z "$gone" ] && continue
  git show --name-only --format= "$c" | grep -qx DECISIONS.md \
    || fail "commit $c changes a pinned value of $f without a DECISIONS.md row: not a plan PR"
  echo "$name: pinned value changed by the plan PR $c"
done
echo "$name: pins: $(pins "$ref" "$f" | grep -c .) values in $f, pinned at the v0.2, v0.3 and v0.5 closes or by a plan PR"

# Rows 1 to 8 ran on this DDL.
[ -n "$ROW_COMMITS" ] || fail "ROW_COMMITS is not set: give the commit that each of rows 1 to 8 printed (\"1=<sha> ... 8=<sha>\")"
for row in 1 2 3 4 5 6 7 8; do
  c=$(echo "$ROW_COMMITS" | tr ' ' '\n' | sed -n "s/^$row=//p" | head -n 1)
  [ -n "$c" ] || fail "ROW_COMMITS names no commit for row $row"
  git cat-file -e "$c^{commit}" 2> /dev/null || fail "row $row: $c is not a commit of this repository"
  stat=$(git diff --stat "$c" "$ref" -- migrations/)
  [ -z "$stat" ] || { echo "$stat" >&2; fail "row $row ran on $c, and migrations/ changed since: it did not run on the frozen DDL"; }
  echo "$name: row $row ran on $c: migrations/ unchanged to $ref"
done
