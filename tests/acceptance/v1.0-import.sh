#!/bin/sh
# v1.0 exit, row 18 of docs/EXIT.md#v1.0: import at size. The export folder of the size data set
# (docs/spec/flow.md#size-data-set: the staging record after row 2, topped up by the event generator, at least 1 G
# events, start value) imported with `import` into an empty installation (docs/spec/data.md#import,
# docs/spec/api.md#reference-analyses). The empty installation is the install folder /work/staging/import (its own
# Compose project); the export folder lies inside it, at /work/staging/import/size-export, because the `cli` container
# sees only the install folder (docs/spec/cli.md#import). Two modes:
#   sh tests/acceptance/v1.0-import.sh start   runs the import, under tmux or systemd-run: checks that the installation
#                                              holds no event and runs no collect, writes RUN_COMMIT (the label
#                                              org.opencontainers.image.revision of the BigBrotr image that
#                                              $INSTALL/compose.yaml pins: the build that imports), the start and end
#                                              time and the exit code of `./bigbrotr import size-export` into
#                                              the run folder /work/staging/run-import, and every 60 s
#                                              "<unix s> <bytes>" of its data folder to disk.tsv
#   sh tests/acceptance/v1.0-import.sh         the check, after the import
# Pass values:
# - the import ran on the code of the commit under test (docs/EXIT.md#v1.0, #early-proofs): RUN_COMMIT is that commit,
#   or an ancestor of it with no change in the build paths (ACC_BUILD_PATHS of lib.sh) since;
# - the data set holds at least 1,000,000,000 events (start value): `tables.events.rows` of MANIFEST.json
#   (docs/spec/data.md#export);
# - the reference analyses A01 to A08 give in ClickHouse the numbers that DuckDB gives on the export folder with its
#   views.sql: each analysis, as written in api.md#reference-analyses (A06 in the form of each engine; T in A08 is
#   the first second after the day cut.as_of of the manifest), returns the same rows in both engines; ClickHouse runs them as `admin` (the
#   row; `reader` has a 4 GB memory limit, docs/spec/api.md#sql-limits, and A01 counts the distinct pairs of 1 G
#   events), after maintain has closed the insert day of the end of the import; the set S (the keys of A05) is not empty, else A04 to A08 compare nothing;
# - `./bigbrotr import size-export` exited 0;
# - the import report equals the manifest: in imports/<N>.json of this import (bigbrotr.import/1, the newest report
#   of the install folder, docs/spec/cli.md#import), `manifest.events` and `manifest.sightings` equal
#   `tables.events.rows` and `tables.sightings.rows` of MANIFEST.json, `events.new` equals `manifest.events` and
#   `sightings.written` equals `manifest.sightings`;
# - reported: the events of each part of the data set (part 2: events with a sighting on a pseudo relay import:...,
#   from DuckDB on the folder; part 1: the rest), the size of S, the import time and the peak disk (the largest growth
#   of the data folder over its size before the import).
# The script prints the image and the commit of the build that imported and the commit that wrote the export.
# Tools: docker compose, duckdb, jq.
set -eu
ACC_NAME=v1.0-import
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need "docker compose" duckdb jq
INSTALL=/work/staging/import
EXPORT=$INSTALL/size-export
RUN_LOG=/work/staging/run-import
name=$ACC_NAME
fail() { acc_fail "$@"; }
[ -x "$INSTALL/bigbrotr" ] || fail "no installation at $INSTALL ($INSTALL/bigbrotr): the empty installation of the row does not exist yet"
[ -s "$EXPORT/MANIFEST.json" ] || fail "no $EXPORT/MANIFEST.json: the export folder of the size data set does not exist yet"
EXPORT=$(cd "$EXPORT" && pwd)
RUN_LOG=$(mkdir -p "$RUN_LOG" && cd "$RUN_LOG" && pwd)
repo=$(pwd)
under=$(sha) || exit 1
cd "$INSTALL"
data=$(sed -n 's/^BIGBROTR_DATA=//p' .env | tail -n 1)

if [ "${1:-}" = start ]; then
  [ "$(ch "$INSTALL" "SELECT count() FROM bigbrotr.events")" = 0 ] || fail "the installation at $INSTALL holds events: the row needs an empty installation"
  ! docker compose ps --services --status running | grep -qx collect || fail "collect runs at $INSTALL: stop it, so the counts compare with the manifest"
  img=$(sed -n 's/^ *image: *\([^ #]*bigbrotr[^ #]*\).*/\1/p' compose.yaml | grep -v -e clickhouse -e postgres -e replay | head -n 1)
  [ -n "$img" ] || fail "$INSTALL/compose.yaml names no BigBrotr image"
  rc=$(docker image inspect -f '{{index .Config.Labels "org.opencontainers.image.revision"}}' "$img" 2> /dev/null) || rc=""
  echo "$rc" | grep -qxE '[0-9a-f]{40}' || fail "the image $img is not on this host or has no commit in its label org.opencontainers.image.revision"
  echo "$rc" > "$RUN_LOG/RUN_COMMIT"; echo "$img" > "$RUN_LOG/RUN_IMAGE"
  date +%s > "$RUN_LOG/import.start"
  ./bigbrotr import size-export > "$RUN_LOG/import.out" 2>&1 &
  pid=$!
  while kill -0 "$pid" 2> /dev/null; do echo "$(date +%s) $(du -sb "$data" | cut -f1)" >> "$RUN_LOG/disk.tsv"; sleep 60; done
  code=0; wait "$pid" || code=$?
  echo "$code" > "$RUN_LOG/import.exit"; date +%s > "$RUN_LOG/import.end"
  echo "$name: import ended with exit $code; now run the check"
  exit 0
