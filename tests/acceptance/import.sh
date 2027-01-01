#!/bin/sh
# Does an export folder hold the record, and does an import bring it back? DuckDB is the outside reader.
#   sh tests/acceptance/import.sh          between two installations of this script, about 2 h. It starts between 22:20 and
#                                          23:15 UTC, because an export holds only days that are closed at 00:15 UTC.
#     A collects for 10 minutes from the seeds and from a relay with events that oracle/events.py made (keys with
#     the string nsec1), and makes at least 3 relays an alias of another. The open day is refused; two exports of one cut
#     are equal; DuckDB reads each table with the rows and columns that the manifest and the views name. B, which never
#     collects, imports the folder: the same events, signatures, sightings and aliases, the registry rules of
#     docs/spec/data.md#import, nothing in another table, and the analyses A01 to A08 with the rows of A.
#   sh tests/acceptance/import.sh EXPORT [EVENTS]   the export folder EXPORT, of at least EVENTS events (default
#                                          1,000,000,000: the size data set, docs/spec/flow.md#size-data-set), into an
#                                          empty installation, in tmux: the report equals the manifest, and A01 to A08
#                                          equal DuckDB on the folder. Reported: the time and the peak disk.
# Tools: docker, docker compose, gh, git, jq, duckdb, sha256sum, comm, python3.
set -eu
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need docker "docker compose" gh git jq duckdb sha256sum comm python3
tab=$(printf '\t')
dq() { duckdb -noheader -csv :memory: "$@"; }
duck() { (cd "$1" && printf '.read views.sql\n%s\n' "$2" | duckdb -batch -noheader -list -separator "$tab" -nullvalue '\N'); }
rows() { jq -r --arg t "$2" '.tables[$t].rows // "none"' "$1/MANIFEST.json"; }

