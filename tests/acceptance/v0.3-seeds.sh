#!/bin/sh
# v0.3 exit, row 7 of docs/EXIT.md#v0.3: the header of the shipped seed list and of the CDN ranges
# (docs/spec/census.md#seeds). The files are read as shipped, from the commit under test (COMMIT, lib.sh sha), not
# from the working tree; nothing of the product runs. Pass:
# - the `# date: YYYY-MM-DD` line of config/seeds.txt and the first line `# date: YYYY-MM-DD` of config/cdn-ranges.txt
#   are at most 60 days before the tag and not after it (the date of the tag v0.3.0, before it today);
# - the seed header has the lines of census.md#seeds, in this order, each `# <key>: <value>`: date, staging, criteria,
#   window (`<start>/<end>`, UTC, at least 6 h), network_rate (a number), relays_per_event (a number), nip77_share when
#   the staging record has it (two numbers in [0, 1]), then the
#   `bytes` lines: `<group> <share> <bytes per event> <of large contents>`, one for each kind group of
#   data.md#kind-group-ids (encrypted, app, social, other), the last number never above the one before it; and one
#   `total 1 <bytes per event>`; each once; then text and text_all (each two numbers, uncompressed and compressed);
# - each URL line ends with `# <cumulative share> <mean relays per event>`: cumulative, so in (0, 1] and never lower
#   than the line above; a mean over the relays that served an event, so at least 1;
# - each range line of config/cdn-ranges.txt is `<CIDR> <provider> <source URL>`.
# Tools: awk, git, date.
set -eu
ACC_NAME=v0.3-seeds
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need awk git date
c=$(sha) || exit 1
seeds=$(git show "$c:config/seeds.txt" 2> /dev/null) || seeds=""
cdn=$(git show "$c:config/cdn-ranges.txt" 2> /dev/null) || cdn=""
{ [ -n "$seeds" ] && [ -n "$cdn" ]; } \
  || acc_fail "no config/seeds.txt or config/cdn-ranges.txt in $c: the seed list and the CDN ranges are not shipped yet (gates/seeds/, lane census)"
# The date the tag was made (for an annotated tag its tagger date; for a plain tag the date of its commit).
tag=$(git for-each-ref --format='%(creatordate:short)' refs/tags/v0.3.0)
[ -n "$tag" ] || tag=$(date -u +%F)
h=$(printf '%s\n' "$seeds" | awk '/^#/ { print; next } { exit }')
keys=$(echo "$h" | sed -n 's/^# \([a-z0-9_]*\): .*/\1/p' | uniq | tr '\n' ' ')
want="date staging criteria window network_rate relays_per_event bytes text text_all "
[ "$(echo "$keys" | sed 's/relays_per_event nip77_share /relays_per_event /')" = "$want" ] \
  || acc_fail "the seed header keys are '$keys', want '$want', with nip77_share after relays_per_event or without it"
val() { echo "$h" | sed -n "s/^# $1: //p"; }
age() {  # age FILE DATE: fail unless DATE is within 60 days before the tag
  echo "$2" | grep -qxE '[0-9]{4}-[0-9]{2}-[0-9]{2}' || acc_fail "$1: the date '$2' is not YYYY-MM-DD"
  a=$(( ($(date -u -d "$tag" +%s) - $(date -u -d "$2" +%s)) / 86400 ))
  { [ "$a" -ge 0 ] && [ "$a" -le 60 ]; } || acc_fail "$1: dated $2, $a days before the tag date $tag (want 0 to 60)"
}
age config/seeds.txt "$(val date)"
first=$(printf '%s\n' "$cdn" | head -n 1)
case $first in "# date: "*) age config/cdn-ranges.txt "${first#\# date: }" ;; *) acc_fail "the first line of config/cdn-ranges.txt is not '# date: <YYYY-MM-DD>'" ;; esac
[ -n "$(val staging)" ] || acc_fail "the seed header names no staging instance"
[ -n "$(val criteria)" ] || acc_fail "the seed header names no criteria"
w=$(val window)
utc() { echo "$1" | grep -qE 'Z$' && date -u -d "$1" +%s 2> /dev/null; }
from=$(utc "${w%%/*}") || from=""
to=$(utc "${w#*/}") || to=""
{ [ -n "$from" ] && [ -n "$to" ]; } || acc_fail "the window '$w' is not <start>/<end> in UTC"
check "$(( to - from ))" ">=" 21600 "the validation window in s"
val network_rate | grep -qxE '[0-9]+' || acc_fail "network_rate '$(val network_rate)' is not a number of events per day"
val relays_per_event | grep -qxE '[0-9]+(\.[0-9]+)?' || acc_fail "relays_per_event '$(val relays_per_event)' is not a number"
for k in text text_all; do
  val "$k" | awk '!/^[0-9]+ [0-9]+$/ { bad = 1 } END { exit bad || NR != 1 }' || acc_fail "$k '$(val "$k")' is not one line of two numbers"
done
val nip77_share | awk '!/^[0-9.]+ [0-9.]+$/ || $1 > 1 || $2 > 1 { bad = 1 } END { exit bad || NR > 1 }' \
  || acc_fail "nip77_share '$(val nip77_share)' is not one line of two numbers from 0 to 1"
val bytes | awk '!/^((encrypted|app|social|other) [0-9.]+ [0-9.]+ [0-9]+|total 1 [0-9.]+)$/ || $4 + 0 > $3 + 0 { print "bad bytes line: " $0; bad = 1 }
                 { seen[$1]++ }
                 END { split("encrypted app social other total", g, " ")
                       for (i = 1; i <= 5; i++) if (seen[g[i]] != 1) { printf "%d bytes lines %s, want 1\n", seen[g[i]], g[i]; bad = 1 }
                       exit bad }' >&2 \
  || acc_fail "the '# bytes:' lines are not one '<group> <share> <bytes per event> <of large contents>' for each kind group of data.md#kind-group-ids and one 'total 1 <bytes per event>'"
printf '%s\n' "$seeds" | grep -E '^wss?://' | awk '
  { n++ }
  !match($0, /#[ \t]*[0-9.]+[ \t]+[0-9.]+[ \t]*$/) { printf "line %d has no share and mean\n", n; bad = 1; next }
  { split(substr($0, RSTART + 1), v, " "); s = v[1] + 0; m = v[2] + 0
    if (s <= 0 || s > 1 || s < last || m < 1) { printf "line %d: share %s, mean %s\n", n, v[1], v[2]; bad = 1 }
    last = s }
  END { if (n == 0) { print "no URL line"; bad = 1 } exit bad }' >&2 \
  || acc_fail "a URL line of config/seeds.txt does not end with '# <cumulative share> <mean relays per event>': a share in (0, 1] that never falls (it is cumulative) and a mean of at least 1"
printf '%s\n' "$cdn" | sed 1d | grep -vE '^[[:space:]]*$' | awk '
  !/^[0-9a-fA-F:.]+\/[0-9]+[ \t]+[^ \t]+[ \t]+https?:\/\/[^ \t]+[ \t]*$/ { print "bad range line: " $0; bad = 1 } END { exit bad }' >&2 \
  || acc_fail "a range line of config/cdn-ranges.txt is not '<CIDR> <provider> <source URL>'"
echo "$ACC_NAME: $(printf '%s\n' "$seeds" | grep -cE '^wss?://') seed lines, $(printf '%s\n' "$cdn" | sed 1d | grep -cvE '^[[:space:]]*$') CDN ranges in $c"
