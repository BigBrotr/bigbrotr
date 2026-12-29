#!/bin/sh
# v0.5 exit, row 5 of docs/EXIT.md#v0.5: the census on real relays, on the staging stack ($STAGING, default /data/staging,
# project bigbrotr-staging; its install folder $STAGING_DIR, default $STAGING/current; the run folder $RUN, default
# $STAGING/run-v0.5-census, outside the install folder), at most about 2 h (estimate) (docs/spec/census.md#exit-tests;
# docs/EXIT.md#runs; docs/spec/deploy.md#staging). Compose in the install folder must resolve to the project
# bigbrotr-staging (its .env sets COMPOSE_PROJECT_NAME), else the script fails. Tor is on in the staging bigbrotr.toml
# (networks = ["clearnet", "tor"]). Two modes:
#   sh tests/acceptance/v0.5-census.sh start   when the run starts: writes RUN_START (Unix ms) and RUN_COMMIT (the label
#                                              org.opencontainers.image.revision of the collect image) into $RUN, the
#                                              container Id and raw StartedAt of collect, census and maintain (lib.sh
#                                              run_marks), the
#                                              attempts of each candidate, the catch-all endpoints, each relay and its
#                                              state, and per month the count and checksum of the sightings that the
#                                              run must leave as they are (below)
#   sh tests/acceptance/v0.5-census.sh         the check, when the run ends (about 2 h later)
# SQL is the script's own, through lib.sh ch and pg on the staging folder (ClickHouse user admin, secrets/ch_admin).
# The check first judges the run (docs/EXIT.md#runs): RUN_COMMIT is an ancestor of the commit under test with the same
# record path (lib.sh run_commit); collect, census, maintain and the image of the `cli` service (the wrapper
# ./bigbrotr runs it for `rebuild`) are the build of RUN_COMMIT (the label org.opencontainers.image.revision
# of their images). Printed, not judged (row 5 lists neither): the same containers as at RUN_START with oom_kill 0
# (lib.sh no_oom) and no InsertRejected (lib.sh no_insert_rejected).
# Pass values, one check each (docs/EXIT.md#v0.5 row 5):
# - at least 5,000 candidates validated, by validations that ran to their end, counted apart: passes, the distinct
#   relays with a relay_state_log row with reason `validated` into `active` or `alias` since RUN_START that is the first
#   registry row of the relay (from_state empty: a candidate, not a re-validated alias or dormant row); failures, the
#   candidate URLs whose `attempts` went up since RUN_START (attempts at the end above attempts at RUN_START), each
#   counted once however many attempts it added, only for the URLs with no `relay` row at the check (so a pass that also
#   adds an attempt is not counted twice);
# - a verdict in alias_tests for every URL the alias test tests: each relay with a relay_state_log row into or out of
#   `alias` since RUN_START (from_state differs from to_state; so that this list and the next miss no relay, a relay
#   that is not in the registry at the start mode needs its first relay_state_log row, and a relay whose state went
#   into or out of `alias` since the start mode needs a relay_state_log row of that change since RUN_START: the
#   registry against the start mode, own SQL), and each candidate validated since RUN_START on an
#   endpoint (scheme, host, port) that is catch-all at RUN_START or at the check, has an alias_tests row since
#   RUN_START: the row of its URL (or its relay id), or the endpoint row of its scheme, host and port with
#   catch_all = 1 (a row whose URL is the step 1 random path <scheme>://<host>[:<port>]/bb-<16 hex>,
#   census.md#alias-test; the row of another candidate of the endpoint does not count). A
#   candidate needs no row when its endpoint had no reference when it was validated (no path test runs,
#   census.md#alias-test): no other URL of the endpoint `active` (the root included), and the root not an `alias`
#   whose alias_of chain (data.md#canonical: followed while the target is an alias, at most 8 steps; a cycle maps to
#   itself) ends at an `active` relay. The state and alias_of of a relay at that time come from its newest
#   relay_state_log row before it (a relay with no relay_state_log row: its registry row now), by the script's own
#   SQL. A pair test (census.md#scheme-pair) writes the row of the candidate's URL, which counts as its row. An endpoint is catch-all
#   when any of these says so: the registry (endpoint.catch_all at RUN_START or at the check); the newest alias_tests
#   row with a catch_all value of its scheme, host and port up to RUN_START (in the 30 days before it: step 1 is cached
#   30 days) or up to the check (argMax(catch_all, at)); or the script's own step 1 at the check
#   (census.md#alias-test): for each distinct (scheme, host, port) of the candidates validated since RUN_START, one
#   connection to <scheme>://<host>:<port>/bb-<16 random hex>, one ["REQ", <sub>, {"limit":1}] (never an EVENT), and a
#   valid NIP-01 answer (census.md#validation step 2: EOSE, an EVENT with that subscription id, CLOSED with a reason,
#   or an AUTH challenge; a NOTICE alone is not enough) within the open timeout (10 s, Tor 30 s) and the silence rule
#   (30 s, Tor 90 s) makes it catch-all. At most 32 connections at a time, 8 through Tor. A .onion endpoint goes
#   through the SOCKS5 proxy of the staging `tor` service (socks5h, deploy.md#services: the name is never resolved
#   here); without that service, and for .i2p and .loki, the endpoint is skipped and the count printed. A connect,
#   TLS or timeout error before the upgrade, or HTTP 429 or 503 (a refusal, census.md#check-result), gives no
#   answer: printed as error, not catch-all. The endpoints where the script's
#   step 1 and endpoint.catch_all at the check disagree are printed. The
#   rows on the host classes of the row (catch-all, hosts with at least 10 URLs, haven hosts of
#   tests/acceptance/data/families.tsv, hypertuna.com, lang.relays.land) are printed; a class with no test since RUN_START adds no check (step 1 is kept 30 days).
#   As the row says, a change into or out of `alias` with any reason counts: `relay alias` (operator), `relay block`
#   and an import write no alias_tests row, so staging must have no such action during the run;
# - a changed alias decision changes relay_day after `rebuild relay_day` and no sightings row. Judged for
#   every relay A whose alias decision the live test changed since RUN_START and that has sightings rows with ins up
#   to done_ins of relay_day and before the day of RUN_START (at least one such relay, else "run again"), in either
#   direction: from `active` into an alias of B (B not an alias itself), or from `alias` back to `active` by a
#   re-test (relay_state_log reason `alias-retest` or `validated`; then B is A itself). Months removed as a whole
#   (prune_log `months`, `keep`, `provenance`) are left out, because a rebuild copies their rows unchanged.
#   After the rebuild, once no `rebuild:relay_day` job is queued or running (at most 60 min): relay_day has a new
#   uuid in system.tables (EXCHANGE TABLES swapped in a new table: the script's own sign), `derived` has state `ok`
#   (else its state is printed) and a new epoch, and its relay map version (`derived.canon`) is not older than
#   before. Per relay A: the map at that version maps A to B; O is the map of A at RUN_START (its newest relay_canon
#   row with `at` before RUN_START; no row: A). When O differs from B, relay_day of B and of O equals the direct count
#   (so O no longer counts A's pairs), and for an alias A relay_day has no row of A. When O equals B (the map never
#   held the other decision, such as an alias made and undone between two reloads), this is printed and only B is
#   judged. The direct count of a relay X, one query for every X: per day, the distinct (created_at, id) of the
#   sightings whose address maps to X in the map at that version (the script's own argMax(canonical, version) over
#   relay_canon rows with version up to it, an address with no such row is its own relay; not the product's
#   dictionary), ins up to the new done_ins, pseudo relays left out. No sightings row changed: for an alias A, no
#   row of B (FINAL) with ins on or after the day of RUN_START has the (created_at, id, method, src, first_seen) of a
#   row of A with ins before that day (a copy of A's old rows under B; A's rows of the run are left out, because A
#   and B are one server and can receive one event in the same ms); per month (the partition value), the count and
#   the checksum of
#   every column of the sightings (FINAL) with ins before the UTC day of RUN_START, or local (src 0) live or req rows
#   first seen more than 10 min before RUN_START, are equal at RUN_START and at the check (a late copy of an old key
#   merges by min, so these rows cannot change; collect writes the receive time within seconds, so a row added in the
#   run with an older first_seen, such as a copy of A's rows under B, shows; the months that prune_log shows removed
#   as a whole since RUN_START are left out; A is a relay with rows before the day of RUN_START), the same holds for ins up to the old done_ins before and after
#   the rebuild, and no mutation of bigbrotr.sightings (ALTER UPDATE or DELETE, lightweight DELETE) was created since
#   RUN_START (a prune with --kinds, --author, --id or --import during the run also fails here: run again);
# - at least 5 Tor relays with an `open` check `ok` or `fail` since RUN_START, by census or collect; a Tor relay is a
#   relay whose URL host ends in .onion (the script's own test, not the product's `network`).
# Tools: docker compose, docker, git, python3 with the module websockets (13 or later; Debian: python3-websockets),
# awk, comm.
set -eu
STAGING=${STAGING:-/data/staging}
RUN=${RUN:-$STAGING/run-v0.5-census}
FAMILIES=tests/acceptance/data/families.tsv
ACC_NAME=v0.5-census
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need "docker compose" docker git python3 awk comm
python3 -I -c 'import websockets.sync.client' 2> /dev/null \
  || acc_fail "python3 module websockets (13 or later) is not installed: install it on this host (Debian: python3-websockets)"
