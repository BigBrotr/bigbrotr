#!/bin/sh
# v0.2 exit, row 4 of docs/EXIT.md#v0.2: 65 minutes of `collect` (one hour of span plus the start-up) on 200 relays of
# at least 5 software families, 5 of them NIP-77 relays (strfry and one other), on the staging stack (/work/staging,
# project bigbrotr-staging; the run replaces the soak for its time). Rows 5 and 6 (v0.2-history-oracle.sh,
# v0.2-nip77.sh) judge sessions of this run. STAGING is its install folder (default /work/staging/current when it
# holds a compose.yaml, else /work/staging). Two modes:
#   sh tests/acceptance/v0.2-run.sh start   when collect starts, under tmux or systemd-run: writes RUN_START (Unix ms)
#                                           and the container Id and raw StartedAt of collect and clickhouse (lib.sh
#                                           run_marks) into $RUN_LOG, starts the live oracle for 3,600 s, and for 65 minutes
#                                           copies every minute the sum of the cold bytes of the relay_status rows,
#                                           with its Unix time, to cold.tsv, and every 10 minutes the relay_status
#                                           day counters to relay_status.tsv and, when the history credit is 0,
#                                           the `status --why credit` text to credit.txt
#   sh tests/acceptance/v0.2-run.sh         the check, after the run
# The check counts only what was written since RUN_START, with its own SQL (CH: the staging ClickHouse; PG: its
# PostgreSQL). Pass values (start values unless the spec fixes them):
# - span >= 3600 s and relays with sightings >= 180 of 200, since RUN_START; every invariant of doctor/1 is 0;
# - copies resolved in RAM >= 99% and repeated bodies <= 1% (status/1 `ingest`);
# - oom_kill 0 for collect and clickhouse (lib.sh no_oom, docs/EXIT.md#runs: the cgroup counter 0, then the same
#   container Id and raw StartedAt as at RUN_START and running; a kill of the main process that a restart follows
#   leaves a new cgroup that reads 0, so the cgroup alone does not see it);
# - the live oracle of the hour as v0.1 row 2: 0 missing, 0 found only by another method, covered >= 90%;
# - no InsertRejected (lib.sh no_insert_rejected, docs/EXIT.md#runs): no INSERT with an exception in system.query_log
#   since RUN_START, and no alert_state row of InsertRejected that fires or changed since RUN_START. The `alerts` of
#   status/1 are no source here: no rule fills them before v0.3;
# - cold bytes above 0 in at least one reading of the relay_status rows (one a minute, since RUN_START): the run had
#   cold months;
# - each HistoryCreditZero: no alert rule runs before v0.3, so each 10-minute sample with history credit 0 (status/1
#   `roles.collect.governor.credit_ratio`) is printed with the `status --why credit` text taken with it. The alert
#   needs credit 0 for 30 minutes (docs/spec/flow.md#alerts), so at least two samples see each one;
# - reported, no pass value: refusals per software family (oracle.py refusal), the relays with refused and
#   inconsistent sessions and the broad-filter flags per family. The refusal pass value is a row of the v1.0 runs.
set -eu
ACC_NAME=v0.2-run
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
if [ -z "${STAGING:-}" ]; then
  STAGING=/work/staging; [ -e /work/staging/current/compose.yaml ] && STAGING=/work/staging/current
fi
BB=${BB:-docker compose -p bigbrotr-staging exec -T collect bigbrotr}
CH=${CH:-docker compose -p bigbrotr-staging exec -T clickhouse clickhouse-client --user bigbrotr --password bigbrotr}
PG=${PG:-docker compose -p bigbrotr-staging exec -T postgres psql -U bigbrotr -d bigbrotr -At -F ' '}
RUN_LOG=${RUN_LOG:-/work/staging/run-v0.2}
export RUN_LOG
ORACLE=tests/acceptance/oracle/oracle.py
fail() { echo "v0.2-run: $*" >&2; exit 1; }

if [ "${1:-}" = start ]; then
  mkdir -p "$RUN_LOG"
  python3 -c 'import time; print(int(time.time() * 1000))' > "$RUN_LOG/RUN_START"
  run_marks "$RUN_LOG" "$STAGING" collect clickhouse
  nohup python3 "$ORACLE" listen --count 4 --seconds 3600 --out "$RUN_LOG/oracle" > "$RUN_LOG/oracle.out" 2>&1 &
  end=$(($(date +%s) + 65 * 60))
  n=0
  while [ "$(date +%s)" -lt "$end" ]; do
    t=$(date +%s)
    c=$($PG -c "SELECT coalesce(sum(cold_bytes), 0) FROM relay_status" < /dev/null) && echo "$t $c" >> "$RUN_LOG/cold.tsv"
    if [ $((n % 10)) = 0 ]; then
      $PG -c "SELECT $t, r.url, s.day, s.conns_day, COALESCE((SELECT sum(v::bigint) FROM jsonb_each_text(s.refusals_day) AS j(k, v)), 0)
        FROM relay_status AS s JOIN relay AS r ON r.id = s.relay WHERE s.day IS NOT NULL" >> "$RUN_LOG/relay_status.tsv" || true
      if $BB status --json | jq -e '.roles.collect.governor.credit_ratio == 0' > /dev/null 2>&1; then
        { echo "--- $t"; $BB status --why credit || true; } >> "$RUN_LOG/credit.txt"
      fi
    fi
    n=$((n + 1))
    sleep 60
  done
  exit 0
