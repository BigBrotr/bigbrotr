#!/bin/sh
# Is the record right while it runs? A run of collect and census on a stack that is up, with a second reader on five
# relays and one sample a minute; then the check of it. The pass values: docs/EXIT.md.
#   sh tests/acceptance/run.sh start LENGTH [FOLDER]   right after an install, under tmux or systemd-run
#   sh tests/acceptance/run.sh check LENGTH [FOLDER]   after it, before anything else changes the stack
# LENGTH is 65m, 12h, 72h, 7d. FOLDER is the install folder (default: staging). The run writes to run-LENGTH beside it.
# The stack collects every relay of the registry, or it has `memory = "3GB"` and `init --relays seeds:20`.
# COMMIT is the build that ran. From 6 h the check asks the memory rule, from 24 h the refusals of a day, from 7 days
# that each check of the census reached 1,500 relays and that no connection went to a stranger.
# Tools: docker, docker compose, jq, curl, python3, git, df, getent.
set -eu
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need docker "docker compose" jq curl python3 git df getent
mode=${1:-}; length=${2:-}
case $mode in start|check) ;; *) acc_fail "usage: run.sh start|check LENGTH [FOLDER]" ;; esac
seconds=$(seconds "$length") || exit 1
[ "$seconds" -ge 3900 ] || acc_fail "a run is at least 65 minutes"
staging "${3:-}"
RUN=$RUNS/run-$length
listen=3600; [ "$seconds" -lt 172800 ] || listen=86400   # the live oracle: the first hour, or the last 24 h

toml() {  # toml KEY: a dotted key of bigbrotr.toml, a list one item a line; nothing when it is absent
  python3 -c 'import sys, tomllib
t = tomllib.load(open(sys.argv[1], "rb"))
for k in sys.argv[2].split("."): t = t.get(k) if isinstance(t, dict) else None
print(*(t if isinstance(t, list) else [] if t is None else [t]), sep="\n")' "$DIR/bigbrotr.toml" "$1" || acc_fail "cannot read $1 of $DIR/bigbrotr.toml"
}
data() { sed -n 's/^BIGBROTR_DATA=//p' "$DIR/.env" | tail -n 1 | tr -d "\"'"; }
pid() { docker inspect -f '{{.State.Pid}}' "$(cid "$DIR" "$1")"; }
active() { pg "$DIR" "SELECT id FROM relay WHERE state = 'active'" | sort; }

# metric SERVICE NAME [SKIP]: the sum of a counter of a role on its internal port (docs/spec/deploy.md#services), less
# the lines whose labels match SKIP; null when it cannot be read.
metric() {
  port=9464; [ "$1" != census ] || port=9465
  ip=$(docker inspect -f '{{range .NetworkSettings.Networks}}{{.IPAddress}} {{end}}' "$(cid "$DIR" "$1")" | awk '{ print $1 }')
  { curl -fsS --max-time 10 --retry 2 "http://$ip:$port/metrics" 2> /dev/null || true; } | awk -v n="$2" -v skip="${3:-^$}" \
    '$1 == n || index($1, n "{") == 1 { seen = 1; if ($1 !~ skip) s += $NF } END { if (seen) printf "%.0f\n", s; else print "null" }'
}
status() {  # bigbrotr.status/1, at most three tries; {} when none gave it
  for _ in 1 2 3; do
    st=$(bb "$DIR" status --json 2> /dev/null) || true
    if echo "$st" | jq -e '.format == "bigbrotr.status/1"' > /dev/null 2>&1; then echo "$st"; return 0; fi
    sleep 3
  done
  echo '{}'
}
number() { x=$("$@" 2> /dev/null) || x=""; case $x in ''|*[!0-9.]*) echo null ;; *) echo "$x" ;; esac; }
largest() { ch "$DIR" "SELECT max(b) FROM (SELECT sum(bytes_on_disk) AS b FROM system.parts WHERE database = 'bigbrotr' AND active
  AND table IN (SELECT name FROM system.tables WHERE database = 'bigbrotr' AND storage_policy = 'record') GROUP BY table, partition_id)"; }
