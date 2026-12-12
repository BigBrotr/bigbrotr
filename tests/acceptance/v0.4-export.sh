#!/bin/sh
# v0.4 exit, row 4 of docs/EXIT.md#v0.4: export round trip (docs/spec/api.md#export, docs/spec/deploy.md#exit-tests).
# Installation A: init --yes, 10 minutes of collect, then collect and census stop, so the cut holds still. Two exports
# of that cut (`export --out`), then `import export` of the first into installation B, a new installation whose
# collect and census never start (a Compose profile that is never turned on), so B holds only what the import wrote.
# Pass:
# - DuckDB reads the schema and the counts of the manifest: `sha256sum -c SHA256SUMS` passes; for each table of
#   MANIFEST.json the folder holds as many Parquet files as the manifest says; a table with 0 files has 0 rows (DuckDB
#   cannot read an empty glob); else DuckDB counts its rows as the manifest says and describes its columns: they are
#   the columns of its bb view on A (events: bb.event; sightings: bb.sighting; relays: bb.relay; another table
#   <t>s: bb.<t>, when A has that view; system.columns, own SQL) plus the exceptions of docs/spec/data.md#export
#   (events: sig; sightings: relay_url, method, access, src; relays: state, alias_of_url, canonical_url), less the
#   hive column month; a column that is a string or an enum in the view, and each exception, is VARCHAR in the file
#   (ids in hex, level, method and access as text); DuckDB counts each file's rows as its `files` entry says;
#   views.sql loads in DuckDB and bb.event counts the manifest's events;
# - the same rows after the import: the events of A and B (FINAL) have the same count and the same fingerprint over
#   id, pubkey, created_at, kind, tags, content, sig and level; the sightings of A (src 0) and the imported sightings
#   of B (src above 0) have the same count and fingerprint over id, relay address, method and first_seen;
# - the same bb.* counts: bb.event and bb.sighting count the same rows on A and B. An import writes only events,
#   sightings and registry rows (docs/spec/data.md#import), so the views over the other tables (sessions, checks) of
#   B are empty by design; the script prints every scan view of both for the record;
# - sig equal on every event row: the fingerprint over (id, sig) is equal, and B has no event row whose sig differs
#   from the sig of the same id in the Parquet files (DuckDB), and that join finds every event of B;
# - two exports of the same cut have equal file lists and checksums: the same relative paths, the same SHA256SUMS, and
#   the same path, rows, bytes, blake3 and sha256 in each `files` entry of the two manifests (the cut is not compared:
#   its as_of_ms may be the clock of each export).
# Tools: docker compose, gh, git, jq, duckdb, sha256sum.
set -eu
ACC_NAME=v0.4-export
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need "docker compose" gh git jq duckdb sha256sum
candidate ""  # the CI artefact `candidate` of the commit under test (docs/spec/code.md#artefacts)
trap down_all EXIT

install export-a; a=$DIR
up "$a"
sleep 600
(cd "$a" && docker compose stop collect census > /dev/null 2>&1)
n=$(ch "$a" "SELECT count() FROM bigbrotr.events")
[ "$n" -gt 0 ] || acc_fail "10 minutes of collect wrote no event"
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
  case $t in
    events) v=event; extra="sig" ;;
    sightings) v=sighting; extra="relay_url method access src" ;;
    relays) v=relay; extra="state alias_of_url canonical_url" ;;
    *) v=${t%s}; extra="" ;;
  esac
  ch "$a" "SELECT name, if(match(type, '^(LowCardinality\\\\()?(Nullable\\\\()?(String|Enum8|Enum16)'), 'VARCHAR', '-')
           FROM system.columns WHERE database = 'bb' AND table = '$v' FORMAT TSV" | tr '\t' , > "$a/cols-view-$t.csv" \
    || acc_fail "cannot read the columns of bb.$v on A"
  if [ ! -s "$a/cols-view-$t.csv" ]; then
    echo "$ACC_NAME: $t: $rows rows in $files files, as the manifest says; A has no view bb.$v, so its columns are not compared"
    continue
  fi
  for x in $extra; do echo "$x,VARCHAR"; done >> "$a/cols-view-$t.csv"
  want=$(cut -d, -f1 "$a/cols-view-$t.csv" | sort -u | paste -sd ' ' -)
  have=$(cut -d, -f1 "$a/cols-file-$t.csv" | sort -u | paste -sd ' ' -)
  [ "$want" = "$have" ] || acc_fail "$t: the files have the columns '$have', want those of bb.$v and data.md#export: '$want'"
  bad=$(awk -F, 'NR == FNR { if ($2 == "VARCHAR") w[$1] = 1; next } ($1 in w) && $2 != "VARCHAR" { print $1 ":" $2 }' \
          "$a/cols-view-$t.csv" "$a/cols-file-$t.csv" | paste -sd ' ' -)
  [ -z "$bad" ] || acc_fail "$t: columns that bb.$v has as text are not VARCHAR in the files: $bad"
  echo "$ACC_NAME: $t: $rows rows in $files files, as the manifest says; the columns of bb.$v and data.md#export"
