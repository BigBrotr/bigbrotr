#!/bin/sh
# v1.0 exit, rows 2 and 3 of docs/EXIT.md#v1.0: 7 days of collect and census on every relay of the registry, on the
# staging stack (project bigbrotr-staging; the run replaces the soak for its time). Its install folder is the folder of
# that Compose project (the label com.docker.compose.project.working_dir of its collect container); lib.sh reads the
# engines through it (ch, pg: its secrets/ch_admin) and runs the product through its wrapper (bb). Two modes:
#   sh tests/acceptance/v1.0-run7d.sh start   when the run starts, under tmux or systemd-run. It writes RUN_COMMIT (the
#                                             label org.opencontainers.image.revision of the image of collect),
#                                             RUN_START (Unix ms), the container Id and raw StartedAt of collect
#                                             and clickhouse (run_marks) and nip77-start.txt (the relays active with NIP-77 at the
#                                             start, for v1.0-audit.sh) into $RUN_LOG. Then for 7 days: the governor
#                                             row every 2 s from one psql session (credit.tsv: the sample time, the
#                                             tick time, credit and cap); each minute from RUN_START the collect cgroup
#                                             memory (memory.tsv: memory.current read from the host,
#                                             /sys/fs/cgroup/system.slice/docker-<id>.scope/, as no_oom does; the image
#                                             has no shell and no cat; the container id is looked up at each sample),
#                                             the bytes received by its network namespace (rx.tsv: every interface but
#                                             lo in /proc/<pid>/net/dev, read from the host),
#                                             the free bytes of the file system of BIGBROTR_DATA/clickhouse from the
#                                             host (disk.tsv, df), one status/1 sample (shares.tsv: the two ingest
#                                             shares; status.tsv: free disk, history guard, history work left,
#                                             bottleneck; alerts.tsv: the open alerts with their fix), the text of
#                                             `status history` when HistoryCreditZero starts to fire (credit.txt);
#                                             every 10 minutes the counter bb_net_connections_opened_total of collect
#                                             and census (metrics.tsv); and for the last 24 h the live oracle on the
#                                             first 5 tracer relays
#   sh tests/acceptance/v1.0-run7d.sh         the check, after the run and before the soak takes the stack back
# The check counts only what was written since RUN_START, with its own SQL. Pass values (start values unless the spec
# fixes them; the words of docs/EXIT.md "Runs"):
# Row 2 (row 1 of the table, with these changes):
# - the run is on the final build (docs/EXIT.md#early-proofs): RUN_COMMIT is an ancestor of the commit under test with
#   the same record path (run_commit), and no path that goes into the image or its deployment (IMAGE_PATHS below:
#   crates, migrations, Cargo files, the toolchain, Dockerfile, deploy, config, compose.yaml) changed between them; a
#   harness (tests/load, gates) or a workflow is not the build;
# - the setup: every relay of the registry, so `[collect] relays` of the staging bigbrotr.toml is "discovered" (or
#   absent: the default, docs/spec/config.md);
# - span >= 604800 s (the 7 days of the run); the relays with sightings in the run ([RUN_START, RUN_START + 7 days))
#   that are `active` now are at least 90% of the `active` relays of the registry; every invariant of doctor/1 is 0, from `doctor --full --json` (it
#   sweeps every partition again; plain doctor reads the stored day results, docs/spec/cli.md#doctor);
# - copies resolved in RAM >= 99% and repeated bodies <= 1% (status/1 `ingest`) in every sample, one each minute from
#   RUN_START to the end of the run;
# - oom_kill 0 for collect and clickhouse (no_oom); no InsertRejected (no_insert_rejected);
#   RestartCount is no mark: Docker sets it to 0 on `docker restart`, on a stop and start and on a daemon restart, and
#   the cgroup of a start after an OOM kill of the main process reads 0 again; the run does not read `docker events`
#   either (the daemon keeps only its last 256 events). The marks of docs/EXIT.md#runs see every OOM kill;
# - collector memory: mean of the last hour <= 1.1 x mean of hour 3, and mean of day 7 <= 1.1 x mean of day 2;
# - the live oracle on 5 relays (done.relays holds 5) for the last 24 h as v0.1 row 2: its log started at or after
#   RUN_START + 6 days, ran >= 86340 s, 0 missing, 0 found only by another method, covered >= 90%;
# - each HistoryCreditZero printed with the `status history` text (the text must exist when alert_state shows that
#   it fired since RUN_START); each fired alert printed with its `fix` from the minute samples, and each alert that
#   alert_state shows as fired since RUN_START but no sample caught, with its documentation anchor (its cause goes into
#   the Close comment). Limit: alert_state keeps one row per alert, so a script cannot count firings; once credit.txt
#   holds one text, a second HistoryCreditZero that starts and ends between two minute samples has no text of its own;
# - refusal: relays with refusals in more than 10% of their connection attempts on a day at most 5% of the relays of
#   the run, judged over all relays and reported per family, from the `checks` rows (as v1.0-run72h.sh: an attempt
#   is an `open` row that dialed, so not status `skip` or `unknown` and not reason `blocked-address`);
# - credit settles within 5 min inside 25% (docs/spec/flow.md#credit-settles): in each window of 3,600 s from
#   RUN_START, the credit of each 10 s governor tick after the first 300 s of the window lies within +-25% of the
#   median of those ticks: the largest |tick - median| / median over the windows is at most 0.25. Coverage: the
#   ticks seen (the governor `at` of the samples, one sample every 2 s) start within 60 s of RUN_START, end within 60 s
#   of the end, and no two ticks seen are more than 60 s apart (a late tick or a short stop of the sampler is no
#   failure of the row; the check prints the first 20 gaps over 15 s, holes over 60 s marked);
# - free disk above the history guard: in every minute sample, disk.free_bytes of status/1 and the free bytes that the
#   host gives for the file system of BIGBROTR_DATA/clickhouse (disk.tsv, df) are both above disk.history_guard_bytes;
# - history at least 90% of `bandwidth` while work is left, else `roles.collect.bottleneck` names a stage
#   (docs/spec/flow.md#status): every status sample has the fields relays.history, relays.history_done,
#   governor.wanted and bottleneck. A sample has work left when relays.history_done is below relays.history or
#   governor.wanted is above 0; a sample with work left whose bottleneck is a stage (not none, not bandwidth) passes. A
#   stretch is a run of samples with work left and no stage named, with no gap over 90 s; it lasts from its first
#   sample to 60 s after its last. Every stretch is judged, whatever its length: the bytes of the req and neg sessions
#   inside it (each session's bytes spread evenly over its time from started to ended) / its length >= 0.9 x
#   `[resources] bandwidth` of the staging bigbrotr.toml (default "5MB/s", docs/spec/config.md). A session still open
#   has no bytes yet (its row is written at open), so the check first waits, at most 3,600 s, until every req or neg
#   session that started before the end of the run has ended. The session bytes are the product's own number, so the
#   check compares them with the host: for every stretch, the bytes of the ended sessions that overlap it are at most
#   the bytes the collect container received (rx.tsv) from the first start to the last end of those sessions, and so
#   are the bytes of all of them over the run (rx bytes hold live traffic and TLS too, so they are an upper bound).
#   A stretch that fails while a session still open overlaps it cannot be judged: the row fails and names the session
#   (run the check again when it has ended), so a hung session never hides a stretch. The check prints the time with work left, the time judged and each failing stretch;
# - reported: the shares of refused and inconsistent sessions and the broad-filter flags per family, `sessions` bytes
#   per day (as v1.0-run72h.sh).
# Row 3 (the census part, census.md#exit-tests):
# - every check of the census (open, read, nip11, http, dns, ssl, net, geo; write, stored and retained when the write
#   probe is on: `[census] write_probe = true` in the staging bigbrotr.toml, which needs the owner's consent,
#   docs/spec/config.md; net and geo need only `asn_database` and `geo_database`, so they are always asked) runs on at
#   least 1,500 relays. The relays the census measured in the run: those with a census `open` row (method < 128) since
#   RUN_START; so aliases and blocked relays of a host do not count. A relay or host check (open, read, nip11, http,
#   write, stored, retained; dns, ssl) counts for a relay when it has a census row with status ok or fail since
#   RUN_START (a host check for each measured relay of its host). `net` and `geo` run only when an address is first
#   seen or the database edition changes (census.md#checks), so on a stack that ran before few run in the 7 days: they
#   count for a relay when, for each address its census `open` rows used in the run, the newest census `net` (or `geo`)
#   row of that address, at any time, has status ok or fail. This follows the row text proposed to the lead (EXIT.md
#   v1.0 row 3: "for net and geo, the newest row of each address the run used, at any time"); a `skip` or `unknown`
#   row is a check that did not run;
# - no health change from an unknown or refused round: 0 rows of relay_state_log (PostgreSQL) since RUN_START that
#   keep the relay `active` (from and to `active`), whose round outcome is unknown or refused, or whose round is
#   stored as unknown in `rounds`, with a health other than the row before;
# - relay_state_log equals the state computed again from the `checks` and `rounds` rows by the rules of
#   census.md#health-evidence, #refusals and #life-cycle (the judge below, no product code): after each round since
#   RUN_START, the computed state, health and round outcome equal those of the newest log row; 0 rounds differ;
# - new connections per UTC clock hour from `checks` (both writers) at most 12 per relay and 60 per host. What counts
#   is what census.md#pace step 2 and collect.md#limits put in the connection budget, "every census connection and
#   HTTP request", "new connections and NIP-11 GETs": per relay the rows of the checks that dial, `open`, `nip11`,
#   `write`, `stored` (a second connection) and `retained` (a new connection, census.md#write-probe); per host those
#   rows of its relays plus `ssl` (one TLS handshake to the host and port). `read` and `http` use the `open` socket,
#   `dns`, `net`, `geo` and `live` open no connection to the relay. A row that made no connection is not counted:
#   status `skip` (the check did not run: a paused host, census.md#pace) and reason `blocked-address` (the dial guard
#   refused the address). A row stored as `unknown` is counted: the census keeps the dials of a round that failed the
#   canary as `unknown` (census.md#canary), so leaving them out would count fewer connections than were made;
# - connections that write no `checks` row: the growth of bb_net_connections_opened_total (collect and census) less
#   the checks rows since RUN_START that dial, printed and said so.
# Tools: docker compose, jq, python3, curl.
set -eu
ACC_NAME=v1.0-run7d
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need "docker compose" jq python3 curl
P=bigbrotr-staging
RUN_LOG=/data/staging/run7d
export RUN_LOG
ORACLE=tests/acceptance/oracle/oracle.py
DAY=86400
RUN_S=$((7 * DAY))
# The paths that go into the image or its deployment: "the final build" of docs/EXIT.md#early-proofs for row 2.
IMAGE_PATHS="crates design/study/system design/brand/png/social-card.png migrations Cargo.toml Cargo.lock rust-toolchain.toml Dockerfile deploy config compose.yaml"
fail() { acc_fail "$@"; }

