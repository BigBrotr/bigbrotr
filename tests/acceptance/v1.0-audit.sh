#!/bin/sh
# v1.0 exit, row 15 of docs/EXIT.md#v1.0: the audit round (docs/spec/collect.md#audit, #scheduler;
# statistics.md#relay-removal-month), over the days of the 7-day run of row 2 (v1.0-run7d.sh, run folder
# /data/staging/run7d), on the staging stack (project bigbrotr-staging). The outside reference list is the v0l JSONL
# dumps of those days, placed in /data/staging/v0l/ (one event per line; plain, .gz or .zst files). Independent
# client: jq reads the dumps; nothing is sent to any relay. Own SQL only (the staging ClickHouse and PostgreSQL).
# Pass values:
# - a full audit round over all NIP-77 relays ends in less than 7 days: the round starts at RUN_START; each relay
#   active with NIP-77 at that start (nip77-start.txt, written by the start mode of v1.0-run7d.sh: state `active` and
#   history class `nip77` of relay_status) has an `ok` `neg` audit session (`compared` > 0, docs/spec/collect.md#audit)
#   that started at or after RUN_START and ended within 604,800 s of it; an audit session is a `neg` session with
#   `compared` > 0, as docs/spec/statistics.md#relay-removal-month counts it; collect.md#audit does not say that a
#   session with an empty local set (`compared` = 0) is a finished audit, so such a relay is not counted as audited;
# - less than 1% of the ids of the reference list are missing from the record (start value): an id is there when this
#   installation saw it in the run, a sighting with src 0 (an imported row is not a fetch) first seen before
#   RUN_START + 604,800 s (the soak after the run does not count). The list is cut to the window of the
#   row, the 7 days of the run: ids whose created_at is in [RUN_START, RUN_START + 604,800 s); the same bound reads
#   `sightings`; the script prints how many ids of the dumps the cut leaves out (a monthly dump holds other
#   days). Events that no installation stores are left out, as oracle.py check-live does
#   (docs/spec/collect.md#verification): an ephemeral kind (20000-29999) and an id that is not 64 lower-case hex digits
#   (by jq); and, among the missing ids, a wrong id or signature or an event over max_event_size on its canonical
#   serialization (oracle.py valid and canonical_size, docs/spec/config.md#event-size). The signature check runs only
#   when the missing ids are 1% or more, since leaving events out can only lower the share; the dumps cover the days
#   of the run: each whole UTC day inside the 7 days from RUN_START holds events of the dumps (by created_at);
# - measured and written: the `gone` rows of `transitions` and the ids below the horizons of `retention` (sum of n)
#   written since RUN_START, each per sighting written since RUN_START;
# - reported: the size of relay_removal_month (rows, bytes on disk) and the time of its day step (the INSERT queries
#   into it since RUN_START in system.query_log).
# Tools: docker compose, jq, zstd, gzip, python3.
set -eu
ACC_NAME=v1.0-audit
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need "docker compose" jq zstd gzip python3
P=bigbrotr-staging
# sch ARGS: clickhouse-client as admin of the staging ClickHouse (secrets/ch_admin of the install folder of $P, the label
# com.docker.compose.project.working_dir of its collect container).
sdir() { docker inspect -f '{{index .Config.Labels "com.docker.compose.project.working_dir"}}' "$(docker compose -p "$P" ps -q collect | head -n 1)"; }
sch() { CLICKHOUSE_PASSWORD=$(cat "$(sdir)/secrets/ch_admin") docker compose -p "$P" exec -T -e CLICKHOUSE_PASSWORD clickhouse clickhouse-client --user admin "$@"; }
RUN_LOG=/data/staging/run7d
V0L=/data/staging/v0l
fail() { acc_fail "$@"; }

test -s "$RUN_LOG/RUN_START" || fail "no $RUN_LOG/RUN_START: the 7-day run of row 2 (v1.0-run7d.sh) has not run"
start=$(cat "$RUN_LOG/RUN_START")
run_commit "$RUN_LOG"   # the 7-day run counts for the commit under test (docs/EXIT.md#runs)
S="fromUnixTimestamp64Milli(toInt64($start))"
sch --query "SELECT count() FROM system.tables WHERE database = 'bigbrotr' AND name = 'transitions'" < /dev/null 2> /dev/null | grep -qx 1 \
  || fail "no table bigbrotr.transitions on the staging stack: the audit (v0.5) does not run there"
