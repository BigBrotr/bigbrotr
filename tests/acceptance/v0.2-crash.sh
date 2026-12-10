#!/bin/sh
# v0.2 exit, row 3 of docs/EXIT.md#v0.2: the crash drill (docs/spec/code.md#crash-drill), 20 cycles at 10 x live with
# the ClickHouse data on LazyFS. Pass: 20 of 20 cycles; each cycle lost unsynced bytes above 0 (the drill really threw
# data away); 0 acknowledged epochs lost; every locator gap inside a day of `marked_day` (the repair that rebuilds those
# days is v0.3: docs/EXIT.md#v0.3 row 13); 0 invariant violations.
# The summary line, as code.md#crash-drill prints it at v0.2 (from v0.3 the field is "0 locator gaps"):
#   20 of 20 cycles · <n> acknowledged epochs · 0 lost · 0 locator gaps outside marked days · 0 invariant violations
# tools/longrun job `crash` runs it; CRASH_LOG names its output, else this script runs it now.
set -eu
if [ ! -x tests/load/crash-drill ]; then
  echo "v0.2-crash: tests/load/crash-drill does not exist yet (lane measure): not built, so not passed" >&2
  exit 1
fi
log=${CRASH_LOG:-}
if [ -z "$log" ]; then
  log=$(mktemp); trap 'rm -f "$log"' EXIT
  tests/load/crash-drill --cycles 20 > "$log" 2>&1 || { tail -n 20 "$log"; exit 1; }
fi
grep -Eq '20 of 20 cycles · [0-9,]+ acknowledged epochs · 0 lost · 0 locator gaps( outside marked days)? · (.* · )?0 invariant violations' "$log" \
  || { echo "v0.2-crash: the summary line is not 20 of 20 cycles with 0 lost, 0 gaps outside a marked day, 0 violations" >&2; exit 1; }
cycles=$(grep -Ec '^[0-9]+ +' "$log")
zero=$(grep -E '^[0-9]+ +' "$log" | grep -Ec ' 0(\.0+)? ?(B|kB|KB|MB) ' || true)
test "$cycles" -eq 20 && test "$zero" -eq 0 \
  || { echo "v0.2-crash: $cycles cycle lines, $zero with 0 bytes lost unsynced (want 20 and 0)" >&2; exit 1; }
