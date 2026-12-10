#!/bin/sh
# v0.3 exit, row 12 of docs/EXIT.md#v0.3: load test rows 6 and 7 (docs/spec/flow.md#load-test, harness in
# docs/spec/code.md#load-test), on the replay server. Pass values: docs/EXIT.md#load-test:
# - row 6, `id_index` rebuild at 10 x live: the row prints PASS and its live p95, and that p95 is at most 5 s;
# - row 7, ClickHouse data on an 8 GiB volume: the row prints PASS and each of its values, which the script checks
#   again from the numbers of the row: credit 0 within at most 2 ticks; each live subscription closed by the guard;
#   0 rejected inserts; `prune --before` frees space; resume under 60 s; the gaps return as `req` with row 0 passing.
# The report gives one line per row ("<row>  <test>  PASS|FAIL  <measures>", docs/spec/flow.md#load-test); the words
# of the measures of rows 6 and 7 are not fixed there, so the patterns below are this script's reading.
# tools/longrun job `loadtest` runs the harness; LOADTEST_LOG names its output (the run with rows 6 and 7), else this
# script runs `tests/load/run --rows 6,7` now.
set -eu
fail() { echo "v0.3-loadtest: $*" >&2; exit 1; }
[ -x tests/load/run ] || fail "tests/load/run does not exist yet (load test harness, lane measure): not built, so not passed"
log=${LOADTEST_LOG:-}
if [ -z "$log" ]; then
  log=$(mktemp); trap 'rm -f "$log"' EXIT
  tests/load/run --rows 6,7 > "$log" 2>&1 || { tail -n 20 "$log"; exit 1; }
fi
row() { grep -E "^(row )?$1 +" "$log" | grep -E ' (PASS|✓)( |$)' | grep -vE ' (FAIL|✗)( |$)' | head -n 1; }
r6=$(row 6); r7=$(row 7)
test -n "$r6" || { grep -E '^(row )?6 ' "$log" >&2; fail "row 6 does not print PASS"; }
test -n "$r7" || { grep -E '^(row )?7 ' "$log" >&2; fail "row 7 does not print PASS"; }
echo "$r6"; echo "$r7"

p95=$(echo "$r6" | sed -n 's/.*p95[^0-9]*\([0-9.]*\) *s.*/\1/p')
test -n "$p95" || fail "row 6 gives no live p95"
awk -v v="$p95" 'BEGIN { exit !(v <= 5) }' || fail "row 6: live p95 $p95 s (want at most 5 s)"

ticks=$(echo "$r7" | sed -n 's/.*credit 0 [^0-9]*\([0-9]*\) ticks\{0,1\}.*/\1/p')
{ test -n "$ticks" && [ "$ticks" -le 2 ]; } || fail "row 7: credit 0 not within 2 ticks (${ticks:-no value})"
echo "$r7" | grep -qiE 'live subscriptions? closed' || fail "row 7 does not say the guard closed each live subscription"
echo "$r7" | grep -qE '(^|[^0-9])0 (inserts )?rejected' || fail "row 7 does not give 0 rejected inserts"
echo "$r7" | grep -qiE 'prune --before[^·]*freed? [0-9]' || fail "row 7 does not give the space prune --before freed"
resume=$(echo "$r7" | sed -n 's/.*resume[^0-9]*\([0-9.]*\) *s.*/\1/p')
{ test -n "$resume" && awk -v v="$resume" 'BEGIN { exit !(v < 60) }'; } || fail "row 7: resume ${resume:-no value} s (want under 60 s)"
echo "$r7" | grep -qiE 'gaps?[^·]* req' || fail "row 7 does not say the gaps returned as req"
grep -Eq '^(row )?0 +completeness +PASS +0 missing · 0 extra' "$log" || fail "row 0 completeness is not 0 missing, 0 extra after row 7"
