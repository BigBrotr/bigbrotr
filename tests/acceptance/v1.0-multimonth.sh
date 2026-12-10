#!/bin/sh
# v1.0 exit, row 7 of docs/EXIT.md#v1.0: multi-month (docs/spec/code.md#load-test, row "Many months";
# docs/spec/flow.md#load-test): 6 full months at full density, then one simulated history sync that inserts into all 6
# at once. tools/longrun job `multimonth` (`gates/multimonth/run`, timeout 96 h) runs it on its own stack;
# MULTIMONTH_LOG names its output, else this script runs it now. Pass values (start values):
# - backlog cleared within 48 h;
# - peak disk need at most 1.2 x the largest partition;
# - `bb.*` reads within 2 x the test corpus values, during the sync: the reads of the `bb.*` lookup views (event by id
#   through id_index, the relay page through relay_sightings; docs/spec/code.md#load-test, read load) against the
#   measured values of docs/spec/api.md#read-paths: id_index 5.5 / 10.3 ms p50 / p99 at 1 client and 83.7 / 183.5 ms at
#   128; relay_sightings 6.1 / 13.5 and 89.1 / 187.6 ms; a line of tags (4.1 / 17.6, 39.3 / 126.1 ms), address (cold,
#   36 ms), by_author (7 ms) or by_time (3 ms) is judged too when the output has it;
# - chain under 50% of the epoch, every chain line;
# - the setup: 6 full months ("months <n>", the count of tools/longrun), at least 6.
# Output lines the script reads (the last number on a line, with its unit, is the measured value; a verdict mark is
# not read): "months <n>", "backlog cleared after <x> h", "peak disk need <x> GB", "largest partition <x> GB",
# "read <plan> ... <c> client(s) p50|p99 <x> ms", "chain <x> %". Long proofs may count early
# (docs/EXIT.md#early-proofs): the script prints the commit of the build.
set -eu
name=v1.0-multimonth
fail() { echo "$name: $*" >&2; exit 1; }
# measure FILE ERE: for each line that matches ERE (in lower case), "<number> <unit>" of the last number on the line
measure() {
  awk -v re="$2" 'tolower($0) ~ re { n = split($0, w, /[ \t]+/); v = ""
    for (i = 1; i <= n; i++) { t = w[i]; gsub(/,/, "", t)
      if (t ~ /^[0-9]+(\.[0-9]+)?%?$/) { u = "-"; if (t ~ /%$/) { sub(/%$/, "", t); u = "%" }
        else if (i < n && w[i + 1] ~ /^(ms|s|min|h|%|B|kB|MB|GB|TB|GiB|cores?)$/) u = w[i + 1]
        v = t " " u } }
    if (v != "") print v }' "$1"
}
# check NAME ERE OP LIMIT UNIT: every line that matches ERE measures OP (le, lt, ge, eq) LIMIT in UNIT; at least one line
check() {
  vals=$(measure "$report" "$2")
  [ -n "$vals" ] || fail "the report has no line for $1"
  echo "$name: $1: $(echo "$vals" | tr '\n' ' ')(pass: $3 $4 $5)"
  echo "$vals" | while read -r v u; do
    echo "$v $u" | awk -v op="$3" -v lim="$4" -v lu="$5" '{ v = $1; u = $2; if (u ~ /^cores?$/) u = "cores"; if (lu ~ /^cores?$/) lu = "cores"
      f["ms"] = 0.001; f["s"] = 1; f["min"] = 60; f["h"] = 3600; f["B"] = 1; f["kB"] = 1e3; f["MB"] = 1e6; f["GB"] = 1e9; f["TB"] = 1e12; f["GiB"] = 1073741824
      if (u != lu) { if (!(u in f) || !(lu in f)) exit 1; v = v * f[u] / f[lu] }
      exit !((op == "le" && v <= lim) || (op == "lt" && v < lim) || (op == "ge" && v >= lim) || (op == "eq" && v == lim)) }' || exit 1
  done || fail "$1: a measured value is not $3 $4 $5"
}
# number NAME ERE UNIT: the first measured value of a line that matches ERE, in UNIT
number() {
  m=$(measure "$report" "$2" | head -n 1)
  [ -n "$m" ] || fail "the output has no line for $1"
  echo "$m" | awk -v lu="$3" '{ f["B"] = 1; f["kB"] = 1e3; f["MB"] = 1e6; f["GB"] = 1e9; f["TB"] = 1e12; f["GiB"] = 1073741824
    if ($2 != lu) { if (!($2 in f) || !(lu in f)) exit 1; print $1 * f[$2] / f[lu] } else print $1 }' || fail "$1: unit not $3"
}

report=${MULTIMONTH_LOG:-}
if [ -z "$report" ]; then
  if [ ! -x gates/multimonth/run ]; then
    echo "$name: gates/multimonth/run does not exist yet (the multi-month harness, lane gates): not built, so not passed" >&2
    exit 1
  fi
  report=$(mktemp); trap 'rm -f "$report"' EXIT
  gates/multimonth/run > "$report" 2>&1 || { tail -n 20 "$report"; exit 1; }
fi
[ -s "$report" ] || fail "no output $report: the multimonth job did not write one"
echo "$name: build $(grep -o -m 1 'dev-[0-9a-f]\{7,40\}' "$report" || git rev-parse --short HEAD)"

check "full months" '^months [0-9]' ge 6 -
check "backlog cleared" '^backlog cleared' le 48 h
need=$(number "peak disk need" '^peak disk need' B)
largest=$(number "largest partition" '^largest partition' B)
echo "$name: peak disk need $need B, largest partition $largest B"
awk -v n="$need" -v l="$largest" 'BEGIN { exit !(n <= 1.2 * l) }' || fail "the peak disk need is over 1.2 x the largest partition"
while IFS='|' read -r what ere ms must; do
  if [ "$must" = optional ] && ! grep -Eq "$ere" "$report"; then continue; fi
  check "read $what (2 x $ms ms)" "$ere" le "$(awk -v m="$ms" 'BEGIN { print 2 * m }')" ms
done <<'REF'
id_index 1 client p50|^read id_index .* 1 clients? .*p50|5.5|must
id_index 1 client p99|^read id_index .* 1 clients? .*p99|10.3|must
id_index 128 clients p50|^read id_index .* 128 clients .*p50|83.7|must
id_index 128 clients p99|^read id_index .* 128 clients .*p99|183.5|must
relay_sightings 1 client p50|^read relay_sightings .* 1 clients? .*p50|6.1|must
relay_sightings 1 client p99|^read relay_sightings .* 1 clients? .*p99|13.5|must
relay_sightings 128 clients p50|^read relay_sightings .* 128 clients .*p50|89.1|must
relay_sightings 128 clients p99|^read relay_sightings .* 128 clients .*p99|187.6|must
tags 1 client p50|^read tags .* 1 clients? .*p50|4.1|optional
tags 1 client p99|^read tags .* 1 clients? .*p99|17.6|optional
tags 128 clients p50|^read tags .* 128 clients .*p50|39.3|optional
tags 128 clients p99|^read tags .* 128 clients .*p99|126.1|optional
address cold|^read address .*cold|36|optional
by_author 1 client|^read by_author .* 1 clients?|7|optional
by_time 1 client|^read by_time .* 1 clients?|3|optional
REF
check "chain share of the epoch" '^chain ' lt 50 %
echo "$name: the multi-month rows pass"