# stack_dir: the install folder of the project $P; `docker compose` in it must reach the same project.
stack_dir() {
  c=$(docker compose -p "$P" ps -q collect 2> /dev/null | head -n 1)
  [ -n "$c" ] || acc_fail "no collect service in the Compose project $P: the staging stack is not up"
  d=$(docker inspect -f '{{index .Config.Labels "com.docker.compose.project.working_dir"}}' "$c")
  { [ -d "$d" ] && [ -s "$d/secrets/ch_admin" ]; } || acc_fail "the install folder '$d' of $P has no secrets/ch_admin"
  [ "$(cd "$d" && docker compose ps -q collect 2> /dev/null | head -n 1)" = "$c" ] \
    || acc_fail "docker compose in $d does not reach the project $P: set COMPOSE_PROJECT_NAME=$P in its .env"
  echo "$d"
}
cid() { (cd "$DIR" && docker compose ps -q "$1" | head -n 1); }
# mem_now: memory.current of the collect container, read from the host (the image has no shell and no cat; the path of
# no_oom in lib.sh); the container is looked up at each sample; x when it cannot be read.
mem_now() {
  c=$(cid collect) && i=$(docker inspect -f '{{.Id}}' "$c" 2> /dev/null) \
    && cat "/sys/fs/cgroup/system.slice/docker-$i.scope/memory.current" 2> /dev/null || echo x
}
# rx_now: the bytes received by the network namespace of the collect container (every interface but lo), read from
# the host in /proc/<pid>/net/dev; the container is looked up at each sample; x when it cannot be read.
rx_now() {
  c=$(cid collect) && p=$(docker inspect -f '{{.State.Pid}}' "$c" 2> /dev/null) && [ "${p:-0}" -gt 0 ] \
    && awk 'NR > 2 { sub(/:/, " "); if ($1 != "lo") s += $2 } END { if (NR > 2) printf "%.0f\n", s; else exit 1 }' "/proc/$p/net/dev" 2> /dev/null \
    || echo x
}
# ch_data: the ClickHouse data folder of the stack, BIGBROTR_DATA of its .env (relative to the install folder)/clickhouse.
ch_data() {
  d=$(sed -n 's/^BIGBROTR_DATA=//p' "$DIR/.env" | tail -n 1 | tr -d "\"'")
  [ -n "$d" ] || fail "no BIGBROTR_DATA in $DIR/.env"
  case $d in /*) ;; *) d="$DIR/${d#./}" ;; esac
  [ -d "$d/clickhouse" ] || fail "no folder $d/clickhouse (BIGBROTR_DATA of $DIR/.env)"
  echo "$d/clickhouse"
}
# status_json: bigbrotr.status/1 of the stack, at most 3 tries; empty when none gave it.
status_json() {
  for _ in 1 2 3; do
    s=$(bb "$DIR" status --json 2> /dev/null) || true
    if echo "$s" | jq -e '.format == "bigbrotr.status/1"' > /dev/null 2>&1; then echo "$s"; return 0; fi
    sleep 5
  done
  return 0
}
oracle_ch() {  # the oracle with its SQL as admin of the staging ClickHouse
  CLICKHOUSE_PASSWORD=$(cat "$DIR/secrets/ch_admin") \
    CH="docker compose -p $P exec -T -e CLICKHOUSE_PASSWORD clickhouse clickhouse-client --user admin" python3 "$ORACLE" "$@"
}
opened() {  # the counter bb_net_connections_opened_total of one role, from /metrics on port 9464 (collect.md, roles table)
  ip=$(docker inspect --format '{{range .NetworkSettings.Networks}}{{.IPAddress}} {{end}}' "$(cid "$1")" | awk '{ print $1 }')
  curl -fsS "http://$ip:9464/metrics" | awk '$1 ~ /^bb_net_connections_opened_total/ { s += $2 } END { print s + 0 }'
}
# toml KEY: the value of a dotted KEY of the staging bigbrotr.toml ($TOML), read with Python's tomllib: a list one
# item per line, a boolean as true or false; nothing when the key is absent (its default applies).
toml() {
  python3 -c 'import sys, tomllib
t = tomllib.load(open(sys.argv[1], "rb"))
for k in sys.argv[2].split("."):
    t = t.get(k) if isinstance(t, dict) else None
if isinstance(t, bool): print("true" if t else "false")
elif isinstance(t, list): print("\n".join(str(x) for x in t))
elif t is not None: print(t)' "$TOML" "$1" || fail "cannot read $1 of $TOML"
}

if [ "${1:-}" = start ]; then
  DIR=$(stack_dir) || exit 1
  mkdir -p "$RUN_LOG"
  for f in memory.tsv rx.tsv disk.tsv shares.tsv status.tsv alerts.tsv credit.tsv credit.err credit.txt metrics.tsv oracle.out; do rm -f "${RUN_LOG:?}/$f"; done
  c=$(docker inspect -f '{{index .Config.Labels "org.opencontainers.image.revision"}}' "$(cid collect)")
  echo "$c" | grep -qxE '[0-9a-f]{40}' || fail "the image of collect on $P has no label org.opencontainers.image.revision"
  echo "$c" > "$RUN_LOG/RUN_COMMIT"
  python3 -c 'import time; print(int(time.time() * 1000))' > "$RUN_LOG/RUN_START"
  run_marks "$RUN_LOG" "$DIR" collect clickhouse
  # The relays of the audit round of row 15 (v1.0-audit.sh): active with NIP-77 (history class nip77) at its start.
  pg "$DIR" "SELECT r.id FROM relay AS r JOIN relay_status AS s ON s.relay = r.id WHERE r.state = 'active' AND s.class = 'nip77' ORDER BY 1" \
    > "$RUN_LOG/nip77-start.txt" || fail "cannot read the active nip77 relays at the start"
  data=$(ch_data) || exit 1
  t0=$(($(cat "$RUN_LOG/RUN_START") / 1000)); end=$((t0 + RUN_S)); listen=$((end - DAY)); n=0; credit_was=0
  # The governor row, upserted every 10 s tick (docs/spec/data.md, governor), read every 2 s by one psql session.
  (while [ "$(date +%s)" -lt "$end" ]; do
     printf '%s\n\\watch 2\n' "SELECT extract(epoch FROM clock_timestamp())::bigint, (extract(epoch FROM at) * 1000)::bigint, credit, cap FROM governor" \
       | (cd "$DIR" && timeout $((end - $(date +%s) + 1)) docker compose exec -T postgres psql -U bigbrotr -d bigbrotr -At -F ' ') \
       >> "$RUN_LOG/credit.tsv" 2>> "$RUN_LOG/credit.err" || true
     sleep 2
   done) &
  while [ "$(date +%s)" -lt "$end" ]; do
    t=$(date +%s)
    echo "$t $(mem_now)" >> "$RUN_LOG/memory.tsv"
    echo "$t $(rx_now)" >> "$RUN_LOG/rx.tsv"
    echo "$t $(df -B1 --output=avail "$data" 2> /dev/null | tail -n 1 | tr -d ' ' | grep -xE '[0-9]+' || echo x)" >> "$RUN_LOG/disk.tsv"
    st=$(status_json)
    echo "$st" | jq -r --arg t "$t" '"\($t) \(.roles.collect.ingest.dedupe_hit_share // "null") \(.roles.collect.ingest.repeated_bodies_share // "null")"' \
      2> /dev/null | grep . >> "$RUN_LOG/shares.tsv" || echo "$t null null" >> "$RUN_LOG/shares.tsv"
    echo "$st" | jq -r --arg t "$t" '"\($t) \(.disk.free_bytes // "null") \(.disk.history_guard_bytes // "null") \(.roles.collect.relays.history // "null") \(.roles.collect.relays.history_done // "null") \(.roles.collect.governor.wanted // "null") \(.roles.collect.bottleneck // "null")"' \
      2> /dev/null | grep . >> "$RUN_LOG/status.tsv" || echo "$t null null null null null null" >> "$RUN_LOG/status.tsv"
    echo "$st" | jq -r --arg t "$t" '.alerts[]? | "\($t)\t\(.name)\t\(.fix // [] | join(" ; "))"' >> "$RUN_LOG/alerts.tsv" 2> /dev/null || true
    if echo "$st" | jq -e '.alerts[]? | select(.name == "HistoryCreditZero")' > /dev/null 2>&1; then
      if [ "$credit_was" = 0 ]; then { echo "--- $t"; bb "$DIR" status history 2>&1 || true; } >> "$RUN_LOG/credit.txt"; fi
      credit_was=1
    else
      credit_was=0
    fi
    if [ $((n % 10)) -eq 0 ]; then
      for role in collect census; do echo "$t $role $(opened $role || echo x)" >> "$RUN_LOG/metrics.tsv"; done
    fi
    if [ "$t" -ge "$listen" ] && [ ! -e "$RUN_LOG/oracle.out" ]; then
      nohup python3 "$ORACLE" listen --count 5 --seconds "$DAY" --out "$RUN_LOG/oracle" > "$RUN_LOG/oracle.out" 2>&1 &
    fi
    n=$((n + 1))
    now=$(date +%s); sleep $((60 - (now - t0) % 60))
  done
  wait
  exit 0
fi

test -s "$RUN_LOG/RUN_START" || fail "no $RUN_LOG/RUN_START: run the start mode when the run starts"
start=$(cat "$RUN_LOG/RUN_START")
DIR=$(stack_dir) || exit 1
for f in RUN_COMMIT restarts memory.tsv rx.tsv disk.tsv shares.tsv status.tsv credit.tsv metrics.tsv; do
  test -s "$RUN_LOG/$f" || fail "no $RUN_LOG/$f: the start mode did not run"
done
rc=$(cat "$RUN_LOG/RUN_COMMIT")
echo "commit of the run: $rc"
run_commit "$RUN_LOG"
# shellcheck disable=SC2086 # the paths are words
changed=$(git diff --name-only "$rc" "$(sha)" -- $IMAGE_PATHS | head -n 3 | tr '\n' ' ')
[ -z "$changed" ] || fail "row 2 must run on the final build, and paths of the image changed since RUN_COMMIT $rc ($changed): the run starts again"
TOML="$DIR/bigbrotr.toml"
test -s "$TOML" || fail "no bigbrotr.toml of the staging stack at $TOML"
rel=$(toml collect.relays)
[ "${rel:-discovered}" = discovered ] || fail "[collect] relays of $TOML is not \"discovered\": row 2 runs on every relay of the registry"
echo "setup: [collect] relays = \"discovered\""
S="fromUnixTimestamp64Milli(toInt64($start))"
ST="to_timestamp($start / 1000.0)"

# --- Row 2 -----------------------------------------------------------------------------------------------------------
# Per relay: first and last sighting since RUN_START, and the sightings inside the run (before RUN_START + RUN_S):
# the relays are counted inside the run; the span may reach past its end (a later sighting still shows collect ran).
ch "$DIR" "SELECT relay, toUnixTimestamp64Milli(min(fs)), toUnixTimestamp64Milli(max(fs)), countIf(fs < $S + INTERVAL $RUN_S SECOND)
  FROM (SELECT relay, min(first_seen) AS fs FROM bigbrotr.sightings WHERE src = 0
        GROUP BY created_at, id, relay, method HAVING fs >= $S) GROUP BY relay FORMAT TSV" > "$RUN_LOG/sightings-relays.tsv" \
  || fail "the sightings since RUN_START cannot be read"
span=$(awk 'NR == 1 { a = $2; b = $3 } { if ($2 < a) a = $2; if ($3 > b) b = $3 } END { printf "%d", NR ? (b - a) / 1000 : 0 }' "$RUN_LOG/sightings-relays.tsv")
pg "$DIR" "SELECT id FROM relay WHERE state = 'active'" | sort > "$RUN_LOG/active.txt" || fail "the registry cannot be read"
active=$(grep -c . "$RUN_LOG/active.txt" || true)
relays=$(awk -F '\t' '$4 > 0 { print $1 }' "$RUN_LOG/sightings-relays.tsv" | sort | comm -12 - "$RUN_LOG/active.txt" | grep -c . || true)
echo "since RUN_START: $relays of the $active active relays have sightings; span $span s"
check "$active" ">" 0 "active relays of the registry"
check "$((relays * 1000 / active))" ">=" 900 "active relays with sightings since RUN_START, per mille of the active relays"
check "$span" ">=" "$RUN_S" "span of the sightings since RUN_START, s"
bb "$DIR" doctor --full --json | jq -e '.format == "bigbrotr.doctor/1" and ([.invariants[]] | add) == 0' > /dev/null || fail "doctor: an invariant above 0"

awk -v t0=$((start / 1000)) -v run=$RUN_S 'function num(x) { return x ~ /^[0-9.eE+-]+$/ }
  { n++; if (n == 1) first = $1; if (n > 1 && $1 - last > 90) gap++; last = $1
    if (!num($2) || !num($3)) { bad++; if (!b1) b1 = $1 " (no ingest shares)"; next }
    if ($2 + 0 < 0.99 || $3 + 0 > 0.01) { bad++; if (!b1) b1 = $1 " (" $2 ", " $3 ")" }
    if (!seen || $2 + 0 < lo) lo = $2 + 0; if (!seen || $3 + 0 > hi) hi = $3 + 0; seen = 1 }
  END { printf "status shares: %d samples, copies resolved in RAM at least %s, repeated bodies at most %s\n", n, lo, hi
    if (first > t0 + 120 || last < t0 + run - 120 || gap) { print "the samples do not cover each minute of the run"; exit 1 }
    if (bad) { print bad " samples fail, the first at " b1; exit 1 } }' "$RUN_LOG/shares.tsv" \
  || fail "copies resolved in RAM under 99% or repeated bodies over 1% in a sample, or a minute without a sample"
no_oom "$RUN_LOG" "$DIR"
echo "oom_kill 0 for collect and clickhouse"

awk -v day=$DAY '$2 ~ /^[0-9]+$/ { n++; t[n] = $1; m[n] = $2; if (n == 1) t0 = $1 } END {
  last = t[n]; if (last - t0 < 7 * day - 120) { print "samples cover " int((last - t0) / 3600) " h, under 7 days"; exit 1 }
  for (i = 1; i <= n; i++) {
    if (t[i] >= t0 + 7200 && t[i] < t0 + 10800) { h3 += m[i]; nh3++ }
    if (t[i] > last - 3600) { hl += m[i]; nhl++ }
    if (t[i] >= t0 + day && t[i] < t0 + 2 * day) { d2 += m[i]; nd2++ }
    if (t[i] >= t0 + 6 * day && t[i] < t0 + 7 * day) { d7 += m[i]; nd7++ } }
  if (!nh3 || !nhl || !nd2 || !nd7) { print "no samples in hour 3, the last hour, day 2 or day 7"; exit 1 }
  printf "collector memory: hour 3 %.0f MB, last hour %.0f MB (ratio %.2f); day 2 %.0f MB, day 7 %.0f MB (ratio %.2f)\n",
    h3 / nh3 / 1e6, hl / nhl / 1e6, (hl / nhl) / (h3 / nh3), d2 / nd2 / 1e6, d7 / nd7 / 1e6, (d7 / nd7) / (d2 / nd2)
  exit (hl / nhl > 1.1 * h3 / nh3 || d7 / nd7 > 1.1 * d2 / nd2) }' "$RUN_LOG/memory.tsv" \
  || fail "collector memory grew over 1.1 x (last hour against hour 3, or day 7 against day 2), or the samples do not cover the run"

os=$(jq -r '.start_ms // empty' "$RUN_LOG/oracle/done" 2> /dev/null || true)
check "${os:-none}" ">=" $((start + 6 * DAY * 1000 - 1000)) "start of the live oracle log (Unix ms), against RUN_START + 6 days: the last 24 h of the run"
check "$(jq '.relays | length' "$RUN_LOG/oracle/done" 2> /dev/null || echo none)" == 5 "relays the live oracle listened to"
oracle_ch check-live --log "$RUN_LOG/oracle" --min-covered 0.9 --min-seconds $((DAY - 60)) || fail "the live oracle of the last 24 h"

no_insert_rejected "$RUN_LOG" "$DIR"
echo "no InsertRejected since RUN_START"
fired=$(pg "$DIR" "SELECT alert FROM alert_state WHERE alert != 'heartbeat'
          AND (state = 'firing' OR since >= $ST OR resolved_at >= $ST) ORDER BY 1") || fail "alert_state cannot be read"
if [ -s "$RUN_LOG/credit.txt" ]; then
  echo "HistoryCreditZero fired; name the cause of each in the Close comment:"; cat "$RUN_LOG/credit.txt"
elif echo "$fired" | grep -qx HistoryCreditZero; then
  fail "HistoryCreditZero fired since RUN_START (alert_state), but no sample took its status history text"
fi
if [ -s "$RUN_LOG/alerts.tsv" ] || [ -n "$fired" ]; then
  echo "alerts that fired since RUN_START, each with its fix; name the cause of each in the Close comment:"
  cut -f2- "$RUN_LOG/alerts.tsv" 2> /dev/null | sort -u | sed 's/\t/: /; s/^/  /'
  for a in $fired; do
    cut -f2 "$RUN_LOG/alerts.tsv" 2> /dev/null | grep -qx "$a" && continue
    echo "  $a: no minute sample caught it (alert_state); its fix: the alerts page, anchor #$(echo "$a" | sed 's/\([a-z0-9]\)\([A-Z]\)/\1-\2/g' | tr '[:upper:]' '[:lower:]')"
  done
fi

ch "$DIR" "SELECT 0, r.url, toString(toDate(c.at)), countIf(c.type = 'open' AND c.status NOT IN ('skip', 'unknown') AND c.reason != 'blocked-address'),
    countIf((c.type = 'open' AND c.status = 'fail' AND c.reason = 'http'
             AND (coalesce(c.http_status, 0) IN (429, 403) OR (coalesce(c.http_status, 0) = 503 AND c.retry_after IS NOT NULL)))
            OR (c.type = 'read' AND c.status = 'fail' AND c.reason = 'rate-limited'))
  FROM bigbrotr.checks AS c INNER JOIN (SELECT id, any(url) AS url FROM bigbrotr.relays GROUP BY id) AS r ON r.id = c.relay
  WHERE c.at >= $S AND c.relay != 0 AND c.type IN ('open', 'read')
  GROUP BY r.url, toDate(c.at)" > "$RUN_LOG/refusals.tsv" || fail "the checks rows cannot be read"
test -s "$RUN_LOG/refusals.tsv" || fail "no checks rows since RUN_START: the refusal measure has no data"
python3 "$ORACLE" refusal --samples "$RUN_LOG/refusals.tsv" --share 0.10 --relays 0.05 || fail "refusal above 5% of the relays"

python3 - "$((start / 1000))" "$RUN_S" "$RUN_LOG/credit.tsv" <<'EOF' || fail "the credit did not settle within 5 min inside 25% (docs/spec/flow.md#credit-settles), or a governor tick was not seen"
import sys
t0, run, ticks = int(sys.argv[1]), int(sys.argv[2]), {}
for line in open(sys.argv[3]):
    f = line.split()
    if len(f) != 4 or not all(x.lstrip("-").isdigit() for x in f): continue
    ticks[int(f[1]) / 1000] = int(f[2])   # one value per governor tick, keyed by its time
# Coverage: the ticks seen cover the run with no hole over 60 s (a late tick upsert or a short stop of the sampler is
# not a lost row; the row asks that the credit settles, not that every tick is seen). Every hole over 15 s is printed.
seen = sorted(t for t in ticks if t0 <= t <= t0 + run)
gaps = [(a, b) for a, b in zip(seen, seen[1:]) if b - a > 15]
holes = [(a, b) for a, b in gaps if b - a > 60]
print("governor ticks seen: %d; gaps over 15 s: %d; holes over 60 s: %d" % (len(seen), len(gaps), len(holes)))
for a, b in gaps[:20]:
    print("  %s from +%d s, %d s without a tick seen" % ("hole" if b - a > 60 else "gap ", a - t0, b - a))
if len(gaps) > 20: print("  ... %d more" % (len(gaps) - 20))
if not seen or seen[0] > t0 + 60 or seen[-1] < t0 + run - 60 or holes:
    print("the ticks seen do not cover the run within 60 s: the credit cannot be judged")
    sys.exit(1)
ticks = {int(t): c for t, c in ticks.items()}
win = {}
for t, c in ticks.items():
    if t0 <= t < t0 + run and (t - t0) % 3600 >= 300: win.setdefault((t - t0) // 3600, []).append(c)
if not win: print("no credit tick after the first 5 minutes of a window"); sys.exit(1)
worst, at = 0.0, None
for w, xs in sorted(win.items()):
    xs.sort(); n = len(xs); med = xs[n // 2] if n % 2 else (xs[n // 2 - 1] + xs[n // 2]) / 2
    spread = max(abs(x - med) for x in xs) / med if med else (0.0 if max(xs) == 0 else float("inf"))
    if spread > worst: worst, at = spread, w
print("credit: %d windows of 3,600 s, %d ticks, largest |tick - median| / median %.3f%s (pass: at most 0.25)" % (
    len(win), sum(len(x) for x in win.values()), worst, "" if at is None else " in window %d" % at))
sys.exit(0 if worst <= 0.25 else 1)
EOF

# status.tsv: "<t> <free_bytes> <history_guard_bytes> ..."; disk.tsv: "<t> <avail bytes from the host>", the same t.
awk 'FNR == NR { h[$1] = $2; next }
  { n++; if ($2 !~ /^[0-9]+$/ || $3 !~ /^[0-9]+$/ || !(($1) in h) || h[$1] !~ /^[0-9]+$/) { miss++; next }
    if ($2 + 0 <= $3 + 0) low++; if (h[$1] + 0 <= $3 + 0) { hlow++; if (!f1) f1 = $1 } }
  END { printf "free disk above the history guard: status/1 in %d of %d samples, the host (df) in %d (%d samples without a value)\n",
          n - low - miss, n, n - hlow - miss, miss
        if (hlow) print "  the host gave free bytes at or under the guard first at " f1
        exit (n == 0 || low > 0 || hlow > 0 || miss > 0) }' "$RUN_LOG/disk.tsv" "$RUN_LOG/status.tsv" \
  || fail "free disk fell to the history guard (status/1 or the host), or a sample has no disk value"

bw=$(toml resources.bandwidth)
bw=${bw:-5MB/s}
bps=$(echo "$bw" | awk '{ v = $0 + 0; u = $0; sub(/^[0-9.]+ */, "", u); sub(/\/s$/, "", u)
  f["B"] = 1; f["kB"] = 1e3; f["KB"] = 1e3; f["MB"] = 1e6; f["GB"] = 1e9; f["KiB"] = 1024; f["MiB"] = 1048576; f["GiB"] = 1073741824
  if (!(u in f)) exit 1; printf "%.0f", v * f[u] }') || fail "cannot read [resources] bandwidth \"$bw\" of $TOML"
