#!/bin/sh
# v1.0 exit, rows 2 and 3 of docs/EXIT.md#v1.0: 7 days of collect and census on every relay of the registry, on the
# staging stack (/work/staging, project bigbrotr-staging; the run replaces the soak for its time). Two modes:
#   sh tests/acceptance/v1.0-run7d.sh start   when the run starts, under tmux or systemd-run; for 7 days it writes
#                                             RUN_START (Unix ms), nip77-start.txt (the relays active with NIP-77
#                                             at the start, for v1.0-audit.sh) and RUN_COMMIT (the label
#                                             org.opencontainers.image.revision of the image of collect) into $RUN_LOG;
#                                             every 10 s the governor row (credit.tsv: its time, credit and cap); every
#                                             60 s the collect cgroup memory (memory.tsv) and a status sample
#                                             (status.tsv: free disk, history guard, history work left, bottleneck); every
#                                             10 minutes the open alerts with their fix, `status --why credit` while
#                                             HistoryCreditZero fires, and the counter
#                                             bb_net_connections_opened_total of collect and census (metrics.tsv); and
#                                             for the last 24 h the live oracle on the first 5 tracer relays
#   sh tests/acceptance/v1.0-run7d.sh         the check, after the run
# The check prints the commit of the run (docs/EXIT.md#early-proofs) and counts only what was written
# since RUN_START, with its own SQL (CH: the staging ClickHouse; PG: its PostgreSQL). Pass values (start values unless
# the spec fixes them):
# Row 2 (row 1 of the table, with these changes):
# - span >= 604800 s (the 7 days of the run); relays with sightings since RUN_START >= 90% of the `active` relays of the
#   registry; every invariant of doctor/1 is 0;
# - copies resolved in RAM >= 99% and repeated bodies <= 1% (status/1 `ingest`); oom_kill 0 for collect and clickhouse;
# - collector memory: mean of the last hour <= 1.1 x mean of hour 3, and mean of day 7 <= 1.1 x mean of day 2;
# - the live oracle on 5 relays for the last 24 h as v0.1 row 2: ran >= 86340 s, 0 missing, 0 found only by another
#   method, covered >= 90%;
# - no InsertRejected; each HistoryCreditZero printed with the `status --why credit` text; each fired alert printed with
#   its `fix` (its cause goes into the Close comment);
# - refusal: relays with refusals in more than 10% of their connection attempts on a day at most 5% of the relays of
#   the run, per family, from the `checks` rows (as v1.0-run72h.sh);
# - credit settles within 5 min inside 25% (docs/spec/flow.md#credit-settles): in each window of 3,600 s from
#   RUN_START, the credit samples of the 10 s tick after the first 300 s of the window each lie within +-25% of the
#   median of those samples: the largest |sample - median| / median over the windows is at most 0.25;
# - free disk above the history guard: every status sample has disk.free_bytes > disk.history_stop_bytes;
# - history at least 90% of `bandwidth` while work is left, else `roles.collect.bottleneck` names a stage
#   (docs/spec/flow.md#status): for each whole day of the run in which every status sample had work left
#   (relays.history_done below relays.history, or governor.wanted above 0), the bytes of the req and neg sessions that
#   ended that day / 86400 s >= 0.9 x `[resources] bandwidth` of the staging bigbrotr.toml (default "5MB/s",
#   docs/spec/config.md), or else every status sample of that day has a bottleneck that is a stage (not none, not
#   bandwidth);
# - reported: the shares of refused and inconsistent sessions and the broad-filter flags per family, `sessions` bytes
#   per day.
# Row 3 (the census part, census.md#exit-tests):
# - every check of the census (open, read, nip11, http, dns, ssl, net, geo; write, stored and retained when the write
#   probe is on) has a census row (method < 128) since RUN_START for at least 1,500 relays (a host or address check
#   counts for every relay of its host);
# - no health change from an unknown or refused round: 0 rows of relay_state_log since RUN_START whose round outcome
#   is unknown or refused, or whose round is stored as unknown in `rounds`, with a health other than the row before;
# - relay_state_log equals the health computed again from the `checks` and `rounds` rows by the rules of
#   census.md#health-evidence and census.md#life-cycle (the judge below, no product code): 0 rounds where the two differ;
# - new connections per UTC clock hour from the `open` rows of `checks` (both writers) at most 12 per relay and 60 per
#   host;
# - connections that write no `checks` row: the growth of bb_net_connections_opened_total (collect and census) less
#   the `open` rows since RUN_START, printed and said so.
# Tools: docker compose, jq, python3, curl.
set -eu
ACC_NAME=v1.0-run7d
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need "docker compose" jq python3 curl
P=bigbrotr-staging
sbb() { docker compose -p "$P" exec -T collect bigbrotr "$@"; }
sch() { docker compose -p "$P" exec -T clickhouse clickhouse-client --user bigbrotr --password bigbrotr "$@"; }
spg() { docker compose -p "$P" exec -T postgres psql -U bigbrotr -d bigbrotr -At -F ' ' "$@"; }
RUN_LOG=/work/staging/run7d
export RUN_LOG
ORACLE=tests/acceptance/oracle/oracle.py
DAY=86400
cid() { docker compose -p "$P" ps -q "$1"; }
cgroup() { echo "/sys/fs/cgroup/system.slice/docker-$(cid "$1").scope"; }
revision() { docker inspect --format '{{index .Config.Labels "org.opencontainers.image.revision"}}' "$(cid collect)"; }
workdir() { docker inspect --format '{{index .Config.Labels "com.docker.compose.project.working_dir"}}' "$(cid collect)"; }
opened() {  # the counter bb_net_connections_opened_total of one role, from /metrics on port 9464 (collect.md, roles table)
  ip=$(docker inspect --format '{{range .NetworkSettings.Networks}}{{.IPAddress}} {{end}}' "$(cid "$1")" | awk '{ print $1 }')
  curl -fsS "http://$ip:9464/metrics" | awk '$1 ~ /^bb_net_connections_opened_total/ { s += $2 } END { print s + 0 }'
}
fail() { acc_fail "$@"; }

