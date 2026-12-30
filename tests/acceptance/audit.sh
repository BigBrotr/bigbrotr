#!/bin/sh
# Does the audit reach every relay with NIP-77 in a week, and what does the record miss of a list made by others?
#   sh tests/acceptance/audit.sh [DUMPS] [FOLDER]   after run.sh start 7d; DUMPS (default: v0l beside the stack) holds
#                                                    the v0l dumps of its days: one event a line, plain, .gz or .zst
# - Each relay that had NIP-77 at the start has an `ok` audit session that compared something and ended within 7 days
#   (docs/spec/collect.md#audit).
# - Under 1% of the ids of the dumps created in those 7 days are missing: not seen by this installation (src 0) before
#   the end of the run. An id that no installation stores is no loss: an ephemeral kind, a wrong id or signature, an
#   event over max_event_size (docs/spec/config.md#event-size). The dumps hold events of each whole UTC day of the run.
# - Reported: what relays removed, and the size and the time of its table (docs/spec/statistics.md#relay-removal-month).
# Tools: docker compose, jq, zstd, gzip, python3.
set -eu
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need "docker compose" jq zstd gzip python3
staging "${2:-}"; ran 7d
dumps=${1:-$RUNS/v0l}
[ -n "$(ls "$dumps" 2> /dev/null)" ] || acc_fail "no dumps in $dumps: put the v0l dumps of the days of the run there"
S="fromUnixTimestamp64Milli(toInt64($START))"; E="fromUnixTimestamp64Milli(toInt64($((START + 604800000))))"

relays=$(paste -sd, "$RUN/nip77-start.txt")
echo "$relays" | grep -qxE '[0-9]+(,[0-9]+)*' || acc_fail "$RUN/nip77-start.txt names no relay"
open=$(ch "$DIR" "SELECT groupArray(relay) FROM (SELECT arrayJoin([$relays]) AS relay) WHERE relay NOT IN (SELECT relay FROM bigbrotr.sessions FINAL
  WHERE method = 'neg' AND status = 'ok' AND compared > 0 AND started >= $S AND ended < $E)")
[ "$open" = "[]" ] || acc_fail "relays with NIP-77 at the start and no ok audit session in 7 days: $open"
echo "$ACC_NAME: $(grep -c . "$RUN/nip77-start.txt") relays with NIP-77, each audited within 7 days"

lines() { for f in "$dumps"/*; do case $f in *.zst) zstd -dc "$f" ;; *.gz) gzip -dc "$f" ;; *) cat "$f" ;; esac; done; }
from=$(((START + 999) / 1000)); to=$((from + 604800)); d0=$((START / 86400000 + 1)); d1=$(((START + 604800000) / 86400000))
in="created_at >= $from AND created_at < $to"
stored="(created_at, toFixedString(unhex(id), 32)) IN (SELECT created_at, id FROM bigbrotr.sightings WHERE src = 0 AND $in AND first_seen < $E)"
# "ids <in the 7 days> <missing> <whole days with an event>", then "miss <id>" for each missing id.
lines | jq -r 'select(.id | type == "string" and test("^[0-9a-f]{64}$")) | select(.kind < 20000 or .kind > 29999) | [.id, .created_at] | @tsv' \
  | (cd "$DIR" && CLICKHOUSE_PASSWORD=$(cat secrets/ch_admin) docker compose exec -T -e CLICKHOUSE_PASSWORD clickhouse clickhouse-client --user admin \
      --external --file - --name ref --structure 'id String, created_at UInt64' --query "
      SELECT 'ids', toString(uniqExact(id)), toString(uniqExactIf(id, NOT ($stored))),
             toString(uniqExactIf(intDiv(created_at, 86400), created_at >= $d0 * 86400 AND created_at < $d1 * 86400)) FROM ref WHERE $in
      UNION ALL SELECT DISTINCT 'miss', id, '', '' FROM ref WHERE $in AND NOT ($stored) FORMAT TSV") > "$RUN/v0l.tsv" \
  || acc_fail "the dumps cannot be compared with the record"
read -r _ ids missing days <<EOF
$(grep '^ids' "$RUN/v0l.tsv")
EOF
check "$ids" ">" 0 "ids of the dumps in the 7 days"
check "$days" == $((d1 - d0)) "whole UTC days of the run with an event in the dumps"
awk '$1 == "miss" { print $2 }' "$RUN/v0l.tsv" > "$RUN/v0l-missing.txt"
none=0
if [ $((missing * 100)) -ge "$ids" ]; then   # to leave some out can only lower the share
  none=$(lines | python3 -I -c '
import json, sys
sys.path.insert(0, sys.argv[1])
import oracle
want = set(open(sys.argv[2]).read().split())
out = 0
for line in sys.stdin:
    try:
        e = json.loads(line)
    except ValueError:
        continue
    if isinstance(e, dict) and e.get("id") in want:
        want.discard(e["id"])
        out += (oracle.canonical_size(e) or 0) > oracle.MAX_EVENT or not oracle.valid(e)
print(out)' "$ORACLE" "$RUN/v0l-missing.txt") || acc_fail "the missing ids cannot be checked"
fi
echo "$ACC_NAME: $ids ids of the dumps in the 7 days, $missing missing, $none of them events that no installation stores"
[ $(((missing - none) * 100)) -lt $((ids - none)) ] || acc_fail "1% or more of the ids of the dumps are missing ($RUN/v0l-missing.txt)"

echo "$ACC_NAME: reported, since the start of the run:"
ch "$DIR" "SELECT (SELECT count() FROM bigbrotr.transitions FINAL WHERE state = 'gone' AND at >= $S), (SELECT sum(n) FROM bigbrotr.retention WHERE at >= $S),
    (SELECT count() FROM bigbrotr.sightings WHERE src = 0 AND first_seen >= $S) FORMAT TSV" \
  | awk '{ if ($3 == 0) exit 1; printf "  %d sightings; %d events gone from a relay (%.6f each), %d under its horizon (%.6f each)\n", $3, $1, $1 / $3, $2, $2 / $3 }' \
  || acc_fail "no sighting since the start of the run"
ch "$DIR" "SELECT '  relay_removal_month: ' || toString(sum(rows)) || ' rows, ' || formatReadableSize(sum(bytes_on_disk)) FROM system.parts
  WHERE database = 'bigbrotr' AND table = 'relay_removal_month' AND active"
ch "$DIR" "SELECT '  its day step: ' || toString(count()) || ' inserts, mean ' || toString(round(avg(query_duration_ms) / 1000, 1)) || ' s, longest '
    || toString(round(max(query_duration_ms) / 1000, 1)) || ' s' FROM system.query_log
  WHERE type = 'QueryFinish' AND event_time >= $S AND query_kind = 'Insert' AND has(tables, 'bigbrotr.relay_removal_month_part')"
