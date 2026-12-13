#!/bin/sh
# v0.4 exit, row 9 of docs/EXIT.md#v0.4: the crash drill with the statistics (docs/spec/code.md#crash-drill), 20 cycles
# at 10 x live. The script reads the newest crash-drill/1 report of `tests/load/crash-drill --cycles 20` with the code
# under test (docs/spec/code.md#load-report; tools/longrun job `crash`), else it runs the drill now. Pass, from the
# fields of crash-drill/1:
# - 20 of 20 cycles; each cycle lost unsynced bytes (above 0); 0 acknowledged epochs lost (present equals acked);
#   present_epochs and acked_epochs are numbers and acked_epochs above 0 in each cycle (a cycle that acknowledged
#   nothing proves nothing); 0 locator gaps (docs/EXIT.md#v0.3 row 13 stays);
# - after maintain's repair every statistics table equals a rebuild: statistics_differences 0 in each cycle, and
#   statistics_tables names every statistics table of the commit, taken from the commit itself: each CREATE TABLE
#   bigbrotr.<t> (also CREATE OR REPLACE TABLE) in migrations/clickhouse/ of the commit with storage_policy 'derived'
#   (string literals removed before the split on ";", so a COMMENT with ";" keeps its table), less the tables that
#   docs/spec/data.md#tables and docs/spec/statistics.md name as no statistics table: the locators (id_index, tags,
#   by_time, by_author, by_arrival), relay_latest, relay_health_day, derived_state, the working tables (day_pairs,
#   day_events, day_new, absence_pairs, and prune_keys of data.md#small-record, which has no rebuild) and the rebuild
#   targets <t>_next; author_kind and current must be among them;
# - by_arrival has a row for each acknowledged event: by_arrival_gaps 0 in each cycle;
# - invariants 0 in each cycle: the field is a number or, as in doctor/1, an object of counts whose sum is 0.
# Tools: jq, git, python3.
set -eu
ACC_NAME=v0.4-crash
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need jq git python3
f=$(report crash-drill "--cycles 20")
[ "$(jq -r .format "$f")" = crash-drill/1 ] || acc_fail "$f is not crash-drill/1"
check "$(jq '.cycles | length' "$f")" == 20 "cycles in $f"
for c in 'select((.lost_unsynced_bytes | type) != "number" or .lost_unsynced_bytes <= 0)|lost no unsynced bytes (a number above 0)' \
         'select((.acked_epochs | type) != "number" or (.present_epochs | type) != "number")|have no epoch counts' \
         'select((.acked_epochs // 0) <= 0)|acknowledged no epoch' \
         'select(.present_epochs != .acked_epochs)|lost an acknowledged epoch' \
         'select(.locator_gaps != 0)|have a locator gap' \
         'select(.statistics_differences != 0)|have a statistics table that differs from its rebuild' \
         'select(.by_arrival_gaps != 0)|have an acknowledged event without its by_arrival row' \
         'select((.invariants | if type == "object" then ([.[]] | add // 0) else . end) != 0)|have an invariant violation'; do
  check "$(jq "[.cycles[] | ${c%%|*}] | length" "$f")" == 0 "cycles that ${c#*|}"
done
s=$(sha)
# shellcheck disable=SC2016 # the backticks are a Python regular expression
want=$(git ls-tree --name-only "$s" migrations/clickhouse/ | grep '\.sql$' | while read -r p; do git show "$s:$p"; echo ';'; done \
  | python3 -c '
import re, sys
skip = {"id_index", "tags", "by_time", "by_author", "by_arrival", "relay_latest", "relay_health_day", "derived_state",
        "day_pairs", "day_events", "day_new", "absence_pairs", "prune_keys"}
# String literals first (a COMMENT may hold ";" or "--"); the policy name is kept, every other string becomes empty.
lit = re.compile(r"\x27(?:[^\x27\\]|\\.|\x27\x27)*\x27", re.S)
sql = lit.sub(lambda m: m.group(0) if m.group(0) == "\x27derived\x27" else "\x27\x27", sys.stdin.read())
sql = re.sub(r"--[^\n]*", "", sql)
for st in sql.split(";"):
    m = re.search(r"CREATE\s+(?:OR\s+REPLACE\s+)?TABLE\s+(?:IF\s+NOT\s+EXISTS\s+)?`?bigbrotr`?\.`?(\w+)", st, re.I)
    if m and re.search(r"storage_policy\s*=\s*\x27derived\x27", st) and m.group(1) not in skip \
            and not m.group(1).endswith("_next"):
        print(m.group(1))
' | sort -u)
for t in author_kind current; do
  echo "$want" | grep -qx "$t" || acc_fail "migrations/clickhouse/ of $s creates no statistics table $t: not built, so not passed"
done
got=$(jq -r '.statistics_tables // [] | .[]' "$f" | sort -u)
missing=$(echo "$want" | grep -vxF -e "$got" | paste -sd ' ' -) || true
[ -z "$missing" ] || acc_fail "$f: statistics_tables does not name the statistics tables $missing of migrations/clickhouse/"
echo "$ACC_NAME: statistics_tables names all $(echo "$want" | grep -c .) statistics tables of migrations/clickhouse/"
echo "$ACC_NAME: 20 of 20 cycles pass in $f"
