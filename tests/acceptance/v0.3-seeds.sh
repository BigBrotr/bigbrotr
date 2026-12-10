#!/bin/sh
# v0.3 exit, row 7 of docs/EXIT.md#v0.3: the header of the shipped seed list and of the CDN ranges
# (docs/spec/census.md#seeds). The files are read as shipped; nothing of the product runs. Pass:
# - config/seeds.txt and config/cdn-ranges.txt: the date in the header (the first YYYY-MM-DD of the comment lines at
#   the top) is at most 60 days before the tag, and not after it. The tag date: TAG_DATE (YYYY-MM-DD), else the date
#   of the git tag v0.3.0, else today (the check before the tag);
# - the seed header names the staging instance, a validation pass of at least 6 h (a header line of the window or the
#   pass with its length in h or days), the criteria (a line that names them, with the 90% answer share), the network
#   rate (a number of events per day), the relays per event over the whole staging registry (a number), and the bytes
#   per kind (header lines that give a kind, its share in % and its bytes per event);
# - each URL line ends with `# <cumulative share> <mean relays per event>`: the share in (0, 1] and never lower than the
#   line above, the mean at least 1;
# - each range line of config/cdn-ranges.txt is an address range with a comment that names its source.
# The specification fixes the content of the header, not the form of its lines: the patterns above are this
# script's reading of the content list.
set -eu
fail() { echo "v0.3-seeds: $*" >&2; exit 1; }
for f in config/seeds.txt config/cdn-ranges.txt; do
  test -s "$f" || fail "no $f: the seed list and the CDN ranges are not shipped yet (gates/seeds/, lane census)"
done
tag=${TAG_DATE:-$(git log -1 --format=%cs v0.3.0 2> /dev/null || date -u +%F)}
header() { awk '/^#/ { print; next } { exit }' "$1"; }
for f in config/seeds.txt config/cdn-ranges.txt; do
  d=$(header "$f" | grep -oE '[0-9]{4}-[0-9]{2}-[0-9]{2}' | head -n 1)
  test -n "$d" || fail "$f: the header has no date"
  age=$(( ($(date -u -d "$tag" +%s) - $(date -u -d "$d" +%s)) / 86400 ))
  echo "$f: header date $d, $age days before the tag date $tag"
  { [ "$age" -ge 0 ] && [ "$age" -le 60 ]; } || fail "$f: the header date is not within 60 days before the tag"
done

h=$(header config/seeds.txt)
echo "$h" | grep -qi 'staging' || fail "the seed header does not name the staging instance"
hours=$(echo "$h" | grep -iE 'window|pass' | grep -oiE '[0-9]+(\.[0-9]+)? ?(h|hours?|d|days?)\b' | head -n 1 \
  | awk '{ n = $0 + 0; print ($0 ~ /d/ ? n * 24 : n) }')
test -n "$hours" || fail "the seed header gives no length of the validation pass"
awk -v h="$hours" 'BEGIN { exit !(h >= 6) }' || fail "the validation pass is $hours h (want at least 6 h)"
echo "$h" | grep -i 'criteria' | grep -q '90 *%' || fail "the seed header does not name the criteria (with the 90% answer share)"
echo "$h" | grep -qiE '[0-9][0-9,.]* *(distinct )?events (per|a|/) *day' || fail "the seed header gives no network rate in events per day"
echo "$h" | grep -qiE 'relays per event[^0-9]*[0-9]+(\.[0-9]+)?' || fail "the seed header gives no relays per event over the staging registry"
{ echo "$h" | grep -qiE 'bytes' && echo "$h" | grep -qiE 'kind[^0-9]*[0-9]+.*[0-9.]+ *%.*[0-9][0-9,.]* *(B|bytes)\b'; } \
  || fail "the seed header gives no bytes per kind (a kind, its share in %, its bytes per event)"

grep -E '^wss?://' config/seeds.txt | awk '
  { n++ }
  !match($0, /#[ \t]*[0-9.]+[ \t]+[0-9.]+[ \t]*$/) { printf "line %d has no share and mean\n", n; bad = 1; next }
  { split(substr($0, RSTART + 1), v, " "); s = v[1] + 0; m = v[2] + 0
    if (s <= 0 || s > 1 || s < last || m < 1) { printf "line %d: share %s, mean %s\n", n, v[1], v[2]; bad = 1 }
    last = s }
  END { if (n == 0) { print "no URL line"; bad = 1 } exit bad }' >&2 \
  || fail "a URL line of config/seeds.txt lacks a cumulative share in (0, 1] that never falls, or a mean relays per event of at least 1"
grep -vE '^(#|[[:space:]]*$)' config/cdn-ranges.txt | awk '
  !/^[0-9a-fA-F:.]+\/[0-9]+[ \t]+#[ \t]*[^ \t]/ { print "no source: " $0; bad = 1 } END { exit bad }' >&2 \
  || fail "a range of config/cdn-ranges.txt does not name its source"
echo "v0.3-seeds: $(grep -cE '^wss?://' config/seeds.txt) seed lines, $(grep -cvE '^(#|[[:space:]]*$)' config/cdn-ranges.txt) CDN ranges"