d=${STAGING_DIR:-$STAGING/current}
test -s "$d/compose.yaml" || acc_fail "no staging stack in $d (compose.yaml): the run did not happen"
case "$(cd "$RUN" 2> /dev/null && pwd -P)/" in "$(cd "$d" && pwd -P)"/*) acc_fail "the run folder $RUN is inside the install folder $d";; esac
p=$(cd "$d" && docker compose config --no-interpolate --format json < /dev/null | python3 -I -c 'import json, sys; print(json.load(sys.stdin)["name"])' 2> /dev/null) \
  || acc_fail "docker compose config failed in $d"
[ "$p" = bigbrotr-staging ] || acc_fail "Compose in $d addresses the project '$p', not bigbrotr-staging (set COMPOSE_PROJECT_NAME in $d/.env)"
# port_of ALIAS: the port of the URL of the relay row ALIAS in PostgreSQL: written, else the default of its scheme.
port_of() { echo "coalesce(substring($1.url from '^wss?://(?:\[[^]]*\]|[^/:]*):([0-9]+)')::integer, CASE WHEN $1.url LIKE 'wss:%' THEN 443 ELSE 80 END)"; }
PORT=$(port_of r)
# The first registry row of a relay: a candidate that enters the registry (no state before).
FIRST="(l.from_state IS NULL OR l.from_state = '')"
# The catch-all endpoints now, one line "<host name> <scheme> <port>".
catch_all() { pg "$d" "SELECT h.name, e.scheme, e.port FROM endpoint AS e JOIN host AS h ON h.id = e.host WHERE e.catch_all"; }
# The host and the port of a relay URL in ClickHouse (own regex: domain() and port() give '' and 0 for IPv6).
CHHOST="extract(url, '^wss?://([[][^]]*[]]|[^/:?#]*)')"
CHPORT="if(extract(url, '^wss?://(?:[[][^]]*[]]|[^/:?#]*):([0-9]+)') = '', if(protocol(url) = 'wss', 443, 80),
           toUInt32(extract(url, '^wss?://(?:[[][^]]*[]]|[^/:?#]*):([0-9]+)')))"
# sightings_months START: per month of sightings (its partition value), the count and the checksum of every column of
# the rows (FINAL) that a run that starts at START (Unix ms) must leave as they are: ins before the UTC day of START
# (days since 1970-01-01), or a local live or req row (src 0) first seen more than 10 min before START (collect writes
# the receive time within seconds; a copy of an old row made in the run would carry its old first_seen). One line
# "<month> <count> <sum>".
sightings_months() {
  o=$(ch "$d" "SELECT multiIf(created_at < 1577836800, 0, created_at >= 2208988800, 1, toYYYYMM(toDateTime(least(created_at, 4294967295)))) AS p,
                  count(), sum(cityHash64(created_at, id, relay, method, src, first_seen, ins, kind))
           FROM bigbrotr.sightings FINAL
           WHERE ins < intDiv($1, 86400000)
              OR (src = 0 AND method IN ('live', 'req', 'live_auth', 'req_auth') AND first_seen < fromUnixTimestamp64Milli(toInt64($1 - 600000)))
           GROUP BY p ORDER BY p
           SETTINGS do_not_merge_across_partitions_select_final = 1 FORMAT TSV") || return 1
  [ -z "$o" ] || printf '%s\n' "$o" | tr '\t' ' '
}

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
  pg "$d" "SELECT id, state FROM relay ORDER BY id" > "$RUN/relays.start" || acc_fail "cannot read the relay table"
  rm -f "$RUN/sightings.day"
  sightings_months "$(cat "$RUN/RUN_START")" > "$RUN/sightings.start" || acc_fail "cannot read bigbrotr.sightings"
  echo $(($(cat "$RUN/RUN_START") / 86400000)) > "$RUN/sightings.day"
  echo "$ACC_NAME: RUN_START $(cat "$RUN/RUN_START"), RUN_COMMIT $(cat "$RUN/RUN_COMMIT") written to $RUN; $(grep -c . "$RUN/candidates.start" || true) candidates, $(grep -c . "$RUN/catch-all.start" || true) catch-all endpoints, $(grep -c . "$RUN/relays.start" || true) relays, $(grep -c . "$RUN/sightings.start" || true) months of sightings that the run must leave as they are"
  exit 0
fi

test -s "$RUN/RUN_START" || acc_fail "no $RUN/RUN_START: run the start mode when the census run starts"
start=$(cat "$RUN/RUN_START")
run_commit "$RUN"
rc=$(cat "$RUN/RUN_COMMIT")
for v in collect census maintain; do
  c=$(cd "$d" && docker compose ps -q "$v" | head -n 1)
  [ -n "$c" ] || acc_fail "$v does not run in $d"
  r=$(docker inspect -f '{{index .Config.Labels "org.opencontainers.image.revision"}}' "$c" 2> /dev/null) || r=""
  [ "$r" = "$rc" ] || acc_fail "$v in $d runs the build of '${r:-no revision label}', not of RUN_COMMIT $rc"
done
# The wrapper ./bigbrotr runs `docker compose run --rm cli`: the image of the service cli runs the rebuild.
ci=$(cd "$d" && docker compose --profile cli config --format json < /dev/null | python3 -I -c 'import json, sys; print(json.load(sys.stdin)["services"]["cli"]["image"])' 2> /dev/null) \
  || acc_fail "the Compose project in $d has no service cli with an image (the wrapper ./bigbrotr runs it)"
r=$(docker image inspect -f '{{index .Config.Labels "org.opencontainers.image.revision"}}' "$ci" 2> /dev/null) || r=""
[ "$r" = "$rc" ] || acc_fail "the cli image $ci in $d is the build of '${r:-no revision label}', not of RUN_COMMIT $rc"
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
# Its rows wait in alias_journal (PostgreSQL, data.md) until the next round sends them to alias_tests: the check reads
# alias_tests once no row of a test before now waits there, 20 minutes at most.
now=$(($(date +%s) * 1000)) tries=0
while :; do
  left=$(pg "$d" "SELECT count(*) FROM alias_journal WHERE (test ->> 'at')::bigint < $now") || acc_fail "cannot read alias_journal"
  [ "$left" != 0 ] || break
  tries=$((tries + 1))
  [ "$tries" -le 120 ] || acc_fail "$left rows of alias tests still wait in alias_journal after 20 min: does the census run?"
  sleep 10
done
ch "$d" "SELECT relay, url, toString(verdict), ifNull(catch_all, 2), protocol(url), $CHHOST, $CHPORT,
                match(url, '^wss?://[^/]*/bb-[0-9a-f]{16}\$')
         FROM bigbrotr.alias_tests FINAL WHERE at >= $since FORMAT TSV" > "$RUN/alias_tests.tsv" || acc_fail "cannot read bigbrotr.alias_tests"
