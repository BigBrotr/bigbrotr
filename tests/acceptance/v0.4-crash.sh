#!/bin/sh
# v0.4 exit, row 9 of docs/EXIT.md#v0.4: the crash drill with the statistics (docs/spec/code.md#crash-drill), 20 cycles
# at 10 x live with the ClickHouse data on LazyFS and the job per insert day active. Pass:
# - 20 of 20 cycles; each cycle lost unsynced bytes; 0 acknowledged epochs lost; 0 locator gaps (the v0.3 row stays);
# - after maintain's repair, `author_kind` and `current` equal a rebuild: the statistics column of each of the 20
#   cycles reads "= rebuild ✓" and the summary line says 0 statistics differences;
# - `by_arrival` has a row for each acknowledged event: a line of the drill output that names by_arrival with 0
#   missing (code.md#crash-drill names the check, not its line: this pattern is this script's reading);
# - invariants 0.
# The summary line at v0.4 (code.md#crash-drill):
#   20 of 20 cycles · <n> acknowledged epochs · 0 lost · 0 locator gaps · 0 statistics differences · 0 invariant violations
# tools/longrun job `crash` runs it; CRASH_LOG names its output, else this script runs it now.
set -eu
fail() { echo "v0.4-crash: $*" >&2; exit 1; }
[ -x tests/load/crash-drill ] || fail "tests/load/crash-drill does not exist yet (lane measure): not built, so not passed"
log=${CRASH_LOG:-}
if [ -z "$log" ]; then
  log=$(mktemp); trap 'rm -f "$log"' EXIT
  tests/load/crash-drill --cycles 20 > "$log" 2>&1 || { tail -n 20 "$log"; exit 1; }
fi
grep -Eq '20 of 20 cycles · [0-9,]+ acknowledged epochs · 0 lost · 0 locator gaps · 0 statistics differences · 0 invariant violations' "$log" \
  || fail "the summary line is not 20 of 20 cycles with 0 lost, 0 locator gaps, 0 statistics differences, 0 violations"
grep -Eq 'acked_epochs_checked [1-9]' "$log" || fail "the drill checked no acknowledged epoch"
cycles=$(grep -Ec '^[0-9]+ +' "$log")
zero=$(grep -E '^[0-9]+ +' "$log" | grep -Ec ' 0(\.0+)? ?(B|kB|KB|MB) ' || true)
covers=$(grep -E '^[0-9]+ +' "$log" | grep -Ec 'covers ✓' || true)
stats=$(grep -E '^[0-9]+ +' "$log" | grep -Ec '= rebuild ✓' || true)
{ [ "$cycles" -eq 20 ] && [ "$zero" -eq 0 ] && [ "$covers" -eq 20 ] && [ "$stats" -eq 20 ]; } \
  || fail "$cycles cycle lines, $zero with 0 bytes lost unsynced, $covers with id_index covers ✓, $stats with statistics = rebuild ✓ (want 20, 0, 20, 20)"
{ grep -Eiq 'author_kind' "$log" && grep -Eiq '(^|[^_a-z])current([^_a-z]|$)' "$log"; } \
  || fail "the drill output does not name author_kind and current among the tables it compared with a rebuild"
grep -Ei 'by_arrival' "$log" | grep -Eq '(^|[^0-9])0 missing' \
  || fail "the drill output has no by_arrival line with 0 missing: a row for each acknowledged event is not shown"
