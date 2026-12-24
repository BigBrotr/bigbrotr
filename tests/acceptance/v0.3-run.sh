#!/bin/sh
# v0.3 exit, rows 1 and 11 of docs/EXIT.md#v0.3: 65 minutes of `collect` and `census` on every relay of the registry,
# on the staging stack (project bigbrotr-staging; the run replaces the soak for its time). STAGING is its install
# folder (default /work/staging/current when it holds a compose.yaml, else /work/staging); the script reads the
# engines through it, as admin with its secrets/ch_admin (lib.sh ch and pg). Two modes:
#   sh tests/acceptance/v0.3-run.sh start   when the run starts, under tmux or systemd-run: a new run folder $RUN_LOG
#                                           with RUN_START (Unix ms), RUN_COMMIT (the label
#                                           org.opencontainers.image.revision of the image that collect runs, the same
#                                           for census; docs/spec/code.md#acceptance), the container Id and raw
#                                           StartedAt of collect and clickhouse (lib.sh run_marks) and the ids of the `active` relays; it starts
#                                           the live oracle on 5 relays for 3,600 s and for 65 minutes copies the
#                                           governor credit of status/1 every 10 s (the governor tick); in a loop of its
#                                           own, so a slow scrape never delays a credit sample, every 60 s from
#                                           RUN_START: status/1 (the two ingest shares, disk with `df` of the ClickHouse
#                                           data folder beside it, history work, `roles.collect.bottleneck`, alerts with
#                                           their fix, the `status history` text while HistoryCreditZero fires),
#                                           then the history bytes counter of collect (with its time in ms) and the rx
#                                           bytes of the network namespace of collect; when the 65 minutes end it writes
#                                           RUN_END (Unix ms)
#   sh tests/acceptance/v0.3-run.sh         the check, after the run
# The check counts the rows of its own SQL only in [RUN_START, RUN_END): staging collects on after the run
# (docs/EXIT.md#runs), so such a row written later never counts. Two checks read up to the time of the check, as the
# words of docs/EXIT.md#runs say ("since RUN_START", "not firing"): `doctor` (invariants 0) and no InsertRejected
# (lib.sh no_insert_rejected). For `doctor` the script first waits (at most 30 min) until `invariants_checked_to`
# covers every insert day of the run that is closed at the check, so no day of the run is left unchecked. Run the
# check right after RUN_END. No RUN_END: the run did not finish, and the check
# fails.
# Pass values (start values unless the spec fixes them; the words of a run: docs/EXIT.md#runs):
# - the run is on the code under test: RUN_COMMIT an ancestor of COMMIT and the record path the same (lib.sh run_commit);
# row 1 (v0.2 row 4, with these changes):
# - span >= 3600 s; the `active` relays with sightings since RUN_START >= 90% of the `active` relays of the registry at
#   the start of the run (the start value of the row); the same share for the registry at the end is reported only;
#   every invariant of doctor/1 is 0;
# - copies resolved in RAM >= 99% and repeated bodies <= 1% (status/1 `ingest`) in every sample of each minute from
#   RUN_START; oom_kill 0 for collect and clickhouse (lib.sh no_oom: cgroup, then Id, raw StartedAt, running);
# - the live oracle on the first 5 relays of config/tracer-relays.txt, as v0.1 row 2: it ran >= 3,540 s, 0 missing,
#   0 found only by another method, covered >= 90%;
# - no InsertRejected (lib.sh no_insert_rejected: system.query_log and alert_state); each HistoryCreditZero printed
#   with its `status history` text;
# - credit settles within 5 min inside 25% (docs/spec/flow.md#credit-settles): in each window of 3,600 s from
#   RUN_START, each 10 s sample of credit_share after the first 300 s of the window lies within +-25% of the median of
#   those samples; "each" sample: a sample with no credit_share, or more than 15 s with no sample (so a 10 s tick with
#   no sample) in that part of a window before the end of the credit loop (CREDIT_END, which the start mode writes; at
#   or before RUN_END), is a missed sample and fails; the script prints each;
# - free disk above the history guard: in every sample both status/1 `disk.free_bytes` and the free bytes that `df`
#   gives for the ClickHouse data folder (BIGBROTR_DATA/clickhouse) are above the larger of status/1
#   `disk.history_guard_bytes` and the guard that the script computes by the rule of docs/spec/flow.md#disk: 5/3 x
#   `disk_free_min` of `[resources]` in STAGING/bigbrotr.toml; "auto" (also when the key is absent) = max(10 GB,
#   1.2 x the largest partition of a record table: its own SQL on system.parts in each sample, the query of
#   docs/spec/data.md#partitions, the bytes on disk of the active parts of each partition of events and sightings); a size
#   (docs/spec/config.md#resources units, GB = 10^9) as written; a percent of the size of the volume (`df`); "0" (no
#   limit) gives 0. A sample with no value it needs fails;
# - history at least 90% of `bandwidth` while work is left, else a stage named (docs/spec/flow.md#status), judged per
#   one-minute window between two one-minute samples (both ends are its samples). A sample says work is left when
#   status/1 `relays.history_done` is below `relays.history` or `governor.wanted` is above 0 (the words of
#   flow.md#status); a sample without these values is a missed sample and fails. A window where both samples say work
#   is left: the history and audit bytes of collect in it (counter bb_net_received_bytes_total, every method but
#   live; `bandwidth` limits both) are >= 0.9 x `[resources] bandwidth` of STAGING/bigbrotr.toml
#   (docs/spec/config.md#resources: KB/s, KiB/s, MB/s, MiB/s, GB/s, GiB/s, TB/s; 5MB/s when the key is absent; a
#   value the script cannot read, or "0" (no limit, so no number to judge), fails with one line), or
#   `roles.collect.bottleneck` names a stage in both samples: a name of the STAGE column of `status collect` (sockets,
#   hosts, permits, admission, dedupe, writer, chain, engine, wanted, derived); `none`, `bandwidth`, an empty or any
#   other value names no stage. A window where one sample says work is left (the work ended or came back inside it):
#   the 90% over the window, or a stage named in that sample. A window with no work left is not judged. A failed
#   scrape of the counter at either end of a judged window fails it;
# - a cross-check of the history counter: in each one-minute window the history bytes of the counter are at most the
#   rx bytes of all interfaces but lo of the network namespace of collect (/proc/<pid>/net/dev from the host; no
#   permessage-deflate, docs/spec/collect.md, so the wire carries at least the counted bytes); a counter that counts
#   bytes that never came over the wire fails; a missed rx sample fails the window;
# - each fired alert has its fix: every alert in status/1 has its `fix`; every alert of the run has a fix (from
#   status/1, else from the rule of docs/spec/flow.md#alerts): each alert_state row that the start mode copied at
#   RUN_END firing, or with since or resolved_at since RUN_START (so a short one between two samples too; the copy, so
#   a later firing on staging does not hide it), and each alert name that a status sample recorded; the script prints
#   each, for its cause in the Close comment; a HistoryCreditZero of the run needs its `status history` text;
# - reported, no pass value: refusals per software family from the `checks` rows (oracle.py refusal), the shares of
#   the sessions since RUN_START that are `refused` and `inconsistent` per family, and the broad-filter flags per family.
# row 11, the census in the run (relay_state_log read in PostgreSQL, its authority: docs/spec/data.md#relays):
# - no health change from an unknown or refused round: no relay_state_log row since RUN_START with from_state =
#   to_state changes the health of the row before it when its round outcome is unknown or refused, or its round is
#   stored as unknown (a state change is judged by the next check);
# - relay_state_log equals the state computed again from the `checks` and `rounds` rows by the rules of
#   docs/spec/census.md#life-cycle (oracle.py check-states): health, round outcome, and the state changes down-7d,
#   refused-30d and the return of a dormant relay to active;
# - new connections per relay and UTC clock hour from the `open` rows of `checks` (census and collect) at most 12,
#   per host at most 60, every `open` row of the host (relay 0 too: host-level rows; docs/spec/collect.md: the budget
#   hours are UTC clock hours). A row with status `skip` (the check did not run, docs/spec/census.md: `monitor` while
#   the host is paused) or reason `blocked-address` (the dial guard made no connection) is not a connection and does
#   not count. The first and the last clock
#   hour of the run are cut by RUN_START and RUN_END. The first counts whole (its opens before RUN_START too) when the
#   collect and census containers of RUN_START started before it began; the last counts whole (its opens after RUN_END
#   too) when the hour has ended and collect and census are still the containers of RUN_START, not restarted. Else
#   the script counts the part of the hour in the run and prints the hour as cut, not judged whole;
# - connections that write no `checks` row, counted from the counter bb_net_connections_opened_total of collect
#   and census (copied at the start and at RUN_END) less the `open` rows in [RUN_START, RUN_END): the script prints the
#   number (a failed scrape fails the row); a restart resets a counter, so when the collect or census container or its
#   raw start time at RUN_END differs from RUN_START it prints "restarted: not counted" in place of the number;
# - reported: the relay_state_log rows since RUN_START in PostgreSQL and in its ClickHouse copy.
# Tools: docker, docker compose, jq, curl, python3, awk, df, git.
set -eu
ACC_NAME=v0.3-run
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need docker "docker compose" jq curl python3 awk df git
if [ -z "${STAGING:-}" ]; then
  STAGING=/work/staging; [ -e /work/staging/current/compose.yaml ] && STAGING=/work/staging/current