if [ "${1:-}" = start ]; then
  mkdir -p "$RUN_LOG"
  c=$(revision || true); [ -n "$c" ] || fail "the image of collect on $P has no label org.opencontainers.image.revision"
  echo "$c" > "$RUN_LOG/RUN_COMMIT"
  python3 -c 'import time; print(int(time.time() * 1000))' > "$RUN_LOG/RUN_START"
  # The relays of the audit round of row 15 (v1.0-audit.sh): active with NIP-77 (history class nip77) at its start.
  spg -c "SELECT r.id FROM relay AS r JOIN relay_status AS s ON s.relay = r.id WHERE r.state = 'active' AND s.class = 'nip77' ORDER BY 1" \
    > "$RUN_LOG/nip77-start.txt" || fail "cannot read the active nip77 relays at the start"
  now=$(date +%s); end=$((now + 7 * DAY)); listen=$((end - DAY)); n=0
  (while [ "$(date +%s)" -lt "$end" ]; do  # the governor row, written every 10 s tick (docs/spec/data.md, governor)
     spg -c "SELECT extract(epoch FROM at)::bigint, credit, cap FROM governor" >> "$RUN_LOG/credit.tsv" 2> /dev/null || true
     sleep 10
   done) &
  while [ "$(date +%s)" -lt "$end" ]; do
    t=$(date +%s)
    echo "$t $(cat "$(cgroup collect)/memory.current")" >> "$RUN_LOG/memory.tsv"
    st=$(sbb status --json || true)
    echo "$st" | jq -r --arg t "$t" '"\($t) \(.disk.free_bytes) \(.disk.history_stop_bytes) \(.roles.collect.relays.history) \(.roles.collect.relays.history_done) \(.roles.collect.governor.wanted) \(.roles.collect.bottleneck)"' \
      >> "$RUN_LOG/status.tsv" 2> /dev/null || true
    if [ $((n % 10)) -eq 0 ]; then
      echo "$st" | jq -r --arg t "$t" '.alerts[]? | "\($t) \(.name)"' >> "$RUN_LOG/alerts.tsv" 2> /dev/null || true
      echo "$st" | jq -r --arg t "$t" '.alerts[]? | "\($t) \(.name): \(.fix | join(" ; "))"' >> "$RUN_LOG/alerts-fix.txt" 2> /dev/null || true
      if echo "$st" | jq -e '.alerts[]? | select(.name == "HistoryCreditZero")' > /dev/null 2>&1; then
        { echo "--- $t"; sbb status --why credit || true; } >> "$RUN_LOG/credit.txt"
      fi
      for role in collect census; do echo "$t $role $(opened $role || echo x)" >> "$RUN_LOG/metrics.tsv"; done
    fi
    if [ "$t" -ge "$listen" ] && [ ! -e "$RUN_LOG/oracle.out" ]; then
      nohup python3 "$ORACLE" listen --count 5 --seconds "$DAY" --out "$RUN_LOG/oracle" > "$RUN_LOG/oracle.out" 2>&1 &
    fi
    n=$((n + 1))
    sleep 60
  done
  exit 0
