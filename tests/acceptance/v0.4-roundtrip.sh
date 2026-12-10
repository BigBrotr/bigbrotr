#!/bin/sh
# v0.4 exit, row 3 of docs/EXIT.md#v0.4: round trip between two installations (docs/spec/data.md#import, the reference
# analyses of docs/spec/api.md#reference-analyses).
# 1. oracle/events.py makes keys and signs events with them: kind 1 notes with the string nsec1 in the content or in a
#    tag, the kind 0 profile of each such key, and kind 3 lists of other made keys that tag them (kinds that a default
#    installation keeps `full`).
# 2. A replay relay serves those events: `bigbrotr-replay serve --events <file>` (docs/spec/code.md#replay-serve), run as
#    a container on the Compose network of A, at ws://acc-replay:7777/r0. A and B install the CI artefact
#    `candidate-test-dial` of the commit under test (docs/spec/code.md#artefacts), so A may dial that address; the
#    replay image comes from the same push run (ghcr.io/bigbrotr/bigbrotr-replay:dev-<sha>).
# 3. Installation A: init --yes, the replay relay added, 10 minutes of collect; at least 3 aliases set with
#    `relay alias <url> --of <url>` (a path address of an active host made an alias of that host); then collect and
#    census stop, so the export holds every row of A; `export --out`.
# 4. Installation B: collect and census never start (a Compose profile never turned on), so B has no record rows; the
#    import runs without collect (docs/spec/flow.md#governor); its registry holds two addresses of A, one of them
#    blocked (another state, not an alias decision). Then `import export` of A's folder into B: exit 0.
# Pass:
# - A holds every made event (the script's own SQL), so the replay relay was collected;
# - each of A01 to A08 returns the same rows on A and on B (A06 in its ClickHouse form; T = cut.as_of_ms / 1000 of the
#   manifest in place of 1796813892 in A08), and S (the authors that A02 or A03 find) holds every made key with nsec1,
#   on both; the script prints the size of S;
# - every address of A's relays file is one relay of B, each with its own id (no address merged into another);
# - an address new to B takes the state and the alias decision of the folder: same state, alias_of naming the relay of
#   alias_of_url, alias_method = 'import' for an alias, discovered_source = 'import:<id>';
# - an address that B held keeps its row (id) and its state, and the import report imports/<N>.json
#   (bigbrotr.import/1, docs/spec/cli.md#import) lists it in `conflicts` with state_here blocked and state_folder the
#   state of the folder.
# Tools: docker compose, docker, gh, git, jq, duckdb, python3.
set -eu
ACC_NAME=v0.4-roundtrip
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need "docker compose" docker gh git jq duckdb python3
td=$(artefact candidate-test-dial)
candidate "$td"
s=$(sha)
rimg=""
for t in "$s" "$(git rev-parse --short=7 "$s")"; do
  docker pull -q "ghcr.io/bigbrotr/bigbrotr-replay:dev-$t" > /dev/null 2>&1 && { rimg="ghcr.io/bigbrotr/bigbrotr-replay:dev-$t"; break; }
done
test -n "$rimg" || acc_fail "no image ghcr.io/bigbrotr/bigbrotr-replay:dev-<sha> for $s (docs/spec/code.md#artefacts)"
replay="acc-replay-$$"
cleanup() { docker rm -f "$replay" > /dev/null 2>&1 || true; down_all; }
trap cleanup EXIT
held='services:\n  clickhouse:\n    ports: !reset []\n  collect:\n    profiles: [held]\n  census:\n    profiles: [held]\n'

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
sleep 600
made=$(wc -l < "$a/made/events.jsonl")
ids=$(jq -r '.id' "$a/made/events.jsonl" | sed "s/.*/unhex('&')/" | paste -sd, -)
got=$(ch "$a" "SELECT uniqExact(id) FROM bigbrotr.events WHERE id IN ($ids)")
[ "$got" -eq "$made" ] || acc_fail "A holds $got of the $made made events after 10 minutes of collect"
n=0
for u in $(pg "$a" "SELECT url FROM relay WHERE state = 'active' AND network = 'clearnet' AND url ~ '^wss://[^/]+/?$' AND url != '$url' ORDER BY id LIMIT 3"); do
  host=$(echo "$u" | sed 's|^wss://||; s|/$||')
  bb "$a" relay add "wss://$host/acceptance-alias" > /dev/null || true
  alias=$(pg "$a" "SELECT url FROM relay WHERE url LIKE 'wss://$host/acceptance-alias%' LIMIT 1")
  test -n "$alias" || continue
  bb "$a" relay alias "$alias" --of "$u" > /dev/null && n=$((n + 1))
done
[ "$n" -ge 3 ] || acc_fail "only $n aliases set with relay alias (want at least 3)"
[ "$(pg "$a" "SELECT count(*) FROM relay WHERE state = 'alias' AND alias_method = 'operator'")" -ge 3 ] || acc_fail "A holds fewer than 3 operator aliases"
(cd "$a" && docker compose stop collect census > /dev/null 2>&1)
bb "$a" export --out exports/a > "$a/export.out" || acc_fail "export exited $?"
ex="$a/exports/a"
jq -e '.format == "bigbrotr.export/1"' "$ex/MANIFEST.json" > /dev/null || acc_fail "no bigbrotr.export/1 manifest"
t=$(jq '.cut.as_of_ms / 1000 | floor' "$ex/MANIFEST.json")

