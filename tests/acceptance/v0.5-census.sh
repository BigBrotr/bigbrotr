#!/bin/sh
# v0.5 exit, row 5 of docs/EXIT.md#v0.5: the census on real relays, on the staging stack (/work/staging, project
# bigbrotr-staging), at most about 2 h (estimate) (docs/spec/census.md#exit-tests). Tor is on in the staging
# bigbrotr.toml (networks = ["clearnet", "tor"]). Two modes:
#   sh tests/acceptance/v0.5-census.sh start   when the run starts: writes RUN_START (Unix ms) into $RUN_LOG and keeps,
#                                              from the registry, the highest relay id, the attempts of each candidate
#                                              and the catch-all endpoints that have an active relay
#   sh tests/acceptance/v0.5-census.sh         the check, when the run ends (about 2 h later)
# The check counts only what was written since RUN_START, with its own SQL (CH: the staging ClickHouse; PG: its
# PostgreSQL). Pass values:
# - 5,000 candidates validated: candidates whose validation ran since RUN_START, that is relays that entered the
#   registry since then (id above the kept highest id, not `blocked`, not `import`) plus candidates whose `attempts`
#   grew (docs/spec/census.md#validation: a pass moves the candidate into `relay`, a failure counts an attempt);
# - the alias test writes a verdict to alias_tests for every URL it tests (docs/spec/census.md#alias-test,
#   docs/spec/data.md#census-tables):
#   - alias_tests has rows since RUN_START, some on catch-all hosts (catch_all = 1), some on a host with many URLs
#     (at least 2 URLs in the registry), and some on each host with real paths: hypertuna.com, lang.relays.land and at
#     least one haven host (a host with a path URL of family haven in tests/acceptance/data/families.tsv);
#   - each alias decision of the live test since RUN_START in the registry (alias_method = 'live-v1') has its row in
#     alias_tests: verdict `alias` for a relay in state `alias`, `separate` or `inconclusive` for an active one;
#   - each relay that entered the registry since RUN_START on an endpoint that was catch-all at RUN_START, with an
#     active relay, went through step 4 of validation: its URL has a row in alias_tests since RUN_START;
# - a changed alias decision changes the relay statistics after the rebuild and no `sightings` row: a relay A that the
#   live test turned from `active` into an alias of B since RUN_START, with rows in relay_day; the script asks for the
#   rebuild with `bigbrotr maintain rebuild relay_day` (trigger 3 of docs/spec/data.md#canonical; it rebuilds derived
#   tables only). After it: relay_day was built with a newer map (`derived.canon` grew), relay_day has no row of A
#   (A counts under B), and the sightings of A and B up to the insert day relay_day covered are the same rows
#   (count and checksum of every column, read with FINAL);
# - 5 Tor relays measured: Tor relays with a census `open` row since RUN_START whose status is `ok` or `fail` (a
#   measurement; `unknown` and `skip` are not).
set -eu
BB=${BB:-docker compose -p bigbrotr-staging exec -T collect bigbrotr}
BBM=${BBM:-docker compose -p bigbrotr-staging exec -T maintain bigbrotr}
CH=${CH:-docker compose -p bigbrotr-staging exec -T clickhouse clickhouse-client --user bigbrotr --password bigbrotr}
PG=${PG:-docker compose -p bigbrotr-staging exec -T postgres psql -U bigbrotr -d bigbrotr -At -v ON_ERROR_STOP=1}  # fields apart by |
RUN_LOG=${RUN_LOG:-/work/staging/run-v0.5-census}
FAMILIES=tests/acceptance/data/families.tsv
fail() { echo "v0.5-census: $*" >&2; exit 1; }
ch() { $CH --query "$1" < /dev/null; }
pg() { $PG -c "$1" < /dev/null; }
# The port of a relay URL in PostgreSQL: written, else the default of its scheme.
PORT="coalesce(substring(r.url from '^wss?://(?:\[[^]]*\]|[^/:]*):([0-9]+)')::integer, CASE WHEN r.url LIKE 'wss:%' THEN 443 ELSE 80 END)"

