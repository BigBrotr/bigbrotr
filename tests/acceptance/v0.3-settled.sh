#!/bin/sh
# v0.3 exit, row 8 of docs/EXIT.md#v0.3: the physical layout is settled (docs/spec/data.md#freeze); it freezes at v1.0.
# The script judges the commit under test in a scratch worktree of it ($ACC_WORK/settled-v0.3, removed at the end;
# cargo builds into $ACC_WORK/settled-v0.3-target, kept for the next run). Pass:
# - tables_match_data_md and frozen_ddl_hash of the test target schema of bigbrotr-store pass on the commit;
# - "the physical hash, pinned at this close": for each physical item below, changed in the migrations and in the DDL
#   of docs/spec/data.md alike (so tables_match_data_md has nothing to see), frozen_ddl_hash fails, and its failure
#   text names the pinned set that differs by the word `physical` (data.md#freeze). The items are those that
#   data.md#freeze settles at the v0.3 close (partition granularity, fsync policy, codecs, index granularity):
#   - a codec of each of events, sightings, sessions and samples: the first column of the table in data.md with a
#     ZSTD(n) codec gets ZSTD(n+1);
#   - the index granularity of events, sightings and sessions: index_granularity = N becomes 2N (a table with no
#     index_granularity has the engine default 8192 and gets index_granularity = 16384);
#   - the fsync policy of each synced table settled at v0.3 (data.md#freeze: record, statistics, derived_state,
#     by_arrival; read as every table of data.md with fsync_part_directory = 1 that a migration of the commit creates,
#     less the tables with their own settle time: the census tables of data.md#census-tables, `transitions` and
#     `retention`, settled at the v0.5 close and pinned in the `census` hash, and the ledger `schema_migrations`, in
#     no group of the fsync policy): fsync_part_directory = 1 becomes 0;
#   - the partition granularity of events, sightings and samples: toYYYYMM( becomes toYYYYMMDD(;
#   - the columns and key of samples (data.md#freeze: "samples: columns, key, partition, codecs", settled at the v0.3
#     close, so in the physical pin, the only pin of that close): a column type of samples changed as below.
#   A codec, a granularity or a setting is not a logical item, so only the physical hash can see the change;
# - "the right test fails for the right reason" (data.md#freeze): with one column type of events and one of samples
#   changed in the migrations only, tables_match_data_md fails, and its failure text names the table and the column.
#   The changed column is the first column of the table in data.md whose type has a change: UInt8 to UInt64 one size
#   wider (UInt64 one size smaller), FixedString(N) to FixedString(N+1), DateTime64(3) to DateTime64(6).
# - Each test is the one test of the test target `schema` of bigbrotr-store (crates/store/tests/schema/,
#   docs/spec/code.md) whose path is <name> or <module>::<name>, from `cargo test -p bigbrotr-store --test schema --
#   --list` (libtest prints the paths relative to the target, with no "schema::"), and runs with --exact; a failure
#   counts only as the test's own failure (libtest "---- <path> stdout ----"). A name counts as a word: case is
#   ignored, and the characters around it are not letters, digits or `/` (so `physical_hash` and `PHYSICAL` name
#   physical; a file path such as `schema/physical.rs` does not).
# Tools: cargo, git, python3, docker, docker compose, curl.
set -eu
ACC_NAME=v0.3-settled
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need cargo git python3 docker "docker compose" curl
s=$(sha)
git ls-tree --name-only "$s" migrations/clickhouse/ | grep -q '\.sql$' \
  || acc_fail "the commit $s has no file in migrations/clickhouse/: not built, so not passed"
for t in tables_match_data_md frozen_ddl_hash; do
  git grep -q "fn $t" "$s" -- crates/store/tests/ || acc_fail "the test $t of crates/store/tests/ does not exist yet (lane store): not built, so not passed"
done