done
jq -r '.files[] | "\(.path) \(.rows)"' "$e1/MANIFEST.json" | while read -r p r; do
  got=$(dq -c "SELECT count(*) FROM read_parquet('$e1/$p')")
  [ "$got" -eq "$r" ] || acc_fail "$p: DuckDB counts $got rows, the manifest says $r"
done
got=$(cd "$e1" && dq -c ".read views.sql" -c "SELECT count(*) FROM bb.event") || acc_fail "views.sql does not load in DuckDB"
[ "$got" -eq "$(jq '.tables.events.rows' "$e1/MANIFEST.json")" ] || acc_fail "bb.event in DuckDB counts $got rows, not the manifest's events"

# Two exports of the same cut.
(cd "$e1" && find . -type f | sort) > "$a/files-one.txt"; (cd "$e2" && find . -type f | sort) > "$a/files-two.txt"
diff "$a/files-one.txt" "$a/files-two.txt" > /dev/null || acc_fail "the two exports of the same cut have different file lists"
cmp -s "$e1/SHA256SUMS" "$e2/SHA256SUMS" || acc_fail "the two exports of the same cut have different SHA256SUMS"
for e in "$e1" "$e2"; do jq -c '.files | map([.path, .rows, .bytes, .blake3, .sha256]) | sort' "$e/MANIFEST.json"; done > "$a/manifests.txt"
[ "$(sort -u "$a/manifests.txt" | wc -l)" -eq 1 ] || acc_fail "the two manifests differ in their files entries"
echo "$ACC_NAME: two exports of the same cut: equal file lists and checksums"

# Import into an empty installation.
install export-b; b=$DIR
hold "$b" collect census
up "$b"
[ "$(ch "$b" "SELECT count() FROM bigbrotr.events") $(ch "$b" "SELECT count() FROM bigbrotr.sightings")" = "0 0" ] \
  || acc_fail "installation B is not empty before the import"
cp -r "$e1" "$b/export-a"
bb "$b" import export export-a > "$b/import.out" 2>&1 || { tail -n 20 "$b/import.out" >&2; acc_fail "import export failed"; }

ev="SELECT count(), sum(cityHash64(id, pubkey, created_at, kind, tags, content, sig, level)) FROM bigbrotr.events FINAL"
sg() {  # sg WHERE: count and fingerprint of the sightings, by relay address
  echo "SELECT count(), sum(cityHash64(hex(s.id), r.url, toString(s.method), s.fs)) FROM (
          SELECT id, relay, method, min(first_seen) AS fs FROM bigbrotr.sightings WHERE $1 GROUP BY created_at, id, relay, method) AS s
        INNER JOIN (SELECT id, any(url) AS url FROM bigbrotr.relays GROUP BY id) AS r ON r.id = s.relay"
}
sig="SELECT count(), sum(cityHash64(id, sig)) FROM bigbrotr.events FINAL"
[ "$(ch "$a" "$ev")" = "$(ch "$b" "$ev")" ] || acc_fail "the events of B differ from the events of A (count or fingerprint)"
[ "$(ch "$a" "$sig")" = "$(ch "$b" "$sig")" ] || acc_fail "sig differs on an event row of B"
[ "$(ch "$a" "$(sg 'src = 0')")" = "$(ch "$b" "$(sg 'src != 0')")" ] || acc_fail "the imported sightings of B differ from the sightings of A"
ch "$b" "SELECT lower(hex(id)), lower(hex(sig)) FROM bigbrotr.events FINAL" > "$b/sig-b.tsv"
nb=$(grep -c . "$b/sig-b.tsv") || true
r=$(dq -c "SELECT count(*), count(*) FILTER (WHERE lower(p.sig) != b.sig)
           FROM read_csv('$b/sig-b.tsv', delim = '\t', header = false, columns = {'id': 'VARCHAR', 'sig': 'VARCHAR'}) AS b
           JOIN read_parquet('$e1/events/**/*.parquet', hive_partitioning = true) AS p ON lower(p.id) = b.id") \
  || acc_fail "DuckDB cannot join the events of B with the Parquet files"
[ "${r%,*}" -eq "$nb" ] || acc_fail "only ${r%,*} of the $nb events of B match an id of the Parquet files (the sig check would be empty)"
[ "${r#*,}" -eq 0 ] || acc_fail "${r#*,} event rows of B have a sig other than the Parquet files"
for v in event sighting; do
  na=$(ch "$a" "SELECT count() FROM bb.$v"); nb=$(ch "$b" "SELECT count() FROM bb.$v")
  [ "$na" = "$nb" ] || acc_fail "bb.$v counts $na rows on A and $nb on B"
done
bb_counts "$a" > "$a/counts.txt"; bb_counts "$b" > "$b/counts.txt"
paste "$a/counts.txt" "$b/counts.txt" | sed "s/^/$ACC_NAME: A and B: /"
echo "$ACC_NAME: import into an empty installation: same events and sightings, sig equal on every row, same bb.event and bb.sighting counts"
