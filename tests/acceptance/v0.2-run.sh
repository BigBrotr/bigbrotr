#!/bin/sh
# v0.2 exit, row 4 of docs/EXIT.md#v0.2: 65 minutes of `collect` (one hour of span plus the start-up) on 200 relays of
# at least 5 software families, 5 of them NIP-77 relays (strfry and one other), on the staging stack (/work/staging,
# project bigbrotr-staging; the run replaces the soak for its time). Rows 5 and 6 (v0.2-history-oracle.sh,
# v0.2-nip77.sh) judge sessions of this run. STAGING is its install folder (default /work/staging/current when it
# holds a compose.yaml, else /work/staging). Two modes:
#   sh tests/acceptance/v0.2-run.sh start   when collect starts, under tmux or systemd-run: a new run in $RUN_LOG. It
#                                           writes RUN_START (Unix ms), RUN_COMMIT (the label
#                                           org.opencontainers.image.revision of the image that collect runs,
#                                           docs/spec/code.md#acceptance) and the container Id and raw StartedAt of
#                                           collect and clickhouse (lib.sh run_marks), and starts the live oracle for
#                                           3,600 s. Then for 65 minutes, each minute from RUN_START, with its Unix
#                                           time: the two shares of status/1 `roles.collect.ingest` (shares.tsv) and
#                                           the sum of the cold bytes of the relay_status rows (cold.tsv); and every
#                                           10 minutes, when the history credit is 0, the `status --why credit` text
#                                           (credit.txt)
#   sh tests/acceptance/v0.2-run.sh         the check, after the run
# The check counts only what was written since RUN_START, with its own SQL (CH: the staging ClickHouse; PG: its
# PostgreSQL). Pass values (start values unless the spec fixes them; the words of a run: docs/EXIT.md#runs):
# - the run is on the code under test (lib.sh run_commit): RUN_COMMIT is an ancestor of the commit under test (COMMIT,
#   default the head of origin/dev) and the record path is the same in both;
# - span >= 3600 s and relays with sightings >= 180 of 200, since RUN_START; every invariant of doctor/1 is 0;
# - copies resolved in RAM >= 99% and repeated bodies <= 1% (status/1 `ingest`) in every sample, one each minute from
#   RUN_START for 65 minutes, and in one more read at the check. A minute with no sample fails, and so does a sample
#   with no share;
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
# - reported, no pass value: the relays whose host was paused in the run (refused_until at or after RUN_START), the
#   relays with refused and inconsistent sessions and the broad-filter flags, each per family. The refusal measure
#   comes at v0.3, from the checks rows; its pass value is a row of the v1.0 runs.
# Tools: docker, docker compose, jq, python3, awk, git.
set -eu
ACC_NAME=v0.2-run
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need docker "docker compose" jq python3 awk git
if [ -z "${STAGING:-}" ]; then
  STAGING=/work/staging; [ -e /work/staging/current/compose.yaml ] && STAGING=/work/staging/current
fi
BB=${BB:-docker compose -p bigbrotr-staging exec -T collect bigbrotr}
CH=${CH:-docker compose -p bigbrotr-staging exec -T clickhouse clickhouse-client --user bigbrotr --password bigbrotr}
# PG prints one column: the script expands it with no quotes, so it can hold no quoted separator.
PG=${PG:-docker compose -p bigbrotr-staging exec -T postgres psql -U bigbrotr -d bigbrotr -At}
RUN_LOG=${RUN_LOG:-/work/staging/run-v0.2}
export RUN_LOG
ORACLE=tests/acceptance/oracle/oracle.py
fail() { echo "v0.2-run: $*" >&2; exit 1; }