END_RUN="$S + INTERVAL $RUN_S SECOND"
# A session still open has no bytes yet: wait, at most 3,600 s, until every history session of the run has ended.
i=0
while :; do
  n_open=$(ch "$DIR" "SELECT count() FROM bigbrotr.sessions FINAL
    WHERE method IN ('req', 'neg') AND status = 'open' AND started < $END_RUN") || fail "the open history sessions cannot be read"
  if [ "$n_open" = 0 ] || [ $i -ge 60 ]; then break; fi
  [ $i -gt 0 ] || echo "waiting for $n_open req or neg sessions of the run to end (at most 3,600 s)"
  i=$((i + 1)); sleep 60
done
# One line per req or neg session of the run: "<id> <started ms> <ended ms> <bytes> <1 when still open>", one read.
ch "$DIR" "SELECT id, toUnixTimestamp64Milli(started), toUnixTimestamp64Milli(ended), bytes, status = 'open'
  FROM bigbrotr.sessions FINAL WHERE method IN ('req', 'neg') AND started < $END_RUN AND (status = 'open' OR ended >= $S)
  FORMAT TSV" > "$RUN_LOG/history-sessions.tsv" || fail "the history sessions cannot be read"
echo "history against bandwidth $bw ($bps B/s), in every stretch with history work left and no stage named:"
python3 - "$start" "$RUN_S" "$bps" "$RUN_LOG/status.tsv" "$RUN_LOG/history-sessions.tsv" "$RUN_LOG/rx.tsv" <<'EOF' || fail "history under 90% of bandwidth while work was left and roles.collect.bottleneck named no stage, session bytes over the bytes the collect container received, or the row cannot be judged"
import sys, bisect
t0, run, bps = int(sys.argv[1]) // 1000, int(sys.argv[2]), int(sys.argv[3])
samples, miss = [], 0
for line in open(sys.argv[4]):
    f = line.split()
    if len(f) < 7 or not all(x.isdigit() for x in f[:1] + f[3:6]) or f[6] in ("null", ""):
        miss += 1; continue
    samples.append((int(f[0]), int(f[4]) < int(f[3]) or int(f[5]) > 0, f[6] not in ("none", "bandwidth")))
if miss:
    print("  %d status samples lack relays.history, relays.history_done, governor.wanted or bottleneck: the row cannot be judged" % miss)
    sys.exit(1)
samples.sort()
# The bytes per second of the run: each ended session's bytes spread evenly over [started, ended), cut to the run.
rate, still_open, ended = [0.0] * (run + 1), [], []
for line in open(sys.argv[5]):
    f = line.split()
    if len(f) != 5: continue
    sid, a, b, n = f[0], int(f[1]) / 1000, int(f[2]) / 1000, int(f[3])
    if f[4] == "1":
        still_open.append((a, sid)); continue
    if b <= a: a = b - 1
    ended.append((a, b, n))
    per = n / (b - a)
    lo, hi = max(int(a) - t0, 0), min(int(b) - t0, run)
    if lo < hi: rate[lo] += per; rate[hi] -= per
acc = [0.0] * (run + 1)
cur = tot = 0.0
for i in range(run):
    cur += rate[i]; tot += cur; acc[i + 1] = tot
def bytes_in(a, b):
    a, b = min(max(a - t0, 0), run), min(max(b - t0, 0), run)
    return acc[b] - acc[a]
# Stretches: runs of samples with work left and no stage named, no gap over 90 s.
stretches, cur = [], None
for t, left, named in samples:
    if left and not named:
        if cur is not None and t - cur[1] <= 90: cur[1] = t
        else:
            if cur is not None: stretches.append(cur)
            cur = [t, t]
    else:
        if cur is not None: stretches.append(cur)
        cur = None
if cur is not None: stretches.append(cur)
left_s = 60 * sum(1 for _, left, _ in samples if left)
named_s = 60 * sum(1 for _, left, named in samples if left and named)
still_open.sort()
# The check of the session bytes from the host: the bytes that the network namespace of the collect container received
# (rx.tsv, each minute) are an upper bound of the history bytes (live traffic, the answers of the engines and TLS add to them). A
# session's bytes arrived somewhere between its start and its end, so the sessions that overlap a stretch are compared
# with what the container received from the first start to the last end of them. A counter that falls (a new
# network namespace) starts again from its new value.
rx, cum, prev = [], 0, None
for line in open(sys.argv[6]):
    f = line.split()
    if len(f) != 2 or not f[0].isdigit() or not f[1].isdigit(): continue
    v = int(f[1])
    if prev is not None: cum += v if v < prev else v - prev
    prev = v; rx.append((int(f[0]), cum))
rx_t = [t for t, _ in rx]
def rx_between(a, b):   # bytes received from the last sample at or before a to the first at or after b; None outside
    i, j = bisect.bisect_right(rx_t, a) - 1, bisect.bisect_left(rx_t, b)
    return None if i < 0 or j >= len(rx) else rx[j][1] - rx[i][1]
ended.sort()
e_start = [x[0] for x in ended]
longest = max((b - a for a, b, _ in ended), default=0)
inside = [x for x in ended if rx_between(x[0], x[1]) is not None]
whole = sum(n for _, _, n in inside)
got = rx_between(min(a for a, _, _ in inside), max(b for _, b, _ in inside)) if inside else 0
print("  bytes received by the collect container (host, /proc/<pid>/net/dev): %d samples; the %d ended req and neg sessions inside them hold %.1f GB, the container received %.1f GB in their time"
      % (len(rx), len(inside), whole / 1e9, (got or 0) / 1e9))
rx_bad = 1 if whole > (got or 0) else 0
if not rx:
    print("  rx.tsv holds no sample: the session bytes cannot be checked from the host"); rx_bad = 1
judged_s = bad = unjudged = 0
for a, b in stretches:
    e = min(b + 60, t0 + run)
    n = max(e - a, 1)
    lo = bisect.bisect_left(e_start, a - longest - 1)
    hi = bisect.bisect_left(e_start, e)
    near = [x for x in ended[lo:hi] if x[1] > a and rx_between(x[0], x[1]) is not None]
    if near:
        h0, h1 = min(x[0] for x in near), max(x[1] for x in near)
        sb, rb = sum(x[2] for x in near), rx_between(h0, h1)
        if sb > rb:
            rx_bad += 1
            if rx_bad <= 20:
                print("  stretch from +%d s, %d s: its %d sessions hold %.1f MB, and the container received %.1f MB from +%d s to +%d s: the session bytes are not true"
                      % (a - t0, n, len(near), sb / 1e6, rb / 1e6, h0 - t0, h1 - t0))
    r = bytes_in(a, e) / n
    if r >= 0.9 * bps:
        judged_s += n; continue
    o = next((x for x in still_open if x[0] < e), None)
    if o is not None:
        unjudged += 1
        if unjudged <= 5:
            print("  stretch from +%d s, %d s: %.2f MB/s from the ended sessions, %.0f%% of bandwidth, and session %s, open since +%d s, has no bytes yet: not judged"
                  % (a - t0, n, r / 1e6, 100 * r / bps, o[1], o[0] - t0))
        continue
    judged_s += n; bad += 1
    if bad <= 20:
        print("  stretch from +%d s, %d s: %.2f MB/s, %.0f%% of bandwidth, no stage named: fails" % (a - t0, n, r / 1e6, 100 * r / bps))
print("  work left for %d s: %d s with a stage named; %d stretches with no stage named, %d s judged, %d fail, %d not judged"
      % (left_s, named_s, len(stretches), judged_s, bad, unjudged))
if still_open:
    print("  %d req or neg sessions of the run are still open after the wait, the oldest %s since +%d s" % (
          len(still_open), still_open[0][1], still_open[0][0] - t0))
if unjudged:
    print("  a stretch under 90% overlaps a session that is still open: the row cannot be judged; run the check again when it has ended")
if rx_bad:
    print("  the req and neg sessions hold more bytes than the collect container received (%d cases): the bytes of the row are not true" % rx_bad)
sys.exit(1 if bad or unjudged or rx_bad else 0)
EOF

ch "$DIR" "SELECT r.url, count(), countIf(s.status = 'refused'), countIf(s.status = 'inconsistent')
  FROM bigbrotr.sessions AS s FINAL INNER JOIN (SELECT id, any(url) AS url FROM bigbrotr.relays GROUP BY id) AS r ON r.id = s.relay
  WHERE s.started >= $S GROUP BY r.url" > "$RUN_LOG/sessions-status.tsv" || fail "the sessions cannot be read"
cut -f1 "$RUN_LOG/sessions-status.tsv" | python3 "$ORACLE" software > "$RUN_LOG/sessions-family.txt"
echo "shares of refused and inconsistent sessions, per family:"
paste "$RUN_LOG/sessions-status.tsv" "$RUN_LOG/sessions-family.txt" | awk '{ n[$6] += $2; r[$6] += $3; i[$6] += $4 }
  END { for (f in n) printf "  %-20s sessions %d · refused %.2f%% · inconsistent %.2f%%\n", f, n[f], 100 * r[f] / n[f], 100 * i[f] / n[f] }'
pg "$DIR" "SELECT r.url FROM relay_status AS s JOIN relay AS r ON r.id = s.relay WHERE s.broad_filters_refused" \
  | python3 "$ORACLE" software | awk '{ print $2 }' | sort | uniq -c | sed 's/^/broad filters refused: /'
days=$(awk -v s="$start" -v n="$(date +%s)" 'BEGIN { printf "%.3f", (n - s / 1000) / 86400 }')
ch "$DIR" "SELECT formatReadableSize((SELECT sum(bytes_on_disk) FROM system.parts WHERE database = 'bigbrotr' AND table = 'sessions' AND active)
    * (SELECT countIf(started >= $S) / greatest(count(), 1) FROM bigbrotr.sessions) / $days)" \
  | sed "s/^/sessions bytes on disk per day, the rows since RUN_START over $days days: /"

