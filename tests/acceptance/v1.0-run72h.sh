#!/bin/sh
# v1.0 exit, row 1 of docs/EXIT.md#v1.0: 72 h of `collect` on 200 relays on the staging stack (/work/staging, project
# bigbrotr-staging; the run replaces the soak for its time). Two modes:
#   sh tests/acceptance/v1.0-run72h.sh start   when collect starts, under tmux or systemd-run; for 72 h it writes
#                                              RUN_START (Unix ms) into $RUN_LOG, then every 60 s "<unix s> <bytes>" of
#                                              the collect cgroup memory to memory.tsv; every 10 minutes the open alerts
#                                              to alerts.tsv; and in one random hour between hour 12 and hour 70 it runs
#                                              the live oracle
#   sh tests/acceptance/v1.0-run72h.sh         the check, after the run
# The start mode also writes RUN_COMMIT: the label org.opencontainers.image.revision of the image that collect runs
# (docs/spec/code.md#acceptance); the check prints it, and v1.0-freeze.sh reads it (docs/EXIT.md#early-proofs).
# The check counts only what was written since RUN_START, with its own SQL (CH: the staging ClickHouse; PG: its
# PostgreSQL). Pass values (start values unless the spec fixes them):
# - span >= 259200 s (72 h) and relays with sightings >= 180 of 200, since RUN_START; every invariant of doctor/1 is 0;
# - copies resolved in RAM >= 99% and repeated bodies <= 1% (status/1 `ingest`);
# - oom_kill 0 in the cgroups of collect and clickhouse;
# - collector memory: mean of the last hour <= 1.1 x mean of hour 3 (hours 1 and 2 are the warm-up);
# - the live oracle of the sampled hour as v0.1 row 2: 0 missing, 0 found only by another method, covered >= 90%;
# - no InsertRejected; each HistoryCreditZero is printed with the `status --why credit` text taken with it;
# - refusal: relays with refusals in more than 10% of their connection attempts on any day are at most 5% of the relays
#   of the run, per software family of tests/acceptance/data/families.tsv (oracle.py refusal), from the `checks` rows since
#   RUN_START (collect-v1 and census): attempts = `open` rows; refusals = the refused class of census.md#refused;
# - reported: the shares of refused and inconsistent sessions and the broad-filter flags per family, and the
#   `sessions` bytes per day (the study "Sessions bytes per day"). The shares are per family: sessions with status
#   `refused`, and with status `inconsistent`, over all sessions started since RUN_START.
# Tools: docker compose, jq, python3, curl.
set -eu
ACC_NAME=v1.0-run72h
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need "docker compose" jq python3 curl
P=bigbrotr-staging
sbb() { docker compose -p "$P" exec -T collect bigbrotr "$@"; }
sch() { docker compose -p "$P" exec -T clickhouse clickhouse-client --user bigbrotr --password bigbrotr "$@"; }
spg() { docker compose -p "$P" exec -T postgres psql -U bigbrotr -d bigbrotr -At -F ' ' "$@"; }
RUN_LOG=/work/staging/run72h
export RUN_LOG
ORACLE=tests/acceptance/oracle/oracle.py
cgroup() { echo "/sys/fs/cgroup/system.slice/docker-$(docker compose -p bigbrotr-staging ps -q "$1").scope"; }
revision() { docker inspect --format '{{index .Config.Labels "org.opencontainers.image.revision"}}' "$(docker compose -p bigbrotr-staging ps -q collect)"; }
fail() { acc_fail "$@"; }

