#!/bin/sh
# Does the census find relays and tell a copy from a relay? Two hours of a running stack
# whose bigbrotr.toml has Tor on, then the questions, by the script's own SQL.
#   sh tests/acceptance/census.sh [FOLDER]   in tmux; FOLDER is the install folder (default: staging)
# 1. at least 5,000 candidates validated, passes and failures;
# 2. each change of the registry has its row in relay_state_log, and each address that a test compared has its row in alias_tests;
# 3. at least 5 Tor relays opened;
# 4. each role runs the build of the commit under test, with oom_kill 0 and no rejected insert.
# A removal, a shorter time of what is kept, a `relay alias`, a `relay block` or an import in these two hours spoils the run.
# Tools: docker compose, git, awk.
set -eu
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need "docker compose" docker git awk
staging "${1:-}"; d=$DIR; RUN=$RUNS/run-census
rm -rf "$RUN"; mkdir -p "$RUN"
same_build "$d" collect census maintain
date +%s%3N > "$RUN/RUN_START"; start=$(cat "$RUN/RUN_START")
since="fromUnixTimestamp64Milli(toInt64($start))"; pgsince="to_timestamp($start / 1000.0)"
run_marks "$RUN" "$d" collect census maintain
pg "$d" "SELECT url, attempts FROM candidate" > "$RUN/candidates.start"
pg "$d" "SELECT id, state FROM relay" > "$RUN/relays.start"
echo "$ACC_NAME: $(grep -c . "$RUN/candidates.start" || true) candidates and $(grep -c . "$RUN/relays.start") relays at the start; two hours from now"
sleep 7200

# 1. Validated candidates. A pass is the first row of a relay in the log; a failure is a candidate with more attempts.
first="(l.from_state IS NULL OR l.from_state = '')"
valid="l.at >= $pgsince AND l.reason = 'validated' AND l.to_state IN ('active', 'alias') AND $first"
passed=$(pg "$d" "SELECT count(DISTINCT l.relay) FROM relay_state_log AS l WHERE $valid")
pg "$d" "SELECT c.url, c.attempts FROM candidate AS c WHERE NOT EXISTS (SELECT 1 FROM relay AS r WHERE r.url = c.url)" > "$RUN/candidates.end"
failed=$(awk 'FILENAME == ARGV[1] { a[$1] = $2; next } $2 > a[$1] + 0 { n++ } END { print n + 0 }' "$RUN/candidates.start" "$RUN/candidates.end")
echo "$ACC_NAME: $passed candidates passed the validation, $failed failed"
check $((passed + failed)) ">=" 5000 "candidates validated in two hours"

# 2. The log and the tests. A test writes its rows into alias_journal, and the round after it sends them to ClickHouse.
now=$(date +%s%3N); i=0
while [ "$(pg "$d" "SELECT count(*) FROM alias_journal WHERE (test ->> 'at')::bigint < $now")" != 0 ]; do
  i=$((i + 1)); [ $i -le 120 ] || acc_fail "rows of alias tests still wait in alias_journal after 20 min"
  sleep 10
done
moved="l.at >= $pgsince AND (l.to_state = 'alias' OR l.from_state = 'alias') AND l.from_state IS DISTINCT FROM l.to_state"
pg "$d" "SELECT r.id, r.state, EXISTS (SELECT 1 FROM relay_state_log AS l WHERE l.relay = r.id AND $first),
           EXISTS (SELECT 1 FROM relay_state_log AS l WHERE l.relay = r.id AND $moved) FROM relay AS r" > "$RUN/relays.end"