w="$ACC_WORK/settled-v0.3"
export CARGO_TARGET_DIR="$ACC_WORK/settled-v0.3-target"
# The engines of the tests (docs/spec/code.md#integration): clickhouse and postgres of the commit's compose.yaml, in a
# scratch Compose project of their own, with ports that Docker picks on 127.0.0.1; removed with their volumes at the end.
proj=acc-settled-v0-3
ov="$ACC_WORK/settled-v0.3.override.yaml"
dc() { docker compose -p "$proj" --project-directory "$w" -f "$w/compose.yaml" -f "$ov" "$@"; }
cleanup() {
  [ -f "$w/compose.yaml" ] && [ -f "$ov" ] && { dc down -v --remove-orphans > /dev/null 2>&1 || true; }
  git worktree remove --force "$w" > /dev/null 2>&1 || rm -rf "$w"; git worktree prune > /dev/null 2>&1 || true
}
mkdir -p "$ACC_WORK"
printf '%s\n' 'services:' '  clickhouse: {ports: !override ["127.0.0.1::8123"]}' '  postgres: {ports: !override ["127.0.0.1::5432"]}' > "$ov"
cleanup
git worktree add -q --detach "$w" "$s" > /dev/null 2>&1 || acc_fail "git worktree add $w $s failed"
trap cleanup EXIT
# The test variables as the commit's own tools/gate sets them (its defaults), with the host and port of the scratch engines.
def() { git show "$s:tools/gate" 2> /dev/null | sed -n "s/^export $1=\${$1:-\(.*\)}\$/\1/p" | head -n 1; }
chu=$(def BB_TEST_CLICKHOUSE); pgu=$(def BB_TEST_POSTGRES)
{ [ -n "$chu" ] && [ -n "$pgu" ]; } || acc_fail "tools/gate of $s sets no default BB_TEST_CLICKHOUSE and BB_TEST_POSTGRES"
dc up -d --wait clickhouse postgres > "$ACC_WORK/settled-v0.3.engines.log" 2>&1 \
  || { tail -n 20 "$ACC_WORK/settled-v0.3.engines.log" >&2; acc_fail "engines not running: clickhouse and postgres of $s did not start"; }
