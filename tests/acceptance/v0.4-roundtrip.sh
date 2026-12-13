#!/bin/sh
# v0.4 exit, row 3 of docs/EXIT.md#v0.4: round trip between two installations (docs/spec/data.md#import, the reference
# analyses of docs/spec/api.md#reference-analyses).
# 1. oracle/events.py makes keys and signs events with them: kind 1 notes with the string nsec1 in the content or in a
#    tag, the kind 0 profile of each such key, and kind 3 lists of other made keys that tag them (kinds that a default
#    installation keeps `full`).
# 2. A replay relay serves those events: `bigbrotr-replay serve --events <file>` (docs/spec/code.md#replay-serve), run as
#    a container on the Compose network of A, at ws://acc-replay:7777/r0. A and B install the CI artefact
#    `candidate-test-dial` of the commit under test (docs/spec/code.md#artefacts), so A may dial that address; the
#    replay image comes from the same push run (ghcr.io/bigbrotr/bigbrotr-replay:dev-<full sha>).
# 3. Installation A: init --yes, the replay relay added, and before the collect a path address wss://<host>/acceptance-alias
#    added for active root relays of A, so these addresses collect sightings; 10 minutes of collect; then each path
#    address with sightings is made an alias of its root with `relay alias <url> --of <url> --confirm=<url>` (at least
#    3); then collect and census stop, so the export holds every row of A; `export --out`.
# 4. Installation B: collect and census never start (a Compose profile never turned on), so B has no record rows; the
#    import runs without collect (docs/spec/flow.md#governor); its registry holds two active addresses of A, one of
#    them blocked with `relay block <url> --confirm=<host>` (another state, not an alias decision); both must be
#    relays of B before the import. Then `import export` of A's folder into B: exit 0.
# 5. The relay map: after the alias decisions on A, and after the import on B, `maintain rebuild relay_day` on each
#    (exit 0). A rebuild of a relay table first reloads the relay map when changes wait, and the reload rebuilds every
#    relay table (docs/spec/cli.md#rebuild, trigger 3 of docs/spec/data.md#canonical). So the map never waits for the
#    hour of heavy jobs. A rebuild ends at step 7 of docs/spec/statistics.md#rebuild: its `derived` row has
#    state ok and canon = the loaded map version. The script waits, at most 60 min after B's rebuild, until on A and
#    on B the map has a version (max(version) of relay_canon, above 0: both hold aliases) and every `derived` row of a
#    relay table (the list of statistics.md#rebuild) has state ok and canon equal to it, relay_day among them.
# 6. `current` is computed per closed insert day (docs/spec/statistics.md#current, #day-job): the script waits until the
#    UTC day D of the end of the import has ended and maintain has run its job for D on A and on B: A and B have the
#    same set of `derived` rows, and every one has state ok and `done_ins` at least D (own SQL), less the locators,
#    whose row holds only a state, and relay_health_day, which follows the UTC days of census checks (B runs no
#    census); and A and B map every address of the folder to the same canonical URL through the loaded relay map
#    (dictGetOrDefault('bigbrotr.canon', ...)), with each alias address of A mapped to its root.
#    maintain checks the closed days at 00:15 UTC and then every 5 minutes (statistics.md#day-job), so the wait is
#    at most until 03:00 UTC of D + 1. A's collect and B's import end on or before D, so every insert day of both is
#    closed then. So the wall time is up to about 24 h: started between 22:00 and 23:15 UTC, the script ends in
#    about 2 h.
# Pass:
# - A holds every made event at level full (the script's own SQL), so the replay relay was collected; at least 3
#   alias addresses have sightings on A before their alias decision;
# - each of A01 to A08 returns the same rows on A and on B (A06 in its ClickHouse form; T = cut.as_of_ms / 1000 of the
#   manifest in place of 1796813892 in A08); A06 returns, on both, every made key with nsec1 with `followers` equal to
#   the number of made follower keys; A07 returns, on both, every made key with nsec1 with the id of its made kind 0;
#   S (the authors that A02 or A03 find) holds every made key with nsec1, on both; the script prints the size of S;
# - every address of A's relays file is one relay of B, each with its own id (no address merged into another);
# - an address new to B (docs/spec/data.md#import), with discovered_source = 'import:<N>' (N the `import` of the
#   report): an alias in the folder (state alias) is an alias in B, alias_of naming the relay of its alias_of_url and
#   alias_method = 'import'; any other address is `active` when the folder's checks hold an `open` with status ok for
#   it, else `dormant` (A was installed by this script, so every check of the folder is in the last 30 days of the cut);
# - each address that the script made an alias on A is an alias of its root in the folder, is new to B, and is an
#   alias of that root in B with alias_method = 'import'; every address of the folder has the same canonical URL in
#   the registry of A and of B (alias_of followed, at most 8 steps, docs/spec/data.md#canonical);
# - an address that B held keeps its row (id) and its state; the import report imports/<N>.json (bigbrotr.import/1,
#   docs/spec/cli.md#import) lists in `conflicts` every such address whose state in B differs from its state in the
#   folder, with state_here the state in B and state_folder the state in the folder (the blocked address among them),
#   and every item of `conflicts` is such an address with those two states.
# Tools: docker compose, docker, gh, git, jq, duckdb, python3.
set -eu
ACC_NAME=v0.4-roundtrip
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need "docker compose" docker gh git jq duckdb python3
td=$(artefact candidate-test-dial)
candidate "$td"
s=$(sha)
rimg="ghcr.io/bigbrotr/bigbrotr-replay:dev-$s"
docker pull -q "$rimg" > /dev/null 2>&1 || acc_fail "no image $rimg (docs/spec/code.md#artefacts)"
replay="acc-replay-$$"
cleanup() { docker rm -f "$replay" > /dev/null 2>&1 || true; down_all; }
trap cleanup EXIT

