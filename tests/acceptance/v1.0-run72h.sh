#!/bin/sh
# v1.0 exit, row 1 of docs/EXIT.md#v1.0: 72 h of `collect` on 200 relays on the staging stack (project bigbrotr-staging;
# the run replaces the soak for its time). Its install folder is the folder of that Compose project (the label
# com.docker.compose.project.working_dir of its collect container); lib.sh reads the engines through it (ch, pg: its
# secrets/ch_admin) and runs the product through its wrapper (bb). Two modes:
#   sh tests/acceptance/v1.0-run72h.sh start   when collect starts, under tmux or systemd-run. It writes RUN_COMMIT (the
#                                              label org.opencontainers.image.revision of the image that collect runs,
#                                              docs/spec/code.md#acceptance), RUN_START (Unix ms) and the container Id and
#                                              raw StartedAt of collect and clickhouse (run_marks) into $RUN_LOG. Then for 72 h, each
#                                              minute from RUN_START: the collect cgroup memory (memory.tsv: memory.current
#                                              read from the host, /sys/fs/cgroup/system.slice/docker-<id>.scope/, as
#                                              no_oom does; the image has no shell and no cat; the container id is looked
#                                              up at each sample), the two
#                                              shares of status/1 `roles.collect.ingest` (shares.tsv), the open alerts
#                                              with their fix (alerts.tsv) and, when HistoryCreditZero starts to fire,
#                                              the text of `status --why credit` (credit.txt). In one random hour between
#                                              hour 12 and hour 70 it runs the live oracle.
#   sh tests/acceptance/v1.0-run72h.sh         the check, after the run and before the soak takes the stack back
# The check counts only what was written since RUN_START, with its own SQL. Pass values (start values unless the spec
# fixes them; the words of docs/EXIT.md "Runs"):
# - the run: RUN_COMMIT is an ancestor of the commit under test and the record path is the same (run_commit);
# - the setup: the `[collect] relays` list of the staging bigbrotr.toml (its install folder, the staging install
#   /work/staging/current of docs/EXIT.md#runs) holds exactly 200 distinct URLs (compared lower case, with no trailing
#   slash); they hold at least 5 software families of tests/acceptance/data/families.tsv; at least 5 of them had an
#   `ok` `neg` session since RUN_START (NIP-77 relays, from the run's own record), strfry and at least one other family
#   among them;
# - span >= 259200 s (72 h) since RUN_START, and relays with sightings >= 180 in [RUN_START, RUN_START + 72 h); every
#   invariant of doctor/1 is 0, from `doctor --full --json` (it sweeps every partition again; plain doctor reads the
#   stored day results, cli.md#doctor);
# - copies resolved in RAM >= 99% and repeated bodies <= 1% (status/1 `ingest`) in every sample, one each minute from
#   RUN_START to the end of the run;
# - oom_kill 0 for collect and clickhouse (no_oom: oom_kill 0 in the cgroup memory.events, then the same container
#   Id and raw StartedAt as at RUN_START, and running);
#   RestartCount is no mark: Docker sets it to 0 on `docker restart`, on a stop and start and on a daemon restart, and
#   the cgroup of a start after an OOM kill of the main process reads 0 again; the run does not read `docker events`
#   either (the daemon keeps only its last 256 events). The marks of docs/EXIT.md#runs see every OOM kill;
# - collector memory: mean of the last hour <= 1.1 x mean of hour 3 (hours 1 and 2 are the warm-up);
# - the live oracle of the sampled hour as v0.1 row 2: its log started at or after RUN_START; each relay it listened to
#   (the first 4 of config/tracer-relays.txt; done.relays holds 4) is in the [collect] relays list; 0 missing, 0 found
#   only by another method, covered >= 90%;
# - no InsertRejected (no_insert_rejected: system.query_log and alert_state);
# - each HistoryCreditZero is printed with the `status --why credit` text taken when it started; when alert_state shows
#   that it fired since RUN_START, that text must exist. Limit: alert_state keeps one row per alert, so a script cannot
#   count firings; once credit.txt holds one text, a second firing that starts and ends between two minute samples has
#   no text of its own;
# - refusal: relays with refusals in more than 10% of their connection attempts on a day are at most 5% of the relays
#   of the run, judged over all relays and reported per software family (oracle.py refusal), from the `checks` rows
#   since RUN_START (collect and census): attempts = the `open` rows that dialed the relay; refusals = the refused
#   class of census.md#refused. An `open` row made no attempt when census.md#check-result says no dial happened:
#   status `skip` (the check did not run: a paused host, census.md#pace step 4), reason `blocked-address` (the dial
#   guard refused the address) and status `unknown` (a fault on this installation's side, reason `monitor`; it is
#   never relay evidence). Leaving these out only makes the share larger (a refused answer is a `fail` row);
# - reported: the shares of refused and inconsistent sessions and the broad-filter flags per family, and the
#   `sessions` bytes per day (the study "Sessions bytes per day": the bytes on disk of `sessions` times the share of
#   its rows started since RUN_START, over the days since RUN_START).
# Tools: docker compose, jq, python3.
set -eu
ACC_NAME=v1.0-run72h
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need "docker compose" jq python3
P=bigbrotr-staging
RUN_LOG=/work/staging/run72h
RUN_S=$((72 * 3600))
ORACLE=tests/acceptance/oracle/oracle.py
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

