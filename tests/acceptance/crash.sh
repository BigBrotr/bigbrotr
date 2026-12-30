#!/bin/sh
# Does an acknowledged epoch survive a crash? 20 cycles of the crash drill (docs/spec/code.md#crash-drill), about 2 h,
# then the power-cut test (docs/spec/code.md#power-cut).
#   sh tests/acceptance/crash.sh [REPORT]   with REPORT: judge this report of the drill alone
# BB_CORPUS names the copy of the test corpus that the drill reads (tests/load/crash-drill).
# Tools: jq, git, docker.
set -eu
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need jq git docker

f=${1:-}
[ -n "$f" ] || f=$(harness crash-drill tests/load/crash-drill --cycles 20) || exit 1
[ "$(jq -r .format "$f")" = crash-drill/1 ] || acc_fail "$f is not crash-drill/1"
check "$(jq '.cycles | length' "$f")" == 20 "cycles in $f"
while IFS='|' read -r bad text; do
  check "$(jq "[.cycles[] | select($bad)] | length" "$f")" == 0 "cycles that $text"
done <<'END'
(.lost_unsynced_bytes // 0) <= 0|lost no unsynced bytes, so were no crash
(.cold_bytes_max // 0) <= 0|held no cold bytes during the load
(.acked_epochs // 0) <= 0|acknowledged no epoch
.present_epochs != .acked_epochs|lost an acknowledged epoch
(.pinned_relays // -1) < 0|have no number of pinned relays
.locator_gaps != 0|have an acknowledged event with no row in a locator
.by_arrival_gaps != 0|have an acknowledged event with no row in by_arrival
.statistics_differences != 0|have a statistics table that differs from its rebuild
(.statistics_rows // 0) <= 0|compared no row of a statistics table
END
check "$(jq '[.cycles[].pinned_relays] | add' "$f")" ">" 0 "relays with a pinned time at the kills"
check "$(jq '[.cycles[].invariants | if type == "object" then (select(has("sightings_without_event") and has("events_without_sighting")
  and ([.[]] | add) == 0)) else select(. == 0) end] | length' "$f")" == 20 "cycles with each invariant 0"
# Each table that the jobs compute is compared: those on the storage `derived`, less the locators, the tables that
# census and maintain write again, and the working tables.
want=$(git show "$(jq -r .commit "$f"):migrations/clickhouse/0001_record.sql" \
  | awk '/^CREATE TABLE/ { t = $0; sub(/^CREATE TABLE (IF NOT EXISTS )?/, "", t); sub(/[ (].*/, "", t); sub(/.*\./, "", t) }
         /storage_policy = .derived/ && t { print t; t = "" }' \
  | grep -vxE 'id_index|tags|by_time|by_author|by_arrival|relay_latest|relay_health_day|derived_state' | grep -vE "$WORKING_TABLES")
for t in author_kind current; do echo "$want" | grep -qx "$t" || acc_fail "the schema file names no statistics table $t"; done
missing=$(echo "$want" | grep -vxF -e "$(jq -r '.statistics_tables // [] | .[]' "$f")" | paste -sd ' ' -) || true
[ -z "$missing" ] || acc_fail "$f: statistics_tables does not name $missing"
echo "$ACC_NAME: 20 of 20 cycles pass ($f)"
[ -z "${1:-}" ] || exit 0

tests/load/power-cut/run > "$ACC_WORK/power-cut.log" 2>&1 || { tail -n 20 "$ACC_WORK/power-cut.log" >&2; acc_fail "a power cut lost a row of an acknowledged epoch, or a control lost none"; }
echo "$ACC_NAME: the power-cut test passes"