if [ "${1:-}" = start ]; then
  mkdir -p "$RUN_LOG"
  c=$(revision || true); [ -n "$c" ] || fail "the image of collect on bigbrotr-staging has no label org.opencontainers.image.revision"
  echo "$c" > "$RUN_LOG/RUN_COMMIT"
  python3 -c 'import time; print(int(time.time() * 1000))' > "$RUN_LOG/RUN_START"
  now=$(date +%s); end=$((now + 72 * 3600)); listen=$((now + (12 + $(od -An -N1 -tu1 /dev/urandom) % 58) * 3600)); n=0
  while [ "$(date +%s)" -lt "$end" ]; do
    t=$(date +%s)
    echo "$t $(cat "$(cgroup collect)/memory.current")" >> "$RUN_LOG/memory.tsv"
    if [ $((n % 10)) -eq 0 ]; then
      sbb status --json | jq -r --arg t "$t" '.alerts[]? | "\($t) \(.name)"' >> "$RUN_LOG/alerts.tsv" || true
      if sbb status --json | jq -e '.alerts[]? | select(.name == "HistoryCreditZero")' > /dev/null 2>&1; then
        { echo "--- $t"; sbb status --why credit || true; } >> "$RUN_LOG/credit.txt"
      fi
    fi
    if [ "$t" -ge "$listen" ] && [ ! -e "$RUN_LOG/oracle.out" ]; then
      nohup python3 "$ORACLE" listen --count 4 --seconds 3600 --out "$RUN_LOG/oracle" > "$RUN_LOG/oracle.out" 2>&1 &
    fi
    n=$((n + 1))
    sleep 60
  done
  exit 0
fi

test -s "$RUN_LOG/RUN_START" || fail "no $RUN_LOG/RUN_START: run the start mode when collect starts"
start=$(cat "$RUN_LOG/RUN_START")
sbb --version > /dev/null 2>&1 || fail "no collect service on the staging stack: the run did not happen"
test -s "$RUN_LOG/memory.tsv" || fail "no memory samples in $RUN_LOG/memory.tsv: the start mode did not run"
test -s "$RUN_LOG/RUN_COMMIT" || fail "no $RUN_LOG/RUN_COMMIT: the start mode did not record the commit of the run"
echo "commit of the run: $(cat "$RUN_LOG/RUN_COMMIT")"
[ "$(revision)" = "$(cat "$RUN_LOG/RUN_COMMIT")" ] || echo "the collect service now runs commit $(revision), not the commit of the run"

counts=$(sch --query "SELECT uniqExact(relay), toInt64(toUnixTimestamp64Milli(max(fs)) - toUnixTimestamp64Milli(min(fs)))
  FROM (SELECT relay, min(first_seen) AS fs FROM bigbrotr.sightings WHERE src = 0
        GROUP BY created_at, id, relay, method HAVING fs >= fromUnixTimestamp64Milli(toInt64($start)))" < /dev/null)
read -r relays span <<EOF
$counts
EOF
echo "since RUN_START: relays with sightings $relays, span $((span / 1000)) s"
{ [ "$relays" -ge 180 ] && [ "$span" -ge 259200000 ]; } || fail "under 180 relays with sightings or a span under 72 h"
sbb doctor --json | jq -e '.format == "bigbrotr.doctor/1" and ([.invariants[]] | add) == 0' > /dev/null || fail "doctor: an invariant above 0"

st=$(sbb status --json)
echo "$st" | jq -e '.roles.collect.ingest | has("dedupe_hit_ratio")' > /dev/null \
  || fail "status/1 has no roles.collect.ingest.dedupe_hit_ratio yet: the copies resolved in RAM cannot be judged"
echo "$st" | jq -e '.roles.collect.ingest | .dedupe_hit_ratio >= 0.99 and .repeated_bodies_ratio <= 0.01' > /dev/null \
  || fail "copies resolved in RAM under 99% or repeated bodies over 1%"

for s in collect clickhouse; do
  n=$(sed -n 's/^oom_kill \([0-9]*\)$/\1/p' "$(cgroup $s)/memory.events")
  test "${n:-x}" = 0 || fail "oom_kill of $s is ${n:-unknown}"
done

awk 'NR == 1 { t0 = $1 } { t[NR] = $1; m[NR] = $2 } END {
  last = t[NR]; if (last - t0 < 72 * 3600 - 120) { print "samples cover " int((last - t0) / 3600) " h, under 72"; exit 1 }
  for (i = 1; i <= NR; i++) { if (t[i] >= t0 + 7200 && t[i] < t0 + 10800) { a += m[i]; na++ } if (t[i] > last - 3600) { b += m[i]; nb++ } }
  if (!na || !nb) { print "no samples in hour 3 or in the last hour"; exit 1 }
  printf "collector memory: hour 3 %.0f MB, last hour %.0f MB, ratio %.2f\n", a / na / 1e6, b / nb / 1e6, (b / nb) / (a / na)
  exit (b / nb > 1.1 * a / na) }' "$RUN_LOG/memory.tsv" || fail "collector memory grew over 1.1 x, or the samples do not cover the run"

