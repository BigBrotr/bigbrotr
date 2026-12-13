#!/bin/sh
# v0.5 exit, row 9 of docs/EXIT.md#v0.5: the census tables, `transitions` and `retention` are settled
# (docs/spec/data.md#freeze); they freeze at v1.0. The script judges the commit under test in a scratch worktree of it
# ($ACC_WORK/settled-v0.5, removed at the end; cargo builds into $ACC_WORK/settled-v0.5-target, kept for the next run).
# Pass:
# - the migrations of the commit create the eight tables: a CREATE TABLE bigbrotr.<t> in migrations/clickhouse/ for
#   rounds, checks, docs, certs, ip_info, alias_tests, transitions and retention (own grep, not the product);
# - tables_match_data_md and frozen_ddl_hash of the test target schema of bigbrotr-store pass on the commit;
# - "with these tables": for each of the eight tables, with one column type changed in the migrations only,
#   tables_match_data_md fails. So the test compares every one of these tables;
# - "with their hash": for each of the eight tables, with the same column type changed in the migrations and in
#   docs/spec/data.md, tables_match_data_md passes (so the changed migrations apply and the DDL agrees) and
#   frozen_ddl_hash fails. So the pinned hash covers
#   every one of these tables, pinned at the v0.5 close (a later change of a settled item updates the pin in its plan
#   PR). The changed column is the first column of the table in data.md that only the census set holds (not a name of a
#   logical item settled at v0.2: relay ids, time units, ins, src, the event key, method; data.md#freeze) and whose type
#   has a change: UInt8 to UInt64 one size wider (UInt64 one size smaller), FixedString(N) to FixedString(N+1),
#   DateTime64(3) to DateTime64(6). So a failure of frozen_ddl_hash comes from the census hash.
# - Each test is the one test of the test target `schema` of bigbrotr-store (crates/store/tests/schema/,
#   docs/spec/code.md) whose path is <name> or <module>::<name>, from `cargo test -p bigbrotr-store --test schema --
#   --list` (libtest prints the paths relative to the target, with no "schema::"), and runs with --exact; a failure
#   counts only as the test's own failure (libtest "---- <path> stdout ----"). The text of that failure must name what
#   data.md#freeze says it names: for tables_match_data_md the changed table and the changed column; for
#   frozen_ddl_hash the pinned set that differs, by the word `census` (the name of the table or column is not enough,
#   because the logical (v0.2) or physical (v0.3) hash could also hold the table by mistake). A name counts as a word:
#   case is ignored, and the characters around it are not letters, digits or `/` (so `census_hash` and
#   `CENSUS_TABLES` name census; a file path such as `schema/census.rs` does not). It names no other of the three
#   set words `logical`, `physical`, `census` (data.md#freeze), so the text shows which hash failed.
# - A proxy: one column type per table is the only change. A hash that leaves out the keys, enum values or codecs of
#   these tables still passes here; the test itself (tables_match_data_md, data.md#freeze) must compare those.
# - The engines: the schema tests use TempDb on the engines of compose.yaml (docs/spec/code.md#integration). As the
#   commit's own tools/gate does, the script runs `docker compose up -d --wait --no-recreate clickhouse postgres` in the
#   scratch worktree (compose.yaml names the project bigbrotr-dev, so it finds the running dev engines and never
#   recreates them), sets BB_TEST_CLICKHOUSE and BB_TEST_POSTGRES to the defaults of that tools/gate unless they are
#   set, and asks ClickHouse for its version over that URL and PostgreSQL for `SELECT 1` (psql in its container, as
#   tools/gate does). Else it fails with "engines
#   not running".
# No study gates this row: the studies run beside the build (ROADMAP.md, Studies).
# Tools: cargo, git, python3, docker compose, curl.
set -eu
ACC_NAME=v0.5-settled
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need cargo git python3 "docker compose" curl
s=$(sha)
tables="rounds checks docs certs ip_info alias_tests transitions retention"
mig=$(git ls-tree --name-only "$s" migrations/clickhouse/ | grep '\.sql$' | while read -r p; do git show "$s:$p"; done)
[ -n "$mig" ] || acc_fail "the commit $s has no file in migrations/clickhouse/: not built, so not passed"
for t in $tables; do
  printf '%s\n' "$mig" | grep -Eiq "CREATE TABLE (IF NOT EXISTS )?\`?bigbrotr\`?\.\`?$t\`?[ (]" \
    || acc_fail "migrations/clickhouse/ of $s creates no table bigbrotr.$t: not built, so not passed"
