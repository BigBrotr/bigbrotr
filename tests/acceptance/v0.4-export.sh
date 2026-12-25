#!/bin/sh
# v0.4 exit, row 4 of docs/EXIT.md#v0.4: export round trip (docs/spec/api.md#export, docs/spec/deploy.md#exit-tests).
# Starts between 22:20 and 23:15 UTC, else exit 1 at once; a normal run ends in about 2 h.
# Installation A: init --yes, 10 minutes of collect, then collect and census stop before 00:00 UTC, so the cut holds
# still. An export at once is refused, because no insert day is closed. When maintain has run its job for the insert day
# of the collect (00:15 UTC), two exports of that cut (`export --out`), then `import` of the first into installation B, a new installation whose
# collect and census never start (a Compose profile that is never turned on), so B holds only what the import wrote.
# Pass:
# - the export before the closed day exits 2, names that insert day and leaves no folder;
# - DuckDB reads the schema and the counts of the manifest: `sha256sum -c SHA256SUMS` passes; for each table of
#   MANIFEST.json the folder holds as many Parquet files as the manifest says; a table with 0 files has 0 rows (DuckDB
#   cannot read an empty glob); else DuckDB counts its rows as the manifest says and describes its columns, less the
#   hive column month: for events, sightings and relays they are the columns of bb.event, bb.sighting and bb.relay
#   in the table of docs/spec/data.md#views plus the exceptions of docs/spec/data.md#export (events: sig; the
#   sightings and relays exceptions are columns of those views already); for another table <t>s, the columns of the
#   view bb.<t> on A (samples: bb.spot_check; system.columns, own SQL), when A has that view. Text: ids in hex (id, pubkey, sig of events and
#   sightings), level, method and access are VARCHAR in the file, and so is every column that is a String in the
#   view on A; an Enum column of a view other than level, method and access may be a number in the file
#   (docs/spec/data.md#export names text only for those three); DuckDB counts each file's rows as its `files` entry
#   says; views.sql loads in DuckDB and bb.event counts the manifest's events;
# - the same rows after the import: the events of A and B (FINAL) have the same count and the same fingerprint over
#   id, pubkey, created_at, kind, tags, content, content_len, sig and level (not the insert day: an import has its own insert
#   day); the sightings of A (src 0) and the imported sightings of B (src above 0) have the same count and
#   fingerprint over id, relay address, method and first_seen, and every sightings row of both names a relay that
#   bigbrotr.relays holds (no row left out of the join);
# - the same bb.* counts: bb.event and bb.sighting count the same rows on A and B. An import writes only events,
#   sightings, the imports row and registry rows (docs/spec/data.md#import): every other record table that the folder
#   carries (the tables of the manifest less events, sightings and relays, and sessions, checks, docs, transitions,
#   retention and samples of data.md#import), where B has it as a MergeTree table not on storage_policy 'derived',
#   has 0 rows on B (own SQL; B never ran collect or census; sessions must be among them). The script prints every
#   scan view of both for the record;
# - sig equal on every event row: the fingerprint over (id, sig) is equal, and B has no event row whose sig differs
#   from the sig of the same id in the Parquet files (DuckDB), and that join finds every event of B;
# - two exports of the same cut have equal file lists and checksums: the same relative paths, the same SHA256SUMS, and
#   the same path, rows, bytes and sha256 in each `files` entry of the two manifests, and the same cut, whose as_of is
#   the insert day of the collect.
# Tools: docker compose, gh, git, jq, duckdb, sha256sum.
set -eu
ACC_NAME=v0.4-export
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need "docker compose" gh git jq duckdb sha256sum
day_window
candidate ""  # the CI artefact `candidate` of the commit under test (docs/spec/code.md#artefacts)
trap down_all EXIT