# The reference analyses of docs/spec/api.md#reference-analyses: "<name> <engine: both, ch or duckdb> <SQL>". {S} is the
# set of keys with the string nsec1 in an event, {T} the first second after the cut.
analyses() {
  cat << 'SQL' | sed "s/{S}/WITH s AS (SELECT DISTINCT pubkey FROM bb.events WHERE content ILIKE '%nsec1%' OR CAST(tags AS VARCHAR) ILIKE '%nsec1%')/; s/{T}/$1/g"
A01	both	SELECT (SELECT count(*) FROM bb.events) AS events, (SELECT count(DISTINCT relay) FROM bb.sighting) AS relays_with_events, (SELECT count(*) FROM (SELECT DISTINCT id, relay FROM bb.sighting)) AS event_relay_pairs
A02	both	SELECT kind, count(*) AS events, count(DISTINCT pubkey) AS authors FROM bb.events WHERE content ILIKE '%nsec1%' GROUP BY kind ORDER BY kind
A03	both	SELECT kind, count(*) AS events, count(DISTINCT pubkey) AS authors FROM bb.events WHERE CAST(tags AS VARCHAR) ILIKE '%nsec1%' GROUP BY kind ORDER BY kind
A04	both	WITH hits AS (SELECT id FROM bb.events WHERE content ILIKE '%nsec1%' OR CAST(tags AS VARCHAR) ILIKE '%nsec1%') SELECT relays, count(*) AS events FROM (SELECT id, count(DISTINCT relay) AS relays FROM bb.sighting WHERE id IN (SELECT id FROM hits) GROUP BY id) GROUP BY relays ORDER BY relays
A05	both	{S} SELECT pubkey, count(*) AS events, min(created_at) AS first, max(created_at) AS last FROM bb.events WHERE pubkey IN (SELECT pubkey FROM s) GROUP BY pubkey ORDER BY pubkey
A06	ch	{S} SELECT t[2] AS pubkey, count(DISTINCT f.pubkey) AS followers FROM bb.current_follows AS f ARRAY JOIN f.tags AS t WHERE t[1] = 'p' AND t[2] IN (SELECT pubkey FROM s) GROUP BY pubkey ORDER BY pubkey
A06	duckdb	{S} SELECT t[2] AS pubkey, count(DISTINCT follower) AS followers FROM (SELECT pubkey AS follower, unnest(tags) AS t FROM bb.current_follows) WHERE t[1] = 'p' AND t[2] IN (SELECT pubkey FROM s) GROUP BY t[2] ORDER BY pubkey
A07	both	{S} SELECT pubkey, created_at, id, CAST(deletion_requested AS INTEGER) AS deletion_requested FROM bb.current_profiles WHERE pubkey IN (SELECT pubkey FROM s) ORDER BY pubkey
A08	both	{S} SELECT pubkey, count(*) AS events FROM bb.events WHERE pubkey IN (SELECT pubkey FROM s) AND created_at >= {T} - 7776000 AND created_at < {T} GROUP BY pubkey ORDER BY pubkey
SQL
}
# analyse DIR EXPORT: each analysis on the installation DIR, as admin, gives the rows of DuckDB on EXPORT. The rows go to
# DIR/A0N.ch and DIR/A0N.duckdb.
analyse() {
  analyses "$(($(date -u -d "$(jq -r .cut.as_of "$2/MANIFEST.json")" +%s) + 86400))" > "$1/analyses.tsv"
  while IFS="$tab" read -r n engine sql; do
    [ "$engine" = duckdb ] || ch "$1" "$sql" > "$1/$n.ch" || acc_fail "$n fails on $(basename "$1")"
    [ "$engine" = ch ] || duck "$2" "$sql" > "$1/$n.duckdb" || acc_fail "$n fails in DuckDB"
  done < "$1/analyses.tsv"
  for n in A01 A02 A03 A04 A05 A06 A07 A08; do
    cmp -s "$1/$n.ch" "$1/$n.duckdb" || { diff "$1/$n.ch" "$1/$n.duckdb" | head -n 10 >&2; acc_fail "$n gives other rows on $(basename "$1") than DuckDB on the folder"; }
    echo "$ACC_NAME: $n equal on $(basename "$1") and in DuckDB ($(wc -l < "$1/$n.ch") rows)"
  done
  [ -s "$1/A05.ch" ] || acc_fail "no key has the string nsec1 in an event: A04 to A08 compare nothing"
}
# import_all DIR FOLDER EXPORT: import DIR/FOLDER, a copy or a mount of EXPORT. Sets REPORT; every event of the folder is
# new and every sighting is written.
import_all() {
  code=0; bb "$1" import "$2" > "$1/import.out" 2>&1 || code=$?
  [ "$code" = 0 ] || { tail -n 20 "$1/import.out" >&2; acc_fail "import exited $code"; }
  REPORT=$(find "$1/imports" -name '*.json' | sort -V | tail -n 1)
  { [ -n "$REPORT" ] && jq -e '.format == "bigbrotr.import/1"' "$REPORT" > /dev/null; } || acc_fail "the import wrote no bigbrotr.import/1 in imports/"
  for t in events sightings; do check "$(jq -r ".manifest.$t" "$REPORT")" == "$(rows "$3" $t)" "$t of the manifest in the report"; done
  check "$(jq -r .events.new "$REPORT")" == "$(rows "$3" events)" "events that the report calls new"
  check "$(jq -r .sightings.written "$REPORT")" == "$(rows "$3" sightings)" "sightings that the report calls written"
}

