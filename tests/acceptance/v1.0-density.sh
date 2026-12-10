#!/bin/sh
# v1.0 exit, row 6 of docs/EXIT.md#v1.0: full density (docs/spec/code.md#load-test, row "Full-density month"): one month
# at 10 G sightings written and read; one `OPTIMIZE FINAL` of a full-density `events` partition; lookups at 1, 10, 30
# and 100 parts; the month through `export` and `import` in several orders; `SELECT kind, count() ... GROUP BY kind` on
# `bb.event` and `bb.sighting` as `reader`; the day pass with a simulated audit day. tools/longrun job `density`
# (`gates/density/run --max-hours 11`, timeout 12 h) runs it on its own stack; DENSITY_LOG names its output, else this
# script runs it now. Pass values (start values):
# - the month holds at least 10,000,000,000 sightings (the setup of the row);
# - chain under 50% of the epoch at 1 x live;
# - the compaction of the month fits in free disk: its peak disk need at most the free disk before it;
# - the reads of docs/spec/api.md#read-paths within 2 x the test corpus values, at each of 1, 10, 30 and 100 parts; the
#   test corpus values are the measured ones of that table (the upper end of a measured range): id_index 5.5 / 10.3 ms
#   p50 / p99 at 1 client and 83.7 / 183.5 ms at 128; tags 4.1 / 17.6 and 39.3 / 126.1 ms; relay_sightings 6.1 / 13.5
#   and 89.1 / 187.6 ms; address (latest kind 0 of one pubkey, cold) 36 ms; by_author 7 ms; by_time 3 ms (1 client);
# - equal rows after each import order: at least 2 orders, each "events · sightings · digest" equal to the month written;
# - each scan within the reader's 4 GB: the peak memory of each of the two scans at most 4 GB (the CONST
#   max_memory_usage of the profile bb_reader, docs/spec/api.md#sql-limits);
# - reported: the time of the day pass and of the month's rebuild.
# Output lines the script reads (the last number on a line, with its unit, is the measured value; a verdict mark is
# not read): "month sightings <n>", "chain at 1× live <x> %", "compaction peak disk need <x> GB",
# "free disk before compaction <x> GB", "read <plan> at <p> parts <c> client(s) p50|p99 <x> ms",
# "month written: events <n> · sightings <m> · digest <hex>", "import order <name>: events <n> · sightings <m> · digest <hex>",
# "scan bb.event as reader peak memory <x> GB", "scan bb.sighting as reader peak memory <x> GB", "day pass <t>",
# "rebuild <t>". Long proofs may count early (docs/EXIT.md#early-proofs): the script prints the commit of the build.
set -eu
name=v1.0-density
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
  echo "$m" | awk -v lu="$3" '{ f["ms"] = 0.001; f["s"] = 1; f["B"] = 1; f["kB"] = 1e3; f["MB"] = 1e6; f["GB"] = 1e9; f["TB"] = 1e12; f["GiB"] = 1073741824
    if ($2 != lu) { if (!($2 in f) || !(lu in f)) exit 1; print $1 * f[$2] / f[lu] } else print $1 }' || fail "$1: unit not $3"
}

report=${DENSITY_LOG:-}
if [ -z "$report" ]; then
  if [ ! -x gates/density/run ]; then
    echo "$name: gates/density/run does not exist yet (the full-density harness, lane gates): not built, so not passed" >&2
    exit 1
  fi
  report=$(mktemp); trap 'rm -f "$report"' EXIT
  gates/density/run --max-hours 11 > "$report" 2>&1 || { tail -n 20 "$report"; exit 1; }
fi
[ -s "$report" ] || fail "no output $report: the density job did not write one"
echo "$name: build $(grep -o -m 1 'dev-[0-9a-f]\{7,40\}' "$report" || git rev-parse --short HEAD)"

check "sightings of the month" '^month sightings' ge 10000000000 -
check "chain at 1 x live" '^chain at 1 ?(×|x) live' lt 50 %
need=$(number "compaction peak disk need" '^compaction peak disk need' B)
free=$(number "free disk before compaction" '^free disk before compaction' B)
echo "$name: compaction of the month: peak disk need $need B, free disk $free B"
awk -v n="$need" -v f="$free" 'BEGIN { exit !(n <= f) }' || fail "the compaction of the month does not fit in free disk"

for p in 1 10 30 100; do
  grep -Eq "^read .* at $p parts" "$report" || fail "no lookup at $p parts in the output"
done
while IFS='|' read -r what ere ms; do
  check "read $what (2 x $ms ms)" "$ere" le "$(awk -v m="$ms" 'BEGIN { print 2 * m }')" ms
done <<'REF'
id_index 1 client p50|^read id_index .* 1 clients? .*p50|5.5
id_index 1 client p99|^read id_index .* 1 clients? .*p99|10.3
id_index 128 clients p50|^read id_index .* 128 clients .*p50|83.7
id_index 128 clients p99|^read id_index .* 128 clients .*p99|183.5
tags 1 client p50|^read tags .* 1 clients? .*p50|4.1
tags 1 client p99|^read tags .* 1 clients? .*p99|17.6
tags 128 clients p50|^read tags .* 128 clients .*p50|39.3
tags 128 clients p99|^read tags .* 128 clients .*p99|126.1
relay_sightings 1 client p50|^read relay_sightings .* 1 clients? .*p50|6.1
relay_sightings 1 client p99|^read relay_sightings .* 1 clients? .*p99|13.5
relay_sightings 128 clients p50|^read relay_sightings .* 128 clients .*p50|89.1
relay_sightings 128 clients p99|^read relay_sightings .* 128 clients .*p99|187.6
address cold|^read address .*cold|36
by_author 1 client|^read by_author .* 1 clients?|7
by_time 1 client|^read by_time .* 1 clients?|3
REF

src=$(sed -n 's/^month written: *//p' "$report" | head -n 1)
[ -n "$src" ] || fail "the output has no line 'month written: ...'"
orders=$(grep -c '^import order ' "$report" || true)
echo "$name: month written: $src; import orders: $orders"
[ "$orders" -ge 2 ] || fail "$orders import orders, not several (at least 2)"
grep '^import order ' "$report" | sed 's/^import order [^:]*: *//' | while read -r l; do
  [ "$l" = "$src" ] || { echo "$name: an import order gives '$l'" >&2; exit 1; }
done || fail "an import order does not give the rows of the month written"

check "scan bb.event as reader" '^scan bb\.event .*reader.*peak memory' le 4 GB
check "scan bb.sighting as reader" '^scan bb\.sighting .*reader.*peak memory' le 4 GB
echo "$name: reported (start values):"
grep -E '^(day pass|rebuild)' "$report" || echo "$name: the output names no time of the day pass or of the rebuild"
echo "$name: the density rows pass"