# 4. Installation B, the same test-dial build.
install roundtrip-b; b=$DIR
printf '%b' "$held" > "$b/compose.override.yaml"
up "$b"
# shellcheck disable=SC2046 # two URLs, one word each
set -- $(pg "$a" "SELECT url FROM relay WHERE state = 'active' AND network = 'clearnet' AND url != '$url' ORDER BY id DESC LIMIT 2")
[ $# -eq 2 ] || acc_fail "A has fewer than 2 other active relays to put in B's registry"
bb "$b" relay add "$1" "$2" > /dev/null || acc_fail "relay add on B failed"
bb "$b" relay block "$2" > /dev/null || acc_fail "relay block on B failed"
conflict=$2
[ "$(ch "$b" "SELECT count() FROM bigbrotr.events") $(ch "$b" "SELECT count() FROM bigbrotr.sightings")" = "0 0" ] || acc_fail "B has record rows before the import"
pg "$b" "SELECT url, id, state FROM relay ORDER BY url" > "$b/registry-before.txt"
cp -r "$ex" "$b/export-a"
rc=0; bb "$b" import export export-a > "$b/import.out" 2>&1 || rc=$?
[ "$rc" -eq 0 ] || { tail -n 20 "$b/import.out" >&2; acc_fail "import export exited $rc (want 0)"; }
rep=""
for f in "$b"/imports/*.json; do [ -f "$f" ] && rep=$f; done
test -n "$rep" || acc_fail "the import wrote no report imports/<N>.json in $b"
jq -e '.format == "bigbrotr.import/1"' "$rep" > /dev/null || acc_fail "$rep is not bigbrotr.import/1"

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
for d in "$a" "$b"; do
  ch "$d" "$S SELECT pubkey FROM s ORDER BY pubkey" > "$d/S.txt"
  awk '$1 != "follower" { print $2 }' "$a/made/keys.tsv" | sort > "$d/made-nsec1.txt"
  missing=$(sort "$d/S.txt" | comm -23 "$d/made-nsec1.txt" - | wc -l)
  [ "$missing" -eq 0 ] || acc_fail "S on $(basename "$d") lacks $missing of the made keys with nsec1"
done
echo "$ACC_NAME: S holds $(wc -l < "$b/S.txt") keys on B, every made key with nsec1 among them"

# The registry of B against the relays file of A.
duckdb -noheader -csv :memory: -c "COPY (SELECT url, state, coalesce(alias_of_url, '') FROM read_parquet('$ex/relays/*.parquet') ORDER BY url) TO '$b/folder-relays.csv' (HEADER false)" \
  || acc_fail "DuckDB cannot read url, state and alias_of_url of the relays file"
pg "$b" "SELECT r.url, r.id, r.state, coalesce(a.url, ''), coalesce(r.alias_method, ''), r.discovered_source FROM relay AS r LEFT JOIN relay AS a ON a.id = r.alias_of ORDER BY r.url" \
  > "$b/registry-after.txt"
python3 - "$b/folder-relays.csv" "$b/registry-before.txt" "$b/registry-after.txt" "$rep" "$conflict" <<'EOF' || acc_fail "the registry of B does not follow the import rules"
import csv, json, sys
folder = {r[0]: (r[1], r[2]) for r in csv.reader(open(sys.argv[1]))}
before = {l.split()[0]: l.split()[1:3] for l in open(sys.argv[2]) if l.strip()}
after = {}
for l in open(sys.argv[3]):
    f = l.rstrip("\n").split(" ")
    if len(f) >= 6:
        after[f[0]] = (f[1], f[2], f[3], f[4], f[5])
report, conflict, bad = json.load(open(sys.argv[4])), sys.argv[5], []
ids = [after[u][0] for u in folder if u in after]
if len(ids) != len(folder):
    bad.append("%d addresses of the folder are not relays of B" % (len(folder) - len(ids)))
if len(set(ids)) != len(ids):
    bad.append("two addresses of the folder share one relay id in B")
for u, (state, alias_url) in folder.items():
    if u not in after:
        continue
    rid, st, alias_of, method, source = after[u]
    if u in before:
        if before[u] != [rid, st]:
            bad.append("%s: B held it as %s, now %s" % (u, before[u], [rid, st]))
    else:
        if st != state:
            bad.append("%s: state %s in B, %s in the folder" % (u, st, state))
        if alias_of != alias_url or (alias_url and method != "import"):
            bad.append("%s: alias of %r (%s) in B, of %r in the folder" % (u, alias_of, method, alias_url))
        if not source.startswith("import:"):
            bad.append("%s: discovered_source %s" % (u, source))
if conflict not in folder or folder[conflict][0] == before.get(conflict, ["", ""])[1]:
    bad.append("the blocked address %s is not a conflict with the folder" % conflict)
listed = [c for c in report.get("conflicts", []) if c.get("url") == conflict]
if len(listed) != 1 or listed[0].get("state_here") != "blocked" or conflict not in folder \
        or listed[0].get("state_folder") != folder[conflict][0]:
    bad.append("the conflicts of the import report do not list %s as blocked here, %s in the folder: %s" % (
        conflict, folder.get(conflict, ("?",))[0], listed))
new = sum(u not in before for u in folder)
print("registry: %d addresses in the folder, %d new to B, %d held by B, %d aliases in the folder" % (
    len(folder), new, len(folder) - new, sum(1 for s, a in folder.values() if a)))
for b in bad[:20]:
    print("registry: " + b, file=sys.stderr)
sys.exit(1 if bad else 0)
EOF