fi

test -s "$RUN_LOG/import.end" || fail "no $RUN_LOG/import.end: run the start mode, which imports the folder"
# The build that imported: the rule of v1.0-restore.sh, an ancestor of the commit under test with no change in the
# build paths since.
rc=$(cat "$RUN_LOG/RUN_COMMIT" 2> /dev/null) || rc=""
echo "$rc" | grep -qxE '[0-9a-f]{40}' || fail "no RUN_COMMIT in $RUN_LOG: the start mode did not record the build that imports"
if [ "$rc" != "$under" ]; then
  git -C "$repo" merge-base --is-ancestor "$rc" "$under" 2> /dev/null \
    || fail "the import ran on the build of $rc, not the commit under test $under or an ancestor of it"
  # shellcheck disable=SC2086 # the paths are words
  changed=$(git -C "$repo" diff --name-only "$rc" "$under" -- $ACC_BUILD_PATHS | head -n 3 | tr '\n' ' ')
  [ -z "$changed" ] || fail "the import ran on the build of $rc; the build paths changed since, up to $under ($changed): import again"
fi
echo "$name: import build $(cat "$RUN_LOG/RUN_IMAGE" 2> /dev/null || echo unknown), commit $rc (commit under test $under);" \
  "export written by $(jq -r '.software | "\(.version) (\(.commit))"' "$EXPORT/MANIFEST.json"); import exit $(cat "$RUN_LOG/import.exit")"

check "$(cat "$RUN_LOG/import.exit")" == 0 "exit code of ./bigbrotr import size-export"
m_events=$(jq -e '.tables.events.rows' "$EXPORT/MANIFEST.json") || fail "the manifest has no tables.events.rows"
as_of=$(jq -er '.cut.as_of' "$EXPORT/MANIFEST.json") || fail "the manifest has no cut.as_of"
T=$(date -u -d "$as_of + 1 day" +%s)
echo "$name: manifest: events $m_events, T $T"
[ "$m_events" -ge 1000000000 ] || fail "the data set holds $m_events events, under 1,000,000,000"

