#!/bin/sh
# v1.0 exit, row 7 of docs/EXIT.md#v1.0: multi-month (docs/spec/code.md#load-test, "Many months"): 6 full months, then
# one simulated history sync into all 6. tools/longrun job `multimonth` (gates/multimonth/run) writes a loadtest/1
# report with the measures of row `multimonth` (docs/spec/code.md#load-report); the script reads the newest one with
# the code under test, else it runs the harness now. Pass values (start values):
# - the setup: `months` at least 6;
# - backlog cleared within 48 h: `backlog_cleared_s` <= 172,800;
# - peak disk need at most 1.2 x the largest partition: `peak_disk_need_bytes` <= 1.2 x `largest_partition_bytes`;
# - `bb.*` reads within 2 x the test corpus values: `read_ms` (p99) of each path at most 2 x its value of
#   docs/spec/code.md#load-report, each of the six measured: event_by_id (the name of the id_index path in this row:
#   bb.event_by_id reads it) 10.3 ms, address 36 ms, by_author 7 ms, tags 17.6 ms, by_time 3 ms, relay_sightings
#   13.5 ms. A path that the report does not hold fails the row: the script never judges fewer paths than these six.
#   A report that also holds the id path under its plan name, id_index, has it judged by the same value. A path with
#   no value there (sightings_of, presence_of) is reported only: the row has no limit for it;
# - chain under 50% of the epoch: `chain_epoch_max` < 0.5.
# The script prints the commit of the report (docs/EXIT.md#early-proofs; v1.0-freeze.sh reads it).
# Tools: jq, git.
set -eu
ACC_NAME=v1.0-multimonth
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
f=$(pick_row multimonth gates/multimonth/run)
echo "$ACC_NAME: report $f, commit $(jq -r .commit "$f")"
m() { measure "$f" multimonth "$@"; }
check "$(m months)" ">=" 6 "full months"
check "$(m backlog_cleared_s)" "<=" 172800 "backlog cleared, s"
check "$(m peak_disk_need_bytes)" "<=" "$(awk -v l="$(m largest_partition_bytes)" 'BEGIN { printf "%.0f", 1.2 * l }')" \
  "peak disk need against 1.2 x the largest partition (bytes)"
for path_ms in event_by_id:10.3 address:36 by_author:7 tags:17.6 by_time:3 relay_sightings:13.5; do
  p=${path_ms%:*}; ms=${path_ms#*:}
  check "$(m read_ms path "$p")" "<=" "$(awk -v v="$ms" 'BEGIN { print 2 * v }')" "read $p p99, ms (2 x $ms)"
done
if jq -e 'any(.measures[]; .row == "multimonth" and .name == "read_ms" and .path == "id_index")' "$f" > /dev/null; then
  check "$(m read_ms path id_index)" "<=" 20.6 "read id_index p99, ms (2 x 10.3)"
fi
jq -r '.measures[] | select(.row == "multimonth" and .name == "read_ms") | select(.path as $p
  | ["event_by_id", "id_index", "address", "by_author", "tags", "by_time", "relay_sightings"] | index($p) | not)
  | "  reported only: read \(.path) p99 \(.value) ms"' "$f"
check "$(m chain_epoch_max)" "<" 0.5 "chain over the epoch"
echo "$ACC_NAME: the multi-month rows pass"