# --- Row 3: the census --------------------------------------------------------------------------------------------
# Relay and host checks: a row since RUN_START. net and geo (address checks, run on change): the newest row of each
# address that the relay's census open rows used in the run, at any time; every such address must have an ok or fail.
ch "$DIR" "SELECT type, uniqExact(rid) FROM (
    SELECT toString(type) AS type, relay AS rid FROM bigbrotr.checks
    WHERE method < 128 AND relay != 0 AND at >= $S AND status IN ('ok', 'fail')
    UNION ALL
    SELECT c.type AS type, r.id AS rid
    FROM (SELECT DISTINCT toString(type) AS type, host FROM bigbrotr.checks
          WHERE method < 128 AND relay = 0 AND type NOT IN ('net', 'geo') AND at >= $S AND status IN ('ok', 'fail')) AS c
    INNER JOIN (SELECT id, any(host) AS host FROM bigbrotr.relays
                WHERE id IN (SELECT relay FROM bigbrotr.checks WHERE method < 128 AND type = 'open' AND relay != 0 AND at >= $S)
                GROUP BY id) AS r ON r.host = c.host)
  GROUP BY type ORDER BY type FORMAT TSV" > "$RUN_LOG/census-checks.tsv" || fail "the census checks cannot be read"
ch "$DIR" "SELECT t, countIf(n_ok = n_ip) FROM (
    SELECT k.t AS t, u.relay AS relay, count() AS n_ip, countIf(l.ok = 1) AS n_ok
    FROM (SELECT DISTINCT relay, ip FROM bigbrotr.checks
          WHERE method < 128 AND type = 'open' AND relay != 0 AND at >= $S AND ip IS NOT NULL) AS u
    CROSS JOIN (SELECT arrayJoin(['net', 'geo']) AS t) AS k
    LEFT JOIN (SELECT toString(type) AS t, ip, toUInt8(toString(argMax(status, at)) IN ('ok', 'fail')) AS ok
               FROM bigbrotr.checks WHERE method < 128 AND type IN ('net', 'geo') AND ip IS NOT NULL GROUP BY type, ip) AS l
           ON l.t = k.t AND l.ip = u.ip
    GROUP BY k.t, u.relay)
  GROUP BY t ORDER BY t FORMAT TSV" >> "$RUN_LOG/census-checks.tsv" || fail "the census net and geo rows cannot be read"