lost=$(awk 'FILENAME == ARGV[1] { s[$1] = $2; next }
            !($1 in s) { if ($3 != "t") print $1 " (new)"; next }
            ((s[$1] == "alias") != ($2 == "alias")) && $4 != "t" { print $1 " (" s[$1] " to " $2 ")" }' "$RUN/relays.start" "$RUN/relays.end" | head -n 5 | paste -sd' ' -)
[ -z "$lost" ] || acc_fail "changes of the registry with no row in relay_state_log: $lost"
# Each path test and pair test writes a row, whatever it says (docs/spec/census.md#alias-test). So a row is due for each
# relay that went into or out of `alias`, and for each candidate that had a reference when it was validated: another
# address of its endpoint (scheme, host, port) was `active`, or the root was an alias whose chain, of at most 8 steps,
# ends at an active relay. The state and the target of a relay at a time are those of its newest row in the log before it.
port_of() { echo "coalesce(substring($1.url from '^wss?://(?:\[[^]]*\]|[^/:]*):([0-9]+)')::integer, CASE WHEN $1.url LIKE 'wss:%' THEN 443 ELSE 80 END)"; }
state_at() { echo "coalesce((SELECT s.to_state FROM relay_state_log AS s WHERE s.relay = $1.id AND s.at < l.at ORDER BY s.at DESC LIMIT 1),
                            CASE WHEN NOT EXISTS (SELECT 1 FROM relay_state_log AS s WHERE s.relay = $1.id) THEN $1.state END)"; }
target_at() { echo "coalesce((SELECT s.alias_of FROM relay_state_log AS s WHERE s.relay = $1.id AND s.at < l.at ORDER BY s.at DESC LIMIT 1), $1.alias_of)"; }
beside="o.id <> r.id AND o.host = r.host AND split_part(o.url, ':', 1) = split_part(r.url, ':', 1) AND $(port_of o) = $(port_of r)"
pg "$d" "SELECT DISTINCT r.id, r.url FROM relay_state_log AS l JOIN relay AS r ON r.id = l.relay WHERE $moved
         UNION SELECT r.id, r.url FROM relay_state_log AS l JOIN relay AS r ON r.id = l.relay WHERE $valid
           AND (EXISTS (SELECT 1 FROM relay AS o WHERE $beside AND $(state_at o) = 'active')
             OR EXISTS (WITH RECURSIVE c (x, n, seen) AS (
                  SELECT o.id, 0, ARRAY[o.id] FROM relay AS o WHERE $beside AND o.url ~ '^wss?://(\[[^]]*\]|[^/]*)/?\$' AND $(state_at o) = 'alias'
                  UNION ALL SELECT $(target_at y), c.n + 1, c.seen || $(target_at y) FROM c JOIN relay AS y ON y.id = c.x
                    WHERE c.n < 8 AND $(state_at y) = 'alias' AND $(target_at y) IS NOT NULL AND NOT $(target_at y) = ANY (c.seen))
                SELECT 1 FROM c JOIN relay AS z ON z.id = c.x WHERE c.n > 0 AND $(state_at z) = 'active'))" > "$RUN/due.txt" || acc_fail "relay_state_log cannot be read"
ch "$d" "SELECT relay, url FROM bigbrotr.alias_tests FINAL WHERE at >= $since FORMAT TSV" | tr '\t' ' ' > "$RUN/tests.txt"
lost=$(awk 'FILENAME == ARGV[1] { if ($1 != 0) r[$1] = 1; u[$2] = 1; next } !($1 in r) && !($2 in u) { print $2 }' "$RUN/tests.txt" "$RUN/due.txt" | head -n 5 | paste -sd' ' -)
[ -z "$lost" ] || acc_fail "addresses that a test compared, with no row in alias_tests: $lost"
echo "$ACC_NAME: $(grep -c . "$RUN/tests.txt" || true) rows of alias tests; each of the $(grep -c . "$RUN/due.txt" || true) addresses that must have one has it"

# 3. Tor, by the name of the host and not by the network that the product wrote.
tor=$(ch "$d" "SELECT uniqExact(relay) FROM bigbrotr.checks WHERE type = 'open' AND at >= $since AND status IN ('ok', 'fail')
               AND relay IN (SELECT id FROM bigbrotr.relays WHERE endsWith(extract(url, '^wss?://([^/:?#]*)'), '.onion'))")
check "$tor" ">=" 5 "Tor relays with an open check, ok or fail"

# 4. The run.
same_build "$d" collect census maintain
no_oom "$RUN" "$d"
no_insert_rejected "$RUN" "$d"
echo "$ACC_NAME: $tor Tor relays opened; oom_kill 0; no insert rejected"
