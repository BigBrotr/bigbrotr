#!/bin/sh
# v0.5 exit, row 5 of docs/EXIT.md#v0.5: the census on real relays, on the staging stack ($STAGING, default /work/staging,
# project bigbrotr-staging; its install folder $STAGING_DIR, default $STAGING/current; the run folder $RUN, default
# $STAGING/run-v0.5-census, outside the install folder), at most about 2 h (estimate) (docs/spec/census.md#exit-tests;
# docs/EXIT.md#runs; docs/spec/deploy.md#staging). Compose in the install folder must resolve to the project
# bigbrotr-staging (its .env sets COMPOSE_PROJECT_NAME), else the script fails. Tor is on in the staging bigbrotr.toml
# (networks = ["clearnet", "tor"]). Two modes:
#   sh tests/acceptance/v0.5-census.sh start   when the run starts: writes RUN_START (Unix ms) and RUN_COMMIT (the label
#                                              org.opencontainers.image.revision of the collect image) into $RUN, the
#                                              RestartCount of collect, census and maintain (lib.sh run_marks), the
#                                              attempts of each candidate and the catch-all endpoints
#   sh tests/acceptance/v0.5-census.sh         the check, when the run ends (about 2 h later)
# SQL is the script's own, through lib.sh ch and pg on the staging folder (ClickHouse user admin, secrets/ch_admin).
# The check first judges the run (docs/EXIT.md#runs): RUN_COMMIT is an ancestor of the commit under test with the same
# record path (lib.sh run_commit); collect and census run the build of RUN_COMMIT (the label
# org.opencontainers.image.revision of their images). Printed, not judged (row 5 lists neither): the same containers as
# at RUN_START with oom_kill 0 (lib.sh no_oom) and no InsertRejected (lib.sh no_insert_rejected). The census code is
# outside the record path: to judge the run on the exact build it ran, run the check with COMMIT=$(cat $RUN/RUN_COMMIT)
# (default COMMIT: origin/dev, lib.sh).
# Pass values, one check each (docs/EXIT.md#v0.5 row 5):
# - at least 5,000 candidates validated, by validations that ran to their end, counted apart: passes, the distinct
#   relays with a relay_state_log row with reason `validated` into `active` or `alias` since RUN_START that is the first
#   registry row of the relay (from_state empty: a candidate, not a re-validated alias or dormant row); failures, the
#   candidate URLs whose `attempts` went up since RUN_START (attempts at the end above attempts at RUN_START), each
#   counted once however many attempts it added, only for the URLs with no `relay` row at the check (so a pass that also
#   adds an attempt is not counted twice);
# - a verdict in alias_tests for every URL the alias test tests: each relay with a relay_state_log row into or out of
#   `alias` since RUN_START (from_state differs from to_state), and each candidate validated since RUN_START on an
#   endpoint (scheme, host, port) that is catch-all at RUN_START or at the check, has an alias_tests row since
#   RUN_START: the row of its URL (or its relay id), or the endpoint row of its scheme, host and port with
#   catch_all = 1 (any row of that scheme, host and port, whatever its path: the row does not fix the path). An endpoint
#   is catch-all when the registry says so (endpoint.catch_all at RUN_START or at the check), or when an alias_tests row
#   of its scheme, host and port has catch_all = 1 in the 30 days before RUN_START or since (step 1 is cached 30 days;
#   the script's own record, not only the product's flag). The
#   rows on the host classes of the row (catch-all, hosts with at least 10 URLs, haven hosts of
#   tests/acceptance/data/families.tsv, hypertuna.com, lang.relays.land) are printed; a class with no test since RUN_START adds no check (step 1 is kept 30 days);
# - a changed alias decision changes relay_day after `maintain rebuild relay_day` and no sightings row: a relay A that
#   the live test turned from `active` into an alias of B since RUN_START (B not an alias itself), with sightings rows
#   (ins up to done_ins of relay_day), so a relay_day built without the decision has rows of A. Months removed as a
#   whole (prune_log `months`, `keep`, `provenance`) are left out, because a rebuild copies their rows unchanged.
#   The run must hold such a change: a run with only `alias` to `active` changes (a "separate" re-test) fails here
#   ("run again"), on the safe side.
#   After the rebuild: relay_day has a new uuid in system.tables (EXCHANGE TABLES swapped in a new table: the
#   script's own sign) and a new epoch in `derived` (it was rebuilt), its relay map version (`derived.canon`) is not older
#   than before and not older than the relay_canon row since RUN_START that maps A to B, and the map at that version
#   maps A to B (so the check holds also when the daily reload applied the decision during the run, before the manual
#   rebuild: the version is compared, not the pending changes); relay_day has no row of A; the sum of
#   n of B per day equals the direct count of distinct (created_at, id) of the sightings whose address maps to B in
#   the map at that version (the script's own argMax(canonical, version) over relay_canon rows with version up to it,
#   an address with no such row is its own relay; not the product's dictionary), ins up to the new done_ins, pseudo
#   relays left out; and the sightings did not change: count and checksum of every column of all sightings (FINAL) with ins up to the old done_ins are equal before
#   and after, and no mutation of bigbrotr.sightings was created during the rebuild;
# - at least 5 Tor relays with an `open` check `ok` or `fail` since RUN_START, by census or collect; a Tor relay is a
#   relay whose URL host ends in .onion (the script's own test, not the product's `network`).
# Tools: docker compose, docker, git, python3, awk, comm.
set -eu
STAGING=${STAGING:-/work/staging}
RUN=${RUN:-$STAGING/run-v0.5-census}
FAMILIES=tests/acceptance/data/families.tsv
ACC_NAME=v0.5-census
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need "docker compose" docker git python3 awk comm
d=${STAGING_DIR:-$STAGING/current}
test -s "$d/compose.yaml" || acc_fail "no staging stack in $d (compose.yaml): the run did not happen"
case "$(cd "$RUN" 2> /dev/null && pwd -P)/" in "$(cd "$d" && pwd -P)"/*) acc_fail "the run folder $RUN is inside the install folder $d";; esac
p=$(cd "$d" && docker compose config --no-interpolate --format json < /dev/null | python3 -I -c 'import json, sys; print(json.load(sys.stdin)["name"])' 2> /dev/null) \
  || acc_fail "docker compose config failed in $d"
[ "$p" = bigbrotr-staging ] || acc_fail "Compose in $d addresses the project '$p', not bigbrotr-staging (set COMPOSE_PROJECT_NAME in $d/.env)"
# The port of a relay URL in PostgreSQL: written, else the default of its scheme.
PORT="coalesce(substring(r.url from '^wss?://(?:\[[^]]*\]|[^/:]*):([0-9]+)')::integer, CASE WHEN r.url LIKE 'wss:%' THEN 443 ELSE 80 END)"
# The first registry row of a relay: a candidate that enters the registry (no state before).
FIRST="(l.from_state IS NULL OR l.from_state = '')"
# The catch-all endpoints now, one line "<host name> <scheme> <port>".
catch_all() { pg "$d" "SELECT h.name, e.scheme, e.port FROM endpoint AS e JOIN host AS h ON h.id = e.host WHERE e.catch_all"; }
# The host and the port of a relay URL in ClickHouse (own regex: domain() and port() give '' and 0 for IPv6).
CHHOST="extract(url, '^wss?://([[][^]]*[]]|[^/:?#]*)')"
CHPORT="if(extract(url, '^wss?://(?:[[][^]]*[]]|[^/:?#]*):([0-9]+)') = '', if(protocol(url) = 'wss', 443, 80),
           toUInt32(extract(url, '^wss?://(?:[[][^]]*[]]|[^/:?#]*):([0-9]+)')))"

if [ "${1:-}" = start ]; then
  mkdir -p "$RUN"
  python3 -c 'import time; print(int(time.time() * 1000))' > "$RUN/RUN_START"
  c=$(cd "$d" && docker compose ps -q collect | head -n 1)
  [ -n "$c" ] || acc_fail "collect does not run in $d at the start of the run"
  docker inspect -f '{{index .Config.Labels "org.opencontainers.image.revision"}}' "$c" > "$RUN/RUN_COMMIT"
  grep -qxE '[0-9a-f]{40}' "$RUN/RUN_COMMIT" || acc_fail "the collect image in $d has no revision label: no RUN_COMMIT"
  run_marks "$RUN" "$d" collect census maintain
  pg "$d" "SELECT url, attempts FROM candidate" > "$RUN/candidates.start" || acc_fail "cannot read the candidate table"
  catch_all > "$RUN/catch-all.start" || acc_fail "cannot read the endpoint table"
  echo "$ACC_NAME: RUN_START $(cat "$RUN/RUN_START"), RUN_COMMIT $(cat "$RUN/RUN_COMMIT") written to $RUN; $(grep -c . "$RUN/candidates.start" || true) candidates, $(grep -c . "$RUN/catch-all.start" || true) catch-all endpoints"
  exit 0
fi

test -s "$RUN/RUN_START" || acc_fail "no $RUN/RUN_START: run the start mode when the census run starts"
start=$(cat "$RUN/RUN_START")
run_commit "$RUN"
rc=$(cat "$RUN/RUN_COMMIT")
for v in collect census; do
  c=$(cd "$d" && docker compose ps -q "$v" | head -n 1)
  [ -n "$c" ] || acc_fail "$v does not run in $d"
  r=$(docker inspect -f '{{index .Config.Labels "org.opencontainers.image.revision"}}' "$c" 2> /dev/null) || r=""
  [ "$r" = "$rc" ] || acc_fail "$v in $d runs the build of '${r:-no revision label}', not of RUN_COMMIT $rc"
done
# Printed, not judged: row 5 does not list oom_kill or InsertRejected (docs/EXIT.md#runs: only in the rows that list them).
for f in no_oom no_insert_rejected; do
  if r=$( ($f "$RUN" "$d") 2>&1); then echo "$ACC_NAME: $f: ok (printed only, row 5 does not list it)"
  else echo "$ACC_NAME: $f: not met (printed only, row 5 does not list it): $(echo "$r" | sed "s/^$ACC_NAME: //" | tr '\n' ' ')"; fi
done
since="fromUnixTimestamp64Milli(toInt64($start))"
pgsince="to_timestamp($start / 1000.0)"
echo "$ACC_NAME: $(( ($(date +%s) - start / 1000) / 60 )) min since RUN_START (the row: at most about 2 h, estimate)"

# At least 5,000 candidates validated: passes and failures counted apart.
passed=$(pg "$d" "SELECT count(DISTINCT l.relay) FROM relay_state_log AS l WHERE reason = 'validated' AND to_state IN ('active', 'alias') AND $FIRST
                   AND at >= $pgsince") \
  || acc_fail "cannot read relay_state_log"
pg "$d" "SELECT c.url, c.attempts FROM candidate AS c WHERE NOT EXISTS (SELECT 1 FROM relay AS r WHERE r.url = c.url)" \
  > "$RUN/candidates.end" || acc_fail "cannot read the candidate table"
failed=$(awk 'FILENAME == ARGV[1] { a[$1] = $2; next } $2 > ($1 in a ? a[$1] : 0) { n++ } END { print n + 0 }' \
  "$RUN/candidates.start" "$RUN/candidates.end")
echo "$ACC_NAME: validations since RUN_START: $passed passes (relays, relay_state_log reason validated), $failed failures (candidate URLs whose attempts went up, each once; no relay row)"
check $((passed + failed)) ">=" 5000 "candidates validated since RUN_START (passes + failures)"

# The alias test writes a verdict for every URL it tests.
ch "$d" "SELECT relay, url, toString(verdict), ifNull(catch_all, 2), protocol(url), $CHHOST, $CHPORT
         FROM bigbrotr.alias_tests WHERE at >= $since FORMAT TSV" > "$RUN/alias_tests.tsv" || acc_fail "cannot read bigbrotr.alias_tests"
echo "$ACC_NAME: alias_tests rows since RUN_START: $(grep -c . "$RUN/alias_tests.tsv" || true)"
cut -f6 "$RUN/alias_tests.tsv" | sort -u > "$RUN/hosts-tested.txt"
pg "$d" "SELECT h.name FROM relay AS r JOIN host AS h ON h.id = r.host GROUP BY h.name HAVING count(*) >= 10" | sort -u > "$RUN/hosts-many.txt"
awk -F '\t' '$2 == "haven" { h = $1; sub(/^wss?:\/\//, "", h); sub(/\/.*/, "", h); sub(/:[0-9]+$/, "", h); print h }' \
  "$FAMILIES" | sort -u > "$RUN/hosts-haven.txt"
