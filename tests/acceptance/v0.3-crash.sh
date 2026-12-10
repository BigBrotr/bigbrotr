#!/bin/sh
# v0.3 exit, row 13 of docs/EXIT.md#v0.3: the crash drill (docs/spec/code.md#crash-drill), 20 cycles at 10 x live
# with the ClickHouse data on LazyFS, after the repair that maintain runs after an unclean stop (it rebuilds the
# marked insert days of each locator). Pass: `id_index` has a row for each acknowledged event: 0 locator gaps, in the
# summary line and in the id_index column of each of the 20 cycles ("covers ✓"). The v0.2 values stay: 20 of 20, each
# cycle lost unsynced bytes, 0 acknowledged epochs lost, 0 invariant violations.
# The summary line at v0.3 (code.md#crash-drill; the form "outside marked days" is v0.2 and fails here):
#   20 of 20 cycles · <n> acknowledged epochs · 0 lost · 0 locator gaps · 0 invariant violations
# tools/longrun job `crash` runs it; CRASH_LOG names its output, else this script runs it now.
set -eu
fail() { echo "v0.3-crash: $*" >&2; exit 1; }
[ -x tests/load/crash-drill ] || fail "tests/load/crash-drill does not exist yet (lane measure): not built, so not passed"
log=${CRASH_LOG:-}
if [ -z "$log" ]; then
  log=$(mktemp); trap 'rm -f "$log"' EXIT
  tests/load/crash-drill --cycles 20 > "$log" 2>&1 || { tail -n 20 "$log"; exit 1; }
fi
grep -Eq '20 of 20 cycles · [0-9,]+ acknowledged epochs · 0 lost · 0 locator gaps · (.* · )?0 invariant violations' "$log" \
  || fail "the summary line is not 20 of 20 cycles with 0 lost, 0 locator gaps after the repair, 0 violations"
grep -Eq 'acked_epochs_checked [1-9]' "$log" || fail "the drill checked no acknowledged epoch"
cycles=$(grep -Ec '^[0-9]+ +' "$log")
zero=$(grep -E '^[0-9]+ +' "$log" | grep -Ec ' 0(\.0+)? ?(B|kB|KB|MB) ' || true)
covers=$(grep -E '^[0-9]+ +' "$log" | grep -Ec 'covers ✓' || true)
{ [ "$cycles" -eq 20 ] && [ "$zero" -eq 0 ] && [ "$covers" -eq 20 ]; } \
  || fail "$cycles cycle lines, $zero with 0 bytes lost unsynced, $covers with id_index covers ✓ (want 20, 0, 20)"