chp=$(dc port clickhouse 8123 | sed -n 's/.*:\([0-9]*\)$/\1/p'); pgp=$(dc port postgres 5432 | sed -n 's/.*:\([0-9]*\)$/\1/p')
{ [ -n "$chp" ] && [ -n "$pgp" ]; } || acc_fail "engines not running: no port of clickhouse or postgres"
BB_TEST_CLICKHOUSE=$(echo "$chu" | sed "s/@[^/]*/@127.0.0.1:$chp/"); BB_TEST_POSTGRES=$(echo "$pgu" | sed "s/@[^/]*/@127.0.0.1:$pgp/")
export BB_TEST_CLICKHOUSE BB_TEST_POSTGRES RUST_TEST_THREADS=8
curl -sf "$BB_TEST_CLICKHOUSE/?query=SELECT%201" > /dev/null || acc_fail "engines not running: ClickHouse does not answer at 127.0.0.1:$chp"
dc exec -T postgres pg_isready -q > /dev/null 2>&1 || acc_fail "engines not running: PostgreSQL does not answer"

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
# change ITEM TABLE WHERE: one item of bigbrotr.TABLE changed in every migration that creates the table, and with
# WHERE = both also in the DDL of docs/spec/data.md. ITEM: type (a column type), codec (ZSTD(n) to ZSTD(n+1) on the
# first column with a ZSTD codec in data.md), granularity (index_granularity doubled), fsync (fsync_part_directory 1
# to 0) or partition (toYYYYMM( to toYYYYMMDD(). Prints what changed; the column name is the first word for type.
change() {
  (cd "$w" && python3 -I - "$1" "$2" "$3" migrations/clickhouse/*.sql <<'EOF'
import re, sys
item, table, where, migs = sys.argv[1], sys.argv[2], sys.argv[3], sys.argv[4:]
wider = {"UInt8": "UInt16", "UInt16": "UInt32", "UInt32": "UInt64", "UInt64": "UInt32", "DateTime64(3)": "DateTime64(6)"}
def other(t):  # the changed type, or None
    f = re.fullmatch(r"FixedString\((\d+)\)", t)
    return "FixedString(%d)" % (int(f.group(1)) + 1) if f else wider.get(t)
head = re.compile(r"CREATE\s+TABLE\s+(?:IF\s+NOT\s+EXISTS\s+)?`?bigbrotr`?\.`?%s`?\s*\(" % table, re.I)
def blocks(text):  # (start, end) of the column list and end of the statement (the next ';') of each CREATE TABLE
    for m in head.finditer(text):
        depth, i = 1, m.end()
        while depth and i < len(text):
            depth += {"(": 1, ")": -1}.get(text[i], 0); i += 1
        semi = text.find(";", i)
        yield m.end(), i - 1, (semi if semi >= 0 else len(text))
doc = open("docs/spec/data.md").read()
b = next(blocks(doc), None)
if b is None:
    sys.exit("docs/spec/data.md has no DDL of bigbrotr.%s" % table)
cols = doc[b[0]:b[1]]
if item == "type":
    pick = [(c, t) for c, t in re.findall(r"^[ \t]*`?(\w+)`?[ \t]+(\w+(?:\([^()]*\))?)", cols, re.M) if other(t)]
    if not pick:
        sys.exit("bigbrotr.%s in docs/spec/data.md has no column with a type to change" % table)
    col, old = pick[0]
    pat, new, part, what = re.compile(r"^([ \t]*`?%s`?[ \t]+)%s(?![\w(])" % (col, re.escape(old)), re.M), other(old), 0, \
        "%s %s -> %s" % (col, old, other(old))
    rep = lambda m: m.group(1) + new
elif item == "codec":
    m = re.search(r"^[ \t]*`?(\w+)`?[ \t]+[^\n]*?CODEC\([^\n]*?ZSTD\((\d+)\)", cols, re.M)
    if not m:
        sys.exit("bigbrotr.%s in docs/spec/data.md has no column with a ZSTD codec" % table)
    col, n = m.group(1), int(m.group(2))
    pat, part, what = re.compile(r"^([ \t]*`?%s`?[ \t]+[^\n]*?CODEC\([^\n]*?ZSTD\()%d\)" % (col, n), re.M), 0, \
        "codec of %s ZSTD(%d) -> ZSTD(%d)" % (col, n, n + 1)
    rep = lambda m: "%s%d)" % (m.group(1), n + 1)
elif item == "granularity":
    # index_granularity = N becomes 2N; a table with no index_granularity has the engine default 8192, so it gets
    # index_granularity = 16384 as the first setting.
    gran = re.compile(r"(\bindex_granularity\s*=\s*)(\d+)")
    pat, part, what = gran, 1, "index_granularity doubled (8192 when not set)"
    rep = lambda m: "%s%d" % (m.group(1), 2 * int(m.group(2)))
    unset = (re.compile(r"(\bSETTINGS\s+)"), lambda m: m.group(1) + "index_granularity = 16384, ")
elif item == "fsync":
    pat, part, what = re.compile(r"(\bfsync_part_directory\s*=\s*)1\b"), 1, "fsync_part_directory 1 -> 0"
    rep = lambda m: m.group(1) + "0"
elif item == "partition":
    pat, part, what = re.compile(r"\btoYYYYMM\("), 1, "partition toYYYYMM -> toYYYYMMDD"
    rep = lambda m: "toYYYYMMDD("
else:
    sys.exit("unknown item %s" % item)
def edit(path):
    text, n, out, last = open(path).read(), 0, [], 0
    for s, e, end in blocks(text):
        a, z = (s, e) if part == 0 else (e, end)
        p, r = pat, rep
        if item == "granularity" and not gran.search(text[a:z]):
            p, r = unset
        new_part, k = p.subn(r, text[a:z], count=1)
        out += [text[last:a], new_part]; last = z; n += k
    out.append(text[last:])
    if n:
        open(path, "w").write("".join(out))
    return n
if sum(edit(p) for p in migs) == 0:
    sys.exit("no migration of bigbrotr.%s has the item to change (%s)" % (table, what))
if where == "both" and edit("docs/spec/data.md") != 1:
    sys.exit("cannot change bigbrotr.%s in docs/spec/data.md (%s)" % (table, what))
print(what)
EOF
  )
}
restore() { (cd "$w" && git checkout -q -- . && git clean -qfd -- migrations docs) || acc_fail "cannot restore the worktree $w"; }

match=$(test_path tables_match_data_md)
hash=$(test_path frozen_ddl_hash)
passes "$match" " on the commit"
passes "$hash" " on the commit"
# The synced tables (data.md#freeze, fsync policy): every table of data.md whose DDL has fsync_part_directory = 1 and
# that a migration of the commit creates (a table of a later stage is not built yet).
synced=$(cd "$w" && python3 -I - migrations/clickhouse/*.sql <<'PY'
import re, sys
nc = lambda text: re.sub(r"--[^\n]*", "", text)   # without SQL comments: a comment may hold a ';'
doc = nc(open("docs/spec/data.md").read())
migs = nc("".join(open(p).read() for p in sys.argv[1:]))
# The tables with their own settle time (data.md#freeze): the census tables (the DDL of data.md#census-tables, up to
# the next anchor), transitions and retention; and the ledger, in no group of the fsync policy.
a = doc.index('<a id="census-tables"></a>')
z = doc.find("<a id=", a + 1)
own = set(re.findall(r"CREATE TABLE bigbrotr\.(\w+)", doc[a:z if z > 0 else len(doc)])) | {"transitions", "retention", "schema_migrations"}
if not {"rounds", "checks"} <= own:
    sys.exit("docs/spec/data.md#census-tables has no DDL of rounds and checks")
for m in re.finditer(r"CREATE TABLE bigbrotr\.(\w+) \((.*?);", doc, re.S):
    t = m.group(1)
    if t not in own and re.search(r"\bfsync_part_directory\s*=\s*1\b", m.group(2)) and \
            re.search(r"CREATE\s+TABLE\s+(?:IF\s+NOT\s+EXISTS\s+)?`?bigbrotr`?\.`?%s`?\s*\(" % t, migs, re.I):
        print(t)
PY
) || acc_fail "cannot read the synced tables of docs/spec/data.md"
echo "$synced" | grep -qx events || acc_fail "no synced table events in docs/spec/data.md and the migrations"
items="codec events
codec sightings
codec sessions
codec samples
granularity events
granularity sightings
granularity sessions
partition events
partition sightings
partition samples
type samples
$(echo "$synced" | sed 's/^/fsync /')"
echo "$items" | while read -r it; do
  # shellcheck disable=SC2086 # ITEM TABLE are two words
  c=$(change $it both) || acc_fail "cannot change the $it in the migrations and data.md"
  fails "$hash" "bigbrotr.${it#* } changed in the migrations and data.md ($c)" physical
  # The physical pin and no other: a text that names logical or census too does not show which hash failed.
  ! grep -Eiq "(^|[^[:alnum:]/])(logical|census)([^[:alnum:]/]|\$)" "$w/failure.txt" \
    || acc_fail "with bigbrotr.${it#* } changed ($c), $hash fails, but its failure text names logical or census too (data.md#freeze)"
  restore
  echo "$ACC_NAME: bigbrotr.${it#* } ($c): $hash fails and names physical"
done || exit 1
for t in events samples; do
  c=$(change type "$t" migrations) || acc_fail "cannot change a column type of bigbrotr.$t in the migrations"
  fails "$match" "bigbrotr.$t changed in the migrations only ($c)" "$t" "${c%% *}"
  restore
  echo "$ACC_NAME: bigbrotr.$t ($c): $match fails and names the table and the column"
done
echo "$ACC_NAME: $match and $hash pass at $s; the physical hash is pinned over codecs, index granularity, fsync and partition (the items above)"
