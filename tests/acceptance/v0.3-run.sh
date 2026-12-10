#!/bin/sh
# v0.3 exit, rows 1 and 11 of docs/EXIT.md#v0.3: 65 minutes of `collect` and `census` on every relay of the registry,
# on the staging stack (/work/staging, project bigbrotr-staging; the run replaces the soak for its time). Two modes:
#   sh tests/acceptance/v0.3-run.sh start   when the run starts, under tmux or systemd-run: writes RUN_START (Unix ms),
#                                           RUN_COMMIT (the label org.opencontainers.image.revision of the image that
#                                           collect runs, docs/spec/code.md#acceptance) and the active relay count into
#                                           $RUN_LOG, starts the live oracle on 5 relays for 3,600 s, and for 65 minutes
#                                           copies the governor credit of status/1 every 10 s (the governor tick),
#                                           status/1 every 60 s (disk, history work, alerts with their fix, the
#                                           `status --why credit` text while HistoryCreditZero fires) and, every 10
#                                           minutes, the history bytes counter of collect with
#                                           `roles.collect.bottleneck`
#   sh tests/acceptance/v0.3-run.sh         the check, after the run
# The check counts only what was written since RUN_START, with its own SQL (CH: the staging ClickHouse; PG: its
# PostgreSQL). Pass values (start values unless the spec fixes them):
# row 1 (v0.2 row 4, with these changes):
# - span >= 3600 s, and relays with sightings since RUN_START >= 90% of the `active` relays of the registry (the
#   larger count of the start and the end of the run); every invariant of doctor/1 is 0;
# - copies resolved in RAM >= 99% and repeated bodies <= 1% (status/1 `ingest`); oom_kill 0 for collect and clickhouse;
# - the live oracle on the first 5 relays of config/tracer-relays.txt, as v0.1 row 2: it ran >= 3,540 s, 0 missing,
#   0 found only by another method, covered >= 90%;
# - no InsertRejected; each HistoryCreditZero printed with its `status --why credit` text;
# - credit settles within 5 min inside 25% (docs/spec/flow.md#credit-settles): in each window of 3,600 s from
#   RUN_START, each 10 s sample of credit_ratio after the first 300 s of the window lies within +-25% of the median of
#   those samples;
# - free disk above the history guard: in every sample free_bytes > history_stop_bytes;
# - history at least 90% of `bandwidth` while work is left, else a stage named (docs/spec/flow.md#status): for each
#   10-minute interval that starts with history work left (status/1 `relays.history_done` below `relays.history`, or
#   `governor.wanted` above 0), the history and audit bytes of collect (counter bb_net_bytes_received_total, every
#   method but live; `bandwidth` limits both) are >= 0.9 x `[resources] bandwidth` of /work/staging/bigbrotr.toml
#   (default 5MB/s), or `roles.collect.bottleneck` names a stage (neither `none` nor `bandwidth`);
# - each fired alert has its `fix` in status/1; the script prints each, for its cause in the Close comment;
# - reported, no pass value: refusals per software family from the `checks` rows (oracle.py refusal), the relays
#   with refused and inconsistent sessions and the broad-filter flags per family.
# row 11, the census in the run:
# - no health change from an unknown or refused round: no relay_state_log row since RUN_START with from_state =
#   to_state changes the health of the row before it when its round outcome is unknown or refused, or its round is
#   stored as unknown;
# - relay_state_log equals the state computed again from the `checks` and `rounds` rows by the rules of
#   docs/spec/census.md#life-cycle and #health-evidence (oracle.py check-states);
# - new connections per relay and UTC clock hour from the `open` rows of `checks` (census and collect) at most 12,
#   per host at most 60 (docs/spec/collect.md: the budget hours are UTC clock hours);
# - connections that write no `checks` row, counted from the counter bb_net_connections_opened_total of collect
#   and census less the `open` rows since RUN_START: the script prints the number.
# Tools: docker, docker compose, jq, curl, python3, awk.
set -eu
for t in docker jq curl python3 awk; do command -v "$t" > /dev/null 2>&1 || { echo "v0.3-run: tool $t is not installed" >&2; exit 1; }; done
BB=${BB:-docker compose -p bigbrotr-staging exec -T collect bigbrotr}
CH=${CH:-docker compose -p bigbrotr-staging exec -T clickhouse clickhouse-client --user bigbrotr --password bigbrotr}
PG=${PG:-docker compose -p bigbrotr-staging exec -T postgres psql -U bigbrotr -d bigbrotr -At -F ' '}
RUN_LOG=${RUN_LOG:-/work/staging/run-v0.3}
STAGING=/work/staging   # the staging install folder: its bigbrotr.toml names `bandwidth`
export RUN_LOG
ORACLE=tests/acceptance/oracle/oracle.py
cgroup() { echo "/sys/fs/cgroup/system.slice/docker-$(docker compose -p bigbrotr-staging ps -q "$1").scope"; }
fail() { echo "v0.3-run: $*" >&2; exit 1; }
# metric SERVICE PORT NAME [SKIP]: the sum of the samples of a counter on the internal metrics port of a staging role
# (docs/spec/deploy.md#services), leaving out the samples whose labels match SKIP.
metric() {
  ip=$(docker inspect -f '{{range .NetworkSettings.Networks}}{{.IPAddress}} {{end}}' "$(docker compose -p bigbrotr-staging ps -q "$1")" | awk '{ print $1 }')
  curl -fsS --max-time 10 "http://$ip:$2/metrics" | awk -v n="$3" -v skip="${4:-^$}" \
    '($1 == n || index($1, n "{") == 1) && $1 !~ skip { s += $NF } END { printf "%.0f\n", s }'
}
conns() { echo $(($(metric collect 9464 bb_net_connections_opened_total) + $(metric census 9465 bb_net_connections_opened_total))); }
history_bytes() { metric collect 9464 bb_net_bytes_received_total 'method="live'; }
active() { $PG -c "SELECT count(*) FROM relay WHERE state = 'active'"; }

