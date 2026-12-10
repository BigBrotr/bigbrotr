#!/bin/sh
# v0.4 exit, row 9 of docs/EXIT.md#v0.4: the crash drill with the statistics (docs/spec/code.md#crash-drill), 20 cycles
# at 10 x live. The script reads the newest crash-drill/1 report of `tests/load/crash-drill --cycles 20` with the code
# under test (docs/spec/code.md#load-report; tools/longrun job `crash`), else it runs the drill now. Pass, from the
# fields of crash-drill/1:
# - 20 of 20 cycles; each cycle lost unsynced bytes (above 0); 0 acknowledged epochs lost (present equals acked);
#   0 locator gaps (docs/EXIT.md#v0.3 row 13 stays);
# - after maintain's repair every statistics table equals a rebuild: statistics_differences 0 in each cycle, and
#   statistics_tables names author_kind and current;
# - by_arrival has a row for each acknowledged event: by_arrival_gaps 0 in each cycle;
# - invariants 0 in each cycle.
# Tools: jq, git.
set -eu
ACC_NAME=v0.4-crash
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need jq git
f=$(report crash-drill "--cycles 20")
[ "$(jq -r .format "$f")" = crash-drill/1 ] || acc_fail "$f is not crash-drill/1"
check "$(jq '.cycles | length' "$f")" == 20 "cycles in $f"
for c in 'select((.lost_unsynced_bytes // 0) <= 0)|lost no unsynced bytes' \
         'select(.present_epochs != .acked_epochs)|lost an acknowledged epoch' \
         'select(.locator_gaps != 0)|have a locator gap' \
         'select(.statistics_differences != 0)|have a statistics table that differs from its rebuild' \
         'select(.by_arrival_gaps != 0)|have an acknowledged event without its by_arrival row' \
         'select(.invariants != 0)|have an invariant violation'; do
  check "$(jq "[.cycles[] | ${c%%|*}] | length" "$f")" == 0 "cycles that ${c#*|}"
done
for t in author_kind current; do
  jq -e --arg t "$t" '.statistics_tables | index($t) != null' "$f" > /dev/null || acc_fail "$f: statistics_tables does not name $t"
done
echo "$ACC_NAME: 20 of 20 cycles pass in $f"