fi
RUN_LOG=${RUN_LOG:-/work/staging/run-v0.3}
export RUN_LOG STAGING
ORACLE=tests/acceptance/oracle/oracle.py
# cid SERVICE: the container of a staging service.
cid() { (cd "$STAGING" && docker compose ps -q "$1" | head -n 1); }
# bbs ARGS: a command of the product in the collect container of staging.
bbs() { (cd "$STAGING" && docker compose exec -T collect bigbrotr "$@"); }
revision() { docker inspect -f '{{index .Config.Labels "org.opencontainers.image.revision"}}' "$(docker inspect -f '{{.Image}}' "$1")"; }
# metric SERVICE PORT NAME [SKIP]: the sum of the samples of a counter on the internal metrics port of a staging role
# (docs/spec/deploy.md#services), leaving out the samples whose labels match SKIP. It prints `x` and returns 1 when the
# scrape fails or the page has no sample of NAME, so a missed scrape never reads as 0.
metric() {
  c=$(cid "$1") || c=""
  [ -n "$c" ] || { echo x; return 1; }
  ip=$(docker inspect -f '{{range .NetworkSettings.Networks}}{{.IPAddress}} {{end}}' "$c" | awk '{ print $1 }')
  page=$(curl -fsS --max-time 10 "http://$ip:$2/metrics" 2> /dev/null) || { echo x; return 1; }
  printf '%s\n' "$page" | awk -v n="$3" -v skip="${4:-^$}" \
    '$1 == n || index($1, n "{") == 1 { seen = 1; if ($1 !~ skip) s += $NF }
     END { if (seen) printf "%.0f\n", s; else { print "x"; exit 1 } }'
}
# conns: bb_net_connections_opened_total of collect and census, summed; nothing and exit 1 when a scrape fails.
conns() { a=$(metric collect 9464 bb_net_connections_opened_total) && b=$(metric census 9465 bb_net_connections_opened_total) && echo $((a + b)); }
history_bytes() { metric collect 9464 bb_net_received_bytes_total 'method="live'; }
# collect_rx: the rx bytes of every interface but lo in the network namespace of collect (/proc/<pid>/net/dev, read
# from the host); `x` and exit 1 when it cannot be read.
collect_rx() {
  c=$(cid collect) || c=""
  pid=$([ -n "$c" ] && docker inspect -f '{{.State.Pid}}' "$c" 2> /dev/null) || pid=0
  [ "${pid:-0}" != 0 ] || { echo x; return 1; }
  awk 'NR > 2 { sub(/^ +/, ""); split($0, f, /[: ]+/); seen = 1; if (f[1] != "lo") s += f[2] }
       END { if (seen) printf "%.0f\n", s; else { print "x"; exit 1 } }' "/proc/$pid/net/dev" 2> /dev/null || { echo x; return 1; }
}
active_ids() { pg "$STAGING" "SELECT id FROM relay WHERE state = 'active'" | sort -u; }
# ch_free: the free bytes of the file system of the staging ClickHouse data folder (BIGBROTR_DATA/clickhouse).
ch_free() {
  d=$(sed -n 's/^BIGBROTR_DATA=//p' "$STAGING/.env" | tail -n 1)
  case $d in /*) ;; *) d="$STAGING/${d#./}" ;; esac
  df -B1 --output=avail "$d/clickhouse" | tail -n 1 | tr -d ' '
}
# ch_size: the size in bytes of that file system (for a percent of disk_free_min).
ch_size() {
  d=$(sed -n 's/^BIGBROTR_DATA=//p' "$STAGING/.env" | tail -n 1)
  case $d in /*) ;; *) d="$STAGING/${d#./}" ;; esac
  df -B1 --output=size "$d/clickhouse" | tail -n 1 | tr -d ' '
}
# largest_part: the bytes on disk of the largest record partition, by the query of docs/spec/data.md#partitions that
# docs/spec/flow.md#disk names (the tables events and sightings).
largest_part() {
  ch "$STAGING" "SELECT max(b) FROM (SELECT table, partition_id, sum(bytes_on_disk) AS b FROM system.parts
    WHERE database = 'bigbrotr' AND active AND table IN ('events', 'sightings')
    GROUP BY table, partition_id)"
}
# mark SERVICE: "<service> <container> <StartedAt, Unix s> <raw StartedAt>" of a staging service, or nothing. The raw
# StartedAt sees two starts in one second; RestartCount is no mark (Docker sets it to 0 on `docker restart`).
mark() {
  c=$(cid "$1") || c=""
  [ -n "$c" ] || return 1
  s=$(docker inspect -f '{{.State.StartedAt}}' "$c") || return 1
  printf '%s %s %s %s\n' "$1" "$c" "$(date -d "$s" +%s)" "$s"
}

if [ "${1:-}" = start ]; then
  test -s "$STAGING/compose.yaml" || acc_fail "no staging stack in $STAGING (docs/spec/deploy.md#staging)"
  rm -rf "$RUN_LOG"; mkdir -p "$RUN_LOG"
  python3 -c 'import time; print(int(time.time() * 1000))' > "$RUN_LOG/RUN_START"
  c=$(cid collect); [ -n "$c" ] || acc_fail "collect does not run in $STAGING"
  revision "$c" > "$RUN_LOG/RUN_COMMIT"
  grep -qxE '[0-9a-f]{40}' "$RUN_LOG/RUN_COMMIT" || acc_fail "the image of collect has no org.opencontainers.image.revision label"
  c=$(cid census); [ -n "$c" ] || acc_fail "census does not run in $STAGING"
  [ "$(revision "$c")" = "$(cat "$RUN_LOG/RUN_COMMIT")" ] || acc_fail "census runs another build than collect"
  run_marks "$RUN_LOG" "$STAGING" collect clickhouse
  { mark collect && mark census; } > "$RUN_LOG/marks.start" || acc_fail "the containers of collect and census cannot be read"
  active_ids > "$RUN_LOG/active.start"
  conns > "$RUN_LOG/conns.start" || true
  [ "$(grep -cE '^[[:space:]]*wss?://' config/tracer-relays.txt 2> /dev/null || true)" -ge 5 ] \
    || acc_fail "config/tracer-relays.txt has fewer than 5 relay URLs: the live oracle needs 5"
  nohup python3 "$ORACLE" listen --count 5 --seconds 3600 --out "$RUN_LOG/oracle" > "$RUN_LOG/oracle.out" 2>&1 &
  end=$(($(date +%s) + 65 * 60))
  echo "$end" > "$RUN_LOG/CREDIT_END"   # the credit loop takes no sample at or after it (Unix s)
  # The one-minute samples, in a loop of their own: status/1, then the history bytes counter (hb, with its time ht in
  # Unix ms) and the rx bytes of collect (rx); null for a failed scrape.
  (
    while [ "$(date +%s)" -lt "$end" ]; do
      t=$(date +%s)
      st=$(bbs status --json 2> /dev/null || echo '{}')
      hb=$(history_bytes || true); ht=$(date +%s%3N); rx=$(collect_rx || true)
      echo "$st" | jq -c --argjson t "$t" --arg df "$(ch_free || echo null)" --arg hb "$hb" --arg ht "$ht" --arg rx "$rx" \
          --arg size "$(ch_size || echo null)" --arg part "$(largest_part || echo null)" '{t: $t,
        free: .disk.free_bytes, df: ($df | tonumber? // null), guard: .disk.history_guard_bytes,
        size: ($size | tonumber? // null), part: ($part | tonumber? // null),
        dedupe: .roles.collect.ingest.dedupe_hit_share, repeated: .roles.collect.ingest.repeated_bodies_share,
        history: .roles.collect.relays.history, done: .roles.collect.relays.history_done,
        wanted: .roles.collect.governor.wanted, neck: (.roles.collect.bottleneck // "missing"),
        hb: ($hb | tonumber? // null), ht: ($ht | tonumber? // null), rx: ($rx | tonumber? // null),
        alerts: [.alerts[]? | {name, fix}]}' >> "$RUN_LOG/status.jsonl" 2> /dev/null \
        || echo "{\"t\": $t}" >> "$RUN_LOG/status.jsonl"
      if echo "$st" | jq -e '.alerts[]? | select(.name == "HistoryCreditZero")' > /dev/null 2>&1; then
        { echo "--- $t"; bbs status history || true; } >> "$RUN_LOG/credit.txt"
      fi
      sleep $(( t + 60 - $(date +%s) > 0 ? t + 60 - $(date +%s) : 0 ))
    done
  ) &
  minutes=$!
  while [ "$(date +%s)" -lt "$end" ]; do
    t=$(date +%s)
    st=$(bbs status --json 2> /dev/null || echo '{}')
    echo "$st" | jq -r --argjson t "$t" '"\($t)\t\(.roles.collect.governor.credit_share // "null")"' >> "$RUN_LOG/credit.tsv" 2> /dev/null \
      || printf '%s\tnull\n' "$t" >> "$RUN_LOG/credit.tsv"
    sleep $(( t + 10 - $(date +%s) > 0 ? t + 10 - $(date +%s) : 0 ))
  done
  wait "$minutes" || true
  python3 -c 'import time; print(int(time.time() * 1000))' > "$RUN_LOG/RUN_END"
  active_ids > "$RUN_LOG/active.end"
  conns > "$RUN_LOG/conns.end" || true
  { mark collect && mark census; } > "$RUN_LOG/marks.end" || : > "$RUN_LOG/marks.end"
  # alert_state at RUN_END (docs/spec/flow.md#alerts): the rows of the run, firing now or with since or resolved_at
  # since RUN_START; a firing after RUN_END would move since.
  start=$(cat "$RUN_LOG/RUN_START")
  pg "$STAGING" "SELECT alert, state, coalesce(to_char(since AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"'), '-'),
                        coalesce(to_char(resolved_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"'), '-')
                 FROM alert_state WHERE alert != 'heartbeat'
                   AND (state = 'firing' OR since >= to_timestamp($start / 1000.0) OR resolved_at >= to_timestamp($start / 1000.0))
                 ORDER BY alert" > "$RUN_LOG/alert_state.tmp" && mv "$RUN_LOG/alert_state.tmp" "$RUN_LOG/alert_state.end"
  exit 0
fi

test -s "$RUN_LOG/RUN_START" || acc_fail "no $RUN_LOG/RUN_START: run the start mode when the run starts"
start=$(cat "$RUN_LOG/RUN_START")
test -s "$RUN_LOG/RUN_END" || acc_fail "no $RUN_LOG/RUN_END: the run did not finish its 65 minutes"
end=$(cat "$RUN_LOG/RUN_END")
# t0, t1: RUN_START and RUN_END in the ClickHouse SQL of the check.
t0="fromUnixTimestamp64Milli(toInt64($start))"; t1="fromUnixTimestamp64Milli(toInt64($end))"
test -s "$RUN_LOG/active.end" || acc_fail "no $RUN_LOG/active.end: the start mode has not finished its 65 minutes"
{ test -s "$RUN_LOG/status.jsonl" && test -s "$RUN_LOG/credit.tsv"; } \
  || acc_fail "no status samples in $RUN_LOG: the start mode did not run"
run_commit "$RUN_LOG"
echo "$ACC_NAME: run commit $(cat "$RUN_LOG/RUN_COMMIT"), the record path as in $(sha)"
no_oom "$RUN_LOG" "$STAGING"
no_insert_rejected "$RUN_LOG" "$STAGING"

# Row 1.
ch "$STAGING" "SELECT DISTINCT relay FROM (SELECT relay, min(first_seen) AS fs FROM bigbrotr.sightings WHERE src = 0
  GROUP BY created_at, id, relay, method HAVING fs >= $t0 AND fs < $t1)" | sort -u > "$RUN_LOG/sighted.txt" \
  || acc_fail "the relays with sightings since RUN_START cannot be read"
span=$(ch "$STAGING" "SELECT toInt64(toUnixTimestamp64Milli(max(fs)) - toUnixTimestamp64Milli(min(fs)))
  FROM (SELECT min(first_seen) AS fs FROM bigbrotr.sightings WHERE src = 0
        GROUP BY created_at, id, relay, method HAVING fs >= $t0 AND fs < $t1)") || acc_fail "the span cannot be read"
check "$span" ">=" 3600000 "first_seen span since RUN_START in ms"
for w in end start; do
  a=$(grep -c . "$RUN_LOG/active.$w" || true); hit=$(comm -12 "$RUN_LOG/active.$w" "$RUN_LOG/sighted.txt" | grep -c . || true)
  if [ "$w" = end ]; then echo "$ACC_NAME: active relays at the end of the run (reported): $a, of them with sightings since RUN_START: $hit"; continue; fi
  echo "$ACC_NAME: active relays at the start of the run: $a, of them with sightings since RUN_START: $hit"
  check "$a" ">" 0 "active relays at the start of the run"
  [ $((hit * 10)) -ge $((a * 9)) ] || acc_fail "active relays with sightings $hit of $a at the start of the run: under 90%"
done
# doctor checks the open insert day itself and reads the stored results of each closed day (docs/spec/cli.md#doctor,
# data.md#write-chain), which maintain writes in its day closure after 00:15 UTC. So every insert day of the run that
# is closed at the check must be covered by `invariants_checked_to` first: wait for it, at most 30 min.
d0=$(date -u -d "@$((start / 1000))" +%Y%m%d); d1=$(date -u -d "@$((end / 1000))" +%Y%m%d)
y=$(date -u -d "yesterday" +%Y%m%d)
need=$d1; [ "$y" -lt "$d1" ] && need=$y   # the last insert day of the run that is closed at the check
i=0
while :; do
  # in the cli service: collect holds no secret of the admin user, which doctor needs
  (cd "$STAGING" && docker compose run --rm -T cli doctor --json) > "$RUN_LOG/doctor.json" 2> /dev/null || true
  jq -e '.format == "bigbrotr.doctor/1"' "$RUN_LOG/doctor.json" > /dev/null || acc_fail "doctor --json printed no bigbrotr.doctor/1"
  [ "$need" -lt "$d0" ] && break   # no insert day of the run is closed: doctor checks the open day itself
  to=$(jq -r '.invariants_checked_to // "" | gsub("-"; "")' "$RUN_LOG/doctor.json")
  echo "$to" | grep -qxE '[0-9]{8}' && [ "$to" -ge "$need" ] && break
  i=$((i + 1)); [ $i -le 60 ] || acc_fail "the day closure has not checked insert day $need of the run (invariants_checked_to ${to:-none}) after 30 min"
  sleep 30
done
jq -e '[.invariants[]] | add == 0' "$RUN_LOG/doctor.json" > /dev/null || acc_fail "doctor: an invariant above 0 (insert days of the run checked to ${to:-the open day})"

s0=$((start / 1000))
jq -s -e --argjson s "$s0" 'length >= 65 and (.[0].t - $s) <= 60 and (.[-1].t - $s) >= 3840
  and ([range(1; length) as $i | .[$i].t - .[$i - 1].t] | max) <= 90' "$RUN_LOG/status.jsonl" > /dev/null \
  || acc_fail "status.jsonl has not one sample each minute from RUN_START for 65 minutes"
jq -s -r '.[] | select(.dedupe == null or .repeated == null or .dedupe < 0.99 or .repeated > 0.01)
  | "\(.t): copies resolved in RAM \(.dedupe), repeated bodies \(.repeated)"' "$RUN_LOG/status.jsonl" > "$RUN_LOG/shares.bad"
if [ -s "$RUN_LOG/shares.bad" ]; then head -n 5 "$RUN_LOG/shares.bad" >&2; acc_fail "copies resolved in RAM under 99% or repeated bodies over 1% in a sample"; fi

n=$(jq '.relays | length' "$RUN_LOG/oracle/done" 2> /dev/null || echo 0)
[ "$n" = 5 ] || acc_fail "the live oracle ran on ${n} relays, not 5 ($RUN_LOG/oracle/done)"
python3 "$ORACLE" check-live --log "$RUN_LOG/oracle" --min-covered 0.9 --min-seconds 3540 || acc_fail "the live oracle on 5 relays"

# Each fired alert: every alert_state row (docs/spec/flow.md#alerts) of the copy at RUN_END, firing then, or with since
# or resolved_at since RUN_START, so an alert that fired and resolved between two status samples counts too; and
# every alert name of a status sample. Its fix: the one status/1
# showed in a sample, else the Fix column of the rule in docs/spec/flow.md#alerts of the commit under test (the gate
# test alerts::every_rule_has_fix_and_anchor holds the code to it).
jq -s -e 'all(.[].alerts[]?; (.fix | length) > 0)' "$RUN_LOG/status.jsonl" > /dev/null || acc_fail "status/1 showed an alert without its fix"
test -e "$RUN_LOG/alert_state.end" || acc_fail "no $RUN_LOG/alert_state.end: the start mode did not copy alert_state at RUN_END"
# alerts.txt: the copy, then each alert name of a status sample that the copy does not hold.
{ cat "$RUN_LOG/alert_state.end"
  jq -r -s '[.[].alerts[]?.name] | unique | .[]' "$RUN_LOG/status.jsonl" | while read -r n; do
    awk -v n="$n" '$1 == n { f = 1 } END { exit !f }' "$RUN_LOG/alert_state.end" || echo "$n status/1 - -"
  done; } > "$RUN_LOG/alerts.txt" || acc_fail "the alerts of the run cannot be listed"
git show "$(sha):docs/spec/flow.md" | awk -F '|' '/^\| Alert \| Severity/ { f = 1; next } f && /^\| `/ { a = $2; gsub(/[` ]/, "", a); x = $6
  gsub(/^ +| +$/, "", x); print a "\t" x; next } f && !/^\|/ { exit }' > "$RUN_LOG/alert-rules.tsv"
test -s "$RUN_LOG/alert-rules.tsv" || acc_fail "docs/spec/flow.md#alerts of the commit under test has no rule table"
while read -r name state since resolved; do
  fix=$(jq -r -s --arg n "$name" '[.[].alerts[]? | select(.name == $n) | .fix | join(" ; ")] | first // empty' "$RUN_LOG/status.jsonl")
  src="status/1"
  if [ -z "$fix" ]; then fix=$(awk -F '\t' -v n="$name" '$1 == n { print $2 }' "$RUN_LOG/alert-rules.tsv"); src="docs/spec/flow.md#alerts"; fi
  [ -n "$fix" ] || acc_fail "alert $name fired in the run (alert_state) and has no fix: no status/1 sample showed it and no rule of flow.md#alerts has that name"
  echo "fired (name its cause in the Close comment): $name, $state, since $since, resolved $resolved · fix ($src): $fix"
done < "$RUN_LOG/alerts.txt"
if grep -q '^HistoryCreditZero ' "$RUN_LOG/alerts.txt" && [ ! -s "$RUN_LOG/credit.txt" ]; then
  acc_fail "HistoryCreditZero fired in the run (alert_state or status/1), but no status sample caught it, so no status history text"
fi
if [ -s "$RUN_LOG/credit.txt" ]; then
  echo "HistoryCreditZero fired; name the cause of each in the Close comment:"; cat "$RUN_LOG/credit.txt"
fi

# Credit settles (docs/spec/flow.md#credit-settles): judged part of window w = [s0 + 3600 w + 300, s0 + 3600 (w + 1)),
# cut at CREDIT_END. A missed sample: a line with no credit_share, or more than 15 s with no line (a 10 s tick with no
# sample) from the start of the judged part, between two lines, or up to its end.
# The judged parts end at the end of the credit loop (CREDIT_END), never later: RUN_END comes after the one-minute loop.
test -s "$RUN_LOG/CREDIT_END" || acc_fail "no $RUN_LOG/CREDIT_END: the start mode did not write the end of the credit loop"
e0=$(cat "$RUN_LOG/CREDIT_END"); [ "$e0" -le $((end / 1000)) ] || e0=$((end / 1000))
awk -F '\t' -v s="$s0" -v e="$e0" '
  function median(a, k,   i, j, x) { for (i = 2; i <= k; i++) { x = a[i]; for (j = i - 1; j >= 1 && a[j] > x; j--) a[j + 1] = a[j]; a[j + 1] = x }
                                     return k % 2 ? a[(k + 1) / 2] : (a[k / 2] + a[k / 2 + 1]) / 2 }
  { t = $1 + 0; if (t < s || t >= e) next; w = int((t - s) / 3600); if (t - s - 3600 * w < 300) next
    m[w]++; at[w, m[w]] = t
    if ($2 == "null" || $2 == "") { printf "missed sample at %d (window %d): no credit_share\n", t, w; holes++; next }
    n[w]++; v[w, n[w]] = $2 + 0 }
  END { for (w = 0; s + 3600 * w + 300 < e; w++) {
          lo = s + 3600 * w + 300; hi = s + 3600 * (w + 1); if (hi > e) hi = e; p = lo
          for (i = 1; i <= m[w]; i++) { if (at[w, i] - p > 15) { printf "missed sample from %d to %d (window %d): no sample\n", p, at[w, i], w; holes++ }; p = at[w, i] }
          if (hi - p > 15) { printf "missed sample from %d to %d (window %d): no sample\n", p, hi, w; holes++ } }
        for (w in n) { k = n[w]; for (i = 1; i <= k; i++) b[i] = v[w, i]; x = median(b, k)
          for (i = 1; i <= k; i++) { d = v[w, i] - x; if (d < 0) d = -d
            if ((x == 0 && d > 0) || (x != 0 && d / x > 0.25)) { printf "window %d: sample %s off the median %s by more than 25%%\n", w, v[w, i], x; bad = 1; break } } }
        if (holes) { printf "%d missed credit samples after the first 300 s of a window: each 10 s sample is judged\n", holes; bad = 1 }
        exit bad }' "$RUN_LOG/credit.tsv" >&2 \
  || acc_fail "credit does not settle within 5 min inside 25%, or a credit sample was missed (docs/spec/flow.md#credit-settles)"
# disk_free_min of [resources] (docs/spec/config.md#resources): dfm_kind auto, size or pct, and dfm its bytes or percent.
dfv=$(awk '/^\[/ { r = ($0 ~ /^\[resources\]/) } r && /^ *disk_free_min *=/ { print; exit }' "$STAGING/bigbrotr.toml")
v=$(echo "$dfv" | sed -n 's/^ *disk_free_min *= *"\([^"]*\)".*/\1/p')
case $v in
  ""|auto) [ -z "$dfv" ] || [ "$v" = auto ] || acc_fail "disk_free_min in $STAGING/bigbrotr.toml cannot be read: $dfv"
           dfm_kind=auto; dfm=0 ;;
  0) dfm_kind=size; dfm=0 ;;
  *%) dfm_kind=pct; dfm=${v%\%}
      echo "$dfm" | grep -qxE '[0-9]+(\.[0-9]+)?' || acc_fail "disk_free_min in $STAGING/bigbrotr.toml cannot be read as a percent: $dfv" ;;
  *) dfm_kind=size
     dfm=$(echo "$v" | awk '{ if (match($0, /^[0-9]+(\.[0-9]+)?/) == 0) exit 1; n = substr($0, 1, RLENGTH); u = substr($0, RLENGTH + 1)
       sub(/^ +/, "", u); m["KB"] = 1e3; m["MB"] = 1e6; m["GB"] = 1e9; m["TB"] = 1e12
       m["KiB"] = 1024; m["MiB"] = 1048576; m["GiB"] = 1073741824; m["TiB"] = 1099511627776; if (!(u in m)) exit 1
       printf "%.0f\n", n * m[u] }') || acc_fail "disk_free_min in $STAGING/bigbrotr.toml cannot be read as a size: $dfv" ;;