if [ "${1:-}" = start ]; then
  mkdir -p "$RUN_LOG"
  # The files of an earlier run in this folder go first: RUN_START last, so a start that fails leaves no run.
  rm -f "$RUN_LOG/RUN_START" "$RUN_LOG/RUN_COMMIT" "$RUN_LOG/shares.tsv" "$RUN_LOG/cold.tsv" "$RUN_LOG/credit.txt"
  c=$(cd "$STAGING" && docker compose ps -q collect | head -n 1)
  [ -n "$c" ] || fail "collect does not run in $STAGING"
  rc=$(docker inspect -f '{{index .Config.Labels "org.opencontainers.image.revision"}}' "$c")
  echo "$rc" | grep -qxE '[0-9a-f]{40}' \
    || fail "the image of collect in $STAGING has no label org.opencontainers.image.revision with a full commit: no RUN_COMMIT"
  echo "$rc" > "$RUN_LOG/RUN_COMMIT"
  python3 -c 'import time; print(int(time.time() * 1000))' > "$RUN_LOG/RUN_START"
  run_marks "$RUN_LOG" "$STAGING" collect clickhouse
  nohup python3 "$ORACLE" listen --count 4 --seconds 3600 --out "$RUN_LOG/oracle" > "$RUN_LOG/oracle.out" 2>&1 &
  end=$(($(cat "$RUN_LOG/RUN_START") / 1000 + 65 * 60))
  n=0
  while [ "$(date +%s)" -lt "$end" ]; do
    t=$(date +%s)
    st=$($BB status --json 2> /dev/null) || st='{}'
    echo "$st" | jq -r --arg t "$t" '"\($t) \(.roles.collect.ingest.dedupe_hit_ratio // "null") \(.roles.collect.ingest.repeated_bodies_ratio // "null")"' \
      2> /dev/null | grep . >> "$RUN_LOG/shares.tsv" || echo "$t null null" >> "$RUN_LOG/shares.tsv"
    c=$($PG -c "SELECT coalesce(sum(cold_bytes), 0) FROM relay_status" < /dev/null) && echo "$t $c" >> "$RUN_LOG/cold.tsv"
    if [ $((n % 10)) = 0 ] && echo "$st" | jq -e '.roles.collect.governor.credit_ratio == 0' > /dev/null 2>&1; then
      { echo "--- $t"; $BB status --why credit || true; } >> "$RUN_LOG/credit.txt"
    fi
    n=$((n + 1))
    now=$(date +%s); sleep $((t + 60 > now ? t + 60 - now : 0))   # the next sample 60 s after this one began
  done
  exit 0
fi

test -s "$RUN_LOG/RUN_START" || fail "no $RUN_LOG/RUN_START: run the start mode when collect starts"
start=$(cat "$RUN_LOG/RUN_START")
$BB --version > /dev/null 2>&1 || fail "no collect service on the staging stack: the run did not happen"
run_commit "$RUN_LOG"
echo "run commit $(cat "$RUN_LOG/RUN_COMMIT"): an ancestor of $(sha), with the same record path"