volume() { d=$(data); case $d in /*) ;; *) d="$DIR/${d#./}" ;; esac; df -B1 --output="$1" "$d/clickhouse" | tail -n 1 | tr -d ' '; }
received() { awk 'NR > 2 { sub(/:/, " "); if ($1 != "lo") s += $2 } END { if (NR > 2) printf "%.0f\n", s }' "/proc/$(pid collect)/net/dev"; }
memory() { cat "/sys/fs/cgroup/system.slice/docker-$(docker inspect -f '{{.Id}}' "$(cid "$DIR" collect)").scope/memory.current"; }

sample() {  # one line of status.jsonl (oracle/samples.py names its fields)
  t=$(date +%s)
  st=$(status)
  hb=$(metric collect bb_net_received_bytes_total 'method="live"'); ht=$(date +%s%3N); rx=$(number received)
  echo "$st" | jq -c --argjson t "$t" --argjson hb "$hb" --argjson ht "$ht" --argjson rx "$rx" --argjson mem "$(number memory)" \
    --argjson df "$(number volume avail)" --argjson size "$(number volume size)" --argjson part "$(number largest)" \
    --argjson cold "$(number pg "$DIR" "SELECT coalesce(sum(cold_bytes), 0) FROM relay_status")" \
    --argjson collect "$(metric collect bb_net_connections_opened_total)" --argjson census "$(metric census bb_net_connections_opened_total)" \
    '{t: $t, free: .disk.free_bytes, guard: .disk.history_guard_bytes, df: $df, size: $size, part: $part,
      dedupe: .roles.collect.ingest.dedupe_hit_share, repeated: .roles.collect.ingest.repeated_bodies_share,
      history: .roles.collect.relays.history, done: .roles.collect.relays.history_done, wanted: .roles.collect.governor.wanted,
      neck: .roles.collect.bottleneck, hb: $hb, ht: $ht, rx: $rx, mem: $mem, cold: $cold, collect: $collect, census: $census,
      alerts: [.alerts[]? | {name, fix}]}' >> "$RUN/status.jsonl"
  if ! echo "$st" | jq -e '.alerts[]? | select(.name == "HistoryCreditZero")' > /dev/null; then
    zero=0
  elif [ "$zero" = 0 ]; then
    { echo "--- $t"; bb "$DIR" status history || true; } >> "$RUN/credit.txt" 2>&1
    zero=1
  fi
}

# The addresses that a role may reach (docs/spec/security.md#outbound), but those of relays, which the check reads from
# the record: the networks of the stack, the DNS servers, and what the operator set for maintain, ClickHouse and cli.
allowed() {
  docker network ls -q --filter "label=com.docker.compose.project=$(docker inspect -f '{{index .Config.Labels "com.docker.compose.project"}}' "$(cid "$DIR" collect)")" \
    | xargs docker network inspect -f '{{range .IPAM.Config}}{{.Subnet}} {{end}}' | xargs -n 1 | sed 's/.*/* & stack/'
  awk '$1 == "nameserver" { print "*", $2, "dns" }' /etc/resolv.conf /run/systemd/resolve/resolv.conf 2> /dev/null || true
  { cat "$DIR/secrets/notify_url" "$DIR/secrets/heartbeat_url" 2> /dev/null || true; sed -n 's/^BIGBROTR_BACKUP_[A-Z_]*=//p' "$DIR/.env"; } \
    | sed -n 's|^["'\'']*https*://\([^/@]*@\)*\([^/:]*\).*|\2|p' | while read -r host; do
    getent ahosts "$host" | awk '{ print "maintain", $1, "operator"; print "clickhouse", $1, "operator" }' || true
  done
}