esac
echo "$ACC_NAME: disk_free_min $dfm_kind ${dfm}; the history guard is 5/3 of it (docs/spec/flow.md#disk)"
jq -s -r --arg k "$dfm_kind" --argjson v "$dfm" '.[]
  | (if $k == "auto" then (if .part == null then null else ([1e10, 1.2 * .part] | max) end)
     elif $k == "pct" then (if .size == null then null else $v / 100 * .size end) else $v end) as $min
  | (if $min == null or .guard == null then null else ([$min * 5 / 3, .guard] | max) end) as $g
  | select(.free == null or .df == null or $g == null or .free <= $g or .df <= $g)
  | "\(.t): free_bytes \(.free), df \(.df), history guard \($g) (status/1 \(.guard), largest record partition \(.part), volume \(.size))"' \
  "$RUN_LOG/status.jsonl" > "$RUN_LOG/disk.bad" || acc_fail "status.jsonl cannot be read"
if [ -s "$RUN_LOG/disk.bad" ]; then head -n 5 "$RUN_LOG/disk.bad" >&2; acc_fail "free disk fell to the history guard, or a sample has no value the guard needs"; fi

bwv=$(awk '/^\[/ { r = ($0 ~ /^\[resources\]/) } r && /^ *bandwidth *=/ { print; exit }' "$STAGING/bigbrotr.toml")
if [ -z "$bwv" ]; then
  bw=5000000