kinds="open read nip11 http dns ssl net geo"
wp=$(toml census.write_probe)
echo "[census] write_probe = ${wp:-false}"
if [ "$wp" = true ]; then kinds="$kinds write stored retained"; fi
for t in $kinds; do
  n=$(awk -v t="$t" '$1 == t { print $2 }' "$RUN_LOG/census-checks.tsv")
  echo "census check $t: ${n:-0} relays with an ok or fail row"
  case $t in
    net) hint=" (asn_database of [census] must be set)" ;;
    geo) hint=" (geo_database of [census] must be set)" ;;
    *) hint="" ;;
  esac
  check "${n:-0}" ">=" 1500 "relays on which the census check $t ran (status ok or fail)$hint"
done

ch "$DIR" "SELECT round FROM bigbrotr.rounds WHERE status = 'unknown' AND finished >= $S - INTERVAL 1 DAY ORDER BY round FORMAT TSV" \
  > "$RUN_LOG/unknown-rounds.txt" || fail "the rounds cannot be read"
unknown=$(paste -sd, "$RUN_LOG/unknown-rounds.txt"); unknown=${unknown:-0}
changed=$(pg "$DIR" "SELECT count(*) FROM (
    SELECT at, from_state, to_state, health, round_outcome, round,
           lag(health) OVER (PARTITION BY relay ORDER BY at) AS before, row_number() OVER (PARTITION BY relay ORDER BY at) AS k
    FROM relay_state_log) AS l
  WHERE at >= $ST AND k > 1 AND from_state = 'active' AND to_state = 'active' AND health IS DISTINCT FROM before
    AND (round_outcome IN ('unknown', 'refused') OR round IN ($unknown))") || fail "relay_state_log cannot be read"