if [ -n "${1:-}" ]; then
  ex=$(cd "$1" && pwd -P) || acc_fail "no export folder $1"
  jq -e '.format == "bigbrotr.export/1"' "$ex/MANIFEST.json" > /dev/null || acc_fail "$ex holds no bigbrotr.export/1"
  check "$(rows "$ex" events)" ">=" "${2:-1000000000}" "events of the folder"
  # shellcheck disable=SC2119 # no argument: the artefact of the commit under test
  candidate
  trap down_all EXIT
  install import-size; b=$DIR
  hold "$b" collect census
  sed -i "/^services:\$/a\\  cli: {volumes: [\"$ex:/run/bigbrotr/size-export:ro\"]}" "$b/compose.override.yaml"
  up "$b"
  [ -z "$(cid "$b" collect)" ] || acc_fail "collect runs"
  check "$(ch "$b" "SELECT count() FROM bigbrotr.events")" == 0 "events before the import"
  data=$(cd "$b" && cd "$(sed -n 's/^BIGBROTR_DATA=//p' .env | tail -n 1)" && pwd)
  ( while :; do du -sb "$data" 2> /dev/null | cut -f1; sleep 60; done > "$b/disk.txt" ) & du=$!
  trap 'kill "$du" 2> /dev/null; down_all' EXIT
  sleep 5; t0=$(date +%s)
  import_all "$b" size-export "$ex"
  t1=$(date +%s); kill "$du" 2> /dev/null || true
  echo "$ACC_NAME: reported: $(rows "$ex" events) events in $((t1 - t0)) s, $(awk 'NR == 1 { b = $1 } $1 > m { m = $1 } END { printf "%.1f GB of disk at the peak, over %.1f GB before", (m - b) / 1e9, b / 1e9 }' "$b/disk.txt")"
  echo "$ACC_NAME: reported: $(duck "$ex" "SELECT count(DISTINCT id) FROM bb.sighting WHERE relay LIKE 'import:%'") of the events come from the generator"
  for t in current deletion; do day_closed "$b" $((t1 / 86400)) 36 $t; done   # A06 and A07 read both
  analyse "$b" "$ex"
  exit 0
fi

day_window
td=$(artefact candidate-test-dial) || exit 1   # the build that may dial an address of the Compose network
candidate "$td"
replay=acc-replay; rimg="ghcr.io/bigbrotr/bigbrotr-replay:dev-$(sha)"
docker pull -q "$rimg" > /dev/null 2>&1 || acc_fail "no image $rimg (docs/spec/code.md#artefacts)"
cleanup() { docker rm -f "$replay" > /dev/null 2>&1 || true; down_all; }
cleanup; trap cleanup EXIT

# 1. Installation A: collect, with the made events and the aliases.
install import-a; a=$DIR
python3 "$ORACLE/events.py" make --out "$a/made" || acc_fail "events.py make failed"
up "$a"
docker run -d --name "$replay" --network "acc-import-a_default" --network-alias "$replay" -v "$a/made:/events:ro" "$rimg" \
  serve --events /events/events.jsonl --listen 0.0.0.0:7777 > /dev/null || acc_fail "the replay relay did not start"
sleep 5
url=ws://$replay:7777/r0
bb "$a" relay add "$url" > /dev/null || acc_fail "relay add of the replay relay failed"
roots="SELECT url FROM relay WHERE state = 'active' AND network = 'clearnet' AND url ~ '^wss://[^/]+/?\$' ORDER BY id LIMIT 10"
i=0
while [ "$(pg "$a" "SELECT count(*) FROM ($roots) AS r")" -lt 3 ]; do
  i=$((i + 1)); [ $i -le 60 ] || acc_fail "A has fewer than 3 active root relays after 10 min"
  sleep 10
done
# A path of a root relay collects as a relay of its own, until the operator makes it an alias.
: > "$a/paths.txt"
for u in $(pg "$a" "$roots"); do
  p="${u%/}/acceptance-alias"
  bb "$a" relay add "$p" > /dev/null 2>&1 || true
  pg "$a" "SELECT id, url, '$u' FROM relay WHERE url LIKE '$p%' AND state = 'active' LIMIT 1" >> "$a/paths.txt"
done
sleep 600
made=$(wc -l < "$a/made/events.jsonl")
ids=$(jq -r '.id' "$a/made/events.jsonl" | sed "s/.*/unhex('&')/" | paste -sd, -)
check "$(ch "$a" "SELECT uniqExactIf(id, level = 'full') FROM bigbrotr.events FINAL WHERE id IN ($ids)")" == "$made" "made events on A at the level full, after 10 min of collect"
: > "$a/aliased.txt"
while read -r id p u; do
  [ "$(ch "$a" "SELECT count() FROM bigbrotr.sightings WHERE relay = $id")" != 0 ] || continue
  bb "$a" relay alias "$p" --of "$u" --confirm="$p" < /dev/null > /dev/null || acc_fail "relay alias $p --of $u failed"
  echo "$p $u" >> "$a/aliased.txt"