echo "$ACC_NAME: alias_tests rows since RUN_START: $(grep -c . "$RUN/alias_tests.tsv" || true)"
cut -f6 "$RUN/alias_tests.tsv" | sort -u > "$RUN/hosts-tested.txt"
pg "$d" "SELECT h.name FROM relay AS r JOIN host AS h ON h.id = r.host GROUP BY h.name HAVING count(*) >= 10" | sort -u > "$RUN/hosts-many.txt"
awk -F '\t' '$2 == "haven" { h = $1; sub(/^wss?:\/\//, "", h); sub(/\/.*/, "", h); sub(/:[0-9]+$/, "", h); print h }' \
  "$FAMILIES" | sort -u > "$RUN/hosts-haven.txt"
echo "$ACC_NAME: hosts tested since RUN_START: $(grep -c . "$RUN/hosts-tested.txt" || true); rows with catch_all = 1 $(awk -F '\t' '$4 == 1' "$RUN/alias_tests.tsv" | wc -l);" \
  "hosts with at least 10 URLs $(comm -12 "$RUN/hosts-many.txt" "$RUN/hosts-tested.txt" | wc -l); haven hosts $(comm -12 "$RUN/hosts-haven.txt" "$RUN/hosts-tested.txt" | wc -l);" \
  "hypertuna.com $(grep -cx hypertuna.com "$RUN/hosts-tested.txt" || true); lang.relays.land $(grep -cx lang.relays.land "$RUN/hosts-tested.txt" || true)"