echo "health changes of active relays from an unknown or refused round: $changed"
check "$changed" == 0 "health changes of active relays from an unknown or refused round"

# The judge: state, health and round outcome of every relay after every round, computed again from checks and rounds
# alone. It reads 8 days before RUN_START, so it knows the last answered round of every relay that is down, and the
# log from 31 days before that, as the starting point of each relay (state, health, outcome, the run of refusals).
W=$((start - 8 * DAY * 1000)); LW=$((W - 31 * DAY * 1000))
ch "$DIR" "SELECT round, toUnixTimestamp64Milli(started), toUnixTimestamp64Milli(finished), toString(status)
  FROM bigbrotr.rounds WHERE finished >= fromUnixTimestamp64Milli(toInt64($W)) ORDER BY started FORMAT TSV" \
  > "$RUN_LOG/judge-rounds.tsv" || fail "the rounds cannot be read"
ch "$DIR" "SELECT relay, toString(type), toUnixTimestamp64Milli(at), ifNull(toUnixTimestamp64Milli(last_at), 0), round, method,
    toString(status), toString(reason), ifNull(http_status, 0), retry_after IS NOT NULL, host_sockets
  FROM bigbrotr.checks WHERE at >= fromUnixTimestamp64Milli(toInt64($W - 3600000)) AND relay != 0 AND type IN ('open', 'read', 'live')
  ORDER BY relay, at FORMAT TSV" > "$RUN_LOG/judge-checks.tsv" || fail "the checks rows cannot be read"
pg "$DIR" "SELECT relay, ms, f, t, h, o, rs, rd FROM (
    SELECT relay, at, (extract(epoch FROM at) * 1000)::bigint AS ms, coalesce(nullif(from_state, ''), '-') AS f, to_state AS t,
           coalesce(nullif(health, ''), '-') AS h, coalesce(round_outcome, '-') AS o, replace(reason, ' ', '_') AS rs,
           coalesce(round, 0) AS rd
    FROM relay_state_log WHERE at >= to_timestamp($LW / 1000.0)
    UNION ALL
    SELECT * FROM (SELECT DISTINCT ON (relay) relay, at, (extract(epoch FROM at) * 1000)::bigint, coalesce(nullif(from_state, ''), '-'),
                          to_state, coalesce(nullif(health, ''), '-'), coalesce(round_outcome, '-'), replace(reason, ' ', '_'), coalesce(round, 0)
                   FROM relay_state_log WHERE at < to_timestamp($LW / 1000.0) ORDER BY relay, at DESC) AS b) AS x
  ORDER BY relay, at" > "$RUN_LOG/judge-log.txt" || fail "relay_state_log cannot be read"