if [ "${1:-}" = start ]; then
  mkdir -p "$RUN_LOG"
  python3 -c 'import time; print(int(time.time() * 1000))' > "$RUN_LOG/RUN_START"
  docker inspect -f '{{index .Config.Labels "org.opencontainers.image.revision"}}' \
    "$(docker inspect -f '{{.Image}}' "$(docker compose -p bigbrotr-staging ps -q collect)")" > "$RUN_LOG/RUN_COMMIT"
  grep -qxE '[0-9a-f]{40}' "$RUN_LOG/RUN_COMMIT" || fail "the image of collect has no org.opencontainers.image.revision label"
  active > "$RUN_LOG/active.start"
  conns > "$RUN_LOG/conns.start" || true
  nohup python3 "$ORACLE" listen --count 5 --seconds 3600 --out "$RUN_LOG/oracle" > "$RUN_LOG/oracle.out" 2>&1 &
  end=$(($(date +%s) + 65 * 60)); n=0
  while [ "$(date +%s)" -lt "$end" ]; do
    t=$(date +%s)
    st=$($BB status --json || echo '{}')
    echo "$st" | jq -r --argjson t "$t" '"\($t)\t\(.roles.collect.governor.credit_ratio // "null")"' >> "$RUN_LOG/credit.tsv" || true
    if [ $((n % 6)) -eq 0 ]; then
      echo "$st" | jq -c --argjson t "$t" '{t: $t, free: .disk.free_bytes, guard: .disk.history_stop_bytes,
        history: .roles.collect.relays.history, done: .roles.collect.relays.history_done,
        wanted: .roles.collect.governor.wanted, alerts: [.alerts[]? | {name, fix}]}' >> "$RUN_LOG/status.jsonl" || true
      echo "$st" | jq -r --arg t "$t" '.alerts[]? | "\($t) \(.name)"' >> "$RUN_LOG/alerts.tsv" || true
      if echo "$st" | jq -e '.alerts[]? | select(.name == "HistoryCreditZero")' > /dev/null 2>&1; then
        { echo "--- $t"; $BB status --why credit || true; } >> "$RUN_LOG/credit.txt"
      fi
    fi
    if [ $((n % 60)) -eq 0 ]; then
      left=$(echo "$st" | jq -r '(.roles.collect.relays.history_done // 0) < (.roles.collect.relays.history // 0)
                                 or (.roles.collect.governor.wanted // 0) > 0')
      neck=$(echo "$st" | jq -r '.roles.collect.bottleneck // "missing"')
      printf '%s\t%s\t%s\t%s\n' "$t" "$(history_bytes || echo x)" "$left" "$neck" >> "$RUN_LOG/history.tsv"
    fi
    n=$((n + 1))
    sleep $(( t + 10 - $(date +%s) > 0 ? t + 10 - $(date +%s) : 0 ))
  done
  active > "$RUN_LOG/active.end"
  conns > "$RUN_LOG/conns.end" || true
  exit 0
fi

test -s "$RUN_LOG/RUN_START" || fail "no $RUN_LOG/RUN_START: run the start mode when the run starts"
start=$(cat "$RUN_LOG/RUN_START")
$BB --version > /dev/null 2>&1 || fail "no collect service on the staging stack: the run did not happen"
{ test -s "$RUN_LOG/status.jsonl" && test -s "$RUN_LOG/history.tsv" && test -s "$RUN_LOG/credit.tsv"; } || fail "no status samples in $RUN_LOG: the start mode did not run"
echo "run commit: $(cat "$RUN_LOG/RUN_COMMIT" 2> /dev/null || echo none)"

# Row 1.
counts=$($CH --query "SELECT uniqExact(relay), toInt64(toUnixTimestamp64Milli(max(fs)) - toUnixTimestamp64Milli(min(fs)))
  FROM (SELECT relay, min(first_seen) AS fs FROM bigbrotr.sightings WHERE src = 0
        GROUP BY created_at, id, relay, method HAVING fs >= fromUnixTimestamp64Milli(toInt64($start)))" < /dev/null)
read -r relays span <<EOF
$counts
EOF
active=$(cat "$RUN_LOG/active.start")
[ -s "$RUN_LOG/active.end" ] && [ "$(cat "$RUN_LOG/active.end")" -gt "$active" ] && active=$(cat "$RUN_LOG/active.end")
echo "since RUN_START: relays with sightings $relays of $active active, span $((span / 1000)) s"
[ "$active" -gt 0 ] || fail "the registry has no active relay"
{ [ $((relays * 10)) -ge $((active * 9)) ] && [ "$span" -ge 3600000 ]; } || fail "relays with sightings under 90% of the active relays, or a span under 3,600 s"
$BB doctor --json | jq -e '.format == "bigbrotr.doctor/1" and ([.invariants[]] | add) == 0' > /dev/null || fail "doctor: an invariant above 0"

st=$($BB status --json)
echo "$st" | jq -e '.roles.collect.ingest | .dedupe_hit_ratio >= 0.99 and .repeated_bodies_ratio <= 0.01' > /dev/null \
  || fail "copies resolved in RAM under 99% or repeated bodies over 1%"
for s in collect clickhouse; do
  n=$(sed -n 's/^oom_kill \([0-9]*\)$/\1/p' "$(cgroup $s)/memory.events")
  test "${n:-x}" = 0 || fail "oom_kill of $s is ${n:-unknown}"
done

python3 "$ORACLE" check-live --log "$RUN_LOG/oracle" --min-covered 0.9 --min-seconds 3540 || fail "the live oracle on 5 relays"

! grep -q ' InsertRejected$' "$RUN_LOG/alerts.tsv" 2> /dev/null || fail "InsertRejected fired"
if [ -s "$RUN_LOG/credit.txt" ]; then
  echo "HistoryCreditZero fired; name the cause of each in the Close comment:"; cat "$RUN_LOG/credit.txt"
fi
jq -s -e 'all(.[].alerts[]; (.fix | length) > 0)' "$RUN_LOG/status.jsonl" > /dev/null || fail "an alert fired without its fix"
jq -r -s '[.[].alerts[] | "\(.name) · fix: \(.fix | join(" ; "))"] | unique | .[]' "$RUN_LOG/status.jsonl" \
  | sed 's/^/fired (name its cause in the Close comment): /'

awk -F '\t' -v s=$((start / 1000)) '
  function median(a, k,   i, j, x) { for (i = 2; i <= k; i++) { x = a[i]; for (j = i - 1; j >= 1 && a[j] > x; j--) a[j + 1] = a[j]; a[j + 1] = x }
                                     return k % 2 ? a[(k + 1) / 2] : (a[k / 2] + a[k / 2 + 1]) / 2 }
  $2 == "null" { missed++; next }
  { w = int(($1 - s) / 3600); if ($1 - s - 3600 * w >= 300) { n[w]++; v[w, n[w]] = $2 + 0; all++ } }
  END { for (w in n) { k = n[w]; for (i = 1; i <= k; i++) b[i] = v[w, i]; m = median(b, k)
          for (i = 1; i <= k; i++) { d = v[w, i] - m; if (d < 0) d = -d
            if ((m == 0 && d > 0) || (m != 0 && d / m > 0.25)) { printf "window %d: sample %s off the median %s by more than 25%%\n", w, v[w, i], m; bad = 1; break } } }
        if (all < 290) { printf "%d credit samples after the first 300 s of a window (%d without credit_ratio), want one each 10 s\n", all, missed; bad = 1 }
        exit bad }' "$RUN_LOG/credit.tsv" >&2 \
  || fail "credit does not settle within 5 min inside 25% (docs/spec/flow.md#credit-settles)"
jq -s -e 'all(.[]; .free != null and .guard != null and .free > .guard)' "$RUN_LOG/status.jsonl" > /dev/null \
  || fail "free disk fell to the history guard, or a sample has no disk value"

bw=$(awk '/^\[/ { r = ($0 ~ /^\[resources\]/) } r && /^ *bandwidth *=/ { print; exit }' "$STAGING/bigbrotr.toml" \
  | sed -n 's/^ *bandwidth *= *"\([0-9.]*\) *\([KMG]\)B\/s".*/\1 \2/p')
bw=$(echo "${bw:-5 M}" | awk '{ print $1 * ($2 == "K" ? 1e3 : $2 == "G" ? 1e9 : 1e6) }')
awk -F '\t' -v bw="$bw" 'NR > 1 && left == "true" && $2 != "x" && b != "x" {
    rate = ($2 - b) / ($1 - t)
    if (rate < 0.9 * bw && (neck == "none" || neck == "bandwidth" || neck == "missing")) {
      printf "history %.1f MB/s from %d, under 90%% of %.1f MB/s, and roles.collect.bottleneck %s names no stage\n", rate / 1e6, t, bw / 1e6, neck; bad = 1 } }
  { t = $1; b = $2; left = $3; neck = $4 } END { exit bad }' "$RUN_LOG/history.tsv" \
  || fail "history under 90% of bandwidth while work was left, with no stage named"

$CH --query "SELECT 0, r.url, toString(toDate(c.at)), countIf(c.type = 'open'),
    countIf((c.type = 'open' AND c.status = 'fail' AND c.reason = 'http'
             AND (coalesce(c.http_status, 0) IN (429, 403) OR (coalesce(c.http_status, 0) = 503 AND c.retry_after IS NOT NULL)))
            OR (c.type = 'read' AND c.status = 'fail' AND c.reason = 'rate-limited'))
  FROM bigbrotr.checks AS c INNER JOIN (SELECT id, any(url) AS url FROM bigbrotr.relays GROUP BY id) AS r ON r.id = c.relay
  WHERE c.at >= fromUnixTimestamp64Milli(toInt64($start)) AND c.relay != 0 AND c.type IN ('open', 'read')
  GROUP BY r.url, toDate(c.at)" < /dev/null > "$RUN_LOG/refusals.tsv"
echo "refusals per family from the checks rows (reported; the pass value is a v1.0 row):"
python3 "$ORACLE" refusal --samples "$RUN_LOG/refusals.tsv" --share 0.10 --relays 0.05 || true
$CH --query "SELECT r.url, toString(s.status) FROM bigbrotr.sessions AS s FINAL INNER JOIN (SELECT id, any(url) AS url FROM bigbrotr.relays GROUP BY id) AS r
  ON r.id = s.relay WHERE s.started >= fromUnixTimestamp64Milli(toInt64($start)) AND toString(s.status) IN ('refused', 'inconsistent')
  GROUP BY r.url, s.status" < /dev/null > "$RUN_LOG/sessions-refused.txt"
echo "relays with refused or inconsistent sessions, per family:"
cut -f1 "$RUN_LOG/sessions-refused.txt" | sort -u | python3 "$ORACLE" software | awk '{ print $2 }' | sort | uniq -c
$PG -c "SELECT r.url FROM relay_status AS s JOIN relay AS r ON r.id = s.relay WHERE s.broad_filters_refused" \
  | python3 "$ORACLE" software | awk '{ print $2 }' | sort | uniq -c | sed 's/^/broad filters refused: /'

# Row 11.
n=$($CH --query "SELECT count() FROM (
    SELECT relay, at, from_state, to_state, toString(health) AS h, toString(round_outcome) AS o, round,
           lagInFrame(toString(health), 1, '') OVER (PARTITION BY relay ORDER BY at ROWS BETWEEN 1 PRECEDING AND CURRENT ROW) AS before
    FROM bigbrotr.relay_state_log)
  WHERE at >= fromUnixTimestamp64Milli(toInt64($start)) AND from_state = to_state AND before != '' AND h != before
    AND (o IN ('unknown', 'refused') OR round IN (SELECT round FROM bigbrotr.rounds WHERE status = 'unknown'))" < /dev/null)
echo "health changes from an unknown or refused round since RUN_START: $n"
[ "$n" -eq 0 ] || fail "a health change from an unknown or refused round"

python3 "$ORACLE" check-states --run "$RUN_LOG" || fail "relay_state_log differs from the state computed again from the checks rows"

$CH --query "SELECT 'relay', toString(relay), toString(toStartOfHour(at, 'UTC')), count() FROM bigbrotr.checks
    WHERE type = 'open' AND relay != 0 AND at >= fromUnixTimestamp64Milli(toInt64($start)) GROUP BY relay, toStartOfHour(at, 'UTC') HAVING count() > 12
  UNION ALL
  SELECT 'host', toString(host), toString(toStartOfHour(at, 'UTC')), count() FROM bigbrotr.checks
    WHERE type = 'open' AND relay != 0 AND at >= fromUnixTimestamp64Milli(toInt64($start)) GROUP BY host, toStartOfHour(at, 'UTC') HAVING count() > 60" \
  < /dev/null > "$RUN_LOG/connections-over.tsv"
if [ -s "$RUN_LOG/connections-over.tsv" ]; then
  head -n 20 "$RUN_LOG/connections-over.tsv"; fail "new connections in an hour over 12 for a relay or over 60 for a host"
fi
{ test -s "$RUN_LOG/conns.start" && test -s "$RUN_LOG/conns.end"; } || fail "no bb_net_connections_opened_total copies in $RUN_LOG: the connections without a checks row cannot be counted"
opens=$($CH --query "SELECT count() FROM bigbrotr.checks WHERE type = 'open' AND relay != 0 AND at >= fromUnixTimestamp64Milli(toInt64($start))" < /dev/null)
echo "connections that wrote no checks row: $(($(cat "$RUN_LOG/conns.end") - $(cat "$RUN_LOG/conns.start") - opens)) (bb_net_connections_opened_total of collect and census since RUN_START, less the $opens open rows of checks; a restart of a role resets its counter)"
