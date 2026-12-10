#!/bin/sh
# v0.3 exit, row 13 of docs/EXIT.md#v0.3: the crash drill (docs/spec/code.md#crash-drill), 20 cycles at 10 x live with
# the ClickHouse data on LazyFS, after the repair that maintain runs after an unclean stop. Pass: `id_index` has a row
# for each acknowledged event: 0 locator gaps (`locator_gaps` 0 in each of the 20 cycles).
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
check "$(jq '[.cycles[].acked_epochs] | add' "$f")" ">" 0 "acknowledged epochs checked over the 20 cycles"
check "$(jq '[.cycles[] | select(.locator_gaps != 0)] | length' "$f")" == 0 "cycles with a locator gap after the repair"
echo "$ACC_NAME: 20 of 20 cycles with 0 locator gaps in $f"