install export-a; a=$DIR
up "$a"
sleep 600
(cd "$a" && docker compose stop collect census > /dev/null 2>&1) || acc_fail "docker compose stop collect census failed on A"
n=$(ch "$a" "SELECT count() FROM bigbrotr.events") || acc_fail "cannot count the events of A"
[ "$n" -gt 0 ] || acc_fail "10 minutes of collect wrote no event"
day=$(($(date -u +%s) / 86400)); as_of=$(date -u -d "@$((day * 86400))" +%F)
[ "$(ch "$a" "SELECT min(ins), max(ins) FROM bigbrotr.events" | tr '\t' ' ')" = "$day $day" ] || acc_fail "the events of A are not all of the insert day $as_of"
rc=0; bb "$a" export --out exports/early > "$a/export-early.out" 2>&1 || rc=$?
[ "$rc" -eq 2 ] || { tail -n 5 "$a/export-early.out" >&2; acc_fail "export exited $rc before an insert day is closed (want 2)"; }
grep -qF "$as_of" "$a/export-early.out" || acc_fail "the refused export does not name $as_of, the first day that can be exported"
[ ! -e "$a/exports/early" ] || acc_fail "the refused export left the folder exports/early"
echo "$ACC_NAME: export before the closed day: exit 2, names $as_of, no folder"
closed_day "$a" "$day" 4
bb "$a" export --out exports/one > "$a/export-one.out" || acc_fail "export --out exports/one exited $?"
bb "$a" export --out exports/two > "$a/export-two.out" || acc_fail "export --out exports/two exited $?"
e1="$a/exports/one"; e2="$a/exports/two"
jq -e '.format == "bigbrotr.export/1"' "$e1/MANIFEST.json" > /dev/null || acc_fail "no bigbrotr.export/1 manifest in $e1"

# DuckDB reads the schema and the counts of the manifest.
(cd "$e1" && sha256sum -c --quiet SHA256SUMS) || acc_fail "sha256sum -c SHA256SUMS fails"
dq() { duckdb -noheader -csv :memory: "$@"; }
for t in $(jq -r '.tables | keys[]' "$e1/MANIFEST.json"); do
  rows=$(jq --arg t "$t" '.tables[$t].rows' "$e1/MANIFEST.json"); files=$(jq --arg t "$t" '.tables[$t].files' "$e1/MANIFEST.json")
  got=$(find "$e1/$t" -name '*.parquet' 2> /dev/null | wc -l)
  [ "$got" -eq "$files" ] || acc_fail "$t: $got Parquet files, the manifest says $files"
  if [ "$files" -eq 0 ]; then
    [ "$rows" -eq 0 ] || acc_fail "$t: 0 files, the manifest says $rows rows"
    echo "$ACC_NAME: $t: 0 rows in 0 files, as the manifest says"; continue
  fi
  got=$(dq -c "SELECT count(*) FROM read_parquet('$e1/$t/**/*.parquet', hive_partitioning = true)") || acc_fail "DuckDB cannot read $t"
  [ "$got" -eq "$rows" ] || acc_fail "$t: DuckDB counts $got rows, the manifest says $rows"
  dq -c "SELECT column_name, column_type FROM (DESCRIBE SELECT * FROM read_parquet('$e1/$t/**/*.parquet', hive_partitioning = true))" \
    > "$a/cols-file-$t.raw" || acc_fail "DuckDB cannot read the schema of $t"
  grep -v '^month,' "$a/cols-file-$t.raw" | sort > "$a/cols-file-$t.csv" || true
  # The expected columns: the lists of docs/spec/data.md#views and #export for the three record tables, else the view.
  case $t in
    events) v=event; spec="id pubkey kind created_at tags content sig level received_bytes insert_day deletion_requested expired vanish_requested" ;;
    sightings) v=sighting; spec="id created_at kind url relay method access import_id first_seen insert_day" ;;
    relays) v=relay; spec="relay_id url relay network state state_reason health round_outcome alias_of discovered_at discovered_source software version" ;;
    samples) v=spot_check; spec="" ;;
    *) v=${t%s}; spec="" ;;
  esac
  ch "$a" "SELECT name, if(match(type, '^(LowCardinality\\\\()?(Nullable\\\\()?String'), 'VARCHAR', '-')
           FROM system.columns WHERE database = 'bb' AND table = '$v' FORMAT TSV" | tr '\t' , > "$a/cols-view-$t.csv" \
    || acc_fail "cannot read the columns of bb.$v on A"
  if [ -n "$spec" ]; then
    want=$(echo "$spec" | tr ' ' '\n' | sort -u | paste -sd ' ' -); from="data.md#views and #export"
  elif [ -s "$a/cols-view-$t.csv" ]; then
    want=$(cut -d, -f1 "$a/cols-view-$t.csv" | sort -u | paste -sd ' ' -); from="bb.$v on A"
  else
    echo "$ACC_NAME: $t: $rows rows in $files files, as the manifest says; A has no view bb.$v, so its columns are not compared"
    continue
  fi
  have=$(cut -d, -f1 "$a/cols-file-$t.csv" | sort -u | paste -sd ' ' -)
  [ "$want" = "$have" ] || acc_fail "$t: the files have the columns '$have', want those of $from: '$want'"
  text="level method access"
  case $t in events|sightings) text="$text id pubkey sig" ;; esac
  for x in $text; do echo "$x,VARCHAR"; done >> "$a/cols-view-$t.csv"
  bad=$(awk -F, 'NR == FNR { if ($2 == "VARCHAR") w[$1] = 1; next } ($1 in w) && $2 != "VARCHAR" { print $1 ":" $2 }' \
          "$a/cols-view-$t.csv" "$a/cols-file-$t.csv" | paste -sd ' ' -)
  [ -z "$bad" ] || acc_fail "$t: columns that must be text (ids in hex, level, method, access, a String of bb.$v) are not VARCHAR in the files: $bad"
  echo "$ACC_NAME: $t: $rows rows in $files files, as the manifest says; the columns of $from"