if [ "${1:-}" = start ]; then
  DIR=$(stack_dir) || exit 1
  mkdir -p "$RUN_LOG"
  rm -f "$RUN_LOG"/memory.tsv "$RUN_LOG"/shares.tsv "$RUN_LOG"/alerts.tsv "$RUN_LOG"/credit.txt "$RUN_LOG"/oracle.out
  c=$(docker inspect -f '{{index .Config.Labels "org.opencontainers.image.revision"}}' "$(cid collect)")
  echo "$c" | grep -qxE '[0-9a-f]{40}' || fail "the image of collect on $P has no label org.opencontainers.image.revision"
  echo "$c" > "$RUN_LOG/RUN_COMMIT"
  python3 -c 'import time; print(int(time.time() * 1000))' > "$RUN_LOG/RUN_START"
  run_marks "$RUN_LOG" "$DIR" collect clickhouse
  t0=$(($(cat "$RUN_LOG/RUN_START") / 1000)); end=$((t0 + RUN_S))
  listen=$((t0 + (12 + $(od -An -N1 -tu1 /dev/urandom) % 58) * 3600)); credit_was=0
  while [ "$(date +%s)" -lt "$end" ]; do
    t=$(date +%s)
    echo "$t $(mem_now)" >> "$RUN_LOG/memory.tsv"
    st=$(status_json)
    echo "$st" | jq -r --arg t "$t" '"\($t) \(.roles.collect.ingest.dedupe_hit_ratio // "null") \(.roles.collect.ingest.repeated_bodies_ratio // "null")"' \
      2> /dev/null | grep . >> "$RUN_LOG/shares.tsv" || echo "$t null null" >> "$RUN_LOG/shares.tsv"
    echo "$st" | jq -r --arg t "$t" '.alerts[]? | "\($t)\t\(.name)\t\(.fix // [] | join(" ; "))"' >> "$RUN_LOG/alerts.tsv" 2> /dev/null || true
    if echo "$st" | jq -e '.alerts[]? | select(.name == "HistoryCreditZero")' > /dev/null 2>&1; then
      if [ "$credit_was" = 0 ]; then { echo "--- $t"; bb "$DIR" status --why credit 2>&1 || true; } >> "$RUN_LOG/credit.txt"; fi
      credit_was=1
    else
      credit_was=0
    fi
    if [ "$t" -ge "$listen" ] && [ ! -e "$RUN_LOG/oracle.out" ]; then
      nohup python3 "$ORACLE" listen --count 4 --seconds 3600 --out "$RUN_LOG/oracle" > "$RUN_LOG/oracle.out" 2>&1 &
    fi
    now=$(date +%s); sleep $((60 - (now - t0) % 60))
  done
  exit 0
