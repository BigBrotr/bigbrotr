#!/bin/sh
# v1.0 exit, row 18 of docs/EXIT.md#v1.0: import at size. The export folder of the size data set
# (docs/spec/flow.md#size-data-set: the staging record after row 2, topped up by the event generator, at least 1 G
# events, start value) imported with `import export` into an empty installation (docs/spec/data.md#import,
# docs/spec/api.md#reference-analyses). Two modes:
#   sh tests/acceptance/v1.0-import.sh start   runs the import, under tmux or systemd-run: checks that the installation
#                                              INSTALL holds no event and runs no collect, writes the start and end time
#                                              and the exit code of `./bigbrotr import export $EXPORT` into $RUN_LOG, and
#                                              every 60 s "<unix s> <bytes>" of its data folder to disk.tsv
#   sh tests/acceptance/v1.0-import.sh         the check, after the import
# Pass values:
# - the data set holds at least 1,000,000,000 events (start value): MANIFEST.json tables.events.rows;
# - the reference analyses A01 to A08 give in ClickHouse the numbers that DuckDB gives on the export folder with its
#   views.sql: each analysis, as written in api.md#reference-analyses (A06 in the form of each engine; T in A08 is
#   cut.as_of_ms / 1000 of the manifest), returns the same rows in both engines; ClickHouse runs them as `reader` with
#   max_execution_time = 3600; the set S (the keys of A05) is not empty, else A04 to A08 compare nothing;
# - the counts equal the manifest: with the script's own SQL, the events of the installation (`events FINAL`) equal
#   tables.events.rows, and the sightings of the import run (`sightings FINAL` with src = the id of the import in
#   `imports`) equal tables.sightings.rows;
# - reported: the events of each part of the data set (part 2: events with a sighting on a pseudo relay import:...,
#   from DuckDB on the folder; part 1: the rest), the size of S, the import time and the peak disk (the largest growth
#   of the data folder over its size before the import).
# Long proofs may count early (docs/EXIT.md#early-proofs): the script prints the image of the build that imported and
# the commit that wrote the export. Tools: docker compose, duckdb, jq.
set -eu
INSTALL=${INSTALL:-/work/staging/import}       # the install folder of the empty installation, its own Compose project
EXPORT=${EXPORT:-/work/staging/size-export}    # the export folder of the size data set
RUN_LOG=${RUN_LOG:-/work/staging/run-import}
name=v1.0-import
fail() { echo "$name: $*" >&2; exit 1; }
[ -x "$INSTALL/bigbrotr" ] || fail "no installation at $INSTALL ($INSTALL/bigbrotr): the empty installation of the row does not exist yet"
[ -s "$EXPORT/MANIFEST.json" ] || fail "no $EXPORT/MANIFEST.json: the export folder of the size data set does not exist yet"
EXPORT=$(cd "$EXPORT" && pwd)
RUN_LOG=$(mkdir -p "$RUN_LOG" && cd "$RUN_LOG" && pwd)
cd "$INSTALL"
ch() { docker compose exec -T -e CLICKHOUSE_PASSWORD="$(cat secrets/ch_admin)" clickhouse clickhouse-client --user admin --query "$1" < /dev/null; }
reader() { docker compose exec -T -e CLICKHOUSE_PASSWORD="$(cat secrets/ch_reader)" clickhouse clickhouse-client --user reader \
  --max_execution_time 3600 --format TSV --query "$1" < /dev/null; }
data=$(sed -n 's/^BIGBROTR_DATA=//p' .env | tail -n 1)

if [ "${1:-}" = start ]; then
  [ "$(ch "SELECT count() FROM bigbrotr.events")" = 0 ] || fail "the installation at $INSTALL holds events: the row needs an empty installation"
  ! docker compose ps --services --status running | grep -qx collect || fail "collect runs at $INSTALL: stop it, so the counts compare with the manifest"
  date +%s > "$RUN_LOG/import.start"
  ./bigbrotr import export "$EXPORT" > "$RUN_LOG/import.out" 2>&1 &
  pid=$!
  while kill -0 "$pid" 2> /dev/null; do echo "$(date +%s) $(du -sb "$data" | cut -f1)" >> "$RUN_LOG/disk.tsv"; sleep 60; done
  code=0; wait "$pid" || code=$?
  echo "$code" > "$RUN_LOG/import.exit"; date +%s > "$RUN_LOG/import.end"
  echo "$name: import ended with exit $code; now run the check"
  exit 0