echo "$ACC_NAME: hosts tested since RUN_START: $(grep -c . "$RUN/hosts-tested.txt" || true); rows with catch_all = 1 $(awk -F '\t' '$4 == 1' "$RUN/alias_tests.tsv" | wc -l);" \
  "hosts with at least 10 URLs $(comm -12 "$RUN/hosts-many.txt" "$RUN/hosts-tested.txt" | wc -l); haven hosts $(comm -12 "$RUN/hosts-haven.txt" "$RUN/hosts-tested.txt" | wc -l);" \
  "hypertuna.com $(grep -cx hypertuna.com "$RUN/hosts-tested.txt" || true); lang.relays.land $(grep -cx lang.relays.land "$RUN/hosts-tested.txt" || true)"
catch_all > "$RUN/catch-all.end" || acc_fail "cannot read the endpoint table"
ch "$d" "SELECT DISTINCT $CHHOST, protocol(url), $CHPORT FROM bigbrotr.alias_tests
         WHERE catch_all = 1 AND at >= $since - INTERVAL 30 DAY FORMAT TSV" > "$RUN/catch-all.tsv" \
  || acc_fail "cannot read bigbrotr.alias_tests"
tr '\t' ' ' < "$RUN/catch-all.tsv" > "$RUN/catch-all.tests"
sort -u "$RUN/catch-all.start" "$RUN/catch-all.end" "$RUN/catch-all.tests" > "$RUN/catch-all.any"
echo "$ACC_NAME: catch-all endpoints: $(grep -c . "$RUN/catch-all.any" || true) ($(sort -u "$RUN/catch-all.start" "$RUN/catch-all.end" | grep -c . || true) from endpoint.catch_all, $(grep -c . "$RUN/catch-all.tests" || true) from alias_tests rows with catch_all = 1)"
# The relays that need a verdict: "<id> <url> <host> <scheme> <port> <why>".
pg "$d" "SELECT DISTINCT r.id, r.url, coalesce(h.name, '-'), split_part(r.url, ':', 1), $PORT, 'alias' FROM relay_state_log AS l
           JOIN relay AS r ON r.id = l.relay LEFT JOIN host AS h ON h.id = r.host
         WHERE l.at >= $pgsince AND (l.to_state = 'alias' OR l.from_state = 'alias') AND l.from_state IS DISTINCT FROM l.to_state" > "$RUN/alias-changes.txt" \
  || acc_fail "cannot read relay_state_log"