if [ "$mode" = start ]; then
  same_build "$DIR" collect census
  if [ -s "$RUN/RUN_START" ] && [ ! -e "$RUN/RUN_END" ]; then
    [ $(($(date +%s%3N) - $(cat "$RUN/RUN_START"))) -gt $((seconds * 1000 + 900000)) ] || acc_fail "a run of $length goes on in $RUN: remove its RUN_START to end it"
  fi
  rm -rf "$RUN"; mkdir -p "$RUN"
  sha > "$RUN/commit"
  start=$(date +%s%3N); echo "$start" > "$RUN/RUN_START"
  t0=$((start / 1000)); end=$((t0 + seconds))
  # Another install removes RUN_START, and the run ends.
  going() { [ "$(date +%s)" -lt "$end" ] && [ "$(cat "$RUN/RUN_START" 2> /dev/null)" = "$start" ]; }
  # shellcheck disable=SC2046 # the names are words
  run_marks "$RUN" "$DIR" $(cd "$DIR" && docker compose ps --services --status running)
  active > "$RUN/active.start"
  # audit.sh judges the relays that had NIP-77 when the run began.
  pg "$DIR" "SELECT r.id FROM relay AS r JOIN relay_status AS s ON s.relay = r.id WHERE r.state = 'active' AND s.class = 'nip77' ORDER BY 1" \
    > "$RUN/nip77-start.txt" || acc_fail "the relays with NIP-77 cannot be read"
  { cp config/tracer-relays.txt "$RUN/relays.txt"; toml collect.relays | grep '^wss*://' > "$RUN/list.txt" && cp "$RUN/list.txt" "$RUN/relays.txt"; } || true
  [ "$(grep -c '^wss*://' "$RUN/relays.txt")" -ge 5 ] || acc_fail "$RUN/relays.txt has fewer than five relays for the live oracle"

  (  # the governor row, written every 10 s and read every 2 s. psql ends by itself after 300 reads: one whose client a
     # timeout killed reads on in the container and holds its connection
    while going; do
      printf '%s\n\\watch i=2 c=300\n' "SELECT extract(epoch FROM clock_timestamp())::bigint, (extract(epoch FROM at) * 1000)::bigint, credit, cap FROM governor" \
        | (cd "$DIR" && timeout 900 docker compose exec -T postgres psql -U bigbrotr -d bigbrotr -At -F ' ') >> "$RUN/credit.tsv" 2>> "$RUN/credit.err" || true
    done
  ) &
  if [ "$seconds" -ge 604800 ]; then
    (  # where each role went; a connection that closed stays in the table for a minute
      n=0
      while going; do
        [ $((n % 180)) != 0 ] || { allowed; cat "$RUN/known.tsv" 2> /dev/null || true; } | sort -u > "$RUN/known.new"
        [ ! -s "$RUN/known.new" ] || mv "$RUN/known.new" "$RUN/known.tsv"
        { cat "$RUN/outbound.tsv" 2> /dev/null || true
          while read -r v _; do python3 "$ORACLE/samples.py" destinations "$v" "$(pid "$v")" || true; done < "$RUN/restarts"
        } | sort -u > "$RUN/outbound.new" && mv "$RUN/outbound.new" "$RUN/outbound.tsv"
        n=$((n + 1)); sleep 20
      done
    ) 2>> "$RUN/outbound.err" &
  fi
  zero=0; heard=0
  while going; do
    if [ $heard = 0 ] && { [ "$listen" = 3600 ] || [ "$(date +%s)" -ge $((end - listen)) ]; }; then
      heard=1
      python3 "$ORACLE/oracle.py" listen --relays "$RUN/relays.txt" --count 5 --seconds "$listen" --out "$RUN/oracle" > "$RUN/oracle.out" 2>&1 &
    fi
    sample
    now=$(date +%s); sleep $((60 - (now - t0) % 60))
  done
  [ "$(cat "$RUN/RUN_START" 2> /dev/null)" = "$start" ] || { pkill -P $$ || true; acc_fail "$RUN/RUN_START is gone or of another run: this run ends with no result"; }
  date +%s%3N > "$RUN/RUN_END.new"
  active > "$RUN/active.end"
  pg "$DIR" "SELECT alert, state, coalesce(since::text, '-') FROM alert_state WHERE alert != 'heartbeat' AND (state = 'firing'
             OR since >= to_timestamp($start / 1000.0) OR resolved_at >= to_timestamp($start / 1000.0)) ORDER BY alert" > "$RUN/alert_state.end"
  wait
  mv "$RUN/RUN_END.new" "$RUN/RUN_END"
  echo "$ACC_NAME: the run of $length ended; now: COMMIT=$(cat "$RUN/commit") sh tests/acceptance/run.sh check $length${3:+ $3}"
  exit 0