else
  v=$(echo "$bwv" | sed -n 's/^ *bandwidth *= *"\([^"]*\)".*/\1/p')
  [ "$v" != 0 ] || acc_fail "bandwidth = \"0\" (no limit) in $STAGING/bigbrotr.toml: the row has no rate to judge history against"
  bw=$(echo "$v" | awk '{ if (match($0, /^[0-9]+(\.[0-9]+)?/) == 0) exit 1; n = substr($0, 1, RLENGTH); u = substr($0, RLENGTH + 1)
    sub(/^ +/, "", u); m["KB/s"] = 1e3; m["MB/s"] = 1e6; m["GB/s"] = 1e9; m["TB/s"] = 1e12
    m["KiB/s"] = 1024; m["MiB/s"] = 1048576; m["GiB/s"] = 1073741824; if (!(u in m) || n + 0 <= 0) exit 1
    printf "%.0f\n", n * m[u] }') || bw=""
  [ -n "$bw" ] || acc_fail "bandwidth in $STAGING/bigbrotr.toml cannot be read as a rate (docs/spec/config.md#resources): $bwv"
fi
echo "$ACC_NAME: bandwidth $bw B/s"
# The STAGE column of `status collect` in docs/spec/flow.md#status.
stages='^(sockets|hosts|permits|admission|dedupe|writer|chain|engine|wanted|derived)$'
# history.tsv, one line per one-minute sample: t, ht (ms), hb, rx, work left (true, false or x when the sample has
# not the values of flow.md#status), roles.collect.bottleneck.
jq -r '[.t, (.ht // "x"), (.hb // "x"), (.rx // "x"),
        (if .history == null or .done == null or .wanted == null then "x" else (.done < .history or .wanted > 0) end),
        (.neck // "missing")] | map(tostring) | @tsv' "$RUN_LOG/status.jsonl" > "$RUN_LOG/history.tsv" \
  || acc_fail "status.jsonl cannot be read"
awk -F '\t' -v bw="$bw" -v stages="$stages" '
  function num(x) { return x ~ /^[0-9]+$/ }
  NR > 1 && num(hb) && num($3) {
    if (!num(rx) || !num($4)) { printf "the window from %d has no rx sample of collect at its start or end\n", t; bad = 1 }
    else if ($3 - hb > $4 - rx) { printf "history bytes %d from %d are more than the %d rx bytes of the network namespace of collect\n", $3 - hb, t, $4 - rx; bad = 1 } }
  NR > 1 && (left == "x" || $5 == "x") { printf "the window from %d to %d has a status sample without the history work values\n", t, $1; bad = 1 }
  NR > 1 && left != "x" && $5 != "x" && (left == "true" || $5 == "true") {
    if (!num(hb) || !num($3) || !num(ht) || !num($2) || $2 <= ht) {
      printf "the window from %d to %d has work left and no history bytes sample at its start or end (a failed scrape of collect)\n", t, $1; bad = 1 }
    else { rate = ($3 - hb) * 1000 / ($2 - ht)
      if (rate < 0.9 * bw) {
        why = ""
        if (left == "true" && neck !~ stages) why = t ": \"" neck "\""
        else if ($5 == "true" && $6 !~ stages) why = $1 ": \"" $6 "\""
        if (why != "") { printf "history %.2f MB/s from %d to %d, under 90%% of %.2f MB/s, work left in %s, and a sample with work left names no stage in roles.collect.bottleneck (%s)\n",
                                rate / 1e6, t, $1, bw / 1e6, (left == "true" && $5 == "true") ? "both samples" : "one sample", why; bad = 1 } } } }
  { t = $1; ht = $2; hb = $3; rx = $4; left = $5; neck = $6 }
  END { exit bad }' "$RUN_LOG/history.tsv" \
  || acc_fail "history under 90% of bandwidth while work was left, with no stage named in each sample with work left, a history, rx or status sample missed, or history bytes above the rx bytes of collect"

ch "$STAGING" "SELECT 0, r.url, toString(toDate(c.at)), countIf(c.type = 'open'),
    countIf((c.type = 'open' AND c.status = 'fail' AND c.reason = 'http'
             AND (coalesce(c.http_status, 0) IN (429, 403) OR (coalesce(c.http_status, 0) = 503 AND c.retry_after IS NOT NULL)))
            OR (c.type = 'read' AND c.status = 'fail' AND c.reason = 'rate-limited'))
  FROM bigbrotr.checks AS c INNER JOIN (SELECT id, any(url) AS url FROM bigbrotr.relays GROUP BY id) AS r ON r.id = c.relay
  WHERE c.at >= $t0 AND c.at < $t1 AND c.relay != 0 AND c.type IN ('open', 'read')
  GROUP BY r.url, toDate(c.at)" > "$RUN_LOG/refusals.tsv" || acc_fail "the refusals cannot be read from checks"
echo "refusals per family from the checks rows (reported; the pass value is a v1.0 row):"
python3 "$ORACLE" refusal --samples "$RUN_LOG/refusals.tsv" --share 0.10 --relays 0.05 || true
ch "$STAGING" "SELECT r.url, count(), countIf(toString(s.status) = 'refused'), countIf(toString(s.status) = 'inconsistent')
  FROM bigbrotr.sessions AS s FINAL INNER JOIN (SELECT id, any(url) AS url FROM bigbrotr.relays GROUP BY id) AS r ON r.id = s.relay
  WHERE s.started >= $t0 AND s.started < $t1 GROUP BY r.url" > "$RUN_LOG/sessions-status.tsv" \
  || acc_fail "the sessions cannot be read"
echo "refused and inconsistent shares of the sessions since RUN_START, per family (reported):"
cut -f1 "$RUN_LOG/sessions-status.tsv" | python3 "$ORACLE" software > "$RUN_LOG/sessions-family.txt" || acc_fail "the families of the sessions cannot be read"
awk -F '\t' 'NR == FNR { split($0, w, "  "); fam[w[1]] = w[2]; next }
  { f = ($1 in fam) ? fam[$1] : "unknown"; n[f] += $2; r[f] += $3; i[f] += $4 }
  END { for (f in n) printf "  %s: %d sessions, refused %.2f%%, inconsistent %.2f%%\n", f, n[f], 100 * r[f] / n[f], 100 * i[f] / n[f] }' \
  "$RUN_LOG/sessions-family.txt" "$RUN_LOG/sessions-status.tsv" | sort
pg "$STAGING" "SELECT r.url FROM relay_status AS s JOIN relay AS r ON r.id = s.relay WHERE s.broad_filters_refused" \
  | python3 "$ORACLE" software | awk '{ print $2 }' | sort | uniq -c | sed 's/^/broad filters refused: /'

# Row 11.
# relay_state_log is read in PostgreSQL, its authority (docs/spec/data.md#relays: the census writes it in the
# transaction of the change and the ClickHouse copy after it). The rounds are a ClickHouse table.
unknown=$(ch "$STAGING" "SELECT arrayStringConcat(groupArray(toString(round)), ',') FROM bigbrotr.rounds
  WHERE toString(status) = 'unknown' AND started >= $t0 - INTERVAL 1 DAY AND started < $t1") \
  || acc_fail "the rounds cannot be read"
n=$(pg "$STAGING" "SELECT count(*) FROM (
    SELECT relay, at, from_state, to_state, health, round_outcome, round,
           lag(health) OVER (PARTITION BY relay ORDER BY at) AS before
    FROM relay_state_log) AS l
  WHERE at >= to_timestamp($start / 1000.0) AND at < to_timestamp($end / 1000.0) AND from_state IS NOT DISTINCT FROM to_state AND before IS NOT NULL
    AND health IS DISTINCT FROM before
    AND (round_outcome IN ('unknown', 'refused') OR round = ANY('{${unknown}}'::integer[]))") \
  || acc_fail "relay_state_log cannot be read"
echo "$ACC_NAME: health changes from an unknown or refused round since RUN_START: $n"
check "$n" == 0 "health changes from an unknown or refused round"
pgn=$(pg "$STAGING" "SELECT count(*) FROM relay_state_log WHERE at >= to_timestamp($start / 1000.0) AND at < to_timestamp($end / 1000.0)") || pgn="?"
chn=$(ch "$STAGING" "SELECT count() FROM (SELECT DISTINCT relay, at FROM bigbrotr.relay_state_log
                     WHERE at >= $t0 AND at < $t1)") || chn="?"
echo "$ACC_NAME: relay_state_log rows since RUN_START: PostgreSQL $pgn, ClickHouse copy $chn (reported)"

python3 "$ORACLE" check-states --run "$RUN_LOG" || acc_fail "relay_state_log differs from the state computed again from the checks rows"

# The cut clock hours: h0 holds RUN_START, h1 holds RUN_END (Unix s); lo and hi bound the opens that count.
test -s "$RUN_LOG/marks.start" || acc_fail "no $RUN_LOG/marks.start: the start mode did not mark collect and census"
h0=$((start / 1000 / 3600 * 3600)); h1=$(((end - 1) / 1000 / 3600 * 3600)); now=$(date +%s)
{ mark collect && mark census; } > "$RUN_LOG/marks.check" || : > "$RUN_LOG/marks.check"
lo="$t0"; hi="$t1"
if [ $((h0 * 1000)) = "$start" ]; then :
elif [ "$(awk -v h="$h0" '$3 >= h { n++ } END { print n + 0 }' "$RUN_LOG/marks.start")" = 0 ]; then
  lo="toDateTime64($h0, 3)"; echo "$ACC_NAME: the clock hour from $h0 counts whole: collect and census ran before it began"
else
  echo "$ACC_NAME: the clock hour from $h0 is cut by RUN_START and not judged whole: collect or census started inside it"
fi
if [ $((h1 * 1000 + 3600000)) = "$end" ]; then :
elif [ "$now" -ge $((h1 + 3600)) ] && cmp -s "$RUN_LOG/marks.start" "$RUN_LOG/marks.check"; then
  hi="toDateTime64($((h1 + 3600)), 3)"; echo "$ACC_NAME: the clock hour from $h1 counts whole: collect and census kept their containers"
else
  echo "$ACC_NAME: the clock hour from $h1 is cut by RUN_END and not judged whole: it has not ended, or collect or census changed container or restarted"
fi
DIALLED="status != 'skip' AND reason != 'blocked-address'"   # an open row that made no connection does not count
ch "$STAGING" "SELECT 'relay', toString(relay), toString(toStartOfHour(at, 'UTC')), count() FROM bigbrotr.checks
    WHERE type = 'open' AND relay != 0 AND $DIALLED AND at >= $lo AND at < $hi GROUP BY relay, toStartOfHour(at, 'UTC') HAVING count() > 12
  UNION ALL
  SELECT 'host', toString(host), toString(toStartOfHour(at, 'UTC')), count() FROM bigbrotr.checks
    WHERE type = 'open' AND $DIALLED AND at >= $lo AND at < $hi GROUP BY host, toStartOfHour(at, 'UTC') HAVING count() > 60" \
  > "$RUN_LOG/connections-over.tsv" || acc_fail "the open rows of checks cannot be read"
if [ -s "$RUN_LOG/connections-over.tsv" ]; then
  head -n 20 "$RUN_LOG/connections-over.tsv"; acc_fail "new connections in an hour over 12 for a relay or over 60 for a host"
fi
{ test -s "$RUN_LOG/conns.start" && test -s "$RUN_LOG/conns.end"; } || acc_fail "no bb_net_connections_opened_total copies in $RUN_LOG: the connections without a checks row cannot be counted"
opens=$(ch "$STAGING" "SELECT count() FROM bigbrotr.checks WHERE type = 'open' AND $DIALLED AND at >= $t0
                                  AND at < $t1") || acc_fail "the open rows of checks cannot be counted"
# A restart resets the counter: at RUN_END collect and census must be the containers of RUN_START, not restarted.
if cmp -s "$RUN_LOG/marks.start" "$RUN_LOG/marks.end"; then
  echo "$ACC_NAME: connections that wrote no checks row: $(($(cat "$RUN_LOG/conns.end") - $(cat "$RUN_LOG/conns.start") - opens)) (bb_net_connections_opened_total of collect and census in the run, less the $opens open rows of checks in [RUN_START, RUN_END); collect and census kept their containers)"
else
  echo "$ACC_NAME: connections that wrote no checks row: collect or census restarted: not counted (its counter was reset; containers at RUN_START: $(tr '\n' ';' < "$RUN_LOG/marks.start") at RUN_END: $(tr '\n' ';' < "$RUN_LOG/marks.end"))"
fi
echo "$ACC_NAME: rows 1 and 11 pass"