counts=$($CH --query "SELECT uniqExact(relay), toInt64(toUnixTimestamp64Milli(max(fs)) - toUnixTimestamp64Milli(min(fs)))
  FROM (SELECT relay, min(first_seen) AS fs FROM bigbrotr.sightings WHERE src = 0
        GROUP BY created_at, id, relay, method HAVING fs >= fromUnixTimestamp64Milli(toInt64($start)))" < /dev/null)
read -r relays span <<EOF
$counts
EOF
echo "since RUN_START: relays with sightings $relays, span $((span / 1000)) s"
{ [ "$relays" -ge 180 ] && [ "$span" -ge 3600000 ]; } || fail "under 180 relays with sightings or a span under 3,600 s"
$BB doctor --json | jq -e '.format == "bigbrotr.doctor/1" and ([.invariants[]] | add) == 0' > /dev/null || fail "doctor: an invariant above 0"

# The two shares of status, one sample each minute from RUN_START for 65 minutes (65 samples, the first at most 60 s
# after RUN_START, the last at least 3,840 s after it, no two more than 90 s apart), then one more read now.
test -s "$RUN_LOG/shares.tsv" || fail "no $RUN_LOG/shares.tsv: the start mode took no sample of status"
awk -v t0="$((start / 1000))" 'function num(x) { return x ~ /^-?[0-9]+(\.[0-9]+)?([eE][-+]?[0-9]+)?$/ }   # a number, as lib.sh check reads one
  $1 + 0 < t0 { next }
  { n++; if (n == 1) first = $1; else if ($1 - last > 90) gap++
    last = $1
    if (!num($2) || !num($3)) { bad++; if (b1 == "") b1 = $1 " (no ingest shares)"; next }
    if ($2 + 0 < 0.99 || $3 + 0 > 0.01) { bad++; if (b1 == "") b1 = $1 " (" $2 ", " $3 ")" }
    if (!seen || $2 + 0 < lo) lo = $2 + 0
    if (!seen || $3 + 0 > hi) hi = $3 + 0
    seen = 1 }
  END { printf "status shares: %d samples since RUN_START", n
    if (seen) printf ", copies resolved in RAM at least %s, repeated bodies at most %s", lo, hi
    print ""
    if (n < 65 || first > t0 + 60 || last < t0 + 3840 || gap) { print "the samples are not one each minute from RUN_START for 65 minutes"; exit 1 }
    if (bad) { print bad " samples fail, the first at " b1; exit 1 } }' "$RUN_LOG/shares.tsv" \
  || fail "copies resolved in RAM under 99% or repeated bodies over 1% in a sample, or a minute without a sample"
st=$($BB status --json)
echo "$st" | jq -e '.roles.collect.ingest | has("dedupe_hit_ratio")' > /dev/null \
  || fail "status/1 has no roles.collect.ingest.dedupe_hit_ratio yet: the copies resolved in RAM cannot be judged"
echo "$st" | jq -e '.roles.collect.ingest | .dedupe_hit_ratio >= 0.99 and .repeated_bodies_ratio <= 0.01' > /dev/null \
  || fail "copies resolved in RAM under 99% or repeated bodies over 1% at the check"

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

# The reports (no pass value). Each query and each oracle step is a command of its own, never a part of a pipe: the
# script has no pipefail, so a failed step in a pipe would print a report with no line, which reads as "none".
# families URLS [PREFIX]: the count of the relay URLs (one a line) per software family; no line for no URL.
families() {
  fam=$(printf '%s\n' "$1" | python3 "$ORACLE" software) || fail "oracle.py software failed: a report has no families"
  printf '%s\n' "$fam" | awk 'NF > 1 { print $2 }' | sort | uniq -c | sed "s/^/${2:-}/"
}
urls=$($PG -c "SELECT r.url FROM relay_status AS s JOIN relay AS r ON r.id = s.relay
  WHERE s.refused_until >= to_timestamp($start / 1000.0)" < /dev/null) || fail "the relays with a paused host cannot be read (relay_status)"
echo "relays whose host was paused in the run, per family (reported; the day counters come at v0.3):"
families "$urls"
$CH --query "SELECT r.url, toString(s.status) FROM bigbrotr.sessions AS s FINAL INNER JOIN (SELECT id, any(url) AS url FROM bigbrotr.relays GROUP BY id) AS r
  ON r.id = s.relay WHERE s.started >= fromUnixTimestamp64Milli(toInt64($start)) AND toString(s.status) IN ('refused', 'inconsistent')
  GROUP BY r.url, s.status" < /dev/null > "$RUN_LOG/sessions-refused.txt" || fail "the refused and inconsistent sessions cannot be read"
urls=$(cut -f1 "$RUN_LOG/sessions-refused.txt" | sort -u)
echo "relays with refused or inconsistent sessions, per family:"
families "$urls"
urls=$($PG -c "SELECT r.url FROM relay_status AS s JOIN relay AS r ON r.id = s.relay WHERE s.broad_filters_refused" < /dev/null) \
  || fail "the broad-filter flags cannot be read (relay_status)"
families "$urls" "broad filters refused: "