fi

[ "$mode" = check ] || acc_fail "usage: run.sh start|check LENGTH [FOLDER]"
for f in RUN_START RUN_END commit status.jsonl credit.tsv active.start; do
  [ -s "$RUN/$f" ] || acc_fail "no $RUN/$f: the run did not start, or did not end"
done
start=$(cat "$RUN/RUN_START"); end=$(cat "$RUN/RUN_END")
[ "$(cat "$RUN/commit")" = "$(sha)" ] || acc_fail "the run is of the build $(cat "$RUN/commit"), not of $(sha): name it with COMMIT"
T0="fromUnixTimestamp64Milli(toInt64($start))"; T1="fromUnixTimestamp64Milli(toInt64($end))"
P0="to_timestamp($start / 1000.0)"; P1="to_timestamp($end / 1000.0)"
no_oom "$RUN" "$DIR"
no_insert_rejected "$RUN" "$DIR"

echo "== the setup"
if [ "$(toml resources.memory)" = 3GB ]; then
  want=$(git show "$(sha):config/seeds.txt" | grep -oE '^wss?://[^[:space:]#]+' | grep -v '\.onion' | head -n 20 | tr '[:upper:]' '[:lower:]' | sed 's:/*$::')
  check "$(echo "$want" | grep -c .)" == 20 "clearnet relays at the head of config/seeds.txt"
  [ "$(toml collect.relays | tr '[:upper:]' '[:lower:]' | sed 's:/*$::')" = "$want" ] || acc_fail "at 3 GB [collect] relays is not the first 20 clearnet lines of config/seeds.txt in their order"
else
  got=$(toml collect.relays) || exit 1
  [ "${got:-discovered}" = discovered ] || acc_fail "[collect] relays is not \"discovered\": the run is on every relay"
fi

echo "== the record"
# The relays of the run; the span may end after it, which shows as well that collect ran to its end.
ch "$DIR" "SELECT relay, toUnixTimestamp64Milli(min(fs)), toUnixTimestamp64Milli(max(fs)), countIf(fs < $T1)
  FROM (SELECT relay, min(first_seen) AS fs FROM bigbrotr.sightings WHERE src = 0
        GROUP BY created_at, id, relay, method HAVING fs >= $T0) GROUP BY relay SETTINGS optimize_aggregation_in_order = 1 FORMAT TSV" > "$RUN/sighted.tsv" \
  || acc_fail "the sightings of the run cannot be read"
span=$(awk '{ if (NR == 1 || $2 < a) a = $2; if ($3 > b) b = $3 } END { printf "%d", (b - a) / 1000 }' "$RUN/sighted.tsv")
check "$span" ">=" $((seconds > 3900 ? seconds : 3600)) "seconds from the first to the last sighting of the run"
all=$(grep -c . "$RUN/active.start" || true)
awk '$4 > 0 { print $1 }' "$RUN/sighted.tsv" | sort > "$RUN/sighted.txt"
hit=$(comm -12 "$RUN/active.start" "$RUN/sighted.txt" | grep -c . || true)
echo "$hit of the $all relays active at the start have sightings of the run ($(comm -12 "$RUN/active.end" "$RUN/sighted.txt" | grep -c . || true) of the $(grep -c . "$RUN/active.end" || true) active at the end); span $span s"
check "$all" ">" 0 "active relays at the start"
check $((hit * 1000 / all)) ">=" 900 "per mille of the active relays with sightings of the run"
# The first hour alone: a count of distinct ids over days takes tens of GB.
m=$(ch "$DIR" "SELECT uniqExact(id), count() FROM (SELECT id, min(first_seen) AS fs FROM bigbrotr.sightings WHERE src = 0
  GROUP BY created_at, id, relay, method HAVING fs >= $T0 AND fs < $T0 + INTERVAL 1 HOUR)
  SETTINGS optimize_aggregation_in_order = 1 FORMAT TSV") || acc_fail "the first hour cannot be read"
