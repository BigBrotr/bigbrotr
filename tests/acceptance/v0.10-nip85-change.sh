#!/bin/sh
# v0.10 exit, row 8 of docs/EXIT.md#v0.10: the NIP-85 daily change on staging (docs/spec/nip85.md#signing). Reported, no
# pass value: for 3 runs in a row of the rank job on staging after the first run of the view (the first run signs the
# whole floor set and does not count), the signed assertions (kind 30382), the deletions (kind 5) and their bytes, for
# the close and for nip85.md. The staging bigbrotr.toml has [rank] seeds and
# [rank.publish] enabled = true. Two modes:
#   sh tests/acceptance/v0.10-nip85-change.sh start   on staging, under tmux or systemd-run: writes RUN_START (Unix ms)
#                                                     and RUN_COMMIT (the label org.opencontainers.image.revision of
#                                                     the image collect runs, docs/spec/code.md#acceptance) into
#                                                     $RUN_LOG, then polls every 300 s until it has recorded the next
#                                                     3 converged runs of one view that are not its first run, one
#                                                     line each in nip85.tsv
#   sh tests/acceptance/v0.10-nip85-change.sh         the report, after the 3 runs
# Why a start mode: own_events keeps one event per signing key and address, so an assertion that a later run replaces is
# gone; each run is counted when it ends, from its own rows. Everything comes from the script's own SQL on staging
# (CH: the staging ClickHouse; PG: its PostgreSQL):
# - rank_runs: the converged runs since RUN_START, their as_of, floor and service key S; T of a run is the first second of
#   the day after as_of (docs/spec/statistics.md#rank). The own events of a run are written in one PostgreSQL transaction
#   after its rank_runs row, and the kind 0 of S is signed again at every run, so a run is counted once the kind 0 of S
#   is not the one seen at the poll before the run appeared.
# - own_events of S with created_at = T: kind 30382 rows (assertions signed by that run) and kind 5 rows (deletions
#   signed by that run), each with the sum of the bytes of the exact signed JSON (`event`); and the kind 30382 rows of
#   S stored after the run, beside the floor of the run.
# The first run of a view (a service key with no earlier converged run) signs the whole floor set: it is not recorded.
# The report fails only when it has fewer than 3 runs in a row of one view, after its first run, since RUN_START.
# Tools: docker compose, python3.
set -eu
CH=${CH:-docker compose -p bigbrotr-staging exec -T clickhouse clickhouse-client --user bigbrotr --password bigbrotr}
PG=${PG:-docker compose -p bigbrotr-staging exec -T postgres psql -U bigbrotr -d bigbrotr -At -F ' '}
RUN_LOG=${RUN_LOG:-/work/staging/nip85-change}
ACC_NAME=v0.10-nip85-change
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need "docker compose" python3
name=$ACC_NAME
fail() { acc_fail "$*"; }

grep -rqs 'rank_runs' migrations/clickhouse/ \
  || fail "no migration creates bigbrotr.rank_runs yet (the rank job, v0.10): not built, so not passed"
grep -rqs 'own_events' migrations/postgres/ \
  || fail "no migration creates own_events yet (own events, v0.5): not built, so not passed"

# The converged runs since RUN_START: "<run> <as_of> <service key hex> <floor> <first run of its view: 1 or 0>".
runs() {
  $CH --query "SELECT run, as_of, lower(hex(service_key)), floor, run = first_of_key
    FROM (SELECT run, as_of, service_key, floor, started, min(run) OVER (PARTITION BY service_key) AS first_of_key
          FROM bigbrotr.rank_runs FINAL WHERE converged = 1)
    WHERE started >= fromUnixTimestamp64Milli(toInt64($1)) ORDER BY run FORMAT TSV" < /dev/null
}
kind0() { $PG -c "SELECT encode(id, 'hex') FROM own_events WHERE pubkey = decode('$1', 'hex') AND kind = 0" < /dev/null; }
count_run() {  # count_run KEY T: "<assertions> <assertion bytes> <deletions> <deletion bytes> <stored assertions>"
  $PG -c "SELECT count(*) FILTER (WHERE kind = 30382 AND created_at = $2),
      coalesce(sum(octet_length(event)) FILTER (WHERE kind = 30382 AND created_at = $2), 0),
      count(*) FILTER (WHERE kind = 5 AND created_at = $2),
      coalesce(sum(octet_length(event)) FILTER (WHERE kind = 5 AND created_at = $2), 0),
      count(*) FILTER (WHERE kind = 30382)
    FROM own_events WHERE pubkey = decode('$1', 'hex')" < /dev/null
}
zeros=0000000000000000000000000000000000000000000000000000000000000000