catch_all > "$RUN/catch-all.end" || acc_fail "cannot read the endpoint table"
# The newest step 1 result of each endpoint in alias_tests: up to RUN_START (in the 30 days before it) and up to now.
ch "$d" "SELECT $CHHOST AS h, protocol(url) AS s, $CHPORT AS p FROM bigbrotr.alias_tests FINAL
         WHERE catch_all IS NOT NULL AND at >= $since - INTERVAL 30 DAY GROUP BY h, s, p
         HAVING argMaxIf(assumeNotNull(catch_all), at, at < $since) = 1 OR argMax(assumeNotNull(catch_all), at) = 1
         FORMAT TSV" > "$RUN/catch-all.tsv" || acc_fail "cannot read bigbrotr.alias_tests"
tr '\t' ' ' < "$RUN/catch-all.tsv" > "$RUN/catch-all.tests"
# The relays that need a verdict: "<id> <url> <host> <scheme> <port> <why>"; a validated candidate has a 7th word:
# `peer` when its endpoint had a reference when it was validated (census.md#alias-test), else `alone` (no path test
# runs, no row needed). The state of a relay X at time T: the to_state of its newest relay_state_log row before T,
# or its state now when it has no row; its alias_of at T: of that row, else of the registry.
state_at() { echo "coalesce((SELECT s.to_state FROM relay_state_log AS s WHERE s.relay = $1.id AND s.at < $2 ORDER BY s.at DESC LIMIT 1),
                            CASE WHEN NOT EXISTS (SELECT 1 FROM relay_state_log AS s WHERE s.relay = $1.id) THEN $1.state END)"; }
alias_at() { echo "coalesce((SELECT s.alias_of FROM relay_state_log AS s WHERE s.relay = $1.id AND s.at < $2 ORDER BY s.at DESC LIMIT 1), $1.alias_of)"; }
# same_ep X: the relay row X is on the endpoint (scheme, host, port) of the relay row r.
same_ep() { echo "$1.host = r.host AND split_part($1.url, ':', 1) = split_part(r.url, ':', 1) AND $(port_of "$1") = $PORT"; }
pg "$d" "SELECT DISTINCT r.id, r.url, coalesce(h.name, '-'), split_part(r.url, ':', 1), $PORT, 'alias' FROM relay_state_log AS l
           JOIN relay AS r ON r.id = l.relay LEFT JOIN host AS h ON h.id = r.host
         WHERE l.at >= $pgsince AND (l.to_state = 'alias' OR l.from_state = 'alias') AND l.from_state IS DISTINCT FROM l.to_state" > "$RUN/alias-changes.txt" \
  || acc_fail "cannot read relay_state_log"
pg "$d" "SELECT DISTINCT r.id, r.url, coalesce(h.name, '-'), split_part(r.url, ':', 1), $PORT, 'validated',
                CASE WHEN EXISTS (SELECT 1 FROM relay AS o WHERE o.id <> r.id AND $(same_ep o) AND $(state_at o l.at) = 'active')
                       OR EXISTS (WITH RECURSIVE c (x, n, seen) AS (
                                    SELECT o.id, 0, ARRAY[o.id] FROM relay AS o
                                    WHERE o.id <> r.id AND $(same_ep o) AND o.url ~ '^wss?://(\[[^]]*\]|[^/]*)\$'
                                      AND $(state_at o l.at) = 'alias'
                                    UNION ALL
                                    SELECT $(alias_at y l.at), c.n + 1, c.seen || $(alias_at y l.at)
                                    FROM c JOIN relay AS y ON y.id = c.x
                                    WHERE c.n < 8 AND $(state_at y l.at) = 'alias' AND $(alias_at y l.at) IS NOT NULL
                                      AND NOT $(alias_at y l.at) = ANY (c.seen))
                                  SELECT 1 FROM c JOIN relay AS z ON z.id = c.x WHERE c.n > 0 AND $(state_at z l.at) = 'active')
                     THEN 'peer' ELSE 'alone' END
         FROM relay_state_log AS l JOIN relay AS r ON r.id = l.relay LEFT JOIN host AS h ON h.id = r.host
         WHERE l.at >= $pgsince AND l.reason = 'validated' AND l.to_state IN ('active', 'alias') AND $FIRST" > "$RUN/validated.txt" \
  || acc_fail "cannot read relay_state_log"
# The registry against relay_state_log: a relay that is new since the start mode has its first relay_state_log row,
# and a relay whose state went into or out of `alias` since then has a relay_state_log row of that change since
# RUN_START. So the lists above miss no relay.
test -e "$RUN/relays.start" || acc_fail "no $RUN/relays.start: run the start mode of this script when the census run starts"
pg "$d" "SELECT r.id, r.state,
                EXISTS (SELECT 1 FROM relay_state_log AS l WHERE l.relay = r.id AND $FIRST),
                EXISTS (SELECT 1 FROM relay_state_log AS l WHERE l.relay = r.id AND l.at >= $pgsince
                          AND (l.to_state = 'alias' OR l.from_state = 'alias') AND l.from_state IS DISTINCT FROM l.to_state)
         FROM relay AS r ORDER BY r.id" > "$RUN/relays.end" || acc_fail "cannot read the relay table"