read -r events sightings <<END
$m
END
check "$events" ">=" 1000 "events of the first hour"
check "$sightings" ">=" "$events" "sightings of the first hour, against its events"

# doctor reads the stored result of each closed insert day, which maintain writes after 00:15 UTC, so wait for it; with
# --full it counts every partition itself.
full=""; [ "$seconds" -lt 172800 ] || full=--full
last=$(date -u -d "@$((end / 1000))" +%Y%m%d); today=$(date -u +%Y%m%d)
[ "$last" -lt "$today" ] || last=$(date -u -d "yesterday" +%Y%m%d)
i=0
while :; do
  # shellcheck disable=SC2086 # the flag is a word or nothing
  bb "$DIR" doctor $full --json > "$RUN/doctor.json" 2> /dev/null || true
  jq -e '.format == "bigbrotr.doctor/1"' "$RUN/doctor.json" > /dev/null || acc_fail "doctor --json printed no bigbrotr.doctor/1"
  if [ -n "$full" ] || [ "$last" -lt "$(date -u -d "@$((start / 1000))" +%Y%m%d)" ]; then break; fi
  [ "$(jq -r '.invariants_checked_to // "0" | gsub("-"; "")' "$RUN/doctor.json")" -lt "$last" ] || break
  i=$((i + 1)); [ $i -le 60 ] || acc_fail "maintain has not checked the insert day $last of the run after 30 min"
  sleep 30
done
jq -e '.invariants | has("sightings_without_event") and has("events_without_sighting") and ([.[]] | add) == 0' "$RUN/doctor.json" > /dev/null \
  || acc_fail "doctor: an invariant is not 0: $(jq -c .invariants "$RUN/doctor.json")"

echo "== the live oracle"
[ "$(jq '.relays | length' "$RUN/oracle/done" 2> /dev/null || echo 0)" = 5 ] || acc_fail "the live oracle did not end on five relays ($RUN/oracle.out)"
[ "$listen" = 3600 ] || check "$(jq .start_ms "$RUN/oracle/done")" ">=" $((start + (seconds - 86401) * 1000)) "start of the live oracle: the last 24 h"
python3 "$ORACLE/oracle.py" check-live --log "$RUN/oracle" --min-covered 0.9 --min-relays 5 --min-seconds $((listen - 60)) || acc_fail "the live oracle"

echo "== the samples"
python3 "$ORACLE/samples.py" judge "$RUN" "$start" "$seconds" "$DIR/bigbrotr.toml" || acc_fail "a sample of the run ($RUN/status.jsonl, credit.tsv)"
status | jq -e '.roles.collect.ingest | .dedupe_hit_share >= 0.99 and .repeated_bodies_share <= 0.01' > /dev/null \
  || acc_fail "at the check: copies resolved in RAM under 99% or repeated bodies over 1%"
git show "$(sha):docs/spec/flow.md" > "$RUN/flow.md"
python3 "$ORACLE/samples.py" alerts "$RUN" "$RUN/flow.md" || acc_fail "an alert with no fix"