done
for t in tables_match_data_md frozen_ddl_hash; do
  git grep -q "fn $t" "$s" -- crates/store/tests/ || acc_fail "the test $t of crates/store/tests/ does not exist yet (lane store): not built, so not passed"
done

w="$ACC_WORK/settled-v0.5"
export CARGO_TARGET_DIR="$ACC_WORK/settled-v0.5-target"
cleanup() { git worktree remove --force "$w" > /dev/null 2>&1 || rm -rf "$w"; git worktree prune > /dev/null 2>&1 || true; }
cleanup
mkdir -p "$ACC_WORK"
git worktree add -q --detach "$w" "$s" > /dev/null 2>&1 || acc_fail "git worktree add $w $s failed"
trap cleanup EXIT
# The engines of the tests, started and addressed as the commit's own tools/gate does.
for v in BB_TEST_CLICKHOUSE BB_TEST_POSTGRES; do
  eval "x=\${$v:-}"
  [ -n "$x" ] || x=$(sed -n "s/^export $v=\\\${$v:-\(.*\)}\$/\1/p" "$w/tools/gate")
  [ -n "$x" ] || acc_fail "tools/gate of $s sets no default for $v, and it is not set: engines not running"
  export "$v=$x"
done
(cd "$w" && docker compose up -d --wait --no-recreate clickhouse postgres > "$w/engines.out" 2>&1) \
  || { tail -n 5 "$w/engines.out" >&2; acc_fail "engines not running: docker compose up -d --wait --no-recreate clickhouse postgres failed in $w"; }
curl -sf "$BB_TEST_CLICKHOUSE/?query=SELECT%20version()" > /dev/null || acc_fail "engines not running: ClickHouse does not answer at BB_TEST_CLICKHOUSE"
(cd "$w" && docker compose exec -T postgres psql -U bigbrotr -d postgres -Atc 'SELECT 1' < /dev/null > /dev/null 2>&1) \
  || acc_fail "engines not running: PostgreSQL of compose.yaml does not answer"