fi

test -s "$RUN_LOG/import.end" || fail "no $RUN_LOG/import.end: run the start mode, which imports the folder"
echo "$name: build $(sed -n 's/^ *image: *\(ghcr\.io\/bigbrotr\/bigbrotr[^ ]*\).*/\1/p' compose.yaml | head -n 1);" \
  "export written by $(jq -r '.software | "\(.version) (\(.commit))"' "$EXPORT/MANIFEST.json"); import exit $(cat "$RUN_LOG/import.exit")"

m_events=$(jq -e '.tables.events.rows' "$EXPORT/MANIFEST.json") || fail "the manifest has no tables.events.rows"
m_sightings=$(jq -e '.tables.sightings.rows' "$EXPORT/MANIFEST.json") || fail "the manifest has no tables.sightings.rows"
T=$(jq -e '.cut.as_of_ms / 1000 | floor' "$EXPORT/MANIFEST.json") || fail "the manifest has no cut.as_of_ms"
echo "$name: manifest: events $m_events, sightings $m_sightings, T $T"
[ "$m_events" -ge 1000000000 ] || fail "the data set holds $m_events events, under 1,000,000,000"

# The counts equal the manifest.
src=$(ch "SELECT id FROM bigbrotr.imports WHERE format = 'export' ORDER BY started DESC LIMIT 1")
[ -n "$src" ] || fail "no import run of format export in bigbrotr.imports"
events=$(ch "SELECT count() FROM bigbrotr.events FINAL")
sightings=$(ch "SELECT count() FROM bigbrotr.sightings FINAL WHERE src = $src")
echo "$name: installation: events $events, sightings of import $src: $sightings"
[ "$events" = "$m_events" ] || fail "the events of the installation ($events) do not equal the manifest ($m_events)"
[ "$sightings" = "$m_sightings" ] || fail "the sightings of import $src ($sightings) do not equal the manifest ($m_sightings)"

# A01 to A08: one line per analysis, "<name><TAB><engine: both, ch or duckdb><TAB><SQL>", the SQL of
# api.md#reference-analyses on one line.
duck() { (cd "$EXPORT" && printf '.read views.sql\n%s\n' "$1" | duckdb -batch -noheader -list -separator '	' -nullvalue '\N'); }
S='WITH s AS (SELECT DISTINCT pubkey FROM bb.event WHERE content ILIKE '"'%nsec1%'"' OR CAST(tags AS VARCHAR) ILIKE '"'%nsec1%'"')'
tab=$(printf '\t')
fails=0
while IFS="$tab" read -r a engine sql; do
  sql=$(echo "$sql" | sed -e "s/{S}/$S/" -e "s/1796813892/$T/g")
  if [ "$engine" != duckdb ]; then reader "$sql" > "$RUN_LOG/$a.ch.tsv" || fail "$a failed in ClickHouse"; fi
  if [ "$engine" != ch ]; then duck "$sql" > "$RUN_LOG/$a.duckdb.tsv" || fail "$a failed in DuckDB"; fi
  [ "$engine" = both ] || continue
  if cmp -s "$RUN_LOG/$a.ch.tsv" "$RUN_LOG/$a.duckdb.tsv"; then echo "$name: $a equal, $(grep -c . "$RUN_LOG/$a.ch.tsv") rows"
  else echo "$name: $a differs: $RUN_LOG/$a.ch.tsv and $RUN_LOG/$a.duckdb.tsv" >&2; fails=1; fi