echo "== the census"
unknown=$(ch "$DIR" "SELECT arrayStringConcat(groupArray(toString(round)), ',') FROM bigbrotr.rounds
  WHERE status = 'unknown' AND started >= $T0 - INTERVAL 1 DAY AND started < $T1") || acc_fail "the rounds cannot be read"
n=$(pg "$DIR" "SELECT count(*) FROM (SELECT at, from_state, to_state, health, round_outcome, round,
    lag(health) OVER (PARTITION BY relay ORDER BY at) AS before, row_number() OVER (PARTITION BY relay ORDER BY at) AS k FROM relay_state_log) AS l
  WHERE at >= $P0 AND at < $P1 AND k > 1 AND from_state IS NOT DISTINCT FROM to_state AND health IS DISTINCT FROM before
    AND (round_outcome IN ('unknown', 'refused') OR round = ANY('{$unknown}'::integer[]))") || acc_fail "relay_state_log cannot be read"
check "$n" == 0 "health changes from an unknown or refused round"
python3 "$ORACLE/oracle.py" check-states --run "$RUN" || acc_fail "relay_state_log is not what the checks give"
echo "rows of relay_state_log in the run: $(pg "$DIR" "SELECT count(*) FROM relay_state_log WHERE at >= $P0 AND at < $P1") in PostgreSQL, $(
  ch "$DIR" "SELECT count() FROM (SELECT DISTINCT relay, at FROM bigbrotr.relay_state_log WHERE at >= $T0 AND at < $T1)") in its copy"
check "$(pg "$DIR" "SELECT count(*) FROM own_events WHERE kind = 30078")" == 0 "events of the write probe in own_events"

# budget KIND STEP WHERE: the most new connections that reached one relay (or host) in any stretch of time, less one
# for each STEP seconds of it (docs/spec/collect.md#limits): the budget is 12 with 300 s for a relay and 60 with 60 s
# for a host, and the rule lets either have two more. 5 s are the time between the budget and the time of the row.
# A dial that reached nothing is said apart: some are given back, and the rows do not say which. Rows of `open` name
# the address that answered; the other checks have the reason alone.
LOST="((type = 'open' AND status != 'ok' AND ip IS NULL AND tls_ms IS NULL AND upgrade_ms IS NULL) OR (type != 'open' AND reason IN ('dns', 'no-name', 'port-closed', 'unreachable')))"
budget() {
  ch "$DIR" "SELECT ceil(over - 5 / $2), '$1 ' || id || ' at ' || toString(toDateTime(t, 'UTC')) FROM (
      SELECT id, t, n - t / $2 - min(n - t / $2) OVER (PARTITION BY id ORDER BY n ROWS UNBOUNDED PRECEDING) + 1 AS over FROM (
        SELECT toString($1) AS id, toUnixTimestamp64Milli(at) / 1000 AS t, row_number() OVER (PARTITION BY $1 ORDER BY at) AS n
        FROM bigbrotr.checks WHERE $3 AND NOT $LOST)) ORDER BY over DESC, id LIMIT 1 FORMAT TSV"
}
# The checks that dial, of both writers. An unknown row did dial; `skip` and `blocked-address` did not.
dialled="status != 'skip' AND reason != 'blocked-address' AND at >= $T0 AND at < $T1"
relay="type IN ('open', 'nip11', 'write', 'stored', 'retained') AND relay != 0 AND $dialled"
host="(type IN ('open', 'nip11', 'write', 'stored', 'retained') OR type = 'ssl') AND $dialled"
for w in "relay|300|14|$relay" "host|60|62|$host"; do
  IFS='|' read -r kind step most where <<END
$w
END
  top=$(budget "$kind" "$step" "$where") || acc_fail "the checks that dial cannot be read"
  echo "new connections in any stretch, less one for each $step s, the fullest $kind: $top"
  check "$(echo "$top" | cut -f1)" "<=" "$most" "new connections that reached one $kind, less one for each $step s"
done
echo "the most dials in an hour that reached nothing: $(ch "$DIR" "SELECT max(c), argMax(relay, c) FROM (SELECT relay,
  count() OVER (PARTITION BY relay ORDER BY toUnixTimestamp(at) RANGE BETWEEN 3599 PRECEDING AND CURRENT ROW) AS c
  FROM bigbrotr.checks WHERE $relay AND $LOST) FORMAT TSV" | sed 's/\t/, to relay /')"
echo "checks that dialled, to compare with the connections opened above; the rest wrote no row: $(ch "$DIR" "SELECT count() FROM bigbrotr.checks WHERE $host")"