if [ "${1:-}" = start ]; then
  mkdir -p "$RUN_LOG"
  python3 -c 'import time; print(int(time.time() * 1000))' > "$RUN_LOG/RUN_START"
  pg "SELECT coalesce(max(id), 0) FROM relay" > "$RUN_LOG/relay_max_id"
  pg "SELECT url, attempts FROM candidate" > "$RUN_LOG/candidates.start"
  pg "SELECT e.host, e.scheme, e.port FROM endpoint AS e WHERE e.catch_all AND EXISTS (SELECT 1 FROM relay AS r
      WHERE r.host = e.host AND r.state = 'active' AND split_part(r.url, ':', 1) = e.scheme AND $PORT = e.port)" > "$RUN_LOG/catch-all.start"
  echo "v0.5-census: RUN_START $(cat "$RUN_LOG/RUN_START") written; highest relay id $(cat "$RUN_LOG/relay_max_id"), $(grep -c . "$RUN_LOG/candidates.start" || true) candidates, $(grep -c . "$RUN_LOG/catch-all.start" || true) catch-all endpoints"
  exit 0
fi

test -s "$RUN_LOG/RUN_START" || fail "no $RUN_LOG/RUN_START: run the start mode when the census run starts"
start=$(cat "$RUN_LOG/RUN_START")
max0=$(cat "$RUN_LOG/relay_max_id")
$BB --version > /dev/null 2>&1 || fail "no collect service on the staging stack: the run did not happen"
since="fromUnixTimestamp64Milli(toInt64($start))"
pgsince="to_timestamp($start / 1000.0)"
echo "v0.5-census: $(( ($(date +%s) - start / 1000) / 60 )) min since RUN_START (the row: at most about 2 h, estimate)"

# 5,000 candidates validated.
entered=$(pg "SELECT count(*) FROM relay WHERE id > $max0 AND state <> 'blocked' AND network <> 'import'") || fail "cannot read the registry"
pg "SELECT url, attempts FROM candidate" > "$RUN_LOG/candidates.end" || fail "cannot read the candidate table"
retried=$(awk -F '|' 'NR == FNR { a[$1] = $2; next } $2 > ($1 in a ? a[$1] : 0) { n++ } END { print n + 0 }' \
  "$RUN_LOG/candidates.start" "$RUN_LOG/candidates.end")
echo "candidates validated since RUN_START: $((entered + retried)) ($entered entered the registry, $retried counted a failed attempt)"
[ $((entered + retried)) -ge 5000 ] || fail "under 5,000 candidates validated"

# The alias test writes a verdict for every URL it tests.
ch "SELECT relay, url, toString(verdict), domain(url), catch_all FROM bigbrotr.alias_tests WHERE at >= $since FORMAT TSV" \
  > "$RUN_LOG/alias_tests.tsv" || fail "cannot read bigbrotr.alias_tests"
echo "alias_tests rows since RUN_START: $(grep -c . "$RUN_LOG/alias_tests.tsv" || true)"
awk -F '\t' '$5 == 1' "$RUN_LOG/alias_tests.tsv" | grep -q . || fail "no alias test since RUN_START on a catch-all host"
pg "SELECT h.name FROM relay AS r JOIN host AS h ON h.id = r.host GROUP BY h.name HAVING count(*) >= 2" > "$RUN_LOG/hosts-many.txt"
cut -f4 "$RUN_LOG/alias_tests.tsv" | sort -u > "$RUN_LOG/hosts-tested.txt"
sort -u "$RUN_LOG/hosts-many.txt" | comm -12 - "$RUN_LOG/hosts-tested.txt" | grep -q . \
  || fail "no alias test since RUN_START on a host with many URLs"
for h in hypertuna.com lang.relays.land; do
  grep -qx "$h" "$RUN_LOG/hosts-tested.txt" || fail "no alias test since RUN_START on $h, a host with real paths"
done
awk -F '\t' '$2 == "haven" && $1 ~ /^wss?:\/\/[^\/]+\/./ { h = $1; sub(/^wss?:\/\//, "", h); sub(/\/.*/, "", h); sub(/:[0-9]+$/, "", h); print h }' \
  "$FAMILIES" | sort -u | comm -12 - "$RUN_LOG/hosts-tested.txt" | grep -q . \
  || fail "no alias test since RUN_START on a haven host with paths (tests/acceptance/data/families.tsv)"