fi

test -s "$RUN_LOG/RUN_START" || fail "no $RUN_LOG/RUN_START: run the start mode when the run starts"
start=$(cat "$RUN_LOG/RUN_START")
sbb --version > /dev/null 2>&1 || fail "no collect service on the staging stack: the run did not happen"
for f in RUN_COMMIT memory.tsv status.tsv credit.tsv metrics.tsv; do
  test -s "$RUN_LOG/$f" || fail "no $RUN_LOG/$f: the start mode did not run"
done
echo "commit of the run: $(cat "$RUN_LOG/RUN_COMMIT")"
[ "$(revision)" = "$(cat "$RUN_LOG/RUN_COMMIT")" ] || echo "the collect service now runs commit $(revision), not the commit of the run"
S="fromUnixTimestamp64Milli(toInt64($start))"

# --- Row 2 -----------------------------------------------------------------------------------------------------------
counts=$(sch --query "SELECT uniqExact(relay), toInt64(toUnixTimestamp64Milli(max(fs)) - toUnixTimestamp64Milli(min(fs)))
  FROM (SELECT relay, min(first_seen) AS fs FROM bigbrotr.sightings WHERE src = 0
        GROUP BY created_at, id, relay, method HAVING fs >= $S)" < /dev/null)
read -r relays span <<EOF
$counts
EOF
active=$(spg -c "SELECT count(*) FROM relay WHERE state = 'active'")
echo "since RUN_START: relays with sightings $relays of $active active, span $((span / 1000)) s"
[ "$active" -gt 0 ] || fail "the registry has no active relay"
[ $((relays * 10)) -ge $((active * 9)) ] || fail "relays with sightings under 90% of the active relays"
[ "$span" -ge $((7 * DAY * 1000)) ] || fail "a span under 7 days"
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

awk -v day=$DAY 'NR == 1 { t0 = $1 } { t[NR] = $1; m[NR] = $2 } END {
  last = t[NR]; if (last - t0 < 7 * day - 120) { print "samples cover " int((last - t0) / 3600) " h, under 7 days"; exit 1 }
  for (i = 1; i <= NR; i++) {
    if (t[i] >= t0 + 7200 && t[i] < t0 + 10800) { h3 += m[i]; nh3++ }
    if (t[i] > last - 3600) { hl += m[i]; nhl++ }
    if (t[i] >= t0 + day && t[i] < t0 + 2 * day) { d2 += m[i]; nd2++ }
    if (t[i] >= t0 + 6 * day && t[i] < t0 + 7 * day) { d7 += m[i]; nd7++ } }
  if (!nh3 || !nhl || !nd2 || !nd7) { print "no samples in hour 3, the last hour, day 2 or day 7"; exit 1 }
  printf "collector memory: hour 3 %.0f MB, last hour %.0f MB (ratio %.2f); day 2 %.0f MB, day 7 %.0f MB (ratio %.2f)\n",
    h3 / nh3 / 1e6, hl / nhl / 1e6, (hl / nhl) / (h3 / nh3), d2 / nd2 / 1e6, d7 / nd7 / 1e6, (d7 / nd7) / (d2 / nd2)
  exit (hl / nhl > 1.1 * h3 / nh3 || d7 / nd7 > 1.1 * d2 / nd2) }' "$RUN_LOG/memory.tsv" \
  || fail "collector memory grew over 1.1 x (last hour against hour 3, or day 7 against day 2), or the samples do not cover the run"