done
jq -r '.files[] | select(.rows != null) | "\(.path) \(.rows)"' "$e1/MANIFEST.json" | while read -r p r; do
  got=$(dq -c "SELECT count(*) FROM read_parquet('$e1/$p')")
  [ "$got" -eq "$r" ] || acc_fail "$p: DuckDB counts $got rows, the manifest says $r"
done
got=$(cd "$e1" && dq -c ".read views.sql" -c "SELECT count(*) FROM bb.event") || acc_fail "views.sql does not load in DuckDB"
[ "$got" -eq "$(jq '.tables.events.rows' "$e1/MANIFEST.json")" ] || acc_fail "bb.event in DuckDB counts $got rows, not the manifest's events"

# Two exports of the same cut.
(cd "$e1" && find . -type f | sort) > "$a/files-one.txt"; (cd "$e2" && find . -type f | sort) > "$a/files-two.txt"
diff "$a/files-one.txt" "$a/files-two.txt" > /dev/null || acc_fail "the two exports of the same cut have different file lists"
cmp -s "$e1/SHA256SUMS" "$e2/SHA256SUMS" || acc_fail "the two exports of the same cut have different SHA256SUMS"
for e in "$e1" "$e2"; do jq -c '.files | map([.path, .rows, .bytes, .sha256]) | sort' "$e/MANIFEST.json"; done > "$a/manifests.txt"
[ "$(sort -u "$a/manifests.txt" | wc -l)" -eq 1 ] || acc_fail "the two manifests differ in their files entries"
c1=$(jq -Sc .cut "$e1/MANIFEST.json"); c2=$(jq -Sc .cut "$e2/MANIFEST.json")
[ "$c1" = "$c2" ] || acc_fail "the two manifests name other cuts: $c1 and $c2"
[ "$(echo "$c1" | jq -r .as_of)" = "$as_of" ] || acc_fail "the cut is not the insert day of the collect, $as_of: $c1"
echo "$ACC_NAME: two exports of the same cut: equal file lists and checksums"

# Import into an empty installation.
install export-b; b=$DIR
hold "$b" collect census
up "$b"
[ "$(ch "$b" "SELECT count() FROM bigbrotr.events") $(ch "$b" "SELECT count() FROM bigbrotr.sightings")" = "0 0" ] \
  || acc_fail "installation B is not empty before the import"
cp -r "$e1" "$b/export-a"
bb "$b" import export-a > "$b/import.out" 2>&1 || { tail -n 20 "$b/import.out" >&2; acc_fail "import failed"; }