echo "== refusals and sessions, per family"
# An attempt is an `open` row that dialled; the refused class: docs/spec/census.md#refused.
ch "$DIR" "SELECT 0, r.url, toString(toDate(c.at)), countIf(c.type = 'open' AND c.status NOT IN ('skip', 'unknown') AND c.reason != 'blocked-address'),
    countIf((c.type = 'open' AND c.status = 'fail' AND c.reason = 'http'
             AND (coalesce(c.http_status, 0) IN (429, 403) OR (coalesce(c.http_status, 0) = 503 AND c.retry_after IS NOT NULL)))
            OR (c.type = 'read' AND c.status = 'fail' AND c.reason = 'rate-limited'))
  FROM bigbrotr.checks AS c INNER JOIN (SELECT id, any(url) AS url FROM bigbrotr.relays GROUP BY id) AS r ON r.id = c.relay
  WHERE c.at >= $T0 AND c.at < $T1 AND c.relay != 0 AND c.type IN ('open', 'read') GROUP BY r.url, toDate(c.at)" > "$RUN/refusals.tsv" \
  || acc_fail "the refusals cannot be read"
[ -s "$RUN/refusals.tsv" ] || acc_fail "the run has no row of checks"
if ! python3 "$ORACLE/oracle.py" refusal --samples "$RUN/refusals.tsv" --share 0.10 --relays 0.05; then
  [ "$seconds" -lt 86400 ] || acc_fail "over 5% of the relays refused more than 10% of the attempts of a day"
  echo "(not judged under a day)"
fi
families() {  # families TEXT: the URLs of stdin, counted per family
  python3 "$ORACLE/oracle.py" software > "$RUN/families.txt" || acc_fail "the families cannot be read"
  awk -v text="$1" 'NF > 1 { n[$2]++ } END { for (f in n) printf "  %s: %s %d\n", text, f, n[f] }' "$RUN/families.txt" | sort
}
pg "$DIR" "SELECT r.url FROM relay_status AS s JOIN relay AS r ON r.id = s.relay WHERE s.refused_until >= $P0" | families "hosts paused"
pg "$DIR" "SELECT r.url FROM relay_status AS s JOIN relay AS r ON r.id = s.relay WHERE s.broad_filters_refused" | families "broad filters refused"
ch "$DIR" "SELECT r.url, count(), countIf(s.status = 'refused'), countIf(s.status = 'inconsistent')
  FROM bigbrotr.sessions AS s FINAL INNER JOIN (SELECT id, any(url) AS url FROM bigbrotr.relays GROUP BY id) AS r ON r.id = s.relay
  WHERE s.started >= $T0 AND s.started < $T1 GROUP BY r.url" > "$RUN/sessions.tsv" || acc_fail "the sessions cannot be read"
cut -f1 "$RUN/sessions.tsv" | python3 "$ORACLE/oracle.py" software > "$RUN/sessions-family.txt" || acc_fail "the families cannot be read"
awk -F '\t' 'NR == FNR { split($0, w, "  "); fam[w[1]] = w[2]; next } { f = ($1 in fam) ? fam[$1] : "unknown"; n[f] += $2; r[f] += $3; i[f] += $4 }
  END { for (f in n) printf "  sessions: %s %d, refused %.2f%%, inconsistent %.2f%%\n", f, n[f], 100 * r[f] / n[f], 100 * i[f] / n[f] }' \
  "$RUN/sessions-family.txt" "$RUN/sessions.tsv" | sort
echo "bytes of sessions a day: $(ch "$DIR" "SELECT formatReadableSize((SELECT sum(bytes_on_disk) FROM system.parts WHERE database = 'bigbrotr' AND table = 'sessions' AND active)
  * (SELECT countIf(started >= $T0 AND started < $T1) / greatest(count(), 1) FROM bigbrotr.sessions) * 86400 / $seconds)")"