# test_path NAME: the path of the one test NAME (or <module>::NAME) of the test target schema of bigbrotr-store.
test_path() {
  if ! (cd "$w" && cargo test --locked -q -p bigbrotr-store --test schema -- --list > "$w/list.out" 2> "$w/list.err"); then
    tail -n 20 "$w/list.err" >&2
    grep -q 'no test target named' "$w/list.err" && acc_fail "bigbrotr-store has no test target schema on $s: not built, so not passed"
    acc_fail "cargo test -p bigbrotr-store --test schema -- --list failed on $s"
  fi
  p=$(sed -n "s/^\(\([A-Za-z0-9_]*::\)*$1\): test\$/\1/p" "$w/list.out")
  [ -n "$p" ] || acc_fail "the test target schema of bigbrotr-store has no test $1 on $s: not built, so not passed"
  [ "$(printf '%s\n' "$p" | wc -l)" = 1 ] || acc_fail "the test target schema of bigbrotr-store has more than one test $1: $(echo "$p" | tr '\n' ' ')"
  echo "$p"
}
# cargo_test PATH: run exactly the test PATH of the target schema of bigbrotr-store in the worktree; output in $w/test.out.
cargo_test() { (cd "$w" && cargo test --locked -q -p bigbrotr-store --test schema -- --exact "$1" > "$w/test.out" 2>&1); }
passes() {
  cargo_test "$1" || { tail -n 20 "$w/test.out" >&2; acc_fail "$1 fails$2"; }
  grep -q 'test result: ok. [1-9]' "$w/test.out" || acc_fail "$1 did not run$2"
}
# fails PATH WHAT NAME...: the test PATH must fail by its own assertion on the changed worktree, and its failure text
# (libtest "---- <path> stdout ----" up to "failures:") must name every NAME as a word (`_` counts as a boundary), so
# a failure for another reason (a later migration that no longer applies) does not count.
fails() {
  p=$1; what=$2; shift 2
  if cargo_test "$p"; then acc_fail "$p passes with $what: the row is not met"; fi
  grep -qF -- "---- $p stdout ----" "$w/test.out" || { tail -n 20 "$w/test.out" >&2; acc_fail "with $what, $p did not run to its own failure (build error?)"; }
  awk -v h="---- $p stdout ----" '$0 == h { on = 1; next } on && /^failures:$/ { exit } on' "$w/test.out" > "$w/failure.txt"
  for n in "$@"; do
    grep -Eiq "(^|[^[:alnum:]/])$n([^[:alnum:]/]|\$)" "$w/failure.txt" \
      || { tail -n 20 "$w/test.out" >&2; acc_fail "with $what, $p fails, but its failure text does not name $n (data.md#freeze)"; }
  done
}
# change TABLE WHERE: one column type of bigbrotr.TABLE changed in every migration that creates it, and with WHERE
# = both also in docs/spec/data.md; prints "<column> <old type> -> <new type>".
change() {
  (cd "$w" && python3 -I - "$1" "$2" migrations/clickhouse/*.sql <<'EOF'
import re, sys
table, where, migs = sys.argv[1], sys.argv[2], sys.argv[3:]
wider = {"UInt8": "UInt16", "UInt16": "UInt32", "UInt32": "UInt64", "UInt64": "UInt32", "DateTime64(3)": "DateTime64(6)"}
# The names of logical items settled at v0.2 (data.md#freeze): never changed here, so only the census hash can fail.
logical = {"relay", "reference", "host", "created_at", "first_seen", "at", "ins", "src", "id", "kind", "pubkey", "method"}
def other(t):  # the changed type, or None
    f = re.fullmatch(r"FixedString\((\d+)\)", t)
    return "FixedString(%d)" % (int(f.group(1)) + 1) if f else wider.get(t)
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
cols = re.findall(r"^[ \t]*`?(\w+)`?[ \t]+(\w+(?:\([^()]*\))?)", doc[b[0]:b[1]], re.M)
pick = [(c, t) for c, t in cols if c not in logical and other(t)]
if not pick:
    sys.exit("bigbrotr.%s in docs/spec/data.md has no census column with a type to change" % table)
col, old = pick[0]
new = other(old)
pat = re.compile(r"^([ \t]*`?%s`?[ \t]+)%s(?![\w(])" % (col, re.escape(old)), re.M)
def edit(path):
    text, n, out, last = open(path).read(), 0, [], 0
    for s, e in blocks(text):
        part, k = pat.subn(lambda m: m.group(1) + new, text[s:e], count=1)
        out += [text[last:s], part]; last = e; n += k
    out.append(text[last:])
    if n:
        open(path, "w").write("".join(out))
    return n
if sum(edit(p) for p in migs) == 0:
    sys.exit("no migration has the column %s %s of bigbrotr.%s" % (col, old, table))
if where == "both" and edit("docs/spec/data.md") != 1:
    sys.exit("cannot change %s of bigbrotr.%s in docs/spec/data.md" % (col, table))
print("%s %s -> %s" % (col, old, new))
EOF
  )
}
restore() { (cd "$w" && git checkout -q -- . && git clean -qfd -- migrations docs) || acc_fail "cannot restore the worktree $w"; }

match=$(test_path tables_match_data_md)
hash=$(test_path frozen_ddl_hash)
passes "$match" " on the commit"
passes "$hash" " on the commit"
for t in $tables; do
  c=$(change "$t" migrations) || acc_fail "cannot change a column of bigbrotr.$t in the migrations"
  fails "$match" "bigbrotr.$t changed in the migrations only ($c)" "$t" "${c%% *}"
  restore
  c=$(change "$t" both) || acc_fail "cannot change a column of bigbrotr.$t in the migrations and data.md"
  # The changed migrations still apply and agree with data.md, so the failure below is the hash's own comparison.
  passes "$match" " with bigbrotr.$t changed in the migrations and data.md ($c): the changed migrations must apply"
  fails "$hash" "bigbrotr.$t changed in the migrations and data.md ($c)" census
  # The census pin and no other: data.md#freeze, the failure names no other of the three set words.
  ! grep -Eiq "(^|[^[:alnum:]/])(logical|physical)([^[:alnum:]/]|\$)" "$w/failure.txt" \
    || acc_fail "with bigbrotr.$t changed ($c), $hash fails, but its failure text names logical or physical too (data.md#freeze)"
  restore
  echo "$ACC_NAME: bigbrotr.$t ($c): $match fails on a change in the migrations only; on a change in both, $match passes and $hash fails"
done
echo "$ACC_NAME: the migrations create the eight tables; $match and $hash pass and cover all eight"