python3 "$ORACLE" check-live --log "$RUN_LOG/oracle" --min-covered 0.9 --min-seconds $((DAY - 60)) \
  || fail "the live oracle of the last 24 h"

! grep -q ' InsertRejected$' "$RUN_LOG/alerts.tsv" 2> /dev/null || fail "InsertRejected fired"
if [ -s "$RUN_LOG/credit.txt" ]; then
  echo "HistoryCreditZero fired; name the cause of each in the Close comment:"; cat "$RUN_LOG/credit.txt"
fi
if [ -s "$RUN_LOG/alerts-fix.txt" ]; then
  echo "alerts that fired, each with its fix; name the cause of each in the Close comment:"
  cut -d' ' -f2- "$RUN_LOG/alerts-fix.txt" | sort -u | sed 's/^/  /'
fi

# One line per relay and day: "0 <url> <day> <connection attempts> <refusals>" (the refused class, census.md#refused).
sch --query "SELECT 0, r.url, toString(toDate(c.at)), countIf(c.type = 'open'),
    countIf((c.type = 'open' AND c.status = 'fail' AND c.reason = 'http'
             AND (coalesce(c.http_status, 0) IN (429, 403) OR (coalesce(c.http_status, 0) = 503 AND c.retry_after IS NOT NULL)))
            OR (c.type = 'read' AND c.status = 'fail' AND c.reason = 'rate-limited'))
  FROM bigbrotr.checks AS c INNER JOIN (SELECT id, any(url) AS url FROM bigbrotr.relays GROUP BY id) AS r ON r.id = c.relay
  WHERE c.at >= $S AND c.relay != 0 AND c.type IN ('open', 'read')
  GROUP BY r.url, toDate(c.at)" < /dev/null > "$RUN_LOG/refusals.tsv"
test -s "$RUN_LOG/refusals.tsv" || fail "no checks rows since RUN_START: the refusal measure has no data"
python3 "$ORACLE" refusal --samples "$RUN_LOG/refusals.tsv" --share 0.10 --relays 0.05 || fail "refusal above 5% of the relays"

python3 - "$((start / 1000))" "$RUN_LOG/credit.tsv" <<'EOF' || fail "the credit did not settle within 5 min inside 25% (docs/spec/flow.md#credit-settles)"
import sys
t0, ticks = int(sys.argv[1]), {}
for line in open(sys.argv[2]):
    f = line.split()
    if len(f) == 3: ticks[int(f[0])] = int(f[1])   # one sample per governor tick, keyed by its time