# 1 and 2. The made events and the replay relay.
install roundtrip-a; a=$DIR
python3 tests/acceptance/oracle/events.py make --out "$a/made" || acc_fail "events.py make failed"

# 3. Installation A, with the replay relay on its Compose network.
up "$a"
docker run -d --name "$replay" --network "acc-$(basename "$a")_default" --network-alias acc-replay \
  -v "$a/made:/events:ro" "$rimg" serve --events /events/events.jsonl --listen 0.0.0.0:7777 > /dev/null \
  || acc_fail "bigbrotr-replay serve --events did not start"
url=ws://acc-replay:7777/r0
sleep 5
bb "$a" relay add "$url" > /dev/null || acc_fail "relay add of the replay relay failed"
roots="SELECT url FROM relay WHERE state = 'active' AND network = 'clearnet' AND url ~ '^wss://[^/]+/?\$' ORDER BY id LIMIT 10"
i=0
while :; do
  c=$(pg "$a" "SELECT count(*) FROM ($roots) AS r") || acc_fail "cannot read the relays of A"
  [ "$c" -lt 3 ] || break
  i=$((i + 1)); [ $i -le 60 ] || acc_fail "A has fewer than 3 active root relays 10 min after its start"
  sleep 10
done
: > "$a/aliases.txt"
for u in $(pg "$a" "$roots"); do
  host=$(echo "$u" | sed 's|^wss://||; s|/$||')
  bb "$a" relay add "wss://$host/acceptance-alias" > /dev/null 2>&1 || true
  pg "$a" "SELECT id, url FROM relay WHERE url LIKE 'wss://$host/acceptance-alias%' AND state = 'active' LIMIT 1" | while read -r id au; do
    echo "$id $au $u" >> "$a/aliases.txt"
  done
done
[ "$(grep -c . "$a/aliases.txt")" -ge 3 ] || acc_fail "only $(grep -c . "$a/aliases.txt") path addresses entered A as active (want at least 3)"
sleep 600
made=$(wc -l < "$a/made/events.jsonl")
ids=$(jq -r '.id' "$a/made/events.jsonl" | sed "s/.*/unhex('&')/" | paste -sd, -)
got=$(ch "$a" "SELECT uniqExact(id) FROM bigbrotr.events WHERE id IN ($ids)") || acc_fail "cannot count the made events on A"
[ "$got" -eq "$made" ] || acc_fail "A holds $got of the $made made events after 10 minutes of collect"
got=$(ch "$a" "SELECT countIf(level = 'full') FROM bigbrotr.events FINAL WHERE id IN ($ids)") || acc_fail "cannot read the levels of the made events on A"
[ "$got" -eq "$made" ] || acc_fail "A holds $got of the $made made events at level full (their kinds are full by default)"
: > "$a/aliased.txt"
while read -r id au u; do
  c=$(ch "$a" "SELECT count() FROM bigbrotr.sightings WHERE relay = $id") || acc_fail "cannot count the sightings of relay $id on A"
  [ "$c" -gt 0 ] || continue
  bb "$a" relay alias "$au" --of "$u" --confirm="$au" < /dev/null > /dev/null || acc_fail "relay alias $au --of $u failed"
  echo "$au $u" >> "$a/aliased.txt"