fi

test -s "$RUN_LOG/RUN_START" || fail "no $RUN_LOG/RUN_START: run the start mode when collect starts"
start=$(cat "$RUN_LOG/RUN_START")
DIR=$(stack_dir) || exit 1
for f in RUN_COMMIT restarts memory.tsv shares.tsv; do
  test -s "$RUN_LOG/$f" || fail "no $RUN_LOG/$f: the start mode did not run"
done
echo "commit of the run: $(cat "$RUN_LOG/RUN_COMMIT")"
run_commit "$RUN_LOG"
S="fromUnixTimestamp64Milli(toInt64($start))"

# The setup: the relays of the run are the [collect] relays list of the staging bigbrotr.toml; NIP-77 from the record.
TOML="$DIR/bigbrotr.toml"
test -s "$TOML" || fail "no bigbrotr.toml of the staging stack at $TOML"
python3 -c 'import sys, tomllib
r = tomllib.load(open(sys.argv[1], "rb")).get("collect", {}).get("relays", "discovered")
if not isinstance(r, list): sys.exit("[collect] relays is %r, not a list of URLs" % (r,))
print("\n".join(str(u).strip().lower().rstrip("/") for u in r))' "$TOML" > "$RUN_LOG/run-relays.all" \
  || fail "the [collect] relays of $TOML is not a list of URLs: row 1 runs on a list of 200 relays"
sort -u "$RUN_LOG/run-relays.all" > "$RUN_LOG/run-relays.txt"
echo "setup: [collect] relays of $TOML lists $(grep -c . "$RUN_LOG/run-relays.all" || true) URLs, $(grep -c . "$RUN_LOG/run-relays.txt" || true) distinct"
ch "$DIR" "SELECT DISTINCT r.nurl FROM bigbrotr.sessions AS s
  INNER JOIN (SELECT id, any(replaceRegexpOne(lower(url), '/+\$', '')) AS nurl FROM bigbrotr.relays GROUP BY id) AS r ON r.id = s.relay
  WHERE s.method = 'neg' AND s.status = 'ok' AND s.started >= $S FORMAT TSV" > "$RUN_LOG/neg-ok.txt" \
  || fail "the neg sessions since RUN_START cannot be read"
python3 "$ORACLE" software < "$RUN_LOG/run-relays.txt" | awk '{ print $2 }' > "$RUN_LOG/run-families.txt"
while read -r u; do if grep -qxF -e "$u" "$RUN_LOG/neg-ok.txt"; then echo 1; else echo 0; fi; done < "$RUN_LOG/run-relays.txt" \
  > "$RUN_LOG/run-neg.txt"
paste "$RUN_LOG/run-relays.txt" "$RUN_LOG/run-neg.txt" "$RUN_LOG/run-families.txt" > "$RUN_LOG/run-families.tsv"
[ "$(grep -c . "$RUN_LOG/run-families.tsv" || true)" = "$(grep -c . "$RUN_LOG/run-relays.txt" || true)" ] \
  || fail "the software families of the relays of the run cannot be read"