ls "$V0L"/* > /dev/null 2>&1 || fail "no v0l dumps in $V0L: place the JSONL dumps of the days of the run there"
test -s "$RUN_LOG/nip77-start.txt" || fail "no $RUN_LOG/nip77-start.txt: the start mode of v1.0-run7d.sh did not record the nip77 relays"

# 1. The audit round.
relays=$(paste -sd, "$RUN_LOG/nip77-start.txt")
echo "$relays" | grep -qxE '[0-9]+(,[0-9]+)*' || fail "$RUN_LOG/nip77-start.txt holds no relay id"
sch --query "SELECT count(), countIf(e IS NULL), max(toUnixTimestamp64Milli(assumeNotNull(e))) - toInt64($start)
  FROM (SELECT r.relay AS relay, a.first_end AS e
        FROM (SELECT arrayJoin([$relays]) AS relay) AS r
        LEFT JOIN (SELECT relay, min(ended) AS first_end FROM bigbrotr.sessions FINAL
                   WHERE method = 'neg' AND status = 'ok' AND compared > 0 AND relay IN ($relays)
                     AND started >= $S AND ended < $S + INTERVAL 604800 SECOND
                   GROUP BY relay) AS a ON a.relay = r.relay)
  SETTINGS join_use_nulls = 1 FORMAT TSV" < /dev/null > "$RUN_LOG/audit-round.tsv"
read -r nrelays open took < "$RUN_LOG/audit-round.tsv"
echo "audit round: $nrelays relays active with NIP-77 at the start, $open without an ok audit session within 604,800 s; the last first session ended $((took / 1000)) s after the start"
[ "$nrelays" -gt 0 ] || fail "no relay active with NIP-77 at the start of the round"
[ "$open" = 0 ] || fail "$open of $nrelays relays active with NIP-77 at the start got no ok neg audit session within 604,800 s: the round did not end in less than 7 days"

# 2. Completeness against the outside reference list.
d0=$((start / 86400000 + 1)); d1=$(((start + 7 * 86400000) / 86400000))  # the whole UTC days of the run: d0 <= day < d1
w0=$(((start + 999) / 1000)); w1=$((w0 + 604800))                          # the window: w0 <= created_at < w1
dumps() {  # every event line of the dumps
  for f in "$V0L"/*; do
    case "$f" in *.zst) zstd -dc "$f" ;; *.gz) gzip -dc "$f" ;; *) cat "$f" ;; esac
  done
}
IN_W="created_at >= $w0 AND created_at < $w1"
# Missing: no sighting of this installation (src 0), so an imported row does not count as fetched.
NOT_STORED="(created_at, toFixedString(unhex(id), 32)) NOT IN (SELECT created_at, id FROM bigbrotr.sightings WHERE src = 0 AND $IN_W
              AND first_seen < fromUnixTimestamp64Milli(toInt64($start + 604800000)))"
# One row "agg <ids in the window> <ids outside> <whole days covered> <missing>", then one row "miss <id>" per missing id.
dumps | jq -r 'select(.id | type == "string" and test("^[0-9a-f]{64}$")) | select(.kind < 20000 or .kind > 29999)
               | [.id, .created_at] | @tsv' \
  | sch --external --file - --name ref --structure 'id String, created_at UInt64' --query "
      SELECT 'agg', toString(uniqExactIf(id, $IN_W)), toString(uniqExactIf(id, NOT ($IN_W))),
             toString(uniqExactIf(intDiv(created_at, 86400), created_at >= $d0 * 86400 AND created_at < $d1 * 86400)),
             toString(uniqExactIf(id, $IN_W AND $NOT_STORED))
      FROM ref
      UNION ALL
      SELECT DISTINCT 'miss', id, '', '', '' FROM ref WHERE $IN_W AND $NOT_STORED
      FORMAT TSV" > "$RUN_LOG/audit-v0l.tsv" || fail "the v0l dumps cannot be compared with events"
agg=$(grep '^agg' "$RUN_LOG/audit-v0l.tsv") || fail "the comparison with the v0l dumps returned no counts"
ref=$(printf '%s\n' "$agg" | cut -f 2); outside=$(printf '%s\n' "$agg" | cut -f 3)
days=$(printf '%s\n' "$agg" | cut -f 4); missing=$(printf '%s\n' "$agg" | cut -f 5)
awk -F '\t' '$1 == "miss" { print $2 }' "$RUN_LOG/audit-v0l.tsv" > "$RUN_LOG/audit-v0l-missing.txt"
echo "outside reference: $ref ids of the v0l dumps inside the window [$w0, $w1); $outside ids outside it left out; $missing missing from the record; $days of the $((d1 - d0)) whole UTC days of the run covered"
[ "$ref" -gt 0 ] || fail "the v0l dumps in $V0L hold no event inside the 7 days of the run"
check "$days" == $((d1 - d0)) "whole UTC days of the run with events in the v0l dumps"
left=0
if [ $((missing * 100)) -ge "$ref" ]; then   # leave out the missing events that no installation stores
  left=$(dumps | python3 -I -c '
import json, sys
sys.path.insert(0, sys.argv[2])
import oracle
want = {l.strip() for l in open(sys.argv[1]) if l.strip()}
seen, out = set(), 0
for line in sys.stdin:
    try:
        e = json.loads(line)
    except ValueError:
        continue
    i = e.get("id") if isinstance(e, dict) else None
    if i not in want or i in seen:
        continue
    seen.add(i)
    if (oracle.canonical_size(e) or 0) > oracle.MAX_EVENT or not oracle.valid(e):
        out += 1
print(out)' "$RUN_LOG/audit-v0l-missing.txt" "$(pwd)/tests/acceptance/oracle") || fail "the missing ids cannot be checked with oracle.py"
fi
echo "of the $missing missing ids, $left are events that no installation stores (wrong id or signature, over max_event_size): left out"
[ $(((missing - left) * 100)) -lt $((ref - left)) ] \
  || fail "$((missing - left)) of $((ref - left)) ids of the v0l dumps in the 7 days of the run are missing: not less than 1%"

# 3. Measured and written, 4. reported.
sch --query "SELECT (SELECT count() FROM bigbrotr.transitions FINAL WHERE state = 'gone' AND at >= $S),
    (SELECT sum(n) FROM bigbrotr.retention WHERE at >= $S),
    (SELECT count() FROM bigbrotr.sightings WHERE src = 0 AND first_seen >= $S) FORMAT TSV" < /dev/null > "$RUN_LOG/audit-gone.tsv"
read -r gone below sightings < "$RUN_LOG/audit-gone.tsv"
awk -v g="$gone" -v r="$below" -v s="$sightings" 'BEGIN { if (s == 0) { print "no sighting since RUN_START"; exit 1 }
  printf "per sighting written since RUN_START (%d): gone rows %d (%.6f), ids below retention horizons %d (%.6f)\n", s, g, g / s, r, r / s }' \
  || fail "no sighting since RUN_START"
sch --query "SELECT sum(rows), formatReadableSize(sum(bytes_on_disk)) FROM system.parts
  WHERE database = 'bigbrotr' AND table = 'relay_removal_month' AND active FORMAT TSV" < /dev/null \
  | awk '{ print "relay_removal_month: " $1 " rows, " $2 " " $3 " on disk" }'
sch --query "SELECT count(), round(avg(query_duration_ms) / 1000, 1), round(max(query_duration_ms) / 1000, 1) FROM system.query_log
  WHERE type = 'QueryFinish' AND event_time >= $S AND query_kind = 'Insert' AND has(tables, 'bigbrotr.relay_removal_month') FORMAT TSV" < /dev/null \
  | awk '{ print "relay_removal_month day step: " $1 " inserts since RUN_START, mean " $2 " s, longest " $3 " s" }'