ev="SELECT count(), sum(cityHash64(id, pubkey, created_at, kind, tags, content, content_len, sig, level)) FROM bigbrotr.events FINAL"
sg() {  # sg WHERE: count and fingerprint of the sightings, by relay address; then the rows with no relay in bigbrotr.relays
  echo "SELECT count(), sum(cityHash64(hex(s.id), r.url, toString(s.method), s.fs)), countIf(r.url = '') FROM (
          SELECT id, relay, method, min(first_seen) AS fs FROM bigbrotr.sightings WHERE $1 GROUP BY created_at, id, relay, method) AS s
        LEFT JOIN (SELECT id, any(url) AS url FROM bigbrotr.relays GROUP BY id) AS r ON r.id = s.relay
        SETTINGS join_use_nulls = 0"
}
sig="SELECT count(), sum(cityHash64(id, sig)) FROM bigbrotr.events FINAL"
[ "$(ch "$a" "$ev")" = "$(ch "$b" "$ev")" ] || acc_fail "the events of B differ from the events of A (count or fingerprint)"
[ "$(ch "$a" "$sig")" = "$(ch "$b" "$sig")" ] || acc_fail "sig differs on an event row of B"
sa=$(ch "$a" "$(sg 'src = 0')") || acc_fail "cannot read the sightings of A"; sb=$(ch "$b" "$(sg 'src != 0')") || acc_fail "cannot read the sightings of B"
[ "$(echo "$sa" | cut -f3)" = 0 ] || acc_fail "$(echo "$sa" | cut -f3) sightings rows of A name a relay that bigbrotr.relays of A does not hold"
[ "$(echo "$sb" | cut -f3)" = 0 ] || acc_fail "$(echo "$sb" | cut -f3) imported sightings rows of B name a relay that bigbrotr.relays of B does not hold"
[ "$sa" = "$sb" ] || acc_fail "the imported sightings of B differ from the sightings of A"
ch "$b" "SELECT lower(hex(id)), lower(hex(sig)) FROM bigbrotr.events FINAL" > "$b/sig-b.tsv"
nb=$(grep -c . "$b/sig-b.tsv") || true
r=$(dq -c "SELECT count(*), count(*) FILTER (WHERE lower(p.sig) != b.sig)
           FROM read_csv('$b/sig-b.tsv', delim = '\t', header = false, columns = {'id': 'VARCHAR', 'sig': 'VARCHAR'}) AS b
           JOIN read_parquet('$e1/events/**/*.parquet', hive_partitioning = true) AS p ON lower(p.id) = b.id") \
  || acc_fail "DuckDB cannot join the events of B with the Parquet files"
[ "${r%,*}" -eq "$nb" ] || acc_fail "only ${r%,*} of the $nb events of B match an id of the Parquet files (the sig check would be empty)"
[ "${r#*,}" -eq 0 ] || acc_fail "${r#*,} event rows of B have a sig other than the Parquet files"
for v in event sighting; do
  na=$(ch "$a" "SELECT count() FROM bb.$v") || acc_fail "cannot count bb.$v on A"
  nb=$(ch "$b" "SELECT count() FROM bb.$v") || acc_fail "cannot count bb.$v on B"
  [ "$na" = "$nb" ] || acc_fail "bb.$v counts $na rows on A and $nb on B"
done
# An import writes only events, sightings, the imports row and the registry rows (data.md#import, "nothing else"). B
# never ran collect or census, so every other record table that the folder carries is empty on B. Left out: the
# registry copies that an import writes (`relays`, `hosts`, `relay_state_log` with reason import:<id>, `relay_canon`
# for a new map version; data.md#import, #canonical) and the `imports` row.
list=$( (jq -r '.tables | keys[]' "$e1/MANIFEST.json"; printf '%s\n' sessions checks docs transitions retention samples) | sort -u \
  | grep -vx -e events -e sightings -e relays -e hosts -e relay_state_log -e relay_canon -e imports | sed "s/.*/'&'/" | paste -sd , -)
held=$(ch "$b" "SELECT name FROM system.tables WHERE database = 'bigbrotr' AND name IN ($list)
                AND engine LIKE '%MergeTree' AND storage_policy != 'derived' ORDER BY name") \
  || acc_fail "cannot list the record tables of B"
echo "$held" | grep -qx sessions || acc_fail "B has no record table bigbrotr.sessions, so the import's other tables cannot be checked"
for t in $held; do
  n=$(ch "$b" "SELECT count() FROM bigbrotr.\`$t\`") || acc_fail "cannot count bigbrotr.$t on B"
  [ "$n" = 0 ] || acc_fail "the import wrote $n rows into bigbrotr.$t of B: an import writes only events, sightings and registry rows"
done
echo "$ACC_NAME: the import wrote nothing into the other record tables of B: $(echo "$held" | paste -sd ' ' -)"
bb_counts "$a" > "$a/counts.txt"; bb_counts "$b" > "$b/counts.txt"
paste "$a/counts.txt" "$b/counts.txt" | sed "s/^/$ACC_NAME: A and B: /"
echo "$ACC_NAME: import into an empty installation: same events and sightings, sig equal on every row, same bb.event and bb.sighting counts"