nolog=$(awk 'FILENAME == ARGV[1] { s[$1] = $2; next }
             !($1 in s) { if ($3 != "t") print $1 " (new, no first relay_state_log row)"; next }
             ((s[$1] == "alias") != ($2 == "alias")) && $4 != "t" { print $1 " (" s[$1] " to " $2 ", no relay_state_log row of the change)" }' \
        "$RUN/relays.start" "$RUN/relays.end")
echo "$ACC_NAME: relays since the start mode: $(awk 'FILENAME == ARGV[1] { s[$1] = 1; next } !($1 in s) { n++ } END { print n + 0 }' "$RUN/relays.start" "$RUN/relays.end") new, $(awk 'FILENAME == ARGV[1] { s[$1] = $2; next } ($1 in s) && ((s[$1] == "alias") != ($2 == "alias")) { n++ } END { print n + 0 }' "$RUN/relays.start" "$RUN/relays.end") into or out of alias"
[ -z "$nolog" ] || acc_fail "registry changes with no relay_state_log row: $(echo "$nolog" | head -n 5 | tr '\n' ' ')"
# The script's own step 1 (census.md#alias-test) on each endpoint of the validated candidates: "<host> <scheme> <port>
# <url>" in, "<host> <scheme> <port> <catch-all|path|error|skipped> <detail>" out. It sends one REQ, never an EVENT.
awk '!(($3 " " $4 " " $5) in s) { s[$3 " " $4 " " $5] = 1; print $3, $4, $5, $2 }' "$RUN/validated.txt" > "$RUN/endpoints.txt"
tc=$(cd "$d" && docker compose ps -q tor 2> /dev/null | head -n 1) || tc=""
tp=""
[ -z "$tc" ] || tp=$(docker inspect -f '{{range .NetworkSettings.Networks}}{{.IPAddress}} {{end}}' "$tc" 2> /dev/null | awk '{ print $1 }')
python3 -I - "${tp:+$tp:9050}" "$RUN/endpoints.txt" > "$RUN/step1.txt" <<'EOF' || acc_fail "the script's own step 1 failed"
import json, secrets, socket, struct, sys, threading, time
from concurrent.futures import ThreadPoolExecutor
from urllib.parse import urlsplit
from websockets.exceptions import ConnectionClosed, InvalidHandshake, InvalidStatus
from websockets.sync.client import connect
proxy, path = sys.argv[1], sys.argv[2]
eps = [line.split() for line in open(path) if line.strip()]
tor_slots = threading.Semaphore(8)
def recvn(s, n):
    b = b""
    while len(b) < n:
        c = s.recv(n - len(b))
        if not c:
            raise OSError("the SOCKS5 proxy closed the connection")
        b += c
    return b
def socks(host, port, t):  # TCP to host:port through the SOCKS5 proxy, which resolves the name (socks5h)
    ph, pp = proxy.rsplit(":", 1)
    s = socket.create_connection((ph, int(pp)), t)
    try:
        s.sendall(b"\x05\x01\x00")
        if recvn(s, 2) != b"\x05\x00":
            raise OSError("the SOCKS5 proxy refused the greeting")
        h = host.encode("ascii")
        s.sendall(b"\x05\x01\x00\x03" + bytes([len(h)]) + h + struct.pack(">H", port))
        r = recvn(s, 4)
        if r[1] != 0:
            raise OSError("SOCKS5 CONNECT failed with code %d" % r[1])
        if r[3] == 1:
            recvn(s, 4 + 2)
        elif r[3] == 4:
            recvn(s, 16 + 2)
        else:
            recvn(s, recvn(s, 1)[0] + 2)
        return s
    except BaseException:
        s.close()
        raise
def valid(m, sub):  # a valid NIP-01 answer, census.md#validation step 2; a NOTICE alone is not one
    if not isinstance(m, list) or not m:
        return False
    if m[0] == "EOSE":
        return True
    if m[0] == "EVENT":
        return len(m) >= 3 and m[1] == sub
    if m[0] == "CLOSED":
        return len(m) >= 3 and isinstance(m[2], str)
    if m[0] == "AUTH":
        return len(m) >= 2 and isinstance(m[1], str)
    return False
def step1(scheme, host, port, t_open, t_read):
    uri = "%s://%s:%d/bb-%s" % (scheme, "[%s]" % host if ":" in host else host, port, secrets.token_hex(8))
    sub = "bb-" + secrets.token_hex(4)
    try:
        sock = socks(host, port, t_open) if host.endswith(".onion") else socket.create_connection((host, port), t_open)
    except (OSError, ValueError, UnicodeError) as e:
        return "error connect: %s" % e
    sock.settimeout(None)  # open_timeout limits the handshake and the loop below the silence; a socket timeout would cut both
    try:
        with connect(uri, sock=sock, open_timeout=t_open, close_timeout=2, compression=None, max_size=2 ** 21,
                     user_agent_header="bigbrotr-acceptance-test") as ws:
            ws.send(json.dumps(["REQ", sub, {"limit": 1}]))
            end = time.monotonic() + t_read
            while True:
                left = end - time.monotonic()
                if left <= 0:
                    return "path no valid NIP-01 answer in %d s" % t_read
                try:
                    raw = ws.recv(timeout=left)
                except TimeoutError:
                    return "path no valid NIP-01 answer in %d s" % t_read
                try:
                    m = json.loads(raw)
                except ValueError:
                    continue
                if valid(m, sub):
                    return "catch-all " + m[0]
    except InvalidStatus as e:  # 429 and 503 are a refusal for now (census.md#check-result), not an answer on the path
        c = e.response.status_code
        return ("error refused: HTTP %d" if c in (429, 503) else "path no upgrade: HTTP %d") % c
    except ConnectionClosed:
        return "path closed with no valid NIP-01 answer"
    except InvalidHandshake as e:
        return "path no upgrade: %s" % e
    except (OSError, TimeoutError) as e:
        return "error %s" % e
    finally:
        sock.close()
def probe(ep):
    try:
        scheme, port, host = ep[1], int(ep[2]), urlsplit(ep[3]).hostname or ""
        if host.endswith((".i2p", ".loki")) or (host.endswith(".onion") and not proxy):
            return "skipped no proxy for this network"
        if host.endswith(".onion"):
            with tor_slots:
                return step1(scheme, host, port, 30, 90)
        return step1(scheme, host, port, 10, 30)
    except Exception as e:  # one endpoint never stops the others
        return "error %s: %s" % (type(e).__name__, e)
with ThreadPoolExecutor(32) as pool:
    for ep, r in zip(eps, pool.map(probe, eps)):
        print(ep[0], ep[1], ep[2], " ".join(r.split())[:160])
EOF
awk '$4 == "catch-all" { print $1, $2, $3 }' "$RUN/step1.txt" > "$RUN/catch-all.step1"
echo "$ACC_NAME: own step 1 on $(grep -c . "$RUN/endpoints.txt" || true) endpoints of the validated candidates:" \
  "$(awk '{ n[$4]++ } END { printf "catch-all %d, path %d, error %d, skipped %d", n["catch-all"], n["path"], n["error"], n["skipped"] }' "$RUN/step1.txt")$([ -n "$tp" ] || echo " (no staging tor service: .onion skipped)")"
dis=$(awk 'function h(x) { gsub(/[][]/, "", x); return x }
           FILENAME == ARGV[1] { c[h($1) " " $2 " " $3] = 1; next }
           ($4 == "catch-all" && !((h($1) " " $2 " " $3) in c)) || ($4 == "path" && (h($1) " " $2 " " $3) in c) { print $1 ":" $3 " (" $2 ") own " $4 }' \
  "$RUN/catch-all.end" "$RUN/step1.txt")
echo "$ACC_NAME: own step 1 and endpoint.catch_all at the check disagree on $(printf '%s' "$dis" | grep -c . || true) endpoints${dis:+: $(echo "$dis" | head -n 10 | tr '\n' ';')}"
sort -u "$RUN/catch-all.start" "$RUN/catch-all.end" "$RUN/catch-all.tests" "$RUN/catch-all.step1" > "$RUN/catch-all.any"
echo "$ACC_NAME: catch-all endpoints: $(grep -c . "$RUN/catch-all.any" || true) ($(sort -u "$RUN/catch-all.start" "$RUN/catch-all.end" | grep -c . || true) from endpoint.catch_all, $(grep -c . "$RUN/catch-all.tests" || true) from alias_tests, $(grep -c . "$RUN/catch-all.step1" || true) from the own step 1)"
# Host names are compared without the square brackets of an IPv6 address.
: > "$RUN/alone.txt"
awk -v alone="$RUN/alone.txt" 'function h(x) { gsub(/[][]/, "", x); return x }
     FILENAME == ARGV[1] { c[h($1) " " $2 " " $3] = 1; next }
     (h($3) " " $4 " " $5) in c { if ($7 == "peer") print; else print > alone }' "$RUN/catch-all.any" "$RUN/validated.txt" \
  | cat "$RUN/alias-changes.txt" - > "$RUN/need-verdict.txt"
missing=$(awk -F '\t' 'function h(x) { gsub(/[][]/, "", x); return x }
                       FILENAME == ARGV[1] { if ($1 != 0) r[$1] = 1; u[$2] = 1; if ($4 == 1 && $8 == 1) e[$5 " " h($6) " " $7] = 1; next }
                       !(($1 in r) || ($2 in u) || (($4 " " h($3) " " $5) in e)) { print $2 " (" $6 ")" }' \
  "$RUN/alias_tests.tsv" FS=' ' "$RUN/need-verdict.txt")
echo "$ACC_NAME: relays that need a verdict: $(grep -c . "$RUN/alias-changes.txt" || true) into or out of alias, $(( $(grep -c . "$RUN/need-verdict.txt" || true) - $(grep -c . "$RUN/alias-changes.txt" || true) )) validated on a catch-all endpoint; $(grep -c . "$RUN/alone.txt" || true) validated on a catch-all endpoint with no other active URL there (no test runs, no row needed)"
[ -z "$missing" ] || acc_fail "relays with no alias_tests row of their URL, or step 1 row of their catch-all endpoint, since RUN_START: $(echo "$missing" | head -n 5 | tr '\n' ' ')"

# A changed alias decision changes the relay statistics after the rebuild and no sightings row. "<A> <B>": B the new
# canonical relay of A (its alias_of when A became an alias; A itself when a re-test made it `active` again).
changed=$(pg "$d" "SELECT r.id, r.alias_of FROM relay AS r WHERE r.state = 'alias' AND r.alias_method = 'live-v1' AND r.alias_at >= $pgsince
  AND EXISTS (SELECT 1 FROM relay_state_log AS l WHERE l.relay = r.id AND l.at >= $pgsince AND l.from_state = 'active' AND l.to_state = 'alias')
  AND EXISTS (SELECT 1 FROM relay AS t WHERE t.id = r.alias_of AND t.state <> 'alias')
  UNION SELECT r.id, r.id FROM relay AS r WHERE r.state = 'active'
  AND EXISTS (SELECT 1 FROM relay_state_log AS l WHERE l.relay = r.id AND l.at >= $pgsince AND l.from_state = 'alias' AND l.to_state = 'active'
                AND l.reason IN ('alias-retest', 'validated'))
  ORDER BY 1") || acc_fail "cannot read the registry"
[ -n "$changed" ] || acc_fail "no alias decision changed by the live test since RUN_START (active into alias, or alias back to active): the statistics change cannot be judged; run again"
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
day0=$(cat "$RUN/sightings.day")
old_ids=$(ch "$d" "SELECT relay FROM bigbrotr.sightings WHERE relay IN ($ids) AND ins <= $done0 AND ins < $day0
                     AND toYYYYMM(toDate(toDateTime(least(created_at, 4294967295)))) NOT IN [${removed:-0}]
                   GROUP BY relay ORDER BY relay FORMAT TSV") || acc_fail "cannot read bigbrotr.sightings"
[ -n "$old_ids" ] || acc_fail "no relay whose alias decision changed since RUN_START has sightings with ins up to $done0 and before the day of RUN_START: the statistics change cannot be judged; run again"
# The judged relays, "<A> <B>".
printf '%s\n' "$old_ids" > "$RUN/judged.ids"
echo "$changed" | awk 'FILENAME == ARGV[1] { k[$1] = 1; next } $1 in k' "$RUN/judged.ids" - > "$RUN/judged.txt"
jids=$(cut -d ' ' -f1 "$RUN/judged.txt" | paste -sd, -)
sum="SELECT count(), sum(cityHash64(created_at, id, relay, method, src, first_seen, ins, kind)) FROM bigbrotr.sightings FINAL
     WHERE ins <= $done0 SETTINGS do_not_merge_across_partitions_select_final = 1 FORMAT TSV"
before=$(ch "$d" "$sum") || acc_fail "cannot read bigbrotr.sightings"
echo "$ACC_NAME: relays with a changed alias decision and old sightings: $(awk '$1 != $2 { n++ } END { print n + 0 }' "$RUN/judged.txt") into alias, $(awk '$1 == $2 { n++ } END { print n + 0 }' "$RUN/judged.txt") out of alias; removed months: ${removed:-none}"
UUID="SELECT uuid FROM system.tables WHERE database = 'bigbrotr' AND name = 'relay_day'"
uuid0=$(ch "$d" "$UUID") || acc_fail "cannot read system.tables"
bb "$d" rebuild relay_day > "$RUN/rebuild.log" 2>&1 < /dev/null || { tail -n 20 "$RUN/rebuild.log" >&2; acc_fail "rebuild relay_day failed"; }
# The reload rebuilds every relay table (cli.md#rebuild): wait until no rebuild of relay_day is queued or running.
waited=0
while :; do
  n=$(pg "$d" "SELECT count(*) FROM job WHERE name = 'rebuild:relay_day' AND state IN ('queued', 'running')") || acc_fail "cannot read the job table"
  [ "$n" != 0 ] || break
  [ "$waited" -lt 3600 ] || acc_fail "a rebuild:relay_day job is still queued or running 60 min after rebuild relay_day"
  sleep 10
  waited=$((waited + 10))
done
read -r canon1 done1 epoch1 state1 <<EOF
$(pg "$d" "SELECT canon, done_ins, epoch, state FROM derived WHERE tbl = 'relay_day'")
EOF
[ "${state1:-}" = ok ] || acc_fail "derived of relay_day is in state '${state1:-no row}' after the rebuild, with no rebuild:relay_day job queued or running"
uuid1=$(ch "$d" "$UUID") || acc_fail "cannot read system.tables"
{ [ -n "$uuid1" ] && [ "$uuid1" != "$uuid0" ]; } || acc_fail "bigbrotr.relay_day has the same uuid after the rebuild ($uuid0): no new table was swapped in"
{ [ -n "${epoch1:-}" ] && [ "$epoch1" -gt "$epoch0" ]; } || acc_fail "relay_day has no new epoch after the rebuild (epoch $epoch0, then ${epoch1:-none})"
[ "$canon1" -ge "$canon0" ] || acc_fail "relay_day was rebuilt with an older relay map (canon $canon0, then $canon1)"
# Per judged relay "<A> <B> <map of A at canon1> <O, the map of A at RUN_START>"; no relay_canon row: A itself.
mp=$(ch "$d" "SELECT relay, argMaxIf(canonical, version, version <= $canon1), argMaxIf(canonical, version, at < $since)
              FROM bigbrotr.relay_canon WHERE relay IN ($jids) GROUP BY relay FORMAT TSV") || acc_fail "cannot read bigbrotr.relay_canon"
printf '%s\n' "$mp" | tr '\t' ' ' | awk 'FILENAME == ARGV[1] { if (NF == 3) { m[$1] = $2; o[$1] = $3 }; next }
  { print $1, $2, ($1 in m && m[$1] != 0) ? m[$1] : $1, ($1 in o && o[$1] != 0) ? o[$1] : $1 }' - "$RUN/judged.txt" > "$RUN/judged-map.txt"
bad=$(awk '$3 != $2 { print $1 " to " $3 " (not " $2 ")" }' "$RUN/judged-map.txt")
[ -z "$bad" ] || acc_fail "the relay map at version $canon1 does not map each relay to its new canonical relay: $(echo "$bad" | head -n 5 | tr '\n' ';')"
same=$(awk '$4 == $2 { print $1 }' "$RUN/judged-map.txt" | paste -sd ' ' -)
[ -z "$same" ] || echo "$ACC_NAME: relays whose map at RUN_START already gave the new canonical relay (only that relay judged): $same"
[ -n "$(awk '$4 != $2' "$RUN/judged-map.txt")" ] \
  || acc_fail "no judged relay changed its relay map since RUN_START (O = B for all): the change of relay_day cannot be judged; run again"
aids=$(awk '$1 != $2 && $4 != $2 { print $1 }' "$RUN/judged-map.txt" | paste -sd, -)
if [ -n "$aids" ]; then
  left=$(ch "$d" "SELECT DISTINCT relay FROM bigbrotr.relay_day FINAL WHERE relay IN ($aids) AND $kept ORDER BY relay FORMAT TSV") \
    || acc_fail "cannot read bigbrotr.relay_day"
  [ -z "$left" ] || acc_fail "after the rebuild relay_day still counts these aliases apart from their canonical relay: $(echo "$left" | head -n 5 | tr '\n' ' ')"
fi
# relay_day of every B, and of every O that differs from its B, against the direct count, in one query each.
xs=$(awk '{ print $2; if ($4 != $2) print $4 }' "$RUN/judged-map.txt" | sort -un | paste -sd, -)
ch "$d" "SELECT relay, day, sum(n) FROM bigbrotr.relay_day FINAL WHERE relay IN ($xs) AND ins <= $done1 AND $kept
         GROUP BY relay, day ORDER BY relay, day FORMAT TSV" > "$RUN/relay_day-x.tsv" || acc_fail "cannot read bigbrotr.relay_day"
ch "$d" "WITH m AS (SELECT relay, argMax(canonical, version) AS c FROM bigbrotr.relay_canon WHERE version <= $canon1 GROUP BY relay)
         SELECT k, day, count() FROM (
           SELECT k, created_at, id FROM (
             SELECT mm.c AS k, s.created_at AS created_at, s.id AS id FROM bigbrotr.sightings AS s
               INNER JOIN (SELECT relay, c FROM m WHERE c IN ($xs)) AS mm ON mm.relay = s.relay
             WHERE s.ins <= $done1 AND s.relay NOT IN (SELECT id FROM bigbrotr.relays WHERE network = 'import')
             UNION ALL
             SELECT relay AS k, created_at, id FROM bigbrotr.sightings
             WHERE relay IN ($xs) AND relay NOT IN (SELECT relay FROM m) AND ins <= $done1
               AND relay NOT IN (SELECT id FROM bigbrotr.relays WHERE network = 'import'))
           GROUP BY k, created_at, id)
         GROUP BY k, toDate(toDateTime(least(created_at, 4294967295))) AS day HAVING $kept ORDER BY k, day FORMAT TSV" \
  > "$RUN/direct-x.tsv" || acc_fail "cannot count the pairs of the relays $xs in bigbrotr.sightings"
cmp -s "$RUN/relay_day-x.tsv" "$RUN/direct-x.tsv" || { diff "$RUN/relay_day-x.tsv" "$RUN/direct-x.tsv" | head -n 6 >&2
  acc_fail "after the rebuild relay_day differs from the direct count of the pairs through the relay map at version $canon1 (relay, day, n above)"; }
# No copy of an alias's old rows under its canonical relay since the day of RUN_START.
pairs=$(awk '$1 != $2' "$RUN/judged-map.txt")
if [ -n "$pairs" ]; then
  as=$(echo "$pairs" | cut -d ' ' -f1 | paste -sd, -)
  bs=$(echo "$pairs" | cut -d ' ' -f2 | paste -sd, -)
  copies=$(ch "$d" "SELECT count() FROM bigbrotr.sightings FINAL WHERE relay IN ($bs) AND ins >= $day0
                      AND (relay, created_at, id, method, src, first_seen) IN (
                        SELECT transform(relay, CAST([$as] AS Array(UInt32)), CAST([$bs] AS Array(UInt32)), toUInt32(0)),
                               created_at, id, method, src, first_seen
                        FROM bigbrotr.sightings FINAL WHERE relay IN ($as) AND ins < $day0
                        SETTINGS do_not_merge_across_partitions_select_final = 1)
                    SETTINGS do_not_merge_across_partitions_select_final = 1") || acc_fail "cannot read bigbrotr.sightings"
  [ "$copies" = 0 ] || acc_fail "$copies sightings rows of a canonical relay with ins on or after day $day0 copy an old row of its alias"
fi
[ "$(ch "$d" "$sum")" = "$before" ] || acc_fail "the sightings changed in the rebuild (count or checksum, ins <= $done0)"
# No sightings row changed since RUN_START: the rows with ins before its UTC day, per month, against the start mode.
test -s "$RUN/sightings.day" || acc_fail "no $RUN/sightings.day: run the start mode of this script when the census run starts"
rm_run=$(ch "$d" "SELECT arrayStringConcat(arraySort(groupUniqArray(toUInt32(replaceAll(m, '-', '')))), ' ')
                  FROM bigbrotr.prune_log FINAL ARRAY JOIN extractAll(arg, '\\\\d{4}-?\\\\d{2}') AS m
                  WHERE what IN ('months', 'keep', 'provenance') AND updated >= $since") || acc_fail "cannot read bigbrotr.prune_log"
sightings_months "$start" > "$RUN/sightings.end" || acc_fail "cannot read bigbrotr.sightings"
diffm=$(awk -v rm=" $rm_run " 'index(rm, " " $1 " ") { next } FILENAME == ARGV[1] { a[$1] = $2 " " $3; next } { b[$1] = $2 " " $3 }
                              END { for (k in a) if (a[k] != b[k]) print k; for (k in b) if (!(k in a)) print k }' \
          "$RUN/sightings.start" "$RUN/sightings.end" | sort -n | head -n 5 | tr '\n' ' ')
[ -z "$diffm" ] || acc_fail "sightings rows with ins before day $(cat "$RUN/sightings.day"), or local live or req rows first seen more than 10 min before RUN_START, changed or were added since RUN_START (count or checksum differ in the months $diffm; a chain lag above 10 min also shows here: run again)"
m=$(ch "$d" "SELECT count() FROM system.mutations WHERE database = 'bigbrotr' AND table = 'sightings' AND create_time >= toDateTime(intDiv($start, 1000))") \
  || acc_fail "cannot read system.mutations"
[ "$m" = 0 ] || acc_fail "$m mutations of bigbrotr.sightings were created since RUN_START (an alias decision or a prune during the run: run again without a prune)"
echo "$ACC_NAME: after the rebuild: uuid $uuid1 (was $uuid0), epoch $epoch1 (was $epoch0), map version $canon1 (was $canon0), $(grep -c . "$RUN/judged-map.txt") relays judged, no relay_day row of their aliases, relay_day of $(echo "$xs" | tr ',' '\n' | grep -c .) relays equals the direct count on $(grep -c . "$RUN/direct-x.tsv" || true) relay days, no copy of an alias's old rows; sightings unchanged in the rebuild and since RUN_START ($(grep -c . "$RUN/sightings.end" || true) months; removed since RUN_START: ${rm_run:-none}), no mutation since RUN_START"

# 5 Tor relays measured, by census or collect.
tor=$(ch "$d" "SELECT uniqExact(relay) FROM bigbrotr.checks WHERE type = 'open' AND at >= $since AND status IN ('ok', 'fail')
               AND relay IN (SELECT id FROM bigbrotr.relays WHERE endsWith($CHHOST, '.onion'))") || acc_fail "cannot read bigbrotr.checks"
echo "$ACC_NAME: Tor relays (URL host .onion) with an open check ok or fail since RUN_START: $tor"
check "$tor" ">=" 5 "Tor relays with an open check since RUN_START"
echo "$ACC_NAME: the census run passes"
