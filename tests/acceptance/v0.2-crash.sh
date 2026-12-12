#!/bin/sh
# v0.2 exit, row 3 of docs/EXIT.md#v0.2: the crash drill (docs/spec/code.md#crash-drill), 20 cycles at 10 x live with
# the ClickHouse data on LazyFS. Pass: 20 of 20 cycles; each cycle lost unsynced bytes (above 0: the drill really threw
# data away); 0 acknowledged epochs lost (each acknowledged epoch present; each cycle reports both counts as
# numbers, and the 20 cycles acknowledged at least one epoch, so the check is not empty); every locator gap inside a day of
# `marked_day` (the repair is v0.3: docs/EXIT.md#v0.3 row 13); 0 invariant violations.
# The script reads the newest crash-drill/1 report of `tests/load/crash-drill --cycles 20` with the code under test
# (tools/longrun job `crash`), else it runs the drill now.
# Tools: jq, git.
set -eu
ACC_NAME=v0.2-crash
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need jq git
f=$(report crash-drill "--cycles 20")
[ "$(jq -r .format "$f")" = crash-drill/1 ] || acc_fail "$f is not crash-drill/1"
check "$(jq '.cycles | length' "$f")" == 20 "cycles in $f"
check "$(jq '[.cycles[] | select((.lost_unsynced_bytes // 0) <= 0)] | length' "$f")" == 0 "cycles that lost no unsynced bytes"
check "$(jq '[.cycles[] | select((.acked_epochs | type) != "number" or (.present_epochs | type) != "number")] | length' "$f")" == 0 \
  "cycles with no number in acked_epochs or present_epochs"
check "$(jq '[.cycles[].acked_epochs] | add' "$f")" ">" 0 "acknowledged epochs checked over the 20 cycles"
check "$(jq '[.cycles[] | select(.present_epochs != .acked_epochs)] | length' "$f")" == 0 "cycles with an acknowledged epoch lost"
check "$(jq '[.cycles[] | select(.locator_gaps_outside_marked != 0)] | length' "$f")" == 0 "cycles with a locator gap outside a marked day"
check "$(jq '[.cycles[] | select(.invariants != 0)] | length' "$f")" == 0 "cycles with an invariant violation"
echo "$ACC_NAME: 20 of 20 cycles pass in $f"