if [ "${1:-}" = start ]; then
  mkdir -p "$RUN_LOG"
  python3 -c 'import time; print(int(time.time() * 1000))' > "$RUN_LOG/RUN_START"
  c=$(docker compose -p bigbrotr-staging ps -q collect)
  [ -n "$c" ] || fail "collect does not run on the staging stack: no image to read RUN_COMMIT from"
  docker inspect -f '{{index .Config.Labels "org.opencontainers.image.revision"}}' "$(docker inspect -f '{{.Image}}' "$c")" > "$RUN_LOG/RUN_COMMIT"
  grep -Eqx '[0-9a-f]{40}' "$RUN_LOG/RUN_COMMIT" || fail "the image of collect has no org.opencontainers.image.revision label"
  start=$(cat "$RUN_LOG/RUN_START")
  : > "$RUN_LOG/nip85.tsv"
  echo "$name: RUN_START $start and RUN_COMMIT $(cat "$RUN_LOG/RUN_COMMIT") written; recording the next 3 converged rank runs after the first run of their view into $RUN_LOG/nip85.tsv"
  seen_now() { runs 0 | awk '{ print $3 }' | sort -u | while read -r k; do echo "$k $(kind0 "$k")"; done; }
  done_runs=0 last=0 seen=$(seen_now)   # seen: "<key> <kind 0 id>" of each view at the poll before
  while [ "$done_runs" -lt 3 ]; do
    new=$(runs "$start" | awk -v last="$last" '$1 > last' | head -n 1)
    if [ -n "$new" ]; then
      read -r run as_of key floor first <<EOF
$new
EOF
      [ "$key" != "$zeros" ] || fail "run $run has no service key: [rank.publish] enabled is false on staging"
      before=$(echo "$seen" | awk -v k="$key" '$1 == k { print $2 }')
      while [ "$(kind0 "$key")" = "$before" ] || [ -z "$(kind0 "$key")" ]; do sleep 60; done
      t=$(((as_of + 1) * 86400))
      if [ "$first" = 1 ]; then  # the first run of a view signs the whole floor set: it does not count
        : > "$RUN_LOG/nip85.tsv"; done_runs=0 last=$run seen=$(seen_now)
        echo "$name: run $run is the first run of its view: not counted"
        continue
      fi
      # A run of another view breaks the row of runs: count again from it.
      if [ -s "$RUN_LOG/nip85.tsv" ] && [ "$(tail -n 1 "$RUN_LOG/nip85.tsv" | cut -d ' ' -f 3)" != "$key" ]; then
        : > "$RUN_LOG/nip85.tsv"; done_runs=0
      fi
      echo "$run $as_of $key $first $t $floor $(count_run "$key" "$t")" >> "$RUN_LOG/nip85.tsv"
      done_runs=$((done_runs + 1)) last=$run
    fi
    seen=$(seen_now)
    [ "$done_runs" -ge 3 ] || sleep 300
  done
  echo "$name: 3 runs recorded"
  exit 0
fi

test -s "$RUN_LOG/RUN_START" || fail "no $RUN_LOG/RUN_START: run the start mode on staging, with [rank.publish] enabled = true"
start=$(cat "$RUN_LOG/RUN_START")
test -s "$RUN_LOG/nip85.tsv" || fail "no run recorded in $RUN_LOG/nip85.tsv: the start mode has not seen a converged run"
recorded=$(grep -c . "$RUN_LOG/nip85.tsv")
[ "$recorded" -ge 3 ] || fail "$recorded of 3 runs recorded in $RUN_LOG/nip85.tsv: let the start mode finish"
# In a row: no converged run of the same view between the first and the last recorded run.
first_run=$(head -n 1 "$RUN_LOG/nip85.tsv" | cut -d ' ' -f 1); last_run=$(tail -n 1 "$RUN_LOG/nip85.tsv" | cut -d ' ' -f 1)
key=$(tail -n 1 "$RUN_LOG/nip85.tsv" | cut -d ' ' -f 3)
between=$(runs "$start" | awk -v a="$first_run" -v b="$last_run" -v k="$key" '$1 >= a && $1 <= b && $3 == k' | grep -c . || true)
[ "$between" = "$recorded" ] || fail "$between converged runs of the view between run $first_run and run $last_run, $recorded recorded: not 3 runs in a row"
firsts=$(awk '$4 == 1' "$RUN_LOG/nip85.tsv" | grep -c . || true)
[ "$firsts" = 0 ] || fail "$firsts recorded runs are the first run of their view: they do not count"
echo "NIP-85 daily change on staging, service key $key, 3 runs after the first run of the view (reported, no pass value; for the close and nip85.md):"
echo "run   as_of  T           floor   assertions signed  bytes        deletions signed  bytes      stored assertions"
awk '{ printf "%-5s %-6s %-11s %-7s %-18s %-12s %-17s %-10s %s\n", $1, $2, $5, $6, $7, $8, $9, $10, $11 }' "$RUN_LOG/nip85.tsv"