done < "$a/paths.txt"
check "$(grep -c . "$a/aliased.txt" || true)" ">=" 3 "path addresses with sightings that became an alias"
check "$(pg "$a" "SELECT count(*) FROM relay WHERE state = 'alias' AND alias_method = 'operator'")" ">=" 3 "aliases by the operator on A"
(cd "$a" && docker compose stop collect > /dev/null 2>&1) || acc_fail "collect does not stop"
# The export reads the state of a relay from ClickHouse, where census copies it at the end of a round. New relays come
# all the time, so only the rows up to now are waited for.
now=$(pg "$a" "SELECT extract(epoch FROM now())")
i=0
while [ "$(pg "$a" "SELECT count(*) FROM relay_state_log WHERE NOT copied AND at <= to_timestamp($now)")" != 0 ]; do
  i=$((i + 1)); [ $i -le 120 ] || acc_fail "census did not copy the relay states of A in 20 min"
  sleep 10
done
(cd "$a" && docker compose stop census > /dev/null 2>&1) || acc_fail "census does not stop"
day=$(($(date -u +%s) / 86400)); as_of=$(date -u -d "@$((day * 86400))" +%F)
[ "$(ch "$a" "SELECT min(insert_day), max(insert_day) FROM bigbrotr.events")" = "$day$tab$day" ] || acc_fail "the events of A are not all of the insert day $as_of"

# 2. A day that is not closed is refused. After it: the relay map with the aliases, and two exports.
code=0; bb "$a" export --out exports/early > "$a/early.out" 2>&1 || code=$?
[ "$code" = 2 ] || { tail -n 5 "$a/early.out" >&2; acc_fail "export of an open insert day exited $code, want 2"; }
grep -qF "$as_of" "$a/early.out" || acc_fail "the refused export does not name $as_of, the first day that it can take"
[ ! -e "$a/exports/early" ] || acc_fail "the refused export left its folder"
day_closed "$a" "$day" 4
rebuild "$a" relay_day
rebuilt() {  # every table that reads the relay map is right with its newest version
  v=$(ch "$a" "SELECT max(version) FROM bigbrotr.relay_of_url") && [ "$v" -gt 0 ] || return 1
  [ "$(pg "$a" "SELECT count(*) FILTER (WHERE state != 'ok' OR canon != $v), count(*) FILTER (WHERE tbl = 'relay_day') FROM derived
                WHERE tbl IN ('relay_day', 'relay_kind_month', 'relay_span', 'replication', 'seen_only_here', 'replication_month', 'author_relay', 'relay_declared',
                  'relay_lag', 'overlap', 'coverage_span', 'coverage_month', 'relay_removal_month', 'arrival_spread', 'id_checks', 'deletion_compliance',
                  'no_holder_left', 'selective_absence', 'selective_absence_author')")" = "0 1" ]
}
end=$(($(date +%s) + 3600))
until rebuilt; do [ "$(date +%s)" -lt "$end" ] || acc_fail "60 min after the rebuild a table of A is not right with the newest relay map"; sleep 30; done
for n in one two; do bb "$a" export --out exports/$n > "$a/export-$n.out" || acc_fail "export --out exports/$n exited $?"; done
ex=$a/exports/one; e2=$a/exports/two
jq -e --arg d "$as_of" '.format == "bigbrotr.export/1" and .cut.as_of == $d' "$ex/MANIFEST.json" > /dev/null || acc_fail "the manifest is no bigbrotr.export/1 with the cut $as_of"
[ "$(cd "$ex" && find . -type f | sort)" = "$(cd "$e2" && find . -type f | sort)" ] || acc_fail "two exports of one cut have other files"
cmp -s "$ex/SHA256SUMS" "$e2/SHA256SUMS" || acc_fail "two exports of one cut have other sums"
[ "$(for e in "$ex" "$e2"; do jq -Sc '[.cut, (.files | map([.path, .rows, .bytes, .sha256]) | sort)]' "$e/MANIFEST.json"; done | sort -u | wc -l)" = 1 ] \
  || acc_fail "the manifests of two exports of one cut differ in the cut or in a file"