python3 - "$start" "$W" "$RUN_LOG/judge-rounds.tsv" "$RUN_LOG/judge-checks.tsv" "$RUN_LOG/judge-log.txt" <<'EOF' \
  || fail "relay_state_log differs from the state computed again from the checks rows"
# Rules of census.md#health-evidence, #refusals and #life-cycle, read from the specification, not from product code.
# Outcome of a round of a relay (a census fresh connection of the round, the collect connections in its slice, or a
# slice in which a live row of collect overlaps and no fresh connection was made):
# - census fresh connection (open + read of the round, method < 128): refused class -> refused; open ok and the REQ
#   answered (read ok, or a CLOSED other than rate-limited) -> answered; status unknown -> unknown; else failed. A
#   refused or failed one is limited when a live row overlaps the slice, and a failed HTTP 503 without Retry-After is
#   limited while host_sockets > 0 and the relay answered in the last 7 days; reason blocked-address is never limited;
# - collect connections (method >= 128) inside the slice, by `at`: a read that answered -> answered; a refused one ->
#   refused; three failed ones in a row (across rounds) -> one failed round; the live row of the slice turns a failed
#   or refused one into limited (never a blocked-address one); a limited or answered round ends the run. The census
#   outcome and the collect rows of a slice are walked together in the order of `at`, and each one's effect on the run
#   applies before the next row is read;
# - no fresh connection and a live row overlaps the slice -> answered.
# Effect: answered -> up (a dormant relay returns to active, up); failed: the third failed round
# in a row -> down, one or two leave the health; limited, refused, unknown -> no health change. In a row: an answered or limited round, or a round
# stored as unknown, ends the run; a refused round neither adds to it nor ends it. The run of refusals starts at the
# first refused round and ends at an answered, limited or failed round. After each round: active and down with the
# last answered round (or the validation) 7 days old or more -> dormant (down-7d); active with a run of refusals 30
# days old or more -> dormant (refused-30d); a relay that leaves active gets health unknown.
# Transitions that no round makes (validation, alias, block, unblock, operator) are taken from the log. Each relay
# starts from its log before the judged rounds; a relay is judged when its run of failed rounds is known (health
# down, or after an answered or limited round). A round within 1 h of a time limit (7 days, 30 days)
# is not counted when the two differ there, so a slice more or less on the limit is no difference.
import sys, bisect
start, W = int(sys.argv[1]), int(sys.argv[2])
DAY, NEAR, INF = 86400000, 3600000, float("inf")
rounds = [(int(r), int(s), int(f), st) for r, s, f, st in (l.rstrip("\n").split("\t") for l in open(sys.argv[3]) if l.strip())]
if not rounds: print("no rounds since 8 days before RUN_START"); sys.exit(1)
ids = [x[0] for x in rounds]; starts = [x[1] for x in rounds]; fins = [x[2] for x in rounds]
idx_of = {r: i for i, r in enumerate(ids)}
unknown_idx = {i for i, x in enumerate(rounds) if x[3] != "ok"}
FAILED_READ = {"timeout", "protocol", "dns", "port-closed", "unreachable", "tls", "http", "blocked-address", "rate-limited"}
def refused(c):
    return c["st"] == "fail" and ((c["type"] == "open" and c["reason"] == "http" and (c["http"] in (429, 403) or (c["http"] == 503 and c["ra"])))
                                  or (c["type"] == "read" and c["reason"] == "rate-limited"))
def answered_read(c): return c["type"] == "read" and (c["st"] == "ok" or (c["st"] == "fail" and c["reason"] not in FAILED_READ))
def failed(c): return c["st"] == "fail" and not refused(c) and not answered_read(c)
def slice_of(t):
    i = bisect.bisect_right(starts, t) - 1
    return i if i >= 0 and t < fins[i] else None
def grouped(path):
    cur, buf = None, []
    for line in open(path):
        f = line.rstrip("\n").split("\t") if "\t" in line else line.split()
        if not f or not f[0]: continue
        if f[0] != cur:
            if buf: yield cur, buf
            cur, buf = f[0], []
        buf.append(f)
    if buf: yield cur, buf
def run_known(v):   # one or two failed rounds leave the health: after a failed, refused or unknown one the log does not say how many
    return v["state"] == "dormant" or (v["state"] == "active" and (v["health"] == "down" or (
        v["health"] in ("unknown", "up") and v["out"] not in ("failed", "refused", "unknown"))))