pg "SELECT id, url, state FROM relay WHERE alias_method = 'live-v1' AND alias_at >= $pgsince" > "$RUN_LOG/decisions.txt"
missing=$(awk -F '\t' 'NR == FNR { v = ($3 == "alias") ? "alias" : "other"; r[$1 " " v] = 1; u[$2 " " v] = 1; next }
  { split($0, f, "|"); v = (f[3] == "alias") ? "alias" : "other"; if (!((f[1] " " v) in r) && !((f[2] " " v) in u)) print f[2] }' \
  "$RUN_LOG/alias_tests.tsv" "$RUN_LOG/decisions.txt")
echo "alias decisions of the live test since RUN_START: $(grep -c . "$RUN_LOG/decisions.txt" || true)"
[ -z "$missing" ] || fail "alias decisions with no matching verdict in alias_tests: $(echo "$missing" | head -n 5 | tr '\n' ' ')"
pg "SELECT r.id, r.url, r.host, split_part(r.url, ':', 1), $PORT FROM relay AS r
    WHERE r.id > $max0 AND r.state IN ('active', 'alias') AND r.host IS NOT NULL" > "$RUN_LOG/entered.txt"
step4=$(awk -F '|' 'NR == FNR { c[$1 " " $2 " " $3] = 1; next } ($3 " " $4 " " $5) in c { print $1 "|" $2 }' \
  "$RUN_LOG/catch-all.start" "$RUN_LOG/entered.txt")
missing=$(echo "$step4" | awk -F '\t' 'NR == FNR { r[$1] = 1; u[$2] = 1; next } NF && !(($1 in r) || ($2 in u)) { print $2 }' \
  "$RUN_LOG/alias_tests.tsv" FS='|' -)
echo "relays that entered on a catch-all endpoint since RUN_START: $(echo "$step4" | grep -c . || true)"
[ -z "$missing" ] || fail "relays validated on a catch-all endpoint with no alias test: $(echo "$missing" | head -n 5 | tr '\n' ' ')"

# A changed alias decision changes the relay statistics after the rebuild and no sightings row.
changed=$(pg "SELECT r.id, r.alias_of FROM relay AS r WHERE r.state = 'alias' AND r.alias_method = 'live-v1' AND r.alias_at >= $pgsince
  AND EXISTS (SELECT 1 FROM relay_state_log AS l WHERE l.relay = r.id AND l.at >= $pgsince AND l.from_state = 'active' AND l.to_state = 'alias')
  ORDER BY r.id") || fail "cannot read the registry"
[ -n "$changed" ] || fail "no relay turned from active into an alias by the live test since RUN_START: the statistics change cannot be judged"
IFS='|' read -r canon0 done_ins <<EOF
$(pg "SELECT canon, done_ins FROM derived WHERE tbl = 'relay_day'")
EOF
[ -n "${done_ins:-}" ] || fail "no derived row of relay_day: the relay statistics do not exist"
ids=$(echo "$changed" | cut -d '|' -f1 | paste -sd, -)
a=$(ch "SELECT relay FROM bigbrotr.relay_day FINAL WHERE relay IN ($ids) GROUP BY relay ORDER BY relay LIMIT 1")
[ -n "$a" ] || fail "no relay that changed to an alias since RUN_START has rows in relay_day: the statistics change cannot be judged"
b=$(echo "$changed" | awk -F '|' -v a="$a" '$1 == a { print $2 }')
sum="SELECT count(), sum(cityHash64(created_at, id, relay, method, src, first_seen, ins, kind)) FROM bigbrotr.sightings FINAL
     WHERE relay IN ($a, $b) AND ins <= $done_ins FORMAT TSV"
before=$(ch "$sum") || fail "cannot read bigbrotr.sightings"
echo "relay $a became an alias of $b: relay_day rows of $a before the rebuild: $(ch "SELECT count() FROM bigbrotr.relay_day FINAL WHERE relay = $a")"
$BBM maintain rebuild relay_day > "$RUN_LOG/rebuild.log" 2>&1 || { tail -n 20 "$RUN_LOG/rebuild.log" >&2; fail "maintain rebuild relay_day failed"; }
canon1=$(pg "SELECT canon FROM derived WHERE tbl = 'relay_day'")
[ "$canon1" -gt "$canon0" ] || fail "relay_day was not rebuilt with a newer relay map (canon $canon0, then $canon1)"
[ "$(ch "SELECT count() FROM bigbrotr.relay_day FINAL WHERE relay = $a")" = 0 ] \
  || fail "after the rebuild relay_day still counts relay $a apart from $b: the statistics did not change"
[ "$(ch "$sum")" = "$before" ] || fail "the sightings of relays $a and $b changed in the rebuild"
echo "after the rebuild: relay_day built with map version $canon1 (was $canon0), no row of $a, sightings of $a and $b unchanged"

# 5 Tor relays measured.
tor=$(ch "SELECT uniqExact(relay) FROM bigbrotr.checks WHERE type = 'open' AND method < 128 AND round > 0 AND at >= $since
  AND status IN ('ok', 'fail') AND relay IN (SELECT id FROM bigbrotr.relays WHERE network = 'tor')") || fail "cannot read bigbrotr.checks"
echo "Tor relays measured since RUN_START: $tor"
[ "$tor" -ge 5 ] || fail "under 5 Tor relays measured"