done <<'SQL'
A01	both	SELECT (SELECT count(*) FROM bb.event) AS events, (SELECT count(DISTINCT relay_url) FROM bb.sighting) AS relays_with_events, (SELECT count(*) FROM (SELECT DISTINCT id, relay_url FROM bb.sighting)) AS event_relay_pairs
A02	both	SELECT kind, count(*) AS events, count(DISTINCT pubkey) AS authors FROM bb.event WHERE content ILIKE '%nsec1%' GROUP BY kind ORDER BY kind
A03	both	SELECT kind, count(*) AS events, count(DISTINCT pubkey) AS authors FROM bb.event WHERE CAST(tags AS VARCHAR) ILIKE '%nsec1%' GROUP BY kind ORDER BY kind
A04	both	WITH hits AS (SELECT id FROM bb.event WHERE content ILIKE '%nsec1%' OR CAST(tags AS VARCHAR) ILIKE '%nsec1%') SELECT relays, count(*) AS events FROM (SELECT id, count(DISTINCT relay_url) AS relays FROM bb.sighting WHERE id IN (SELECT id FROM hits) GROUP BY id) GROUP BY relays ORDER BY relays
A05	both	{S} SELECT pubkey, count(*) AS events, min(created_at) AS first, max(created_at) AS last FROM bb.event WHERE pubkey IN (SELECT pubkey FROM s) GROUP BY pubkey ORDER BY pubkey
A06	ch	{S} SELECT t[2] AS pubkey, count(DISTINCT f.pubkey) AS followers FROM bb.current_follows AS f ARRAY JOIN f.tags AS t WHERE t[1] = 'p' AND t[2] IN (SELECT pubkey FROM s) GROUP BY pubkey ORDER BY pubkey
A06	duckdb	{S} SELECT t[2] AS pubkey, count(DISTINCT follower) AS followers FROM (SELECT pubkey AS follower, unnest(tags) AS t FROM bb.current_follows) WHERE t[1] = 'p' AND t[2] IN (SELECT pubkey FROM s) GROUP BY t[2] ORDER BY pubkey
A07	both	{S} SELECT pubkey, created_at, id, CAST(deleted AS INTEGER) AS deleted FROM bb.current_profile WHERE pubkey IN (SELECT pubkey FROM s) ORDER BY pubkey
A08	both	{S} SELECT pubkey, count(*) AS events FROM bb.event WHERE pubkey IN (SELECT pubkey FROM s) AND created_at >= 1796813892 - 7776000 AND created_at < 1796813892 GROUP BY pubkey ORDER BY pubkey
SQL
if cmp -s "$RUN_LOG/A06.ch.tsv" "$RUN_LOG/A06.duckdb.tsv"; then echo "$name: A06 equal (each engine's form), $(grep -c . "$RUN_LOG/A06.ch.tsv") rows"
else echo "$name: A06 differs: $RUN_LOG/A06.ch.tsv and $RUN_LOG/A06.duckdb.tsv" >&2; fails=1; fi
s=$(grep -c . "$RUN_LOG/A05.ch.tsv" || true)
[ "$fails" = 0 ] || fail "an analysis gives other rows in ClickHouse than in DuckDB on the export folder"
[ "$s" -gt 0 ] || fail "the set S is empty: A04 to A08 compare nothing (api.md#reference-analyses)"

echo "$name: reported:"
part2=$(duck "SELECT count(DISTINCT id) FROM bb.sighting WHERE relay_url LIKE 'import:%'")
echo "  events of part 1 (the staging record): $((m_events - part2)); of part 2 (the event generator): $part2"
echo "  size of S (A05): $s keys"
echo "  import time: $(($(cat "$RUN_LOG/import.end") - $(cat "$RUN_LOG/import.start"))) s"
awk 'NR == 1 { b = $2 } { if ($2 > m) m = $2 } END { if (NR) printf "  peak disk: %.1f GB over %.1f GB before the import\n", (m - b) / 1e9, b / 1e9;
  else print "  peak disk: no samples in disk.tsv" }' "$RUN_LOG/disk.tsv" 2> /dev/null || echo "  peak disk: no disk.tsv"
echo "$name: A01 to A08 equal in ClickHouse and DuckDB, counts equal the manifest"
