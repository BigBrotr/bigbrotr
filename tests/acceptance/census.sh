#!/bin/sh
# Does the census find relays, tell a copy from a relay, and do the statistics follow? Two hours of a running stack
# whose bigbrotr.toml has Tor on, then the questions, by the script's own SQL.
#   sh tests/acceptance/census.sh [FOLDER]   in tmux; FOLDER is the install folder (default: staging)
# 1. at least 5,000 candidates validated, passes and failures;
# 2. each change of the registry has its row in relay_state_log, and each address that a test compared has its row in alias_tests;
# 3. an alias decision of these two hours moves the counts of relay_day after `rebuild relay_day`, and changes no
#    row of sightings;
# 4. at least 5 Tor relays opened;
# 5. each role runs the build of the commit under test, with oom_kill 0 and no rejected insert.
# A prune, a `relay alias`, a `relay block` or an import in these two hours spoils the run.
# Tools: docker compose, git, awk.
set -eu
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need "docker compose" docker git awk
staging "${1:-}"; d=$DIR; RUN=$RUNS/run-census
rm -rf "$RUN"; mkdir -p "$RUN"
same_build "$d" collect census maintain
date +%s%3N > "$RUN/RUN_START"; start=$(cat "$RUN/RUN_START"); day0=$((start / 86400000))
since="fromUnixTimestamp64Milli(toInt64($start))"; pgsince="to_timestamp($start / 1000.0)"
run_marks "$RUN" "$d" collect census maintain
rowsum="count(), sum(cityHash64(created_at, id, relay, method, src, first_seen, insert_day, kind))"

# old_rows: per month, the count and the sum of the sightings that the two hours must leave as they are: of an insert day
# before the start, or of a live or req session of this installation, first seen more than 10 min before the start.
# (collect writes the time of arrival within seconds, so a row that comes later with an older time is a copy.)
old_rows() {
  ch "$d" "SELECT multiIf(created_at < 1577836800, 0, created_at >= 2208988800, 1, toYYYYMM(toDateTime(least(created_at, 4294967295)))) AS p, $rowsum
           FROM bigbrotr.sightings FINAL
           WHERE insert_day < $day0 OR (src = 0 AND method IN ('live', 'req', 'live_auth', 'req_auth') AND first_seen < $since - INTERVAL 10 MINUTE)
           GROUP BY p ORDER BY p SETTINGS do_not_merge_across_partitions_select_final = 1 FORMAT TSV" || acc_fail "the sightings cannot be read"
}
pg "$d" "SELECT url, attempts FROM candidate" > "$RUN/candidates.start"
pg "$d" "SELECT id, state FROM relay" > "$RUN/relays.start"
old_rows > "$RUN/sightings.start"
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

# 3. The relays whose alias decision a test changed, "<A> <B>": B is the relay that A counts for now (its target, or A
# itself when a second test made it a relay again), with sightings of A from before the day of the start. A month that was
# removed whole is left out: a rebuild copies its rows as they are.
pg "$d" "SELECT r.id, r.alias_of FROM relay AS r WHERE r.state = 'alias' AND r.alias_method = 'live-v1' AND r.alias_at >= $pgsince
           AND EXISTS (SELECT 1 FROM relay_state_log AS l WHERE l.relay = r.id AND l.at >= $pgsince AND l.from_state = 'active' AND l.to_state = 'alias')
           AND EXISTS (SELECT 1 FROM relay AS t WHERE t.id = r.alias_of AND t.state <> 'alias')
         UNION SELECT r.id, r.id FROM relay AS r WHERE r.state = 'active' AND EXISTS (SELECT 1 FROM relay_state_log AS l WHERE l.relay = r.id
           AND l.at >= $pgsince AND l.from_state = 'alias' AND l.to_state = 'active' AND l.reason IN ('alias-retest', 'validated')) ORDER BY 1" > "$RUN/changed.txt"