done < "$a/aliases.txt"
n=$(grep -c . "$a/aliased.txt") || true
[ "$n" -ge 3 ] || acc_fail "only $n path addresses have sightings on A to make an alias of (want at least 3)"
[ "$(pg "$a" "SELECT count(*) FROM relay WHERE state = 'alias' AND alias_method = 'operator'")" -ge 3 ] || acc_fail "A holds fewer than 3 operator aliases"
bb "$a" maintain rebuild relay_day < /dev/null > "$a/rebuild.out" 2>&1 \
  || { tail -n 20 "$a/rebuild.out" >&2; acc_fail "maintain rebuild relay_day on A after the alias decisions exited non-zero"; }
(cd "$a" && docker compose stop collect census > /dev/null 2>&1) || acc_fail "docker compose stop collect census failed on A"
bb "$a" export --out exports/a > "$a/export.out" || acc_fail "export exited $?"
ex="$a/exports/a"
jq -e '.format == "bigbrotr.export/1"' "$ex/MANIFEST.json" > /dev/null || acc_fail "no bigbrotr.export/1 manifest"
t=$(jq '.cut.as_of_ms / 1000 | floor' "$ex/MANIFEST.json")
dq() { duckdb -noheader -csv :memory: "$@"; }
dq -c "COPY (SELECT url, state, coalesce(alias_of_url, '') FROM read_parquet('$ex/relays/*.parquet') ORDER BY url) TO '$a/folder-relays.csv' (HEADER false)" \
  || acc_fail "DuckDB cannot read url, state and alias_of_url of the relays file"
python3 -c 'import csv, sys; [print(r[0]) for r in csv.reader(open(sys.argv[1]))]' "$a/folder-relays.csv" > "$a/folder-urls.txt"
# The addresses with a successful open in the folder's checks (type open, status ok; text or enum number).
nck=$(jq '.tables.checks.files // -1' "$ex/MANIFEST.json")
[ "$nck" -ge 0 ] || acc_fail "the manifest of A's export has no table checks (docs/spec/data.md#export): the start state of a new address cannot be judged"
if [ "$nck" -eq 0 ]; then
  : > "$a/folder-open.txt"
else
  ck="read_parquet('$ex/checks/**/*.parquet', hive_partitioning = true)"
  cols=$(dq -c "SELECT column_name FROM (DESCRIBE SELECT * FROM $ck)") || acc_fail "DuckDB cannot read the checks of the folder"
  if echo "$cols" | grep -qx relay_url; then rel="c.relay_url"; join=""
  elif echo "$cols" | grep -qx relay; then rel="r.url"; join="JOIN read_parquet('$ex/relays/*.parquet') AS r ON r.relay_id = c.relay"
  else acc_fail "the checks of the folder have no column relay_url or relay"
  fi
  dq -c "COPY (SELECT DISTINCT $rel FROM $ck AS c $join WHERE CAST(c.type AS VARCHAR) IN ('open', '1')
                AND CAST(c.status AS VARCHAR) IN ('ok', '1') ORDER BY 1) TO '$a/folder-open.txt' (HEADER false)" \
    || acc_fail "DuckDB cannot read the open checks of the folder"
fi
pg "$a" "SELECT r.url, coalesce(t.url, '') FROM relay AS r LEFT JOIN relay AS t ON t.id = r.alias_of ORDER BY r.url" > "$a/registry.txt"

