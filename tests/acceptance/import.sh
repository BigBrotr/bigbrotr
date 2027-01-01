#!/bin/sh
# Does an export hold the record, and does an import bring it back? DuckDB is the outside reader.
#   sh tests/acceptance/import.sh          between two installations of this script, about 20 min. A collects for 10
#                                          minutes from the seeds. DuckDB reads in the folder of its export the rows that
#                                          A has in each table. B, which never collects, imports the lines of A: the same
#                                          events, and the same copies with the times when A found them.
#   sh tests/acceptance/import.sh LINES [EVENTS]   LINES, a folder of `export --jsonl` with at least EVENTS events (default
#                                          1,000,000,000: the size data set, docs/spec/flow.md#size-data-set), into an
#                                          empty installation, in tmux. Reported: the time and the peak disk.
# Tools: docker, docker compose, gh, git, jq, duckdb, sha256sum.
set -eu
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need docker "docker compose" gh git jq duckdb sha256sum
dq() { duckdb -noheader -csv :memory: "$@"; }

# import_all DIR FOLDER LINES: FOLDER, a copy or a mount of the folder LINES, into DIR: each of its events is new.
import_all() {
  (cd "$3" && sha256sum -c --quiet checksums.txt) || acc_fail "checksums.txt of $3 does not hold"
  bb "$1" import "$2" --name from-a --json > "$1/import.json" || { cat "$1/import.json" >&2; acc_fail "the import did not end well"; }
  check "$(jq .new "$1/import.json")" == "$(dq -c "SELECT count(*) FROM '$3/events/*.jsonl.zst'")" "events that the import calls new, and lines of the folder"
  check "$(ch "$1" "SELECT count() FROM bb.events WHERE content IS NOT NULL")" == "$(jq .new "$1/import.json")" "events in the record"
}

# shellcheck disable=SC2119 # no argument: the artefact of the commit under test
candidate
trap down_all EXIT

if [ -n "${1:-}" ]; then
  lines=$(cd "$1" && pwd -P) || acc_fail "no folder $1"
  check "$(dq -c "SELECT count(*) FROM '$lines/events/*.jsonl.zst'")" ">=" "${2:-1000000000}" "events of the folder"
  install import-size; b=$DIR
  hold "$b" collect census
  sed -i "/^services:\$/a\\  cli: {volumes: [\"$lines:/run/bigbrotr/lines:ro\"]}" "$b/compose.override.yaml"
  up "$b"
  data=$(cd "$b" && cd "$(setting "$b" machine.data)" && pwd)
  ( while :; do du -sb "$data" 2> /dev/null | cut -f1; sleep 60; done > "$b/disk.txt" ) & du=$!
  trap 'kill "$du" 2> /dev/null; down_all' EXIT
  t0=$(date +%s)
  import_all "$b" lines "$lines"
  echo "$ACC_NAME: reported: $(($(date +%s) - t0)) s, $(awk 'NR == 1 { b = $1 } $1 > m { m = $1 } END { printf "%.1f GB of disk at the peak, over %.1f GB before", (m - b) / 1e9, b / 1e9 }' "$b/disk.txt")"
  exit 0
fi

install import-a; a=$DIR
up "$a"
sleep 600
(cd "$a" && docker compose stop collect census maintain > /dev/null 2>&1) || acc_fail "the roles of A do not stop"
bb "$a" export --to exports/tables > "$a/tables.out" || acc_fail "the export of the tables exited $?"
bb "$a" export --to exports/lines --jsonl --with-relays > "$a/lines.out" || acc_fail "the export of the lines exited $?"
tables=$a/exports/tables
(cd "$tables" && sha256sum -c --quiet checksums.txt) || acc_fail "checksums.txt of the tables does not hold"
sed -n 's/^CREATE VIEW bb\.\([a-z_]*\) AS .*/\1/p' "$tables/views.sql" > "$a/tables.txt"
while read -r t; do
  from=bb.$t; [ "$t" != relay_health_day ] || from="bb.$t(relay = '')"
  check "$(cd "$tables" && dq -c ".read views.sql" -c "SELECT count(*) FROM bb.$t")" == "$(ch "$a" "SELECT count() FROM $from")" "rows of $t in DuckDB, and on A"
done < "$a/tables.txt"
check "$(cd "$tables" && dq -c ".read views.sql" -c "SELECT count(*) FROM bb.events")" ">" 0 "events of the export"
# The same command writes no month again.
again=$(bb "$a" export --to exports/tables --json) || acc_fail "the second export exited $?"
check "$(echo "$again" | jq .files_written)" == "$(find "$tables" -maxdepth 1 -name '*.parquet' | wc -l)" "files of the second export, and tables that are not by month"

install import-b; b=$DIR
hold "$b" collect census
up "$b"
cp -r "$a/exports/lines" "$b/lines"
import_all "$b" lines "$b/lines"
events="SELECT count(), sum(cityHash64(id, pubkey, created_at, kind, tags, content, sig)) FROM bigbrotr.events FINAL WHERE (content != '' OR content_len = 0)"
[ "$(ch "$a" "$events")" = "$(ch "$b" "$events")" ] || acc_fail "the events of B are not those of A"
# What A found itself is the word of the import on B. The secret path of a relay does not leave A.
copies="SELECT count(), sum(cityHash64(c.id, r.url, c.first, c.last)) FROM (
  SELECT id, relay_url_id, min(noticed_at) AS first, max(noticed_at) AS last FROM bigbrotr.copy_changes
  WHERE change_number % 2 = 0 AND (import_id = 0) = {OWN} AND (created_at, id) IN (SELECT created_at, id FROM bigbrotr.events FINAL WHERE (content != '' OR content_len = 0))
  GROUP BY id, relay_url_id) AS c
  JOIN (SELECT DISTINCT id, url FROM bigbrotr.relay_urls WHERE secret_path = 0 AND url NOT LIKE 'import:%') AS r ON r.id = c.relay_url_id"
on_a=$(ch "$a" "$(echo "$copies" | sed 's/{OWN}/1/')"); on_b=$(ch "$b" "$(echo "$copies" | sed 's/{OWN}/0/')")
[ "$on_a" = "$on_b" ] || acc_fail "the copies of B are not those of A: $on_a on A, $on_b on B"
echo "$ACC_NAME: the folder holds the record of A, and the import brings back $(echo "$on_a" | cut -f1) copies of $(jq .new "$b/import.json") events"