# 3. DuckDB reads each table of the folder. The columns of events, sightings and relays are those of
# docs/spec/data.md#views and #export; those of another table are the ones of its view on A, when it has one.
(cd "$ex" && sha256sum -c --quiet SHA256SUMS) || acc_fail "SHA256SUMS of the export does not hold"
for t in $(jq -r '.tables | keys[]' "$ex/MANIFEST.json"); do
  n=$(rows "$ex" "$t"); files=$(jq --arg t "$t" '.tables[$t].files' "$ex/MANIFEST.json")
  check "$(find "$ex/$t" -name '*.parquet' 2> /dev/null | wc -l)" == "$files" "Parquet files of $t against the manifest"
  if [ "$files" = 0 ]; then check "$n" == 0 "rows of $t, which has no file"; continue; fi
  from="read_parquet('$ex/$t/**/*.parquet', hive_partitioning = true)"
  check "$(dq -c "SELECT count(*) FROM $from")" == "$n" "rows of $t in DuckDB against the manifest"
  dq -c "COPY (SELECT column_name, replace(column_type, chr(34), '') FROM (DESCRIBE SELECT * FROM $from)) TO '$a/have.tsv' (DELIMITER '\t', HEADER false, QUOTE '')"
  if ! jq -e --arg t "$t" 'any(.tables[$t].columns[]; .name == "month")' "$ex/MANIFEST.json" > /dev/null; then sed -i "/^month$tab/d" "$a/have.tsv"; fi   # the folder month=
  jq -r --arg t "$t" '.tables[$t].columns[] | "\(.name)\t\(.type)"' "$ex/MANIFEST.json" | cmp -s - "$a/have.tsv" || acc_fail "$t: DuckDB reads other columns than the manifest names"
  view=${t%s} want=""
  case $t in
    events) view=event; want="id pubkey kind created_at tags content sig level received_bytes insert_day deletion_requested expired vanish_requested" ;;
    sightings) want="id created_at kind url relay method access import_id first_seen insert_day" ;;
    relays) want="relay_id url relay network state state_reason health round_outcome alias_of discovered_at discovered_source software version" ;;
    samples) view=spot_check ;;
  esac
  ch "$a" "SELECT name, if(match(type, '^(LowCardinality\\\\()?(Nullable\\\\()?String'), 'VARCHAR', '-') FROM system.columns WHERE database = 'bb' AND table = '$view' FORMAT TSV" > "$a/view.tsv"
  [ -n "$want" ] || want=$(cut -f1 "$a/view.tsv")
  if [ -z "$want" ]; then echo "$ACC_NAME: $t: $n rows in $files files, as the manifest says; no view of it on A"; continue; fi
  # shellcheck disable=SC2086 # the columns are words
  [ "$(printf '%s\n' $want | sort)" = "$(cut -f1 "$a/have.tsv" | sort)" ] || acc_fail "$t: the files have the columns $(cut -f1 "$a/have.tsv" | paste -sd' ' -), want $(echo "$want" | paste -sd' ' -)"
  # Text in the files: ids in hex, level, method, access, and each String of the view.
  { cat "$a/view.tsv"; for c in level method access; do echo "$c${tab}VARCHAR"; done
    case $t in events|sightings) for c in id pubkey sig; do echo "$c${tab}VARCHAR"; done ;; esac; } > "$a/text.tsv"
  bad=$(awk -F '\t' 'NR == FNR { if ($2 == "VARCHAR") w[$1] = 1; next } ($1 in w) && $2 != "VARCHAR" { print $1 ":" $2 }' "$a/text.tsv" "$a/have.tsv" | paste -sd' ' -)
  [ -z "$bad" ] || acc_fail "$t: columns that must be text are not: $bad"
  echo "$ACC_NAME: $t: $n rows in $files files, as the manifest and the views say"
done
jq -r '.files[] | select(.rows != null) | "\(.path) \(.rows)"' "$ex/MANIFEST.json" > "$a/files.txt"
while read -r p n; do check "$(dq -c "SELECT count(*) FROM read_parquet('$ex/$p')")" == "$n" "rows of $p in DuckDB against the manifest"; done < "$a/files.txt"
check "$(duck "$ex" "SELECT count(*) FROM bb.events")" == "$(rows "$ex" events)" "rows of bb.events by views.sql in DuckDB"