pg "$d" "SELECT DISTINCT r.id, r.url, coalesce(h.name, '-'), split_part(r.url, ':', 1), $PORT, 'validated' FROM relay_state_log AS l
           JOIN relay AS r ON r.id = l.relay LEFT JOIN host AS h ON h.id = r.host
         WHERE l.at >= $pgsince AND l.reason = 'validated' AND l.to_state IN ('active', 'alias') AND $FIRST" > "$RUN/validated.txt" \
  || acc_fail "cannot read relay_state_log"
# Host names are compared without the square brackets of an IPv6 address.
awk 'function h(x) { gsub(/[][]/, "", x); return x }
     FILENAME == ARGV[1] { c[h($1) " " $2 " " $3] = 1; next } (h($3) " " $4 " " $5) in c' "$RUN/catch-all.any" "$RUN/validated.txt" \
  | cat "$RUN/alias-changes.txt" - > "$RUN/need-verdict.txt"
missing=$(awk -F '\t' 'function h(x) { gsub(/[][]/, "", x); return x }
                       FILENAME == ARGV[1] { if ($1 != 0) r[$1] = 1; u[$2] = 1; if ($4 == 1) e[$5 " " h($6) " " $7] = 1; next }
                       !(($1 in r) || ($2 in u) || (($4 " " h($3) " " $5) in e)) { print $2 " (" $6 ")" }' \
  "$RUN/alias_tests.tsv" FS=' ' "$RUN/need-verdict.txt")
echo "$ACC_NAME: relays that need a verdict: $(grep -c . "$RUN/alias-changes.txt" || true) into or out of alias, $(( $(grep -c . "$RUN/need-verdict.txt" || true) - $(grep -c . "$RUN/alias-changes.txt" || true) )) validated on a catch-all endpoint"
[ -z "$missing" ] || acc_fail "relays with no alias_tests row of their URL or catch-all endpoint since RUN_START: $(echo "$missing" | head -n 5 | tr '\n' ' ')"

# A changed alias decision changes the relay statistics after the rebuild and no sightings row.
changed=$(pg "$d" "SELECT r.id, r.alias_of FROM relay AS r WHERE r.state = 'alias' AND r.alias_method = 'live-v1' AND r.alias_at >= $pgsince
  AND EXISTS (SELECT 1 FROM relay_state_log AS l WHERE l.relay = r.id AND l.at >= $pgsince AND l.from_state = 'active' AND l.to_state = 'alias')
  AND EXISTS (SELECT 1 FROM relay AS t WHERE t.id = r.alias_of AND t.state <> 'alias')
  ORDER BY r.id") || acc_fail "cannot read the registry"
[ -n "$changed" ] || acc_fail "no relay turned from active into an alias by the live test since RUN_START: the statistics change cannot be judged; run again"
read -r canon0 done0 epoch0 <<EOF
$(pg "$d" "SELECT canon, done_ins, epoch FROM derived WHERE tbl = 'relay_day'")
EOF
[ -n "${done0:-}" ] || acc_fail "no derived row of relay_day: the relay statistics do not exist"
# The months removed as a whole: their relay_day rows are copied by a rebuild, so they are left out of the checks.
removed=$(ch "$d" "SELECT arrayStringConcat(arraySort(groupUniqArray(toUInt32(replaceAll(m, '-', '')))), ',')
                   FROM bigbrotr.prune_log FINAL ARRAY JOIN extractAll(arg, '\\\\d{4}-?\\\\d{2}') AS m
                   WHERE what IN ('months', 'keep', 'provenance')") || acc_fail "cannot read bigbrotr.prune_log"
kept="toYYYYMM(day) NOT IN [${removed:-0}]"
ids=$(echo "$changed" | cut -d ' ' -f1 | paste -sd, -)
a=$(ch "$d" "SELECT relay FROM bigbrotr.sightings WHERE relay IN ($ids) AND ins <= $done0
               AND toYYYYMM(toDate(toDateTime(least(created_at, 4294967295)))) NOT IN [${removed:-0}]
             GROUP BY relay ORDER BY relay LIMIT 1") || acc_fail "cannot read bigbrotr.sightings"
[ -n "$a" ] || acc_fail "no relay that changed to an alias since RUN_START has sightings with ins up to $done0: the statistics change cannot be judged; run again"
b=$(echo "$changed" | awk -v a="$a" '$1 == a { print $2 }')
sum="SELECT count(), sum(cityHash64(created_at, id, relay, method, src, first_seen, ins, kind)) FROM bigbrotr.sightings FINAL
     WHERE ins <= $done0 SETTINGS do_not_merge_across_partitions_select_final = 1 FORMAT TSV"
before=$(ch "$d" "$sum") || acc_fail "cannot read bigbrotr.sightings"
echo "$ACC_NAME: relay $a became an alias of $b; relay_day rows of $a before the rebuild: $(ch "$d" "SELECT count() FROM bigbrotr.relay_day FINAL WHERE relay = $a AND $kept"); removed months: ${removed:-none}"
UUID="SELECT uuid FROM system.tables WHERE database = 'bigbrotr' AND name = 'relay_day'"
uuid0=$(ch "$d" "$UUID") || acc_fail "cannot read system.tables"
t0=$(ch "$d" "SELECT toUnixTimestamp(now())")
bb "$d" maintain rebuild relay_day > "$RUN/rebuild.log" 2>&1 < /dev/null || { tail -n 20 "$RUN/rebuild.log" >&2; acc_fail "maintain rebuild relay_day failed"; }
read -r canon1 done1 epoch1 <<EOF
$(pg "$d" "SELECT canon, done_ins, epoch FROM derived WHERE tbl = 'relay_day' AND state = 'ok'")
EOF
uuid1=$(ch "$d" "$UUID") || acc_fail "cannot read system.tables"
{ [ -n "$uuid1" ] && [ "$uuid1" != "$uuid0" ]; } || acc_fail "bigbrotr.relay_day has the same uuid after the rebuild ($uuid0): no new table was swapped in"
{ [ -n "${epoch1:-}" ] && [ "$epoch1" -gt "$epoch0" ]; } || acc_fail "relay_day has no new epoch after the rebuild (epoch $epoch0, then ${epoch1:-none})"
[ "$canon1" -ge "$canon0" ] || acc_fail "relay_day was rebuilt with an older relay map (canon $canon0, then $canon1)"
read -r vab mapped <<EOF
$(ch "$d" "SELECT minIf(version, canonical = $b AND at >= $since), argMaxIf(canonical, version, version <= $canon1)
           FROM bigbrotr.relay_canon WHERE relay = $a FORMAT TSV" | tr '\t' ' ')
EOF
[ "${vab:-0}" -gt 0 ] || acc_fail "relay_canon has no row since RUN_START that maps $a to $b: the decision did not reach the relay map"
[ "$canon1" -ge "$vab" ] || acc_fail "relay_day was rebuilt with map version $canon1, older than version $vab that maps $a to $b"
[ "${mapped:-0}" = "$b" ] || acc_fail "the relay map at version $canon1 maps $a to '${mapped:-none}', not to $b"
[ "$(ch "$d" "SELECT count() FROM bigbrotr.relay_day FINAL WHERE relay = $a AND $kept")" = 0 ] \
  || acc_fail "after the rebuild relay_day still counts relay $a apart from $b: the statistics did not change"
ch "$d" "SELECT day, sum(n) FROM bigbrotr.relay_day FINAL WHERE relay = $b AND ins <= $done1 AND $kept GROUP BY day ORDER BY day FORMAT TSV" \
  > "$RUN/relay_day-b.tsv" || acc_fail "cannot read bigbrotr.relay_day"
ch "$d" "WITH m AS (SELECT relay, argMax(canonical, version) AS c FROM bigbrotr.relay_canon WHERE version <= $canon1 GROUP BY relay)
         SELECT day, count() FROM (
           SELECT created_at, id FROM bigbrotr.sightings
           WHERE ins <= $done1 AND (relay IN (SELECT relay FROM m WHERE c = $b) OR (relay = $b AND relay NOT IN (SELECT relay FROM m)))
             AND relay NOT IN (SELECT id FROM bigbrotr.relays WHERE network = 'import')
           GROUP BY created_at, id)
         GROUP BY toDate(toDateTime(least(created_at, 4294967295))) AS day HAVING $kept ORDER BY day FORMAT TSV" \
  > "$RUN/direct-b.tsv" || acc_fail "cannot count the pairs of relay $b in bigbrotr.sightings"
cmp -s "$RUN/relay_day-b.tsv" "$RUN/direct-b.tsv" || { diff "$RUN/relay_day-b.tsv" "$RUN/direct-b.tsv" | head -n 6 >&2
  acc_fail "after the rebuild relay_day of $b differs from the direct count of its pairs through the relay map at version $canon1"; }
[ "$(ch "$d" "$sum")" = "$before" ] || acc_fail "the sightings changed in the rebuild (count or checksum, ins <= $done0)"
m=$(ch "$d" "SELECT count() FROM system.mutations WHERE database = 'bigbrotr' AND table = 'sightings' AND create_time >= toDateTime($t0)")
[ "$m" = 0 ] || acc_fail "the rebuild created $m mutations of bigbrotr.sightings"
echo "$ACC_NAME: after the rebuild: uuid $uuid1 (was $uuid0), epoch $epoch1 (was $epoch0), map version $canon1 (was $canon0; $a maps to $b from version $vab), no row of $a, relay_day of $b equals its direct count on $(grep -c . "$RUN/direct-b.tsv" || true) days, sightings unchanged"

# 5 Tor relays measured, by census or collect.
tor=$(ch "$d" "SELECT uniqExact(relay) FROM bigbrotr.checks WHERE type = 'open' AND at >= $since AND status IN ('ok', 'fail')
               AND relay IN (SELECT id FROM bigbrotr.relays WHERE endsWith($CHHOST, '.onion'))") || acc_fail "cannot read bigbrotr.checks"
echo "$ACC_NAME: Tor relays (URL host .onion) with an open check ok or fail since RUN_START: $tor"
check "$tor" ">=" 5 "Tor relays with an open check since RUN_START"
echo "$ACC_NAME: the census run passes"