# The import report equals the manifest.
rep_f=""; nmax=-1
for f in imports/*.json; do
  b=$(basename "$f" .json)
  case $b in *[!0-9]*|"") continue ;; esac
  if [ "$b" -gt "$nmax" ]; then nmax=$b; rep_f=$f; fi
done
[ -n "$rep_f" ] || fail "no imports/<N>.json in $INSTALL: the import wrote no report"
jq -e '.format == "bigbrotr.import/1"' "$rep_f" > /dev/null || fail "$rep_f is not bigbrotr.import/1"
echo "$name: report $rep_f: events.new $(jq .events.new "$rep_f"), sightings.written $(jq .sightings.written "$rep_f"), manifest $(jq -c .manifest "$rep_f")"
check "$(jq -r '.manifest.events' "$rep_f")" == "$m_events" "manifest.events of the report against tables.events.rows of MANIFEST.json"
m_sightings=$(jq -e '.tables.sightings.rows' "$EXPORT/MANIFEST.json") || fail "the manifest has no tables.sightings.rows"
check "$(jq -r '.manifest.sightings' "$rep_f")" == "$m_sightings" "manifest.sightings of the report against tables.sightings.rows of MANIFEST.json"
check "$(jq -r '.events.new' "$rep_f")" == "$(jq -r '.manifest.events' "$rep_f")" "events.new of $rep_f against its manifest.events"
check "$(jq -r '.sightings.written' "$rep_f")" == "$(jq -r '.manifest.sightings' "$rep_f")" "sightings.written of $rep_f against its manifest.sightings"

# `current` holds the import when maintain has run its job for the insert day of the end of the import (A06, A07).
closed_day "$INSTALL" "$(($(cat "$RUN_LOG/import.end") / 86400))" 36 current

# A01 to A08: one line per analysis, "<name><TAB><engine: both, ch or duckdb><TAB><SQL>", the SQL of
# api.md#reference-analyses on one line.
duck() { (cd "$EXPORT" && printf '.read views.sql\n%s\n' "$1" | duckdb -batch -noheader -list -separator '	' -nullvalue '\N'); }
S='WITH s AS (SELECT DISTINCT pubkey FROM bb.event WHERE content ILIKE '"'%nsec1%'"' OR CAST(tags AS VARCHAR) ILIKE '"'%nsec1%'"')'
tab=$(printf '\t')
fails=0
while IFS="$tab" read -r a engine sql; do
  sql=$(echo "$sql" | sed -e "s/{S}/$S/" -e "s/1796813892/$T/g")
  if [ "$engine" != duckdb ]; then ch "$INSTALL" "$sql" > "$RUN_LOG/$a.ch.tsv" || fail "$a failed in ClickHouse (as admin)"; fi
  if [ "$engine" != ch ]; then duck "$sql" > "$RUN_LOG/$a.duckdb.tsv" || fail "$a failed in DuckDB"; fi
  [ "$engine" = both ] || continue
  if cmp -s "$RUN_LOG/$a.ch.tsv" "$RUN_LOG/$a.duckdb.tsv"; then echo "$name: $a equal, $(grep -c . "$RUN_LOG/$a.ch.tsv") rows"
  else echo "$name: $a differs: $RUN_LOG/$a.ch.tsv and $RUN_LOG/$a.duckdb.tsv" >&2; fails=1; fi
done <<'SQL'
A01	both	SELECT (SELECT count(*) FROM bb.event) AS events, (SELECT count(DISTINCT relay) FROM bb.sighting) AS relays_with_events, (SELECT count(*) FROM (SELECT DISTINCT id, relay FROM bb.sighting)) AS event_relay_pairs
A02	both	SELECT kind, count(*) AS events, count(DISTINCT pubkey) AS authors FROM bb.event WHERE content ILIKE '%nsec1%' GROUP BY kind ORDER BY kind
A03	both	SELECT kind, count(*) AS events, count(DISTINCT pubkey) AS authors FROM bb.event WHERE CAST(tags AS VARCHAR) ILIKE '%nsec1%' GROUP BY kind ORDER BY kind
A04	both	WITH hits AS (SELECT id FROM bb.event WHERE content ILIKE '%nsec1%' OR CAST(tags AS VARCHAR) ILIKE '%nsec1%') SELECT relays, count(*) AS events FROM (SELECT id, count(DISTINCT relay) AS relays FROM bb.sighting WHERE id IN (SELECT id FROM hits) GROUP BY id) GROUP BY relays ORDER BY relays
A05	both	{S} SELECT pubkey, count(*) AS events, min(created_at) AS first, max(created_at) AS last FROM bb.event WHERE pubkey IN (SELECT pubkey FROM s) GROUP BY pubkey ORDER BY pubkey
A06	ch	{S} SELECT t[2] AS pubkey, count(DISTINCT f.pubkey) AS followers FROM bb.current_follows AS f ARRAY JOIN f.tags AS t WHERE t[1] = 'p' AND t[2] IN (SELECT pubkey FROM s) GROUP BY pubkey ORDER BY pubkey
A06	duckdb	{S} SELECT t[2] AS pubkey, count(DISTINCT follower) AS followers FROM (SELECT pubkey AS follower, unnest(tags) AS t FROM bb.current_follows) WHERE t[1] = 'p' AND t[2] IN (SELECT pubkey FROM s) GROUP BY t[2] ORDER BY pubkey
A07	both	{S} SELECT pubkey, created_at, id, CAST(deletion_requested AS INTEGER) AS deletion_requested FROM bb.current_profile WHERE pubkey IN (SELECT pubkey FROM s) ORDER BY pubkey
A08	both	{S} SELECT pubkey, count(*) AS events FROM bb.event WHERE pubkey IN (SELECT pubkey FROM s) AND created_at >= 1796813892 - 7776000 AND created_at < 1796813892 GROUP BY pubkey ORDER BY pubkey
SQL
if cmp -s "$RUN_LOG/A06.ch.tsv" "$RUN_LOG/A06.duckdb.tsv"; then echo "$name: A06 equal (each engine's form), $(grep -c . "$RUN_LOG/A06.ch.tsv") rows"
else echo "$name: A06 differs: $RUN_LOG/A06.ch.tsv and $RUN_LOG/A06.duckdb.tsv" >&2; fails=1; fi
s=$(grep -c . "$RUN_LOG/A05.ch.tsv" || true)
[ "$fails" = 0 ] || fail "an analysis gives other rows in ClickHouse than in DuckDB on the export folder"
[ "$s" -gt 0 ] || fail "the set S is empty: A04 to A08 compare nothing (api.md#reference-analyses)"

echo "$name: reported:"
part2=$(duck "SELECT count(DISTINCT id) FROM bb.sighting WHERE relay LIKE 'import:%'")
echo "  events of part 1 (the staging record): $((m_events - part2)); of part 2 (the event generator): $part2"
echo "  size of S (A05): $s keys"
echo "  import time: $(($(cat "$RUN_LOG/import.end") - $(cat "$RUN_LOG/import.start"))) s"
awk 'NR == 1 { b = $2 } { if ($2 > m) m = $2 } END { if (NR) printf "  peak disk: %.1f GB over %.1f GB before the import\n", (m - b) / 1e9, b / 1e9;
  else print "  peak disk: no samples in disk.tsv" }' "$RUN_LOG/disk.tsv" 2> /dev/null || echo "  peak disk: no disk.tsv"
echo "$name: A01 to A08 equal in ClickHouse and DuckDB, counts equal the manifest"