fi

test -s "$RUN_LOG/RUN_START" || fail "no $RUN_LOG/RUN_START: run the start mode when collect starts"
start=$(cat "$RUN_LOG/RUN_START")
$BB --version > /dev/null 2>&1 || fail "no collect service on the staging stack: the run did not happen"

counts=$($CH --query "SELECT uniqExact(relay), toInt64(toUnixTimestamp64Milli(max(fs)) - toUnixTimestamp64Milli(min(fs)))
  FROM (SELECT relay, min(first_seen) AS fs FROM bigbrotr.sightings WHERE src = 0
        GROUP BY created_at, id, relay, method HAVING fs >= fromUnixTimestamp64Milli(toInt64($start)))" < /dev/null)
read -r relays span <<EOF
$counts
EOF
echo "since RUN_START: relays with sightings $relays, span $((span / 1000)) s"
{ [ "$relays" -ge 180 ] && [ "$span" -ge 3600000 ]; } || fail "under 180 relays with sightings or a span under 3,600 s"
$BB doctor --json | jq -e '.format == "bigbrotr.doctor/1" and ([.invariants[]] | add) == 0' > /dev/null || fail "doctor: an invariant above 0"

st=$($BB status --json)
echo "$st" | jq -e '.roles.collect.ingest | has("dedupe_hit_ratio")' > /dev/null \
  || fail "status/1 has no roles.collect.ingest.dedupe_hit_ratio yet: the copies resolved in RAM cannot be judged"
echo "$st" | jq -e '.roles.collect.ingest | .dedupe_hit_ratio >= 0.99 and .repeated_bodies_ratio <= 0.01' > /dev/null \
  || fail "copies resolved in RAM under 99% or repeated bodies over 1%"

no_oom "$RUN_LOG" "$STAGING"

python3 "$ORACLE" check-live --log "$RUN_LOG/oracle" --min-covered 0.9 --min-seconds 3540 || fail "the live oracle of the hour"

no_insert_rejected "$RUN_LOG" "$STAGING"

test -s "$RUN_LOG/cold.tsv" || fail "no $RUN_LOG/cold.tsv: the start mode took no reading of the cold bytes"
cold=$(awk -v s="$((start / 1000))" '$1 + 0 >= s { n++; if ($2 + 0 > m + 0) m = $2 } END { printf "%d %.0f\n", n, m }' "$RUN_LOG/cold.tsv")
echo "cold bytes of the relay_status rows: ${cold% *} readings since RUN_START, the largest ${cold#* }"
[ "${cold#* }" -gt 0 ] || fail "no reading of relay_status since RUN_START held cold bytes: the run did not test the cold months"

if [ -s "$RUN_LOG/credit.txt" ]; then
  echo "history credit 0 in a sample; name the cause of each in the Close comment:"; cat "$RUN_LOG/credit.txt"
fi

if [ -s "$RUN_LOG/relay_status.tsv" ]; then
  echo "refusals per family (reported; the pass value is a v1.0 row):"
  python3 "$ORACLE" refusal --samples "$RUN_LOG/relay_status.tsv" --share 0.10 --relays 0.05 || true
fi
$CH --query "SELECT r.url, toString(s.status) FROM bigbrotr.sessions AS s FINAL INNER JOIN (SELECT id, any(url) AS url FROM bigbrotr.relays GROUP BY id) AS r
  ON r.id = s.relay WHERE s.started >= fromUnixTimestamp64Milli(toInt64($start)) AND toString(s.status) IN ('refused', 'inconsistent')
  GROUP BY r.url, s.status" < /dev/null > "$RUN_LOG/sessions-refused.txt"
echo "relays with refused or inconsistent sessions, per family:"
cut -f1 "$RUN_LOG/sessions-refused.txt" | sort -u | python3 "$ORACLE" software | awk '{ print $2 }' | sort | uniq -c
$PG -c "SELECT r.url FROM relay_status AS s JOIN relay AS r ON r.id = s.relay WHERE s.broad_filters_refused" \
  | python3 "$ORACLE" software | awk '{ print $2 }' | sort | uniq -c | sed 's/^/broad filters refused: /'