setup=$(awk -F '\t' '{ n++; if ($3 != "unknown" && !($3 in f)) { f[$3] = 1; nf++ } if ($2 == 1) { k++; if ($3 == "strfry") s++; else if ($3 != "unknown") o++ } }
  END { printf "%d %d %d %d %d\n", n, nf, k, s, o }' "$RUN_LOG/run-families.tsv")
read -r n_relays n_fam n_neg n_strfry n_other <<EOF
$setup
EOF
echo "setup: $n_relays relays listed, $n_fam families, $n_neg NIP-77 relays since RUN_START ($n_strfry strfry, $n_other of other families)"
check "$n_relays" == 200 "distinct relays of the [collect] relays list"
check "$n_fam" ">=" 5 "software families of the relays of the run"
check "$n_neg" ">=" 5 "relays of the run with an ok neg session (NIP-77)"
check "$n_strfry" ">=" 1 "strfry relays among the NIP-77 relays"
check "$n_other" ">=" 1 "NIP-77 relays of a family other than strfry"

# Per relay: first and last sighting since RUN_START, and the sightings inside the run (before RUN_START + RUN_S):
# the relays are counted inside the run; the span may reach past its end (a later sighting still shows collect ran).
ch "$DIR" "SELECT relay, toUnixTimestamp64Milli(min(fs)), toUnixTimestamp64Milli(max(fs)), countIf(fs < $S + INTERVAL $RUN_S SECOND)
  FROM (SELECT relay, min(first_seen) AS fs FROM bigbrotr.sightings WHERE src = 0
        GROUP BY created_at, id, relay, method HAVING fs >= $S) GROUP BY relay FORMAT TSV" > "$RUN_LOG/sightings-relays.tsv" \
  || fail "the sightings since RUN_START cannot be read"
relays=$(awk -F '\t' '$4 > 0' "$RUN_LOG/sightings-relays.tsv" | grep -c . || true)
span=$(awk 'NR == 1 { a = $2; b = $3 } { if ($2 < a) a = $2; if ($3 > b) b = $3 } END { printf "%d", NR ? (b - a) / 1000 : 0 }' "$RUN_LOG/sightings-relays.tsv")
echo "since RUN_START: relays with sightings in the run $relays, span $span s"
check "$relays" ">=" 180 "relays with sightings since RUN_START, inside the run"
check "$span" ">=" "$RUN_S" "span of the sightings since RUN_START, s"
bb "$DIR" doctor --full --json | jq -e '.format == "bigbrotr.doctor/1" and ([.invariants[]] | add) == 0' > /dev/null || fail "doctor: an invariant above 0"

# The shares of status, one sample each minute from RUN_START.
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

awk '$2 ~ /^[0-9]+$/ { n++; t[n] = $1; m[n] = $2; if (n == 1) t0 = $1 } END {
  last = t[n]; if (last - t0 < 72 * 3600 - 120) { print "samples cover " int((last - t0) / 3600) " h, under 72"; exit 1 }
  for (i = 1; i <= n; i++) { if (t[i] >= t0 + 7200 && t[i] < t0 + 10800) { a += m[i]; na++ } if (t[i] > last - 3600) { b += m[i]; nb++ } }
  if (!na || !nb) { print "no samples in hour 3 or in the last hour"; exit 1 }
  printf "collector memory: hour 3 %.0f MB, last hour %.0f MB, ratio %.2f\n", a / na / 1e6, b / nb / 1e6, (b / nb) / (a / na)
  exit (b / nb > 1.1 * a / na) }' "$RUN_LOG/memory.tsv" || fail "collector memory grew over 1.1 x, or the samples do not cover the run"

os=$(jq -r '.start_ms // empty' "$RUN_LOG/oracle/done" 2> /dev/null || true)
check "${os:-none}" ">=" "$start" "start of the live oracle log (Unix ms), against RUN_START"
out=$(jq -r '.relays[]' "$RUN_LOG/oracle/done" | tr '[:upper:]' '[:lower:]' | sed 's:/*$::' | grep -vxF -f "$RUN_LOG/run-relays.txt" | head -n 1) || true
[ -z "$out" ] || fail "the live oracle listened to $out, which is not in the [collect] relays of $TOML: put the first 4 lines of config/tracer-relays.txt in the list"

check "$(jq '.relays | length' "$RUN_LOG/oracle/done" 2> /dev/null || echo none)" == 4 "relays the live oracle listened to"
oracle_ch check-live --log "$RUN_LOG/oracle" --min-covered 0.9 --min-seconds 3540 || fail "the live oracle of the sampled hour"

no_insert_rejected "$RUN_LOG" "$DIR"
echo "no InsertRejected since RUN_START"
fired=$(pg "$DIR" "SELECT count(*) FROM alert_state WHERE alert = 'HistoryCreditZero' AND (state = 'firing'
          OR since >= to_timestamp($start / 1000.0) OR resolved_at >= to_timestamp($start / 1000.0))") || fail "alert_state cannot be read"
