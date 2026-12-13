#!/bin/sh
# v1.0 exit, row 6 of docs/EXIT.md#v1.0: full density (docs/spec/code.md#load-test, "Full-density month"): one month at
# 10 G sightings written and read; one `OPTIMIZE FINAL` of a full-density `events` partition; lookups at 1, 10, 30 and
# 100 parts; the month through `export` and `import` in two orders (its days oldest first and newest first);
# `SELECT kind, count() ... GROUP BY kind` on `bb.event` and `bb.sighting` as `reader`; the day pass with a simulated
# audit day. tools/longrun job `density` (gates/density/run --max-hours 11) writes a loadtest/1 report with the
# measures of row `density` (docs/spec/code.md#load-report); the script reads the newest one with the code under test,
# else it runs the harness now. Pass values (start values):
# - the setup: `sightings_month` at least 10,000,000,000; the one `OPTIMIZE FINAL` ran (`optimize_final_s` is a
#   number); `import_orders` lists both orders, `oldest-first` and `newest-first`;
# - chain under 50% of the epoch at 1 x live: `chain_epoch_max` < 0.5;
# - the compaction of the month fits in free disk: `compaction_need_bytes` <= `free_bytes`;
# - the reads of docs/spec/api.md#read-paths within 2 x the test corpus values: `read_ms` (p99) of each path at each of
#   1, 10, 30 and 100 parts at most 2 x its test corpus value (the single-client p99 of docs/spec/api.md#read-paths,
#   as code.md#load-report lists them: id_index 10.3 ms, address 36 ms, by_author 7 ms, tags 17.6 ms, by_time 3 ms,
#   relay_sightings 13.5 ms); a path with no value there is reported only;
# - equal rows after each import order: `import_unequal` 0;
# - each scan returns its rows within the reader's 4 GB: for view bb.event and view bb.sighting, `scan_rows` is
#   present (it is absent when the scan failed) and at least 1, and `scan_peak_bytes` is at most 4,000,000,000
#   (max_memory_usage of the profile of `reader`, docs/spec/api.md#sql-limits);
# - the day pass with a simulated audit day ran: `day_pass_s` is a number (the report has no other field for it, so the
#   script cannot tell that the day was an audit day; code.md#load-report defines `day_pass_s` as that pass);
# - reported: `day_pass_s` and `rebuild_s`.
# The script prints the commit of the report (docs/EXIT.md#early-proofs; v1.0-freeze.sh reads it).
# Tools: jq, git.
set -eu
ACC_NAME=v1.0-density
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need jq git
# pick_row ROW HARNESS [ARGS]: the newest loadtest report.json under the git common directory that holds measures of row ROW
# (the jobs density and multimonth take no flags, so their row names them; docs/spec/code.md#load-report) and whose
# commit has the code under test (no change in a build path, ACC_BUILD_PATHS of lib.sh), else the path after running
# HARNESS ARGS now.
pick_row() {
  s=$(sha) || exit 1
  base="$(git rev-parse --path-format=absolute --git-common-dir)/loadtest"
  pick() {
    for f in $(printf '%s\n' "$base"/*/report.json | sort -r); do
      [ -f "$f" ] || continue
      jq -e --arg r "$1" '.format == "loadtest/1" and any(.measures[]; .row == $r)' "$f" > /dev/null 2>&1 || continue
      c=$(jq -r '.commit // ""' "$f")
      git merge-base --is-ancestor "$c" "$s" 2> /dev/null || continue
      # shellcheck disable=SC2086 # the paths are words
      [ -z "$(git diff --name-only "$c" "$s" -- $ACC_BUILD_PATHS)" ] || continue
      echo "$f"; return 0
    done
    return 1
  }
  if f=$(pick "$1"); then echo "$f"; return 0; fi
  r=$1; shift
  [ -x "$1" ] || acc_fail "$1 does not exist yet and no report of row $r has the code of $s: not built, so not passed"
  mkdir -p "$ACC_WORK"
  "$@" > "$ACC_WORK/$ACC_NAME.harness.log" 2>&1 || { tail -n 20 "$ACC_WORK/$ACC_NAME.harness.log" >&2; acc_fail "$* failed"; }
  f=$(pick "$r") || acc_fail "$1 wrote no report with measures of row $r and commit $s"
  echo "$f"
}
f=$(pick_row density gates/density/run --max-hours 11)
echo "$ACC_NAME: report $f, commit $(jq -r .commit "$f")"
m() { measure "$f" density "$@"; }
check "$(m sightings_month)" ">=" 10000000000 "sightings of the month"
# present only when it ran (docs/spec/code.md#load-report): measure fails when it is absent, check when it is no number
check "$(m optimize_final_s)" ">=" 0 "the one OPTIMIZE FINAL of a full-density events partition, s"
check "$(m chain_epoch_max)" "<" 0.5 "chain over the epoch at 1 x live"
check "$(m compaction_need_bytes)" "<=" "$(m free_bytes)" "compaction of the month against free disk (bytes)"
for path_ms in id_index:10.3 address:36 by_author:7 tags:17.6 by_time:3 relay_sightings:13.5; do
  p=${path_ms%:*}; ms=${path_ms#*:}
  for parts in 1 10 30 100; do
    check "$(m read_ms path "$p" parts "$parts")" "<=" "$(awk -v v="$ms" 'BEGIN { print 2 * v }')" "read $p p99 at $parts parts, ms (2 x $ms)"
  done
done
jq -r '.measures[] | select(.row == "density" and .name == "read_ms") | select(.path as $p
  | ["id_index", "address", "by_author", "tags", "by_time", "relay_sightings"] | index($p) | not)
  | "  reported only: read \(.path) at \(.parts) parts p99 \(.value) ms"' "$f"
orders=$(m import_orders)
for o in oldest-first newest-first; do
  printf '%s' "$orders" | jq -e --arg o "$o" 'type == "array" and any(.[]; . == $o)' > /dev/null 2>&1 \
    || acc_fail "import order $o not run: import_orders is $orders, want both oldest-first and newest-first"
done
check "$(m import_unequal)" == 0 "import orders whose rows differ from the month written"
for v in bb.event bb.sighting; do
  check "$(m scan_rows view "$v")" ">=" 1 "rows returned by the scan of $v as reader (no scan_rows: the scan failed)"
  check "$(m scan_peak_bytes view "$v")" "<=" 4000000000 "scan of $v as reader, peak bytes"
done
check "$(m day_pass_s)" ">=" 0 "the day pass with a simulated audit day, s (no day_pass_s: it did not run)"
echo "$ACC_NAME: reported (start values): day pass $(m day_pass_s) s, rebuild of the month $(m rebuild_s) s"
echo "$ACC_NAME: the density rows pass"