if [ "$seconds" -ge 604800 ]; then
  echo "== each check of the census on at least 1,500 relays"
  # A check of a host counts for each measured relay of the host. net and geo run when an address is new, so for them
  # the newest row of each address that the relay had in the run counts, whenever it was written.
  ch "$DIR" "WITH measured AS (SELECT relay FROM bigbrotr.checks WHERE method < 128 AND type = 'open' AND relay != 0 AND at >= $T0 AND at < $T1)
    SELECT type, uniqExact(rid) FROM (
      SELECT toString(type) AS type, relay AS rid FROM bigbrotr.checks
      WHERE method < 128 AND relay != 0 AND at >= $T0 AND at < $T1 AND status IN ('ok', 'fail')
      UNION ALL
      SELECT c.type, r.id FROM (SELECT DISTINCT toString(type) AS type, host FROM bigbrotr.checks
          WHERE method < 128 AND relay = 0 AND type NOT IN ('net', 'geo') AND at >= $T0 AND at < $T1 AND status IN ('ok', 'fail')) AS c
      INNER JOIN (SELECT id, any(host) AS host FROM bigbrotr.relays WHERE id IN measured GROUP BY id) AS r ON r.host = c.host)
    GROUP BY type
    UNION ALL
    SELECT t, countIf(n_ok = n_ip) FROM (
      SELECT k.t AS t, u.relay AS relay, count() AS n_ip, countIf(l.ok = 1) AS n_ok
      FROM (SELECT DISTINCT relay, ip FROM bigbrotr.checks
            WHERE method < 128 AND type = 'open' AND relay != 0 AND at >= $T0 AND at < $T1 AND ip IS NOT NULL) AS u
      CROSS JOIN (SELECT arrayJoin(['net', 'geo']) AS t) AS k
      LEFT JOIN (SELECT toString(type) AS t, ip, toUInt8(toString(argMax(status, at)) IN ('ok', 'fail')) AS ok
                 FROM bigbrotr.checks WHERE method < 128 AND type IN ('net', 'geo') AND ip IS NOT NULL GROUP BY type, ip) AS l ON l.t = k.t AND l.ip = u.ip
      GROUP BY k.t, u.relay) GROUP BY t FORMAT TSV" > "$RUN/census.tsv" || acc_fail "the checks of the census cannot be read"
  kinds="open read nip11 http dns ssl net geo"
  [ "$(toml census.write_probe)" != True ] || kinds="$kinds write stored retained"
  for t in $kinds; do
    n=$(awk -v t="$t" '$1 == t { print $2 }' "$RUN/census.tsv")
    echo "$t: ${n:-0} relays"
    check "${n:-0}" ">=" 1500 "relays with an ok or fail of the check $t (net and geo need their databases)"
  done

  echo "== no connection to a stranger"
  { [ -s "$RUN/outbound.tsv" ] && [ -s "$RUN/known.tsv" ]; } || acc_fail "no $RUN/outbound.tsv and known.tsv ($RUN/outbound.err)"
  ch "$DIR" "SELECT DISTINCT toString(arrayJoin(arrayConcat(arrayMap(x -> toString(x), a), arrayMap(x -> toString(x), aaaa),
      if(ip IS NULL, [], [replaceRegexpOne(toString(assumeNotNull(ip)), '^::ffff:', '')]))))
    FROM bigbrotr.checks WHERE at >= $T0 - INTERVAL 2 DAY AND at < $T1 AND type IN ('dns', 'open')" \
    | awk '{ print "collect", $1, "relay"; print "census", $1, "relay" }' >> "$RUN/known.tsv" || acc_fail "the addresses of the relays cannot be read"
  python3 "$ORACLE/samples.py" outbound "$RUN" || acc_fail "a role reached an address that is no relay, no engine and nothing the operator set (docs/spec/security.md#outbound)"
fi

if [ "$seconds" -lt 86400 ]; then
  echo "== each stored event again, its id and its signature"
  n=$(jq -e .data.events "$RUN/doctor.json") || acc_fail "doctor gives no count of events"
  bb "$DIR" scrub --json > "$RUN/scrub.json" || true
  jq -e --argjson n "$n" '.checked >= $n and $n > 0 and .bad == 0' "$RUN/scrub.json" > /dev/null || acc_fail "scrub: $(cat "$RUN/scrub.json"), for $n events"
fi
echo "$ACC_NAME: the run of $length on $(cat "$RUN/commit") passes"