win = {}
for t, c in ticks.items():
    if t >= t0 and (t - t0) % 3600 >= 300: win.setdefault((t - t0) // 3600, []).append(c)
if not win: print("no credit sample after the first 5 minutes of a window"); sys.exit(1)
worst = 0.0
for w, xs in sorted(win.items()):
    xs.sort(); n = len(xs); med = xs[n // 2] if n % 2 else (xs[n // 2 - 1] + xs[n // 2]) / 2
    spread = max(abs(x - med) for x in xs) / med if med else (0.0 if max(xs) == 0 else float("inf"))
    worst = max(worst, spread)
print("credit: %d windows of 3,600 s, largest |sample - median| / median %.3f (pass: at most 0.25)" % (len(win), worst))
sys.exit(0 if worst <= 0.25 else 1)
EOF
awk '$2 != "null" && $3 != "null" { n++; if ($2 + 0 <= $3 + 0) low++ }
  END { printf "free disk above the history guard in %d of %d samples\n", n - low, n; exit (n == 0 || low > 0) }' \
  "$RUN_LOG/status.tsv" || fail "free disk fell to the history guard, or no disk sample"

TOML="$(workdir)/bigbrotr.toml"
test -s "$TOML" || fail "no bigbrotr.toml of the staging stack at $TOML"
bw=$(awk '/^\[/ { r = ($0 ~ /^\[resources\]/) } r && /^[[:space:]]*bandwidth[[:space:]]*=/ { sub(/^[^"]*"/, ""); sub(/".*/, ""); print; exit }' "$TOML")
bw=${bw:-5MB/s}
bps=$(echo "$bw" | awk '{ v = $0 + 0; u = $0; sub(/^[0-9.]+ */, "", u); sub(/\/s$/, "", u)
  f["B"] = 1; f["kB"] = 1e3; f["KB"] = 1e3; f["MB"] = 1e6; f["GB"] = 1e9; f["KiB"] = 1024; f["MiB"] = 1048576; f["GiB"] = 1073741824
  if (!(u in f)) exit 1; printf "%.0f", v * f[u] }') || fail "cannot read [resources] bandwidth \"$bw\" of $TOML"
sch --query "SELECT intDiv(toUnixTimestamp(ended) - intDiv(toInt64($start), 1000), $DAY), sum(bytes)
  FROM bigbrotr.sessions FINAL WHERE method IN ('req', 'neg') AND status != 'open' AND ended >= $S
  GROUP BY 1 ORDER BY 1 FORMAT TSV" < /dev/null > "$RUN_LOG/history-bytes.tsv"
echo "history against bandwidth $bw ($bps B/s), per whole day of the run with history work left all day:"
python3 - "$start" "$bps" "$RUN_LOG/status.tsv" "$RUN_LOG/history-bytes.tsv" <<'EOF' || fail "history under 90% of bandwidth while work was left, and roles.collect.bottleneck named no stage"
import sys
t0, bps = int(sys.argv[1]) // 1000, int(sys.argv[2])
left, named = {}, {}
for line in open(sys.argv[3]):
    f = line.split()
    if len(f) < 7 or "null" in f[3:6]: continue
    d = (int(f[0]) - t0) // 86400
    left[d] = left.get(d, True) and (int(f[4]) < int(f[3]) or int(f[5]) > 0)
    named[d] = named.get(d, True) and f[6] not in ("none", "bandwidth", "null", "")
done = {int(d): int(b) for d, b in (l.split() for l in open(sys.argv[4]) if l.strip())}
bad = 0
for d in range(7):
    rate = done.get(d, 0) / 86400
    if not left.get(d, False):
        print("  day %d: not all day with work left; %.2f MB/s" % (d + 1, rate / 1e6)); continue
    ok = rate >= 0.9 * bps or named.get(d, False)
    print("  day %d: %.2f MB/s, %.0f%% of bandwidth%s" % (d + 1, rate / 1e6, 100 * rate / bps,
          "" if rate >= 0.9 * bps else (" · a stage named in every sample" if ok else " · a sample names no stage")))
    bad += not ok
sys.exit(1 if bad else 0)
EOF

sch --query "SELECT r.url, count(), countIf(s.status = 'refused'), countIf(s.status = 'inconsistent')
  FROM bigbrotr.sessions AS s FINAL INNER JOIN (SELECT id, any(url) AS url FROM bigbrotr.relays GROUP BY id) AS r ON r.id = s.relay
  WHERE s.started >= $S GROUP BY r.url" < /dev/null > "$RUN_LOG/sessions-status.tsv"
cut -f1 "$RUN_LOG/sessions-status.tsv" | python3 "$ORACLE" software > "$RUN_LOG/sessions-family.txt"
echo "shares of refused and inconsistent sessions, per family:"
paste "$RUN_LOG/sessions-status.tsv" "$RUN_LOG/sessions-family.txt" | awk '{ n[$6] += $2; r[$6] += $3; i[$6] += $4 }
  END { for (f in n) printf "  %-20s sessions %d · refused %.2f%% · inconsistent %.2f%%\n", f, n[f], 100 * r[f] / n[f], 100 * i[f] / n[f] }'
spg -c "SELECT r.url FROM relay_status AS s JOIN relay AS r ON r.id = s.relay WHERE s.broad_filters_refused" \
  | python3 "$ORACLE" software | awk '{ print $2 }' | sort | uniq -c | sed 's/^/broad filters refused: /'
sch --query "SELECT formatReadableSize(sum(bytes_on_disk) / 7) FROM system.parts WHERE database = 'bigbrotr' AND table = 'sessions' AND active" < /dev/null \
  | sed 's/^/sessions bytes on disk per day: /'

# --- Row 3: the census --------------------------------------------------------------------------------------------
sch --query "SELECT type, uniqExact(rid) FROM (
    SELECT toString(type) AS type, relay AS rid FROM bigbrotr.checks WHERE method < 128 AND relay != 0 AND at >= $S
    UNION ALL
    SELECT c.type AS type, r.id AS rid
    FROM (SELECT DISTINCT toString(type) AS type, host FROM bigbrotr.checks WHERE method < 128 AND relay = 0 AND at >= $S) AS c
    INNER JOIN (SELECT id, any(host) AS host FROM bigbrotr.relays GROUP BY id) AS r ON r.host = c.host)
  GROUP BY type ORDER BY type FORMAT TSV" < /dev/null > "$RUN_LOG/census-checks.tsv"
kinds="open read nip11 http dns ssl net geo"
if grep -q '^write	' "$RUN_LOG/census-checks.tsv"; then kinds="$kinds write stored retained"; fi
for t in $kinds; do
  n=$(awk -v t="$t" '$1 == t { print $2 }' "$RUN_LOG/census-checks.tsv")
  echo "census check $t: ${n:-0} relays"
  [ "${n:-0}" -ge 1500 ] || fail "the census check $t ran on ${n:-0} relays, under 1,500"
done

changed=$(sch --query "SELECT count() FROM (
    SELECT l.at AS at, l.health AS health, l.round_outcome AS outcome, l.round AS round,
           lagInFrame(l.health) OVER (PARTITION BY l.relay ORDER BY l.at ROWS BETWEEN 1 PRECEDING AND CURRENT ROW) AS before,
           row_number() OVER (PARTITION BY l.relay ORDER BY l.at) AS k
    FROM bigbrotr.relay_state_log AS l)
  WHERE at >= $S AND k > 1 AND health != before
    AND (outcome IN ('unknown', 'refused') OR (round != 0 AND round IN (SELECT round FROM bigbrotr.rounds WHERE status = 'unknown')))" < /dev/null)
echo "health changes from an unknown or refused round: $changed"
[ "$changed" = 0 ] || fail "$changed health changes came from an unknown or refused round"

# The judge: the health of every active relay after every round, computed again from checks and rounds alone.
sch --query "SELECT round, toUnixTimestamp64Milli(started), toUnixTimestamp64Milli(finished), toString(status)
  FROM bigbrotr.rounds WHERE finished >= $S ORDER BY round FORMAT TSV" < /dev/null > "$RUN_LOG/judge-rounds.tsv"
sch --query "SELECT relay, toString(type), toUnixTimestamp64Milli(at), ifNull(toUnixTimestamp64Milli(last_at), 0), round, method,
    toString(status), toString(reason), ifNull(http_status, 0), retry_after IS NOT NULL, host_sockets
  FROM bigbrotr.checks WHERE at >= $S AND relay != 0 AND type IN ('open', 'read', 'live') ORDER BY relay, at FORMAT TSV" \
  < /dev/null > "$RUN_LOG/judge-checks.tsv"
sch --query "SELECT relay, toUnixTimestamp64Milli(at), toString(to_state), toString(health), toString(round_outcome), round
  FROM bigbrotr.relay_state_log WHERE at >= $S - INTERVAL 7 DAY
  UNION ALL
  SELECT relay, toUnixTimestamp64Milli(max(at)), toString(argMax(to_state, at)), toString(argMax(health, at)),
         toString(argMax(round_outcome, at)), argMax(round, at)
  FROM bigbrotr.relay_state_log WHERE at < $S - INTERVAL 7 DAY GROUP BY relay
  ORDER BY 1, 2 FORMAT TSV" < /dev/null > "$RUN_LOG/judge-log.tsv"
python3 - "$start" "$RUN_LOG/judge-rounds.tsv" "$RUN_LOG/judge-checks.tsv" "$RUN_LOG/judge-log.tsv" <<'EOF' \
  || fail "relay_state_log differs from the health computed again from the checks rows"
# Rules of census.md#health-evidence, #refused and #life-cycle, read from the specification, not from product code:
# - a round is a rounds row with status ok; unknown rounds judge nothing and end the run of failed collect connections;
# - a census fresh connection (open + read of the round, method < 128): refused class -> refused; open ok and the REQ
#   answered (read ok, or a CLOSED other than rate-limited) -> answered; else failed; a refused or failed one is
#   limited when a live row overlaps the slice, and a failed HTTP 503 without Retry-After is limited while
#   host_sockets > 0 and the relay answered in the last 7 days (never with reason blocked-address);
# - collect connections (method >= 128) inside the slice, by `at`: a read that answered -> answered; a refused one ->
#   refused; three failed ones in a row (across rounds) -> one failed round; the live row of the slice turns a failed
#   or refused one into limited; a limited or answered round ends the run;
# - no fresh connection and a live row overlaps the slice -> answered;
# - health: answered -> up; failed: unknown or up -> flaky, the third failed round in a row -> down; in a row
#   (census.md#life-cycle, "In a row"): an answered or limited round, or a round stored as unknown, ends the run; a
#   refused round neither adds to it nor ends it; limited, refused, unknown -> no health change. Only `active` relays are judged; a change of state in
#   the log sets the health from the log.
# The judge starts on a relay when its logged health is unknown, up or down (no failed run to know), or at its first
# answered round. It compares its health after each round with the logged health after that round.
import sys, bisect
start = int(sys.argv[1])
rounds = [(int(r), int(s), int(f), st) for r, s, f, st in (l.rstrip("\n").split("\t") for l in open(sys.argv[2]))]
FAILED_READ = {"timeout", "protocol", "dns", "port-closed", "unreachable", "tls", "http", "blocked-address", "rate-limited"}
def refused(c):
    return c["st"] == "fail" and ((c["type"] == "open" and c["reason"] == "http" and (c["http"] in (429, 403) or (c["http"] == 503 and c["ra"])))
                                  or (c["type"] == "read" and c["reason"] == "rate-limited"))
def answered_read(c): return c["type"] == "read" and (c["st"] == "ok" or (c["st"] == "fail" and c["reason"] not in FAILED_READ))
def failed(c): return c["st"] == "fail" and not refused(c) and not answered_read(c)
def rows(path):
    cur, buf = None, []
    for line in open(path):
        f = line.rstrip("\n").split("\t")
        if f[0] != cur:
            if buf: yield cur, buf
            cur, buf = f[0], []
        buf.append(f)
    if buf: yield cur, buf
def judge(rid, checks, log):
    checks = [dict(type=f[1], at=int(f[2]), last=int(f[3]) or int(f[2]), round=int(f[4]), method=int(f[5]), st=f[6], reason=f[7],
                   http=int(f[8]), ra=f[9] == "1", hs=int(f[10])) for f in checks]
    log = [(int(f[1]), f[2], f[3], f[4], int(f[5])) for f in log]
    census = {}
    for c in checks:
        if c["method"] < 128 and c["type"] in ("open", "read"): census.setdefault(c["round"], []).append(c)
    coll = [c for c in checks if c["method"] >= 128 and c["type"] in ("open", "read")]
    coll_at = [c["at"] for c in coll]
    live = [c for c in checks if c["type"] == "live"]
    live_at = [c["at"] for c in live]
    health, state, synced, fails, crun, last_ans, li, bad, judged = "", "", False, 0, 0, None, 0, 0, 0
    for r, s, f, st in rounds:
        while li < len(log) and ((log[li][4] != 0 and log[li][4] <= r) or (log[li][4] == 0 and log[li][0] <= f)):
            if log[li][1] != state: health, synced = log[li][2], log[li][2] in ("unknown", "up", "down")
            state = log[li][1]; li += 1
        if st != "ok": crun = 0; fails = 0; continue   # a round stored as unknown ends the run toward down
        logged = log[li - 1][2] if li else ""
        if state != "active": continue
        lo = bisect.bisect_left(live_at, s - 3600000)
        lv = any(c["at"] <= f and c["last"] >= s for c in live[lo:bisect.bisect_right(live_at, f)])
        outs, fresh = [], False
        cen = census.get(r, [])
        op = next((c for c in cen if c["type"] == "open"), None)
        rd = next((c for c in cen if c["type"] == "read"), None)
        if op is not None and op["st"] in ("ok", "fail"):
            fresh = True
            if refused(op) or (rd and refused(rd)): o = "limited" if lv else "refused"
            elif op["st"] == "ok" and rd is not None and answered_read(rd): o = "answered"
            elif lv or (op["reason"] == "http" and op["http"] == 503 and not op["ra"] and op["hs"] > 0
                        and last_ans is not None and s - last_ans <= 7 * 86400000): o = "limited"
            else: o = "failed"
            outs.append((op["at"], o))
        for c in coll[bisect.bisect_left(coll_at, s):bisect.bisect_left(coll_at, f)]:
            fresh = True
            if answered_read(c): outs.append((c["at"], "answered"))
            elif refused(c): outs.append((c["at"], "limited" if lv else "refused"))
            elif failed(c):
                crun += 1
                if crun == 3: outs.append((c["at"], "limited" if lv else "failed")); crun = 0
        if not fresh and lv: outs.append((s, "answered"))
        for _, o in sorted(outs):
            if o == "answered": health, fails, crun, last_ans, synced = "up", 0, 0, f, True
            elif o == "limited": fails, crun = 0, 0
            elif o == "failed":
                fails += 1
                if health in ("unknown", "up", ""): health = "flaky"
                elif health == "flaky" and fails >= 3: health = "down"
        if synced and f >= start:
            judged += 1
            if health != logged:
                bad += 1
                if bad <= 3: print("  relay %s round %d: computed %s, logged %s" % (rid, r, health, logged))
    return bad, judged
logs = dict(rows(sys.argv[4]))
total_bad = total = 0
for rid, ck in rows(sys.argv[3]):
    b, n = judge(rid, ck, logs.get(rid, []))
    total_bad += b; total += n
print("relay_state_log against the health computed again from checks and rounds: %d of %d relay rounds differ" % (total_bad, total))
sys.exit(1 if total_bad or not total else 0)
EOF

sch --query "SELECT 'relay', max(n) FROM (SELECT relay, toStartOfHour(at, 'UTC') AS h, count() AS n FROM bigbrotr.checks
    WHERE type = 'open' AND relay != 0 AND at >= $S GROUP BY relay, h)
  UNION ALL
  SELECT 'host', max(n) FROM (SELECT host, toStartOfHour(at, 'UTC') AS h, count() AS n FROM bigbrotr.checks
    WHERE type = 'open' AND at >= $S GROUP BY host, h) FORMAT TSV" < /dev/null > "$RUN_LOG/conns-hour.tsv"
per_relay=$(awk '$1 == "relay" { print $2 }' "$RUN_LOG/conns-hour.tsv"); per_host=$(awk '$1 == "host" { print $2 }' "$RUN_LOG/conns-hour.tsv")
echo "new connections in the busiest UTC clock hour, from the open rows of checks: ${per_relay:-0} for one relay, ${per_host:-0} for one host"
[ "${per_relay:-0}" -le 12 ] || fail "a relay got ${per_relay} new connections in one hour, over 12"
[ "${per_host:-0}" -le 60 ] || fail "a host got ${per_host} new connections in one hour, over 60"

opens=$(sch --query "SELECT count() FROM bigbrotr.checks WHERE type = 'open' AND at >= $S" < /dev/null)
metric=$(awk '$3 != "x" { k = $2; if (k in v) { d = $3 - v[k]; s += (d >= 0 ? d : $3) } v[k] = $3 } END { printf "%.0f", s }' "$RUN_LOG/metrics.tsv")
echo "connections with no checks row: $((metric - opens)), counted from the metric bb_net_connections_opened_total of collect and census ($metric) less the open rows of checks since RUN_START ($opens); the CLI and the census HTTP requests write no checks row"