python3 "$ORACLE" check-live --log "$RUN_LOG/oracle" --min-covered 0.9 --min-seconds 3540 || fail "the live oracle of the sampled hour"

! grep -q ' InsertRejected$' "$RUN_LOG/alerts.tsv" 2> /dev/null || fail "InsertRejected fired"
if [ -s "$RUN_LOG/credit.txt" ]; then
  echo "HistoryCreditZero fired; name the cause of each in the Close comment:"; cat "$RUN_LOG/credit.txt"
fi

# One line per relay and day: "0 <url> <day> <connection attempts> <refusals>" (the refused class, census.md#refused).
sch --query "SELECT 0, r.url, toString(toDate(c.at)), countIf(c.type = 'open'),
    countIf((c.type = 'open' AND c.status = 'fail' AND c.reason = 'http'
             AND (coalesce(c.http_status, 0) IN (429, 403) OR (coalesce(c.http_status, 0) = 503 AND c.retry_after IS NOT NULL)))
            OR (c.type = 'read' AND c.status = 'fail' AND c.reason = 'rate-limited'))
  FROM bigbrotr.checks AS c INNER JOIN (SELECT id, any(url) AS url FROM bigbrotr.relays GROUP BY id) AS r ON r.id = c.relay
  WHERE c.at >= fromUnixTimestamp64Milli(toInt64($start)) AND c.relay != 0 AND c.type IN ('open', 'read')
  GROUP BY r.url, toDate(c.at)" < /dev/null > "$RUN_LOG/refusals.tsv"
test -s "$RUN_LOG/refusals.tsv" || fail "no checks rows since RUN_START: the refusal measure has no data"
python3 "$ORACLE" refusal --samples "$RUN_LOG/refusals.tsv" --share 0.10 --relays 0.05 || fail "refusal above 5% of the relays"

# One line per relay: "<url> <sessions> <refused> <inconsistent>", the sessions started since RUN_START.
sch --query "SELECT r.url, count(), countIf(s.status = 'refused'), countIf(s.status = 'inconsistent')
  FROM bigbrotr.sessions AS s FINAL INNER JOIN (SELECT id, any(url) AS url FROM bigbrotr.relays GROUP BY id) AS r ON r.id = s.relay
  WHERE s.started >= fromUnixTimestamp64Milli(toInt64($start)) GROUP BY r.url" < /dev/null > "$RUN_LOG/sessions-status.tsv"
cut -f1 "$RUN_LOG/sessions-status.tsv" | python3 "$ORACLE" software > "$RUN_LOG/sessions-family.txt"
echo "shares of refused and inconsistent sessions, per family:"
paste "$RUN_LOG/sessions-status.tsv" "$RUN_LOG/sessions-family.txt" | awk '{ n[$6] += $2; r[$6] += $3; i[$6] += $4 }
  END { for (f in n) printf "  %-20s sessions %d · refused %.2f%% · inconsistent %.2f%%\n", f, n[f], 100 * r[f] / n[f], 100 * i[f] / n[f] }'
spg -c "SELECT r.url FROM relay_status AS s JOIN relay AS r ON r.id = s.relay WHERE s.broad_filters_refused" \
  | python3 "$ORACLE" software | awk '{ print $2 }' | sort | uniq -c | sed 's/^/broad filters refused: /'
sch --query "SELECT formatReadableSize(sum(bytes_on_disk) / 3) FROM system.parts WHERE database = 'bigbrotr' AND table = 'sessions' AND active" < /dev/null \
  | sed 's/^/sessions bytes on disk per day: /'
