#!/bin/sh
# v1.0 exit, row 15 of docs/EXIT.md#v1.0: the audit round (docs/spec/collect.md#audit, #scheduler;
# statistics.md#relay-removal-month), over the days of the 7-day run of row 2 (v1.0-run7d.sh; RUN_LOG names its
# folder), on the staging stack (project bigbrotr-staging). The outside reference list is the v0l JSONL dumps of those
# days: V0L names a folder that holds them (one event per line; plain, .gz or .zst files), fetched by the operator.
# Independent client: jq reads the dumps; nothing is sent to any relay. Own SQL only (CH: the staging ClickHouse; PG:
# its PostgreSQL). Pass values:
# - a full audit round over all NIP-77 relays ends in less than 7 days: for every `active` relay of class nip77
#   (relay_status.class) and every created_at month of its record (its sightings with src 0), an `ok` `neg` audit
#   session (compared > 0) whose window starts in that month ended after RUN_START; the last of those first sessions
#   ended less than 604,800 s after RUN_START;
# - less than 1% of the ids of the reference list are missing from `events` (start value); events of an ephemeral kind
#   (20000-29999) are left out, since no installation stores them (collect.md#verification);
# - measured and written: the `gone` rows of `transitions` and the ids below the horizons of `retention` (sum of n)
#   written since RUN_START, each per sighting written since RUN_START;
# - reported: the size of relay_removal_month (rows, bytes on disk) and the time of its day step (the INSERT queries
#   into it since RUN_START in system.query_log).
set -eu
P=${P:-bigbrotr-staging}
CH=${CH:-docker compose -p $P exec -T clickhouse clickhouse-client --user bigbrotr --password bigbrotr}
PG=${PG:-docker compose -p $P exec -T postgres psql -U bigbrotr -d bigbrotr -At -F ' '}
RUN_LOG=${RUN_LOG:-/work/staging/run7d}
V0L=${V0L:-$RUN_LOG/v0l}
fail() { echo "v1.0-audit: $*" >&2; exit 1; }

test -s "$RUN_LOG/RUN_START" || fail "no $RUN_LOG/RUN_START: the 7-day run of row 2 (v1.0-run7d.sh) has not run"
start=$(cat "$RUN_LOG/RUN_START")
S="fromUnixTimestamp64Milli(toInt64($start))"
$CH --query "SELECT count() FROM system.tables WHERE database = 'bigbrotr' AND name = 'transitions'" < /dev/null 2> /dev/null | grep -qx 1 \
  || fail "no table bigbrotr.transitions on the staging stack: the audit (v0.5) does not run there"
ls "$V0L"/* > /dev/null 2>&1 || fail "no v0l dumps in $V0L: fetch the JSONL dumps of the days of the run there (V0L)"

# 1. The audit round.
$PG -c "SELECT s.relay FROM relay_status AS s JOIN relay AS r ON r.id = s.relay WHERE s.class = 'nip77' AND r.state = 'active'" \
  | paste -sd, - > "$RUN_LOG/audit-relays.txt"
relays=$(cat "$RUN_LOG/audit-relays.txt")
[ -n "$relays" ] || fail "no active relay of class nip77 in the registry"
$CH --query "SELECT countIf(first_end IS NULL), count(), uniqExact(relay),
    max(toUnixTimestamp64Milli(assumeNotNull(first_end))) - toInt64($start)
  FROM (SELECT m.relay AS relay, m.month AS month, a.first_end AS first_end
        FROM (SELECT DISTINCT relay, toYYYYMM(toDateTime(least(created_at, 4294967295))) AS month
              FROM bigbrotr.sightings WHERE src = 0 AND relay IN ($relays)) AS m
        LEFT JOIN (SELECT relay, toYYYYMM(toDateTime(least(t_from, 4294967295))) AS month, min(ended) AS first_end
                   FROM bigbrotr.sessions FINAL
                   WHERE method = 'neg' AND status = 'ok' AND compared > 0 AND started >= $S AND relay IN ($relays)
                   GROUP BY relay, month) AS a ON a.relay = m.relay AND a.month = m.month)
  SETTINGS join_use_nulls = 1 FORMAT TSV" < /dev/null > "$RUN_LOG/audit-round.tsv"
read -r open pairs nrelays took < "$RUN_LOG/audit-round.tsv"
echo "audit round: $nrelays nip77 relays, $pairs relay months, $open without an ok audit since RUN_START; the round took $((took / 1000)) s"
[ "$pairs" -gt 0 ] || fail "the nip77 relays have no record to audit"
[ "$open" = 0 ] || fail "$open relay months of the nip77 relays got no ok audit session in the run"
[ "$took" -lt 604800000 ] || fail "the full audit round took $((took / 1000)) s, not less than 7 days"

# 2. Completeness against the outside reference list.
for f in "$V0L"/*; do
  case "$f" in *.zst) zstd -dc "$f" ;; *.gz) gzip -dc "$f" ;; *) cat "$f" ;; esac
done | jq -r 'select(.id | type == "string") | select(.kind < 20000 or .kind > 29999) | [.id, .created_at] | @tsv' \
  | $CH --external --file - --name ref --structure 'id String, created_at UInt64' --query "
      SELECT uniqExact(id), uniqExactIf(id, toFixedString(unhex(id), 32) NOT IN (
          SELECT id FROM bigbrotr.events WHERE created_at >= (SELECT min(created_at) FROM ref) AND created_at <= (SELECT max(created_at) FROM ref)))
      FROM ref FORMAT TSV" > "$RUN_LOG/audit-v0l.tsv"
read -r ref missing < "$RUN_LOG/audit-v0l.tsv"
echo "outside reference: $ref ids of the v0l dumps, $missing missing from the record"
[ "$ref" -gt 0 ] || fail "the v0l dumps in $V0L hold no event"
[ $((missing * 100)) -lt "$ref" ] || fail "$missing of $ref ids of the v0l dumps are missing: not less than 1%"

# 3. Measured and written, 4. reported.
$CH --query "SELECT (SELECT count() FROM bigbrotr.transitions WHERE state = 'gone' AND at >= $S),
    (SELECT sum(n) FROM bigbrotr.retention WHERE at >= $S),
    (SELECT count() FROM bigbrotr.sightings WHERE src = 0 AND first_seen >= $S) FORMAT TSV" < /dev/null > "$RUN_LOG/audit-gone.tsv"
read -r gone below sightings < "$RUN_LOG/audit-gone.tsv"
awk -v g="$gone" -v r="$below" -v s="$sightings" 'BEGIN { if (s == 0) { print "no sighting since RUN_START"; exit 1 }
  printf "per sighting written since RUN_START (%d): gone rows %d (%.6f), ids below retention horizons %d (%.6f)\n", s, g, g / s, r, r / s }' \
  || fail "no sighting since RUN_START"
$CH --query "SELECT sum(rows), formatReadableSize(sum(bytes_on_disk)) FROM system.parts
  WHERE database = 'bigbrotr' AND table = 'relay_removal_month' AND active FORMAT TSV" < /dev/null \
  | awk '{ print "relay_removal_month: " $1 " rows, " $2 " " $3 " on disk" }'
$CH --query "SELECT count(), round(avg(query_duration_ms) / 1000, 1), round(max(query_duration_ms) / 1000, 1) FROM system.query_log
  WHERE type = 'QueryFinish' AND event_time >= $S AND query_kind = 'Insert' AND has(tables, 'bigbrotr.relay_removal_month') FORMAT TSV" < /dev/null \
  | awk '{ print "relay_removal_month day step: " $1 " inserts since RUN_START, mean " $2 " s, longest " $3 " s" }'