def judge(rid, raw_checks, raw_log):
    census, coll, live = {}, {}, set()
    for f in raw_checks:
        c = dict(type=f[1], at=int(f[2]), last=int(f[3]) or int(f[2]), round=int(f[4]), method=int(f[5]), st=f[6], reason=f[7],
                 http=int(f[8]), ra=f[9] == "1", hs=int(f[10]))
        if c["type"] == "live":
            j = max(0, bisect.bisect_right(starts, c["at"]) - 1)
            while j < len(rounds) and starts[j] <= c["last"]:
                if fins[j] >= c["at"]: live.add(j)
                j += 1
        elif c["method"] < 128:
            if c["round"] in idx_of: census.setdefault(idx_of[c["round"]], []).append(c)
        else:
            i = slice_of(c["at"])
            if i is not None: coll.setdefault(i, []).append(c)
    log = [dict(at=int(f[1]), frm=f[2], to=f[3], health=f[4], out=f[5], reason=f[6], round=int(f[7])) for f in raw_log]
    seed = [x for x in log if x["at"] < W]
    rest = {}
    for x in log:
        if x["at"] < W: continue
        i = (idx_of.get(x["round"], bisect.bisect_left(ids, x["round"])) if x["round"] else bisect.bisect_left(fins, x["at"]))
        rest.setdefault(min(i, len(rounds) - 1), []).append(x)
    v = dict(state=None, health=None, out="-", fails=0, crun=0, rs=None, ans=None, val=None, synced=False, ans_open=False)
    lg = dict(state=None, health=None, out="-")
    def adopt(x):
        if x["to"] != v["state"]:
            if x["to"] == "active" and v["state"] != "dormant": v["val"] = x["at"]
            v["fails"] = v["crun"] = 0
        v["state"], v["health"] = x["to"], x["health"]
        o = x["out"]
        if o != "-":
            v["out"] = o
            if v["ans_open"] and o != "answered": v["ans"], v["ans_open"] = x["at"], False
            if o == "answered": v["ans"], v["ans_open"], v["rs"] = x["at"], True, None
            elif o in ("limited", "failed"): v["rs"] = None
            elif o == "refused" and v["rs"] is None: v["rs"] = x["at"]
        lg.update(state=x["to"], health=x["health"], out=o)
        v["synced"] = run_known(v)
    for x in seed: adopt(x)
    if v["ans_open"]: v["ans"] = W
    v["ans_open"] = False
    if v["rs"] is not None and v["rs"] < W - 31 * DAY: v["rs"] = W - 31 * DAY
    def deadline(i):
        if v["state"] != "active": return None
        ts = []
        if v["health"] == "down":
            base = v["ans"] if v["ans"] is not None else v["val"]
            ts.append(-INF if base is None else base + 7 * DAY)
        if v["rs"] is not None: ts.append(v["rs"] + 30 * DAY)
        if not ts: return None
        t = min(ts)
        j = 0 if t == -INF else bisect.bisect_left(fins, t)
        j = max(j, i + 1)
        return j if j < len(rounds) else None
    def outcomes(i, s, f):
        lv = i in live
        near = False
        outs, fresh = [], False
        cen = census.get(i, [])
        op = next((c for c in cen if c["type"] == "open"), None)
        rd = next((c for c in cen if c["type"] == "read"), None)
        if op is not None and op["st"] in ("ok", "fail", "unknown"):
            fresh = True
            if op["st"] == "unknown" or (op["st"] == "ok" and rd is not None and rd["st"] == "unknown"): o = "unknown"
            elif refused(op) or (rd is not None and refused(rd)): o = "limited" if lv else "refused"
            elif op["st"] == "ok" and rd is not None and answered_read(rd): o = "answered"
            elif op["reason"] == "blocked-address" or (rd is not None and rd["reason"] == "blocked-address"): o = "failed"
            elif lv: o = "limited"
            elif op["reason"] == "http" and op["http"] == 503 and not op["ra"] and op["hs"] > 0 and v["ans"] is not None:
                age = s - v["ans"]
                near = abs(age - 7 * DAY) <= NEAR
                o = "limited" if age <= 7 * DAY else "failed"
            else: o = "failed"
            outs.append((op["at"], 0, o))
        for c in coll.get(i, []):
            fresh = True
            if answered_read(c): outs.append((c["at"], 1, "answered"))
            elif refused(c): outs.append((c["at"], 1, "limited" if lv else "refused"))
            elif failed(c): outs.append((c["at"], 1, "conn-failed-blocked" if c["reason"] == "blocked-address" else "conn-failed"))
        if not fresh and lv: outs.append((s, 0, "answered"))
        return sorted(outs), near, lv
    bad = judged = 0
    events = set(census) | set(coll) | live | unknown_idx | set(rest)
    events = sorted(e for e in events if e < len(rounds))
    ei, last_i = 0, -1
    while True:
        nxt = events[ei] if ei < len(events) else None
        dl = deadline(last_i)
        if dl is not None and (nxt is None or dl < nxt): i = dl
        elif nxt is not None: i = nxt; ei += 1
        else: break
        if i <= last_i: continue
        last_i = i
        r, s, f, st = rounds[i]
        rows = rest.get(i, [])
        if any(x["frm"] != x["to"] and {x["frm"], x["to"]} != {"active", "dormant"} for x in rows):
            for x in rows: adopt(x)      # a transition that no round makes: taken from the log, not judged
            continue
        border = False
        if st != "ok":
            v["fails"] = v["crun"] = 0   # a round stored as unknown ends the run toward down
            if i in census: v["out"] = "unknown"
        elif v["state"] in ("active", "dormant"):
            outs, border, lv = outcomes(i, s, f)
            for t, _, o in outs:   # census and collect rows together, in the order of `at`
                if o.startswith("conn-failed"):
                    v["crun"] += 1   # one more failed collect connection; the third in a row is one failed round
                    if v["crun"] < 3: continue
                    v["crun"] = 0
                    o = "failed" if o == "conn-failed-blocked" or not lv else "limited"
                v["out"] = o
                if o == "answered":
                    v["state"], v["health"], v["fails"], v["crun"], v["rs"], v["ans"], v["synced"] = "active", "up", 0, 0, None, t, True
                elif o == "limited":
                    v["fails"] = v["crun"] = 0; v["rs"] = None
                    v["synced"] = v["synced"] or v["state"] == "active"
                elif o == "failed":
                    v["rs"] = None
                    if v["state"] == "active":
                        v["fails"] += 1
                        if v["fails"] >= 3: v["health"] = "down"
                elif o == "refused" and v["rs"] is None:
                    v["rs"] = t
        if v["state"] == "active" and v["health"] == "down":
            base = v["ans"] if v["ans"] is not None else v["val"]
            age = INF if base is None else f - base
            border = border or abs(age - 7 * DAY) <= NEAR
            if age >= 7 * DAY: v["state"], v["health"], v["fails"], v["crun"] = "dormant", "unknown", 0, 0
        if v["state"] == "active" and v["rs"] is not None:
            age = f - v["rs"]
            border = border or abs(age - 30 * DAY) <= NEAR
            if age >= 30 * DAY: v["state"], v["health"], v["fails"], v["crun"] = "dormant", "unknown", 0, 0
        for x in rows: lg.update(state=x["to"], health=x["health"], out=x["out"])
        if lg["state"] is None: continue
        differ = v["state"] != lg["state"] or v["health"] != lg["health"] or (lg["out"] != "-" and v["out"] != lg["out"])
        if v["synced"] and f >= start and lg["state"] in ("active", "dormant") and st == "ok":
            judged += 1
            if differ and border:
                BORDER[0] += 1   # within NEAR of the 7-day or 30-day limit: not counted, but printed
            if differ and not border:
                bad += 1
                if bad <= 3:
                    print("  relay %s round %d: computed %s/%s/%s, logged %s/%s/%s" % (
                        rid, r, v["state"], v["health"], v["out"], lg["state"], lg["health"], lg["out"]))
        if differ:   # go on from the log
            v["state"], v["health"] = lg["state"], lg["health"]
            if lg["out"] != "-": v["out"] = lg["out"]
            v["synced"] = run_known(v)
            if v["health"] in ("unknown", "up") and v["synced"]: v["fails"] = 0
    return bad, judged
logs = dict(grouped(sys.argv[5]))
total_bad = total = 0
BORDER = [0]
seen = set()
for rid, ck in grouped(sys.argv[4]):
    seen.add(rid)
    b, n = judge(rid, ck, logs.get(rid, []))
    total_bad += b; total += n
for rid, lg_rows in logs.items():
    if rid not in seen:
        b, n = judge(rid, [], lg_rows)
        total_bad += b; total += n
print("relay_state_log against the state computed again from checks and rounds: %d of %d relay rounds differ" % (total_bad, total))
print("  border rounds: %d relay rounds differ within %d s of the 7-day or 30-day limit and are not counted" % (BORDER[0], NEAR // 1000))
sys.exit(1 if total_bad or not total else 0)
EOF

# The connection budget (census.md#pace step 2, collect.md#limits): every new connection and HTTP request of both
# writers, from the checks rows that dial: per relay `open`, `nip11`, `write`, `stored`, `retained`; per host the same
# rows of its relays plus `ssl` (one TLS handshake to the host). A row that made no connection is left out: status
# `skip` (the check did not run) and reason `blocked-address` (the dial guard refused the address). A row stored as
# `unknown` stays in: a round that failed the canary keeps its dials as `unknown` (census.md#canary).
DIAL="status != 'skip' AND reason != 'blocked-address' AND at >= $S"
RDIAL="type IN ('open', 'nip11', 'write', 'stored', 'retained') AND relay != 0"
ch "$DIR" "SELECT * FROM (SELECT 'relay', count() AS n, toString(relay), toString(toStartOfHour(at, 'UTC')) AS h FROM bigbrotr.checks
    WHERE $RDIAL AND $DIAL GROUP BY relay, h ORDER BY n DESC LIMIT 1)
  UNION ALL
  SELECT * FROM (SELECT 'host', count() AS n, toString(host), toString(toStartOfHour(at, 'UTC')) AS h FROM bigbrotr.checks
    WHERE (($RDIAL) OR type = 'ssl') AND $DIAL GROUP BY host, h ORDER BY n DESC LIMIT 1) FORMAT TSV" > "$RUN_LOG/conns-hour.tsv" \
  || fail "the checks rows that dial cannot be read"
per_relay=$(awk '$1 == "relay" { print $2 }' "$RUN_LOG/conns-hour.tsv"); per_host=$(awk '$1 == "host" { print $2 }' "$RUN_LOG/conns-hour.tsv")
awk -F '\t' '{ printf "new connections in the busiest UTC clock hour for one %s: %d (%s %s, hour %s)\n", $1, $2, $1, $3, $4 }' "$RUN_LOG/conns-hour.tsv"
echo "  counted from the checks rows that dial (open, nip11, write, stored, retained; ssl for the host), both writers"
check "${per_relay:-0}" "<=" 12 "new connections to one relay in one UTC clock hour"
check "${per_host:-0}" "<=" 60 "new connections to one host in one UTC clock hour"

dials=$(ch "$DIR" "SELECT count() FROM bigbrotr.checks WHERE (($RDIAL) OR type = 'ssl') AND $DIAL")
metric=$(awk '$3 != "x" { k = $2; if (k in v) { d = $3 - v[k]; s += (d >= 0 ? d : $3) } v[k] = $3 } END { printf "%.0f", s }' "$RUN_LOG/metrics.tsv")
echo "connections with no checks row: $((metric - dials)), counted from the metric bb_net_connections_opened_total of collect and census ($metric) less the checks rows since RUN_START that dial ($dials); the CLI writes no checks row (collect.md#limits), and its connections are not in this metric"
echo "$ACC_NAME: rows 2 and 3 pass"