# 4. The import into B, which holds two relays of A before it, one of them blocked.
install import-b; b=$DIR
hold "$b" collect census
up "$b"
# Only relays whose state is in ClickHouse: the export gives no state for the others.
# shellcheck disable=SC2046 # two addresses, one word each
set -- $(pg "$a" "SELECT url FROM relay WHERE state = 'active' AND network = 'clearnet' AND url != '$url' AND url ~ '^wss?://[a-z0-9.-]+(:[0-9]+)?(/|\$)'
                  AND NOT EXISTS (SELECT 1 FROM relay_state_log AS l WHERE l.relay = relay.id AND NOT l.copied) ORDER BY id DESC LIMIT 2")
[ $# = 2 ] || acc_fail "A has no 2 other active relays for the registry of B"
bb "$b" relay add "$1" "$2" < /dev/null > /dev/null || acc_fail "relay add on B failed"
bb "$b" relay block "$2" --confirm="$(echo "$2" | sed 's|^[a-z]*://||; s|[/:?#].*||')" < /dev/null > /dev/null || acc_fail "relay block $2 on B failed"
registry() { pg "$1" "SELECT r.url, r.id, r.state, coalesce(a.url, ''), coalesce(r.alias_method, ''), r.discovered_source FROM relay AS r LEFT JOIN relay AS a ON a.id = r.alias_of ORDER BY r.url"; }
registry "$a" > "$a/registry.txt"; registry "$b" > "$b/before.txt"
for u in "$1" "$2"; do awk -v u="$u" '$1 == u { f = 1 } END { exit !f }' "$b/before.txt" || acc_fail "$u is no relay of B before the import"; done
[ "$(ch "$b" "SELECT (SELECT count() FROM bigbrotr.events) + (SELECT count() FROM bigbrotr.sightings)")" = 0 ] || acc_fail "B is not empty before the import"
cp -r "$ex" "$b/export-a"
import_all "$b" export-a "$ex"

# The rows, by a fingerprint over every column but those that belong to an installation (insert day, relay id).
ev="SELECT count(), sum(cityHash64(id, pubkey, created_at, kind, tags, content, content_len, sig, level)), sum(cityHash64(id, sig)) FROM bigbrotr.events FINAL"
sg="SELECT count(), sum(cityHash64(hex(s.id), r.url, toString(s.method), s.fs)), countIf(r.url = '') FROM
      (SELECT id, relay, method, min(first_seen) AS fs FROM bigbrotr.sightings WHERE src SRC 0 GROUP BY created_at, id, relay, method) AS s
      LEFT JOIN (SELECT id, any(url) AS url FROM bigbrotr.relays GROUP BY id) AS r ON r.id = s.relay SETTINGS join_use_nulls = 0"
ea=$(ch "$a" "$ev") || acc_fail "the events of A cannot be read"
eb=$(ch "$b" "$ev") || acc_fail "the events of B cannot be read"
[ "$ea" = "$eb" ] || acc_fail "the events or the signatures of B are not those of A"
sa=$(ch "$a" "$(echo "$sg" | sed 's/SRC/=/')"); sb=$(ch "$b" "$(echo "$sg" | sed 's/SRC/!=/')")
[ "$(echo "$sa" | cut -f3) $(echo "$sb" | cut -f3)" = "0 0" ] || acc_fail "a sighting of A or of B names a relay that bigbrotr.relays does not hold"
[ "$sa" = "$sb" ] || acc_fail "the sightings of B are not those of A"
ch "$b" "SELECT lower(hex(id)), lower(hex(sig)) FROM bigbrotr.events FINAL" > "$b/sig.tsv"
[ "$(dq -c "SELECT count(*) FROM read_csv('$b/sig.tsv', delim = '\t', header = false, columns = {'id': 'VARCHAR', 'sig': 'VARCHAR'}) AS b
            JOIN read_parquet('$ex/events/**/*.parquet', hive_partitioning = true) AS p ON lower(p.id) = b.id AND lower(p.sig) = b.sig")" = "$(grep -c . "$b/sig.tsv")" ] \
  || acc_fail "an event of B has no row with its id and signature in the files"
# An import writes events, sightings and rows of the registry. The logs and kind_lists are written by maintain and migrate.
other=$(ch "$b" "SELECT name FROM system.tables WHERE database = 'bigbrotr' AND storage_policy = 'record' AND name NOT IN ('events', 'sightings', 'imports',
                   'relays', 'hosts', 'relay_state_log', 'relay_of_url', 'config_log', 'kind_lists', 'headline_log', 'deletion_log', 'rank_runs', 'prune_log', 'prune_kept', 'prune_stats')")
echo "$other" | grep -qx sessions || acc_fail "B has no record table sessions: nothing shows that the import wrote no other table"
for t in $other; do check "$(ch "$b" "SELECT count() FROM bigbrotr.\`$t\`")" == 0 "rows that the import wrote into $t"; done

# The relay map of B is that of A for every address of the folder, and has the aliases: the import loads it at its end.
dq -c "COPY (SELECT url, state, coalesce(alias_of, '') FROM read_parquet('$ex/relays/*.parquet') ORDER BY url) TO '$a/folder.csv' (HEADER false)"
python3 -c 'import csv, sys; [print(r[0]) for r in csv.reader(open(sys.argv[1]))]' "$a/folder.csv" > "$a/folder-urls.txt"
canon="WITH u AS (SELECT id, argMax(url, discovered_at) AS url FROM bigbrotr.relays GROUP BY id)
       SELECT r.url, c.url FROM (SELECT url, dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(id), id) AS cid FROM u) AS r LEFT JOIN u AS c ON c.id = r.cid ORDER BY r.url"
same_map() {
  for x in "$a" "$b"; do ch "$x" "$canon" | awk -F '\t' 'NR == FNR { w[$1] = 1; next } $1 in w' "$a/folder-urls.txt" - > "$x/canon.tsv" || return 1; done
  [ "$(grep -c . "$a/canon.tsv")" = "$(grep -c . "$a/folder-urls.txt")" ] && cmp -s "$a/canon.tsv" "$b/canon.tsv" || return 1
  while read -r p u; do grep -qxF "$p$tab$u" "$a/canon.tsv" || return 1; done < "$a/aliased.txt"
}
end=$(($(date +%s) + 3600))
until same_map; do [ "$(date +%s)" -lt "$end" ] || acc_fail "60 min after the import the relay maps of A and B differ, or an alias is missing"; sleep 30; done
for v in event sighting; do check "$(ch "$b" "SELECT count() FROM bb.$v")" == "$(ch "$a" "SELECT count() FROM bb.$v")" "rows of bb.$v on B against A"; done
echo "$ACC_NAME: B holds the events, signatures, sightings and relay map of A, and nothing in the other tables of the record"

# 5. A01 to A08: A, DuckDB and B. B is asked for A06 and A07 only at size: they read current, which waits for the day job.
analyse "$a" "$ex"
while IFS="$tab" read -r n engine sql; do
  case $n in A06|A07) continue ;; esac
  ch "$b" "$sql" | cmp -s - "$a/$n.ch" || acc_fail "$n gives other rows on B than on A"
done < "$a/analyses.tsv"
# The made keys: each is in the set S (A05) of A and of B, with every made follower and its made profile.
awk '$1 != "follower" { print $2 }' "$a/made/keys.tsv" | sort > "$a/keys.txt"
followers=$(grep -c '^follower' "$a/made/keys.tsv")
[ -z "$(cut -f1 "$a/A05.ch" | sort | comm -23 "$a/keys.txt" -)" ] || acc_fail "A05 misses a made key with nsec1"
[ -z "$(awk -F '\t' -v n="$followers" '$2 == n { print $1 }' "$a/A06.ch" | sort | comm -23 "$a/keys.txt" -)" ] || acc_fail "A06 does not give each made key its $followers followers"
[ -z "$(jq -r 'select(.kind == 0) | "\(.pubkey) \(.id)"' "$a/made/events.jsonl" | sort > "$a/kind0.txt"; awk -F '\t' '{ print $1, $3 }' "$a/A07.ch" | sort | comm -23 "$a/kind0.txt" -)" ] \
  || acc_fail "A07 does not give each made key its made profile"
[ "$(wc -l < "$a/kind0.txt")" = "$(wc -l < "$a/keys.txt")" ] || acc_fail "events.py made no profile for each key"

# 6. The registry of B follows the import rules.
registry "$b" > "$b/after.txt"
: > "$a/open.txt"
check "$(jq '.tables.checks.files // -1' "$ex/MANIFEST.json")" ">=" 0 "files of the table checks, which gives a new relay its first state"
[ "$(jq '.tables.checks.files' "$ex/MANIFEST.json")" = 0 ] || dq -c "COPY (SELECT DISTINCT url FROM read_parquet('$ex/checks/**/*.parquet', hive_partitioning = true)
  WHERE type = 'open' AND status = 'ok') TO '$a/open.txt' (HEADER false)"
python3 - "$a/folder.csv" "$a/registry.txt" "$b/before.txt" "$b/after.txt" "$REPORT" "$2" "$a/open.txt" "$a/aliased.txt" << 'PY' || acc_fail "the registry of B does not follow the import rules"
import csv, json, sys
def registry(path):  # url -> id, state, alias of, method, source
    rows = (l.rstrip("\n").split(" ") for l in open(path) if l.strip())
    return {f[0]: f[1:6] for f in rows}
def canon(reg, u):  # alias_of followed, at most 8 steps; a longer chain leaves the address as it is
    c = u
    for _ in range(8):
        if c not in reg or not reg[c][2]:
            return c
        c = reg[c][2]
    return u if c in reg and reg[c][2] else c
folder = {r[0]: (r[1], r[2]) for r in csv.reader(open(sys.argv[1]))}
reg_a, before, after = map(registry, sys.argv[2:5])
report, blocked = json.load(open(sys.argv[5])), sys.argv[6]
opened = {l.strip() for l in open(sys.argv[7]) if l.strip()}
aliased = [l.split() for l in open(sys.argv[8])]
bad, source = [], "import:%s" % report["import_id"]
ids = [after[u][0] for u in folder if u in after]
if len(set(ids)) != len(folder):
    bad.append("the %d addresses of the folder are %d relays of B" % (len(folder), len(set(ids))))
for u, (state, root) in folder.items():
    if u not in after:
        continue
    if canon(reg_a, u) != canon(after, u):
        bad.append("%s: canonical %s on A, %s on B" % (u, canon(reg_a, u), canon(after, u)))
    if u in before:  # a relay that B held keeps its row and its state
        if before[u][:2] != after[u][:2]:
            bad.append("%s: B held it as %s, now %s" % (u, before[u][:2], after[u][:2]))
        continue
    _, st, of, method, src = after[u]
    if state == "alias":
        good = root and (st, of, method) == ("alias", root, "import")
    else:  # A is hours old, so each check of the folder is in the last 30 days of the cut
        good = not of and st == ("active" if u in opened else "dormant")
    if not good or src != source:
        bad.append("%s: %s in B; in the folder %s of %r, with a good open: %s" % (u, after[u], state, root, u in opened))
for p, root in aliased:
    if folder.get(p) != ("alias", root) or p in before:
        bad.append("%s: %s in the folder, held by B before: %s; want an alias of %s, new to B" % (p, folder.get(p), p in before, root))
# conflicts: each relay that B held in another state, with both states, once, and nothing else
want = sorted((u, before[u][1], folder[u][0]) for u in folder if u in before and before[u][1] != folder[u][0])
got = sorted((c.get("url"), c.get("state_here"), c.get("state_folder")) for c in report.get("conflicts") or [])
if want != got:
    bad.append("conflicts of the report: %s, want %s" % (got, want))
if not any(u == blocked and here == "excluded" for u, here, _ in want):
    bad.append("the blocked relay %s is no conflict: the folder has it as %s" % (blocked, folder.get(blocked)))
print("import: registry: %d addresses in the folder, %d held by B before, %d conflicts, %d aliases" % (
    len(folder), sum(u in before for u in folder), len(want), sum(s == "alias" for s, _ in folder.values())))
for b in bad[:20]:
    print("import: " + b, file=sys.stderr)
sys.exit(bool(bad))
PY
echo "$ACC_NAME: the folder holds the record of A, and the import brings it back"