# 4. Installation B, the same test-dial build.
install roundtrip-b; b=$DIR
hold "$b" collect census
up "$b"
# shellcheck disable=SC2046 # two URLs, one word each
set -- $(pg "$a" "SELECT url FROM relay WHERE state = 'active' AND network = 'clearnet' AND url != '$url'
                  AND url ~ '^wss?://[a-z0-9.-]+(:[0-9]+)?(/|\$)' ORDER BY id DESC LIMIT 2")
[ $# -eq 2 ] || acc_fail "A has fewer than 2 other active relays to put in B's registry"
bb "$b" relay add "$1" "$2" < /dev/null > /dev/null || acc_fail "relay add on B failed"
host=$(echo "$2" | sed 's|^[a-z]*://||; s|[/:?#].*||')
bb "$b" relay block "$2" --confirm="$host" < /dev/null > /dev/null || acc_fail "relay block $2 --confirm=$host on B failed"
conflict=$2
[ "$(ch "$b" "SELECT count() FROM bigbrotr.events") $(ch "$b" "SELECT count() FROM bigbrotr.sightings")" = "0 0" ] || acc_fail "B has record rows before the import"
pg "$b" "SELECT url, id, state FROM relay ORDER BY url" > "$b/registry-before.txt"
for u in "$1" "$2"; do
  awk -v u="$u" '$1 == u { f = 1 } END { exit !f }' "$b/registry-before.txt" || acc_fail "$u is not a relay of B before the import (relay add left it a candidate?): the held case is not tested"
done
cp -r "$ex" "$b/export-a"
rc=0; bb "$b" import export export-a > "$b/import.out" 2>&1 || rc=$?
[ "$rc" -eq 0 ] || { tail -n 20 "$b/import.out" >&2; acc_fail "import export exited $rc (want 0)"; }
rep=""
for f in "$b"/imports/*.json; do [ -f "$f" ] && rep=$f; done
test -n "$rep" || acc_fail "the import wrote no report imports/<N>.json in $b"
jq -e '.format == "bigbrotr.import/1"' "$rep" > /dev/null || acc_fail "$rep is not bigbrotr.import/1"
bb "$b" maintain rebuild relay_day < /dev/null > "$b/rebuild.out" 2>&1 \
  || { tail -n 20 "$b/rebuild.out" >&2; acc_fail "maintain rebuild relay_day on B after the import exited non-zero"; }

# 5. Wait until the map reloads have ended on A and B: every relay table rebuilt with the loaded map version.
relay_tables="'relay_day', 'relay_kind_month', 'relay_span', 'replication', 'seen_only_here', 'replication_month',
  'author_relay', 'relay_declared', 'relay_lag', 'overlap', 'coverage_span', 'coverage_month', 'relay_removal_month',
  'arrival_spread', 'id_checks', 'deletion_compliance', 'no_holder_left', 'selective_absence', 'selective_absence_author'"
rebuilt() {  # rebuilt DIR: the map has a version V > 0; every derived row of a relay table is ok with canon = V
  v=$(ch "$1" "SELECT max(version) FROM bigbrotr.relay_canon") || return 1
  [ "$v" -gt 0 ] || return 1
  [ "$(pg "$1" "SELECT count(*) FILTER (WHERE state != 'ok' OR canon != $v), count(*) FILTER (WHERE tbl = 'relay_day')
                FROM derived WHERE tbl IN ($relay_tables)")" = "0 1" ]
}
end=$(( $(date -u +%s) + 3600 ))
for x in "$a" "$b"; do
  until rebuilt "$x"; do
    [ "$(date -u +%s)" -lt "$end" ] || acc_fail "60 min after the rebuild on B, $(basename "$x") has no relay map version above 0, or a relay table is not ok at that version (derived.canon)"
    sleep 30
  done
done
echo "$ACC_NAME: the relay map reloaded on A and B; every relay table rebuilt with it"

# 6. Wait until maintain has closed the insert day of the import, and so every insert day of A's collect, on A and B.
d=$(( $(date -u +%s) / 86400 ))
for x in "$a" "$b"; do
  m=$(ch "$x" "SELECT max(ins) FROM bigbrotr.events") || acc_fail "cannot read max(ins) on $(basename "$x")"
  [ "$m" -le "$d" ] || acc_fail "$(basename "$x") has events with insert day $m after the day $d of the end of the import"
done
deadline=$(( (d + 1) * 86400 + 3 * 3600 ))
echo "$ACC_NAME: import ended on insert day $d; waiting until maintain has run day $d on A and B and both load the same relay map (at most until $(date -u -d "@$deadline" '+%F %R') UTC)"
day_done() {  # day_done DIR: every derived row ok, at insert day d or later but the locators and relay_health_day; current among them
  [ "$(pg "$1" "SELECT count(*) FILTER (WHERE state != 'ok' OR (done_ins < $d AND tbl NOT IN
                  ('id_index', 'tags', 'by_time', 'by_author', 'by_arrival', 'relay_health_day'))) FROM derived")" = 0 ] \
    && [ "$(pg "$1" "SELECT count(*) FROM derived WHERE tbl = 'current'")" = 1 ]
}
canon_q="SELECT r.url, c.url FROM (SELECT id, argMax(url, discovered_at) AS url,
                                          dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(id), id) AS cid
                                   FROM bigbrotr.relays GROUP BY id) AS r
         LEFT JOIN (SELECT id, argMax(url, discovered_at) AS url FROM bigbrotr.relays GROUP BY id) AS c ON c.id = r.cid
         ORDER BY r.url FORMAT TSV"
same_map() {  # same_map: A and B map each folder address to the same canonical URL; A maps its aliases to their roots
  for x in "$a" "$b"; do
    ch "$x" "$canon_q" | awk -F '\t' 'NR == FNR { w[$1] = 1; next } $1 in w' "$a/folder-urls.txt" - > "$x/canon.tsv" || return 1
  done
  [ "$(grep -c . "$a/canon.tsv")" -eq "$(grep -c . "$a/folder-urls.txt")" ] || return 1
  cmp -s "$a/canon.tsv" "$b/canon.tsv" || return 1
  while read -r au u; do grep -qxF "$(printf '%s\t%s' "$au" "$u")" "$a/canon.tsv" || return 1; done < "$a/aliased.txt"
}
while :; do
  why=""
  day_done "$a" || why="maintain has not closed insert day $d on A (a derived row not ok or behind)"
  [ -n "$why" ] || day_done "$b" || why="maintain has not closed insert day $d on B (a derived row not ok or behind)"
  [ -n "$why" ] || [ "$(pg "$a" "SELECT string_agg(tbl, ' ' ORDER BY tbl) FROM derived")" = "$(pg "$b" "SELECT string_agg(tbl, ' ' ORDER BY tbl) FROM derived")" ] \
    || why="A and B have other sets of derived tables"
  [ -n "$why" ] || same_map || why="the relay maps of A and B differ on the folder addresses, or A does not map its aliases to their roots"
  [ -n "$why" ] || break
  [ "$(date -u +%s)" -lt "$deadline" ] || acc_fail "$why at $(date -u '+%F %R') UTC"
  sleep 60
done

# The reference analyses A01 to A08 (docs/spec/api.md#reference-analyses), A06 in its ClickHouse form.
S="WITH s AS (SELECT DISTINCT pubkey FROM bb.event WHERE content ILIKE '%nsec1%' OR CAST(tags AS VARCHAR) ILIKE '%nsec1%')"
analyses() {
  cat <<EOF
SELECT (SELECT count(*) FROM bb.event) AS events, (SELECT count(DISTINCT relay_url) FROM bb.sighting) AS relays_with_events, (SELECT count(*) FROM (SELECT DISTINCT id, relay_url FROM bb.sighting)) AS event_relay_pairs
SELECT kind, count(*) AS events, count(DISTINCT pubkey) AS authors FROM bb.event WHERE content ILIKE '%nsec1%' GROUP BY kind ORDER BY kind
SELECT kind, count(*) AS events, count(DISTINCT pubkey) AS authors FROM bb.event WHERE CAST(tags AS VARCHAR) ILIKE '%nsec1%' GROUP BY kind ORDER BY kind
WITH hits AS (SELECT id FROM bb.event WHERE content ILIKE '%nsec1%' OR CAST(tags AS VARCHAR) ILIKE '%nsec1%') SELECT relays, count(*) AS events FROM (SELECT id, count(DISTINCT relay_url) AS relays FROM bb.sighting WHERE id IN (SELECT id FROM hits) GROUP BY id) GROUP BY relays ORDER BY relays
$S SELECT pubkey, count(*) AS events, min(created_at) AS first, max(created_at) AS last FROM bb.event WHERE pubkey IN (SELECT pubkey FROM s) GROUP BY pubkey ORDER BY pubkey
$S SELECT t[2] AS pubkey, count(DISTINCT f.pubkey) AS followers FROM bb.current_follows AS f ARRAY JOIN f.tags AS t WHERE t[1] = 'p' AND t[2] IN (SELECT pubkey FROM s) GROUP BY pubkey ORDER BY pubkey
$S SELECT pubkey, created_at, id, CAST(deleted AS INTEGER) AS deleted FROM bb.current_profile WHERE pubkey IN (SELECT pubkey FROM s) ORDER BY pubkey
$S SELECT pubkey, count(*) AS events FROM bb.event WHERE pubkey IN (SELECT pubkey FROM s) AND created_at >= $t - 7776000 AND created_at < $t GROUP BY pubkey ORDER BY pubkey
EOF
}
i=0
analyses > "$a/analyses.sql"
while IFS= read -r q; do
  i=$((i + 1))
  ch "$a" "$q" > "$a/A0$i.tsv" || acc_fail "A0$i fails on A"
  ch "$b" "$q" > "$b/A0$i.tsv" || acc_fail "A0$i fails on B"
  cmp -s "$a/A0$i.tsv" "$b/A0$i.tsv" || { diff "$a/A0$i.tsv" "$b/A0$i.tsv" | head -n 10 >&2; acc_fail "A0$i returns other rows on B than on A"; }
  echo "$ACC_NAME: A0$i equal on A and B ($(wc -l < "$a/A0$i.tsv") rows)"
done < "$a/analyses.sql"
# The made keys with nsec1, their kind 0 ids and the number of made followers, from the made files.
awk '$1 != "follower" { print $2 }' "$a/made/keys.tsv" | sort > "$a/made-nsec1.txt"
followers=$(awk '$1 == "follower"' "$a/made/keys.tsv" | wc -l)
jq -r 'select(.kind == 0) | "\(.pubkey) \(.id)"' "$a/made/events.jsonl" | sort > "$a/made-kind0.txt"
for x in "$a" "$b"; do
  side=$(basename "$x")
  ch "$x" "$S SELECT pubkey FROM s ORDER BY pubkey" | sort > "$x/S.txt"
  missing=$(comm -23 "$a/made-nsec1.txt" "$x/S.txt" | wc -l)
  [ "$missing" -eq 0 ] || acc_fail "S on $side lacks $missing of the made keys with nsec1"
  missing=$(awk -F '\t' -v n="$followers" 'NR == FNR { w[$1] = 1; next } $2 == n { delete w[tolower($1)] } END { for (k in w) print k }' \
              "$a/made-nsec1.txt" "$x/A06.tsv" | wc -l)
  [ "$missing" -eq 0 ] || acc_fail "A06 on $side lacks $missing made keys with nsec1, or gives them other than $followers followers"
  missing=$(awk -F '\t' 'NR == FNR { split($0, f, " "); w[f[1] " " f[2]] = 1; next } { delete w[tolower($1) " " tolower($3)] } END { for (k in w) print k }' \
              "$a/made-kind0.txt" "$x/A07.tsv" | wc -l)
  [ "$missing" -eq 0 ] || acc_fail "A07 on $side lacks $missing made keys with nsec1 with the id of their made kind 0"
done
echo "$ACC_NAME: A06 and A07 return every made key with nsec1 ($followers followers each, the made kind 0) on A and B; S holds $(wc -l < "$b/S.txt") keys on B"

# The registry of B against the relays file of A.
pg "$b" "SELECT r.url, r.id, r.state, coalesce(a.url, ''), coalesce(r.alias_method, ''), r.discovered_source FROM relay AS r LEFT JOIN relay AS a ON a.id = r.alias_of ORDER BY r.url" \
  > "$b/registry-after.txt"
python3 - "$a/folder-relays.csv" "$b/registry-before.txt" "$b/registry-after.txt" "$rep" "$conflict" \
  "$a/folder-open.txt" "$a/aliased.txt" "$a/registry.txt" <<'EOF' || acc_fail "the registry of B does not follow the import rules"
import csv, json, sys
folder = {r[0]: (r[1], r[2]) for r in csv.reader(open(sys.argv[1]))}
before = {l.split()[0]: l.split()[1:3] for l in open(sys.argv[2]) if l.strip()}
after = {}
for l in open(sys.argv[3]):
    f = l.rstrip("\n").split(" ")
    if len(f) >= 6:
        after[f[0]] = (f[1], f[2], f[3], f[4], f[5])
report, conflict, bad = json.load(open(sys.argv[4])), sys.argv[5], []
opened = {l.strip() for l in open(sys.argv[6]) if l.strip()}
aliased = [l.split() for l in open(sys.argv[7]) if l.strip()]
reg_a = {}
for l in open(sys.argv[8]):
    f = l.rstrip("\n").split(" ")
    if f[0]:
        reg_a[f[0]] = f[1] if len(f) > 1 else ""
reg_b = {u: v[2] for u, v in after.items()}
def canon(reg, u):  # alias_of followed, at most 8 steps; a longer chain maps the address to itself
    c = u
    for _ in range(8):
        if not reg.get(c):
            return c
        c = reg[c]
    return c if not reg.get(c) else u
source = "import:%s" % report.get("import")
ids = [after[u][0] for u in folder if u in after]
if len(ids) != len(folder):
    bad.append("%d addresses of the folder are not relays of B" % (len(folder) - len(ids)))
if len(set(ids)) != len(ids):
    bad.append("two addresses of the folder share one relay id in B")
for u, (state, alias_url) in folder.items():
    if u not in after:
        continue
    rid, st, alias_of, method, src = after[u]
    if u in before:
        if before[u] != [rid, st]:
            bad.append("%s: B held it as %s, now %s" % (u, before[u], [rid, st]))
    else:
        if state == "alias":
            if not alias_url:
                bad.append("%s: state alias in the folder without alias_of_url" % u)
            if st != "alias" or alias_of != alias_url or method != "import":
                bad.append("%s: %s, alias of %r (%s) in B; the folder: alias of %r" % (u, st, alias_of, method, alias_url))
        else:
            want = "active" if u in opened else "dormant"
            if st != want or alias_of:
                bad.append("%s: state %s (alias of %r) in B, want %s (a successful open in the folder's checks: %s)" % (
                    u, st, alias_of, want, u in opened))
        if src != source:
            bad.append("%s: discovered_source %s, want %s" % (u, src, source))
    if canon(reg_a, u) != canon(reg_b, u):
        bad.append("%s: canonical %s in the registry of A, %s in B" % (u, canon(reg_a, u), canon(reg_b, u)))
# The alias decisions that the script made on A travel with the folder and become import aliases in B.
for au, root in aliased:
    if folder.get(au) != ("alias", root):
        bad.append("%s: the folder has it as %s, want an alias of %s (A's decision)" % (au, folder.get(au), root))
    if au in before:
        bad.append("%s: B held it before the import, so A's alias decision is not tested" % au)
    elif au in after and (after[au][1], after[au][2], after[au][3]) != ("alias", root, "import"):
        bad.append("%s: %s in B, want alias of %s with alias_method import" % (au, after[au][1:4], root))
# The conflicts: every address of the folder that B held in another state, with both states; nothing else.
want = {u: (before[u][1], folder[u][0]) for u in folder if u in before and before[u][1] != folder[u][0]}
items = report.get("conflicts")
if not isinstance(items, list):
    bad.append("the import report has no list `conflicts`")
    items = []
listed = {}
for c in items:
    u = c.get("url")
    if u in listed:
        bad.append("conflicts lists %s twice" % u)
    listed[u] = (c.get("state_here"), c.get("state_folder"))
for u, st in want.items():
    if listed.get(u) != st:
        bad.append("conflicts lists %s as %s, want state_here %s, state_folder %s" % (u, listed.get(u), st[0], st[1]))
for u, st in listed.items():
    if u not in want and not (u in folder and u in before and st == (before[u][1], folder[u][0])):
        bad.append("conflicts lists %s as %s: not an address of the folder that B held with these states" % (u, st))
if conflict not in want or want[conflict][0] != "blocked":
    bad.append("the blocked address %s is not a conflict with the folder (B: %s, folder: %s)" % (
        conflict, before.get(conflict, ["", "none"])[1], folder.get(conflict, ("none",))[0]))
new = sum(u not in before for u in folder)
print("registry: %d addresses in the folder, %d new to B, %d held by B, %d conflicts, %d aliases in the folder, %d of them A's own" % (
    len(folder), new, len(folder) - new, len(want), sum(1 for s, a in folder.values() if s == "alias"), len(aliased)))
for b in bad[:20]:
    print("registry: " + b, file=sys.stderr)
sys.exit(1 if bad else 0)
EOF
echo "$ACC_NAME: the registry of B follows the import rules"