if [ -s "$RUN_LOG/credit.txt" ]; then
  echo "HistoryCreditZero fired; name the cause of each in the Close comment:"; cat "$RUN_LOG/credit.txt"
elif [ "$fired" != 0 ]; then
  fail "HistoryCreditZero fired since RUN_START (alert_state), but no sample took its status --why credit text"
fi

# One line per relay and day: "0 <url> <day> <connection attempts> <refusals>" (the refused class, census.md#refused);
# an attempt is an `open` row that dialed: not skip, not unknown, not blocked-address (census.md#check-result).
ch "$DIR" "SELECT 0, r.url, toString(toDate(c.at)), countIf(c.type = 'open' AND c.status NOT IN ('skip', 'unknown') AND c.reason != 'blocked-address'),
    countIf((c.type = 'open' AND c.status = 'fail' AND c.reason = 'http'
             AND (coalesce(c.http_status, 0) IN (429, 403) OR (coalesce(c.http_status, 0) = 503 AND c.retry_after IS NOT NULL)))
            OR (c.type = 'read' AND c.status = 'fail' AND c.reason = 'rate-limited'))
  FROM bigbrotr.checks AS c INNER JOIN (SELECT id, any(url) AS url FROM bigbrotr.relays GROUP BY id) AS r ON r.id = c.relay
  WHERE c.at >= $S AND c.relay != 0 AND c.type IN ('open', 'read')
  GROUP BY r.url, toDate(c.at)" > "$RUN_LOG/refusals.tsv" || fail "the checks rows cannot be read"
test -s "$RUN_LOG/refusals.tsv" || fail "no checks rows since RUN_START: the refusal measure has no data"
python3 "$ORACLE" refusal --samples "$RUN_LOG/refusals.tsv" --share 0.10 --relays 0.05 || fail "refusal above 5% of the relays"

# Reported. One line per relay: "<url> <sessions> <refused> <inconsistent>", the sessions started since RUN_START.
ch "$DIR" "SELECT r.url, count(), countIf(s.status = 'refused'), countIf(s.status = 'inconsistent')
  FROM bigbrotr.sessions AS s FINAL INNER JOIN (SELECT id, any(url) AS url FROM bigbrotr.relays GROUP BY id) AS r ON r.id = s.relay
  WHERE s.started >= $S GROUP BY r.url" > "$RUN_LOG/sessions-status.tsv" || fail "the sessions cannot be read"
cut -f1 "$RUN_LOG/sessions-status.tsv" | python3 "$ORACLE" software > "$RUN_LOG/sessions-family.txt"
echo "shares of refused and inconsistent sessions, per family:"
paste "$RUN_LOG/sessions-status.tsv" "$RUN_LOG/sessions-family.txt" | awk '{ n[$6] += $2; r[$6] += $3; i[$6] += $4 }
  END { for (f in n) printf "  %-20s sessions %d · refused %.2f%% · inconsistent %.2f%%\n", f, n[f], 100 * r[f] / n[f], 100 * i[f] / n[f] }'
pg "$DIR" "SELECT rtrim(lower(r.url), '/') FROM relay_status AS s JOIN relay AS r ON r.id = s.relay WHERE s.broad_filters_refused" \
  | grep -Fx -f "$RUN_LOG/run-relays.txt" | python3 "$ORACLE" software | awk '{ print $2 }' | sort | uniq -c \
  | sed 's/^/broad filters refused, relays of the run: /' || true
days=$(awk -v s="$start" -v n="$(date +%s)" 'BEGIN { printf "%.3f", (n - s / 1000) / 86400 }')
ch "$DIR" "SELECT formatReadableSize((SELECT sum(bytes_on_disk) FROM system.parts WHERE database = 'bigbrotr' AND table = 'sessions' AND active)
    * (SELECT countIf(started >= $S) / greatest(count(), 1) FROM bigbrotr.sessions) / $days)" \
  | sed "s/^/sessions bytes on disk per day, the rows since RUN_START over $days days: /"
echo "$ACC_NAME: row 1 passes"
