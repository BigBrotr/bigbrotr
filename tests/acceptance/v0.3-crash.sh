#!/bin/sh
# v0.3 exit, row 13 of docs/EXIT.md#v0.3: the crash drill (docs/spec/code.md#crash-drill), 20 cycles at 10 x live with
# the ClickHouse data on LazyFS, after the repair that maintain runs after an unclean stop. Pass: `id_index` has a row
# for each acknowledged event: 0 locator gaps (`locator_gaps` 0 in each of the 20 cycles), read after maintain's
# repair: in each cycle `marked_days` (the insert days collect marked after the stop) is above 0, since the stop is
# unclean, and `repaired_days` (of those, the days the repair rebuilt before the gaps were read) equals it
# (docs/spec/code.md#load-report, crash-drill/1). The script also checks that each cycle was an unclean stop and kept
# its acknowledged epochs, as v0.2-crash.sh does: each cycle lost unsynced bytes (above 0), reports `acked_epochs`
# and `present_epochs` as numbers, and has each acknowledged epoch present; the 20 cycles acknowledged at least one
# epoch.
# The script reads the newest crash-drill/1 report of `tests/load/crash-drill --cycles 20` with the code under test
# (tools/longrun job `crash`, docs/spec/code.md#load-report), else it runs the drill now.
# Tools: jq, git.
set -eu
ACC_NAME=v0.3-crash
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need jq git
f=$(report crash-drill "--cycles 20")
[ "$(jq -r .format "$f")" = crash-drill/1 ] || acc_fail "$f is not crash-drill/1"
check "$(jq '.cycles | length' "$f")" == 20 "cycles in $f"
check "$(jq '[.cycles[] | select((.lost_unsynced_bytes // 0) <= 0)] | length' "$f")" == 0 "cycles that lost no unsynced bytes (no unclean stop)"
check "$(jq '[.cycles[] | select((.acked_epochs | type) != "number" or (.present_epochs | type) != "number")] | length' "$f")" == 0 \
  "cycles with no number in acked_epochs or present_epochs"
check "$(jq '[.cycles[].acked_epochs] | add' "$f")" ">" 0 "acknowledged epochs checked over the 20 cycles"
# Not a clause of row 13: a validity check of the drill (an acknowledged epoch lost means the drill broke the record).
check "$(jq '[.cycles[] | select(.present_epochs != .acked_epochs)] | length' "$f")" == 0 "cycles with an acknowledged epoch lost"
check "$(jq '[.cycles[] | select((.marked_days | type) != "number" or .marked_days <= 0)] | length' "$f")" == 0 \
  "cycles with no number above 0 in marked_days (an unclean stop marks insert days)"
check "$(jq '[.cycles[] | select((.repaired_days | type) != "number" or .repaired_days != .marked_days)] | length' "$f")" == 0 \
  "cycles whose repaired_days differ from marked_days (maintain's repair did not rebuild every marked day before the gaps were read)"
check "$(jq '[.cycles[] | select(.locator_gaps != 0)] | length' "$f")" == 0 "cycles with a locator gap after the repair"
echo "$ACC_NAME: 20 of 20 cycles with 0 locator gaps in $f"
