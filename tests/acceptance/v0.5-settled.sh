#!/bin/sh
# v0.5 exit, row 9 of docs/EXIT.md#v0.5: the census tables, `transitions` and `retention` are settled
# (docs/spec/data.md#freeze); they freeze at v1.0. The script judges the commit under test in a scratch worktree of it
# ($ACC_WORK/settled-v0.5, removed at the end; cargo builds into $ACC_WORK/settled-v0.5-target, kept for the next run).
# Pass:
# - the migrations of the commit create the eight tables: a CREATE TABLE bigbrotr.<t> in migrations/clickhouse/ for
#   rounds, checks, docs, certs, ip_info, alias_tests, transitions and retention (own grep, not the product);
# - schema::tables_match_data_md and schema::frozen_ddl_hash of bigbrotr-store pass on the commit;
# - "with these tables": with one column type of bigbrotr.transitions changed in the migrations only,
#   tables_match_data_md fails; the same for bigbrotr.alias_tests. So the test compares these tables;
# - "with their hash": with the same column type changed in the migrations and in docs/spec/data.md (so
#   tables_match_data_md has nothing to see), frozen_ddl_hash fails; the same for bigbrotr.alias_tests. So the pinned
#   hash covers these tables, pinned at the v0.5 close (a later change of a settled item updates the pin in its plan PR).
#   The changed column is the first column of the table in data.md with a type UInt8 to UInt64 (made one size wider,
#   UInt64 one size smaller); a failure counts only as the test's own failure (libtest "---- <test> stdout ----").
# No study gates this row: the studies run beside the build (ROADMAP.md, Studies).
# Tools: cargo, git, python3.
set -eu
ACC_NAME=v0.5-settled
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need cargo git python3
s=$(sha)
tables="rounds checks docs certs ip_info alias_tests transitions retention"
mig=$(git ls-tree --name-only "$s" migrations/clickhouse/ | grep '\.sql$' | while read -r p; do git show "$s:$p"; done)
[ -n "$mig" ] || acc_fail "the commit $s has no file in migrations/clickhouse/: not built, so not passed"
for t in $tables; do
  printf '%s\n' "$mig" | grep -Eiq "CREATE TABLE (IF NOT EXISTS )?\`?bigbrotr\`?\.\`?$t\`?[ (]" \
    || acc_fail "migrations/clickhouse/ of $s creates no table bigbrotr.$t: not built, so not passed"
done
for t in tables_match_data_md frozen_ddl_hash; do
  git grep -q "fn $t" "$s" -- crates/store/ || acc_fail "the test schema::$t does not exist yet (lane store): not built, so not passed"
done

w="$ACC_WORK/settled-v0.5"
export CARGO_TARGET_DIR="$ACC_WORK/settled-v0.5-target"
cleanup() { git worktree remove --force "$w" > /dev/null 2>&1 || rm -rf "$w"; git worktree prune > /dev/null 2>&1 || true; }
cleanup
mkdir -p "$ACC_WORK"
git worktree add -q --detach "$w" "$s" > /dev/null 2>&1 || acc_fail "git worktree add $w $s failed"
trap cleanup EXIT

# cargo_test NAME: run the test NAME of bigbrotr-store in the worktree; its output in $w/test.out.
cargo_test() { (cd "$w" && cargo test --locked -q -p bigbrotr-store "$1" > "$w/test.out" 2>&1); }
passes() {
  cargo_test "$1" || { tail -n 20 "$w/test.out" >&2; acc_fail "schema::$1 fails$2"; }
  grep -q 'test result: ok. [1-9]' "$w/test.out" || acc_fail "schema::$1 did not run$2"
}
fails() {  # fails TEST WHAT: TEST must fail by its own assertion on the changed worktree
  if cargo_test "$1"; then acc_fail "schema::$1 passes with $2: the row is not met"; fi
  grep -q -- "---- .*$1 stdout ----" "$w/test.out" || { tail -n 20 "$w/test.out" >&2; acc_fail "with $2, schema::$1 did not run to its own failure (build error?)"; }
}
# change TABLE WHERE: one column type of bigbrotr.TABLE changed in every migration that creates it, and with WHERE
# = both also in docs/spec/data.md; prints "<column> <old type> -> <new type>".
change() {
  (cd "$w" && python3 -I - "$1" "$2" migrations/clickhouse/*.sql <<'EOF'
import re, sys
table, where, migs = sys.argv[1], sys.argv[2], sys.argv[3:]
wider = {"UInt8": "UInt16", "UInt16": "UInt32", "UInt32": "UInt64", "UInt64": "UInt32"}
head = re.compile(r"CREATE\s+TABLE\s+(?:IF\s+NOT\s+EXISTS\s+)?`?bigbrotr`?\.`?%s`?\s*\(" % table, re.I)
def blocks(text):  # the column lists of the CREATE TABLE statements of the table: (start, end) of each
    for m in head.finditer(text):
        depth, i = 1, m.end()
        while depth and i < len(text):
            depth += {"(": 1, ")": -1}.get(text[i], 0); i += 1
        yield m.end(), i - 1
doc = open("docs/spec/data.md").read()
b = next(blocks(doc), None)
if b is None:
    sys.exit("docs/spec/data.md has no DDL of bigbrotr.%s" % table)
m = re.search(r"^\s*`?(\w+)`?\s+(UInt8|UInt16|UInt32|UInt64)\b(?!\()", doc[b[0]:b[1]], re.M)
if not m:
    sys.exit("bigbrotr.%s in docs/spec/data.md has no column of type UInt8 to UInt64" % table)
col, old = m.group(1), m.group(2)
pat = re.compile(r"^(\s*`?%s`?\s+)%s\b" % (col, old), re.M)
def edit(path):
    text, n, out, last = open(path).read(), 0, [], 0
    for s, e in blocks(text):
        new, k = pat.subn(r"\g<1>" + wider[old], text[s:e], count=1)
        out += [text[last:s], new]; last = e; n += k
    out.append(text[last:])
    if n:
        open(path, "w").write("".join(out))
    return n
if sum(edit(p) for p in migs) == 0:
    sys.exit("no migration has the column %s %s of bigbrotr.%s" % (col, old, table))
if where == "both" and edit("docs/spec/data.md") != 1:
    sys.exit("cannot change %s of bigbrotr.%s in docs/spec/data.md" % (col, table))
print("%s %s -> %s" % (col, old, wider[old]))
EOF
  )
}
restore() { (cd "$w" && git checkout -q -- . && git clean -qfd -- migrations docs) || acc_fail "cannot restore the worktree $w"; }

passes tables_match_data_md " on the commit"
passes frozen_ddl_hash " on the commit"
for t in transitions alias_tests; do
  c=$(change "$t" migrations) || acc_fail "cannot change a column of bigbrotr.$t in the migrations"
  fails tables_match_data_md "bigbrotr.$t changed in the migrations only ($c)"
  restore
  c=$(change "$t" both) || acc_fail "cannot change a column of bigbrotr.$t in the migrations and data.md"
  fails frozen_ddl_hash "bigbrotr.$t changed in the migrations and data.md ($c)"
  restore
  echo "$ACC_NAME: bigbrotr.$t ($c): tables_match_data_md fails on a change in the migrations only, frozen_ddl_hash on a change in both"
done
echo "$ACC_NAME: the migrations create the eight tables; schema::tables_match_data_md and schema::frozen_ddl_hash pass and cover transitions and alias_tests"