[ -s "$RUN/changed.txt" ] || acc_fail "no test changed an alias decision in two hours, so nothing shows that the statistics follow: run again"
gone=$(ch "$d" "SELECT arrayStringConcat(groupUniqArray(replaceAll(m, '-', '')), ',') FROM bigbrotr.prune_log FINAL
                ARRAY JOIN extractAll(arg, '\\\\d{4}-?\\\\d{2}') AS m WHERE what IN ('months', 'keep', 'provenance')") || acc_fail "prune_log cannot be read"
kept="NOT IN [${gone:-0}]"
state() { pg "$d" "SELECT canon, done_insert_day, epoch, state FROM derived WHERE tbl = 'relay_day'"; }
uuid() { ch "$d" "SELECT uuid FROM system.tables WHERE database = 'bigbrotr' AND name = 'relay_day'"; }
read -r canon0 done0 epoch0 _ << EOT
$(state)
EOT
[ -n "${done0:-}" ] || acc_fail "derived has no row of relay_day"
ch "$d" "SELECT DISTINCT relay FROM bigbrotr.sightings WHERE relay IN ($(cut -d' ' -f1 "$RUN/changed.txt" | paste -sd, -)) AND insert_day <= $done0 AND insert_day < $day0
           AND toYYYYMM(toDateTime(least(created_at, 4294967295))) $kept" | awk 'FILENAME == ARGV[1] { k[$1] = 1; next } $1 in k' - "$RUN/changed.txt" > "$RUN/judged.txt"
[ -s "$RUN/judged.txt" ] || acc_fail "no relay with a changed alias decision has sightings from before the day of the start: run again"
closed="SELECT $rowsum FROM bigbrotr.sightings FINAL WHERE insert_day <= $done0 SETTINGS do_not_merge_across_partitions_select_final = 1"
uuid0=$(uuid); sum0=$(ch "$d" "$closed")
rebuild "$d" relay_day
i=0
while [ "$(pg "$d" "SELECT count(*) FROM job WHERE name = 'rebuild:relay_day' AND state IN ('queued', 'running')")" != 0 ]; do
  i=$((i + 1)); [ $i -le 360 ] || acc_fail "a rebuild of relay_day is still queued or running after 60 min"
  sleep 10
done
read -r canon upto epoch state << EOT
$(state)
EOT
[ "${state:-}" = ok ] || acc_fail "relay_day is '${state:-nowhere}' in derived after its rebuild"
[ "$(uuid)" != "$uuid0" ] || acc_fail "relay_day is the same table after its rebuild"
check "$epoch" ">" "$epoch0" "epoch of relay_day after its rebuild"
check "$canon" ">=" "$canon0" "version of the relay map of relay_day after its rebuild"
# "<A> <B> <O>": O is the relay that A counted for at the start, by the newest map before it.
ch "$d" "SELECT relay, argMaxIf(canonical, version, version <= $canon), argMaxIf(canonical, version, at < $since) FROM bigbrotr.relay_of_url
         WHERE relay IN ($(cut -d' ' -f1 "$RUN/judged.txt" | paste -sd, -)) GROUP BY relay" \
  | awk 'FILENAME == ARGV[1] { m[$1] = $2; o[$1] = $3; next } { b = m[$1] ? m[$1] : $1; if (b != $2) print $1, $2 > "/dev/stderr"; else print $1, $2, o[$1] ? o[$1] : $1 }' \
    - "$RUN/judged.txt" > "$RUN/map.txt" 2> "$RUN/unmapped.txt"
[ ! -s "$RUN/unmapped.txt" ] || acc_fail "the relay map does not follow these decisions (relay, its canonical relay): $(head -n 5 "$RUN/unmapped.txt" | paste -sd';' -)"
[ -n "$(awk '$2 != $3' "$RUN/map.txt")" ] || acc_fail "each changed decision was taken back between two loads of the relay map: run again"
as=$(awk '$1 != $2 && $2 != $3 { print $1 }' "$RUN/map.txt" | paste -sd, -)
[ -z "$as" ] || check "$(ch "$d" "SELECT count() FROM bigbrotr.relay_day FINAL WHERE relay IN ($as) AND toYYYYMM(day) $kept")" == 0 "rows of relay_day that still count an alias apart"
# relay_day of each B and O against a count of the pairs (event, relay) through the map, without the relays of an import.
xs=$(awk '{ print $2; print $3 }' "$RUN/map.txt" | sort -un | paste -sd, -)
ch "$d" "SELECT relay, day, sum(n) FROM bigbrotr.relay_day FINAL WHERE relay IN ($xs) AND insert_day <= $upto AND toYYYYMM(day) $kept
         GROUP BY relay, day ORDER BY relay, day" > "$RUN/relay_day.tsv"
ch "$d" "WITH m AS (SELECT relay, argMax(canonical, version) AS c FROM bigbrotr.relay_of_url WHERE version <= $canon GROUP BY relay)
         SELECT k, toDate(toDateTime(least(created_at, 4294967295))) AS day, count() FROM (
           SELECT DISTINCT if(m.c = 0, s.relay, m.c) AS k, s.created_at AS created_at, s.id AS id FROM bigbrotr.sightings AS s LEFT JOIN m ON m.relay = s.relay
           WHERE s.insert_day <= $upto AND s.relay NOT IN (SELECT id FROM bigbrotr.relays WHERE network = 'import')
             AND (s.relay IN (SELECT relay FROM m WHERE c IN ($xs)) OR s.relay IN ($xs) AND s.relay NOT IN (SELECT relay FROM m)))
         GROUP BY k, day HAVING toYYYYMM(day) $kept ORDER BY k, day SETTINGS join_use_nulls = 0" > "$RUN/direct.tsv"
test -s "$RUN/direct.tsv" || acc_fail "the direct count is empty"
cmp -s "$RUN/relay_day.tsv" "$RUN/direct.tsv" || { diff "$RUN/relay_day.tsv" "$RUN/direct.tsv" | head -n 6 >&2; acc_fail "relay_day is not the direct count of the sightings (relay, day, pairs above)"; }

# No sighting moved: none was copied from an alias to its relay, none changed in the rebuild or in the two hours.
pairs=$(awk '$1 != $2 { a = a "," $1; b = b "," $2 } END { print substr(a, 2), substr(b, 2) }' "$RUN/map.txt")
if [ "$pairs" != " " ]; then
  as=${pairs% *} bs=${pairs#* }
  check "$(ch "$d" "SELECT count() FROM bigbrotr.sightings FINAL WHERE relay IN ($bs) AND insert_day >= $day0 AND (relay, created_at, id, method, src, first_seen) IN (
                      SELECT transform(relay, CAST([$as] AS Array(UInt32)), CAST([$bs] AS Array(UInt32)), toUInt32(0)), created_at, id, method, src, first_seen
                      FROM bigbrotr.sightings FINAL WHERE relay IN ($as) AND insert_day < $day0)")" == 0 "sightings copied from an alias to its relay"
fi
[ "$(ch "$d" "$closed")" = "$sum0" ] || acc_fail "the rebuild changed rows of sightings"
removed=$(ch "$d" "SELECT arrayStringConcat(groupUniqArray(replaceAll(m, '-', '')), ' ') FROM bigbrotr.prune_log FINAL
                   ARRAY JOIN extractAll(arg, '\\\\d{4}-?\\\\d{2}') AS m WHERE what IN ('months', 'keep', 'provenance') AND updated >= $since")
old_rows > "$RUN/sightings.end"
for f in start end; do awk -v rm=" $removed " '!index(rm, " " $1 " ")' "$RUN/sightings.$f" > "$RUN/rows.$f"; done
cmp -s "$RUN/rows.start" "$RUN/rows.end" || { diff "$RUN/rows.start" "$RUN/rows.end" >&2 || true; acc_fail "sightings from before the start changed or came in the two hours (month, rows, sum above; a chain more than 10 min late also shows here)"; }
check "$(ch "$d" "SELECT count() FROM system.mutations WHERE database = 'bigbrotr' AND table = 'sightings' AND create_time >= toDateTime(intDiv($start, 1000))")" == 0 "mutations of sightings since the start"
echo "$ACC_NAME: $(grep -c . "$RUN/map.txt") changed decisions: relay_day equals the direct count on $(grep -c . "$RUN/direct.tsv") days of a relay, and no sighting moved"

# 4. Tor, by the name of the host and not by the network that the product wrote.
tor=$(ch "$d" "SELECT uniqExact(relay) FROM bigbrotr.checks WHERE type = 'open' AND at >= $since AND status IN ('ok', 'fail')
               AND relay IN (SELECT id FROM bigbrotr.relays WHERE endsWith(extract(url, '^wss?://([^/:?#]*)'), '.onion'))")
check "$tor" ">=" 5 "Tor relays with an open check, ok or fail"

# 5. The run.
same_build "$d" collect census maintain
no_oom "$RUN" "$d"
no_insert_rejected "$RUN" "$d"
echo "$ACC_NAME: $tor Tor relays opened; oom_kill 0; no insert rejected"
