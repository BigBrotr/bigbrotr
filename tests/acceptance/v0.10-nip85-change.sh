#!/bin/sh
# v0.10 exit, row 8 of docs/EXIT.md#v0.10: the NIP-85 daily change on staging (docs/spec/nip85.md#signing). Reported, no
# pass value: for 3 runs in a row of the rank job on staging after the first run of the view (the first run signs the
# whole floor set and does not count), the signed assertions (kind 30382), the deletions (kind 5) and their bytes, for
# the close and for nip85.md. The staging bigbrotr.toml has [rank] seeds and [rank.publish] enabled = true. Two modes:
#   sh tests/acceptance/v0.10-nip85-change.sh start   on staging, under tmux or systemd-run: writes RUN_START (Unix ms)
#                                                     and RUN_COMMIT (the label org.opencontainers.image.revision of
#                                                     the image collect runs, docs/spec/code.md#acceptance) into
#                                                     $RUN_LOG, then polls every 60 s until it has measured the next
#                                                     3 converged runs of one view with a new cut that are not its
#                                                     first run, one line each in nip85.tsv
#   sh tests/acceptance/v0.10-nip85-change.sh         the report, after the 3 runs
# Why a start mode: own_events keeps one event per signing key and address, so an assertion that a later run replaces is
# gone; each run is counted when it ends, from its own rows. Everything comes from the script's own SQL on the staging
# stack (install folder $STAGING, default /work/staging/current, project bigbrotr-staging, docs/spec/deploy.md#staging;
# lib.sh ch and pg with its secrets/ch_admin). The run folder $RUN_LOG (default /work/staging/nip85-change) is apart.
# - rank_runs: the converged runs since RUN_START, their as_of C, floor and service key S; T of a run is the first second
#   of day C + 1 (docs/spec/statistics.md#rank).
# - A run whose C equals the C of the view's converged run before it should sign nothing new (nip85.md#signing: two
#   runs at one as_of give equal scores). It has no end mark (its kind 0 does not change), so it is not measured: its
#   line in nip85.tsv says "same cut as run N, not measured", it keeps the row of runs, and it does not count toward
#   the 3.
# - A run with a new C: its own events are written in one PostgreSQL transaction after its rank_runs row, with the kind 0
#   of S, whose content names the cut (nip85.md#kind-0: "created_at before <T as YYYY-MM-DDT00:00:00Z>") and so changes
#   only with C. The run has ended when the kind 0 of S names its T in that form; no older kind 0 can, because T grows,
#   and an older kind 0 names only earlier days (its T, its C). In the same SQL statement: own_events of S with
#   created_at = T, kind 30382 rows (assertions signed by that run) and kind 5 rows (deletions signed by that run),
#   each with the sum of the bytes of the exact signed JSON (`event`), and the kind 30382 rows of S stored after the
#   run, beside the floor of the run. One statement is one snapshot, so no later run can change the counts in between.
# - When a later converged run of the view with a newer C is there before the kind 0 names C, that later run may have
#   replaced the events of this one: it is not recorded, and the row of runs starts again.
# The first run of a view signs the whole floor set: it is not recorded. A run is the first run of its view when the
# converged run just before it, over all views, has another service key, or there is none: a view that comes back
# (seeds A, then B, then A) lost its own events to the other view and signs its whole floor set again.
# The report prints RUN_COMMIT. It fails when RUN_COMMIT is not an ancestor of the commit under test or the record
# path changed since (lib.sh run_commit, docs/EXIT.md#runs), or the code that makes the signed events changed since
# (SIGN_PATHS: the jobs crate with graph and nip85, the maintain loop; core::sign and core::rank are in the record
# path), and when it has fewer than 3 measured runs in a row of one view, after its first run, since RUN_START. "In a
# row" counts converged runs: a run that does not converge does not break the row, and the report shows the as_of of
# each run.
# Tools: docker compose, python3, git.
set -eu
STAGING=${STAGING:-/work/staging/current}
COMPOSE_PROJECT_NAME=bigbrotr-staging
export COMPOSE_PROJECT_NAME
RUN_LOG=${RUN_LOG:-/work/staging/nip85-change}
SIGN_PATHS="crates/jobs crates/bigbrotr/src/maintain.rs crates/bigbrotr/src/maintain"
ACC_NAME=v0.10-nip85-change
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need "docker compose" python3 git
name=$ACC_NAME
fail() { acc_fail "$*"; }

grep -rqs 'rank_runs' migrations/clickhouse/ \
  || fail "no migration creates bigbrotr.rank_runs yet (the rank job, v0.10): not built, so not passed"
grep -rqs 'own_events' migrations/postgres/ \
  || fail "no migration creates own_events yet (own events, v0.5): not built, so not passed"

# The converged runs since $1 (Unix ms): "<run> <as_of> <service key hex> <floor> <first run of its view: 1 or 0>
# <as_of of the view's converged run before it, or -1>". First run: the converged run just before it, over all views,
# has another service key, or there is none.
runs() {
  ch "$STAGING" "SELECT run, as_of, lower(hex(service_key)), floor, prev_key != lower(hex(service_key)), prev_as_of
    FROM (SELECT run, as_of, service_key, floor, started,
                 lagInFrame(lower(hex(service_key)), 1, '') OVER (ORDER BY run
                                                         ROWS BETWEEN 1 PRECEDING AND CURRENT ROW) AS prev_key,
                 lagInFrame(toInt32(as_of), 1, -1) OVER (PARTITION BY service_key ORDER BY run
                                                         ROWS BETWEEN 1 PRECEDING AND CURRENT ROW) AS prev_as_of
          FROM bigbrotr.rank_runs FINAL WHERE converged = 1)
    WHERE started >= fromUnixTimestamp64Milli(toInt64($1)) ORDER BY run FORMAT TSV"
}
# count_run KEY T CUT: "<kind 0 names CUT: t or f> <assertions> <assertion bytes> <deletions> <deletion bytes>
# <stored assertions>", one snapshot.
count_run() {
  pg "$STAGING" "SELECT coalesce((SELECT bool_or(position('$3' IN convert_from(event, 'UTF8')::jsonb ->> 'content') > 0)
                FROM own_events WHERE pubkey = decode('$1', 'hex') AND kind = 0), false),
      count(*) FILTER (WHERE kind = 30382 AND created_at = $2),
      coalesce(sum(octet_length(event)) FILTER (WHERE kind = 30382 AND created_at = $2), 0),
      count(*) FILTER (WHERE kind = 5 AND created_at = $2),
      coalesce(sum(octet_length(event)) FILTER (WHERE kind = 5 AND created_at = $2), 0),
      count(*) FILTER (WHERE kind = 30382)
    FROM own_events WHERE pubkey = decode('$1', 'hex')"
}
zeros=0000000000000000000000000000000000000000000000000000000000000000

if [ "${1:-}" = start ]; then
  test -s "$STAGING/compose.yaml" || fail "no staging stack in $STAGING (project bigbrotr-staging)"
  mkdir -p "$RUN_LOG"
  python3 -c 'import time; print(int(time.time() * 1000))' > "$RUN_LOG/RUN_START"
  c=$(cd "$STAGING" && docker compose ps -q collect)
  [ -n "$c" ] || fail "collect does not run on the staging stack: no image to read RUN_COMMIT from"
  docker inspect -f '{{index .Config.Labels "org.opencontainers.image.revision"}}' "$(docker inspect -f '{{.Image}}' "$c")" > "$RUN_LOG/RUN_COMMIT"
  grep -Eqx '[0-9a-f]{40}' "$RUN_LOG/RUN_COMMIT" || fail "the image of collect has no org.opencontainers.image.revision label"
  start=$(cat "$RUN_LOG/RUN_START")
  : > "$RUN_LOG/nip85.tsv"
  echo "$name: RUN_START $start and RUN_COMMIT $(cat "$RUN_LOG/RUN_COMMIT") written; measuring the next 3 converged rank runs with a new cut after the first run of their view into $RUN_LOG/nip85.tsv"
  done_runs=0 last=0
  while [ "$done_runs" -lt 3 ]; do
    all=$(runs "$start") || fail "bigbrotr.rank_runs cannot be read"
    new=$(echo "$all" | awk -v last="$last" '$1 > last' | head -n 1)
    if [ -z "$new" ]; then sleep 60; continue; fi
    read -r run as_of key floor first prev <<EOF
$new
EOF
    [ "$key" != "$zeros" ] || fail "run $run has no service key: [rank.publish] enabled is false on staging"
    last=$run
    if [ "$first" = 1 ]; then  # the first run of a view signs the whole floor set: it does not count
      : > "$RUN_LOG/nip85.tsv"; done_runs=0
      echo "$name: run $run is the first run of its view: not counted"
      continue
    fi
    # A run of another view breaks the row of runs: count again from it.
    if [ -s "$RUN_LOG/nip85.tsv" ] && [ "$(tail -n 1 "$RUN_LOG/nip85.tsv" | cut -d ' ' -f 3)" != "$key" ]; then
      : > "$RUN_LOG/nip85.tsv"; done_runs=0
    fi
    t=$(((as_of + 1) * 86400))
    cut=$(date -u -d "@$t" +%Y-%m-%dT%H:%M:%SZ)
    if [ "$as_of" = "$prev" ]; then  # same cut as the run before: no end mark, so not measured and not counted
      all=$(runs 0) || fail "bigbrotr.rank_runs cannot be read"
      p=$(echo "$all" | awk -v k="$key" -v r="$run" '$3 == k && $1 < r { p = $1 } END { print p }')
      echo "$run $as_of $key $first $t $floor - - - - - same-cut-as-run-$p,not-measured" >> "$RUN_LOG/nip85.tsv"
      echo "$name: run $run has the cut of run $p: kept in the row, not measured, not counted"
      continue
    fi
    while :; do
      line=$(count_run "$key" "$t" "$cut") || fail "own_events cannot be read"
      case $line in t\ *) break ;; esac
      all=$(runs "$start") || fail "bigbrotr.rank_runs cannot be read"
      if echo "$all" | awk -v k="$key" -v r="$run" -v c="$as_of" '$3 == k && $1 > r && $2 > c { f = 1 } END { exit !f }'; then
        line=""; break
      fi
      sleep 60
    done
    if [ -z "$line" ]; then
      : > "$RUN_LOG/nip85.tsv"; done_runs=0
      echo "$name: run $run: a later run of the view ended before its kind 0 was seen, so its events may be replaced: not counted, the row starts again"
      continue
    fi
    echo "$run $as_of $key $first $t $floor ${line#t } -" >> "$RUN_LOG/nip85.tsv"
    done_runs=$((done_runs + 1))
  done
  echo "$name: 3 runs measured"
  exit 0
fi

test -s "$RUN_LOG/RUN_START" || fail "no $RUN_LOG/RUN_START: run the start mode on staging, with [rank.publish] enabled = true"
test -s "$STAGING/compose.yaml" || fail "no staging stack in $STAGING (project bigbrotr-staging)"
start=$(cat "$RUN_LOG/RUN_START")
run_commit "$RUN_LOG"
rc=$(cat "$RUN_LOG/RUN_COMMIT"); s=$(sha) || exit 1
# shellcheck disable=SC2086 # the paths are words
sign_changed=$(git diff --name-only "$rc" "$s" -- $SIGN_PATHS | head -n 3 | tr '\n' ' ')
[ -z "$sign_changed" ] || fail "the code that makes the signed events changed since RUN_COMMIT $rc ($sign_changed): the run starts again"
test -s "$RUN_LOG/nip85.tsv" || fail "no run recorded in $RUN_LOG/nip85.tsv: the start mode has not seen a converged run"
recorded=$(grep -c . "$RUN_LOG/nip85.tsv")
measured=$(awk '$12 == "-"' "$RUN_LOG/nip85.tsv" | grep -c . || true)
[ "$measured" -ge 3 ] || fail "$measured of 3 runs with a new cut measured in $RUN_LOG/nip85.tsv: let the start mode finish"
# In a row: no converged run of the same view between the first and the last recorded run.
first_run=$(head -n 1 "$RUN_LOG/nip85.tsv" | cut -d ' ' -f 1); last_run=$(tail -n 1 "$RUN_LOG/nip85.tsv" | cut -d ' ' -f 1)
key=$(tail -n 1 "$RUN_LOG/nip85.tsv" | cut -d ' ' -f 3)
all=$(runs "$start") || fail "bigbrotr.rank_runs cannot be read"
between=$(echo "$all" | awk -v a="$first_run" -v b="$last_run" -v k="$key" '$1 >= a && $1 <= b && $3 == k' | grep -c . || true)
[ "$between" = "$recorded" ] || fail "$between converged runs of the view between run $first_run and run $last_run, $recorded recorded: not 3 runs in a row"
firsts=$(awk '$4 == 1' "$RUN_LOG/nip85.tsv" | grep -c . || true)
[ "$firsts" = 0 ] || fail "$firsts recorded runs are the first run of their view: they do not count"
echo "NIP-85 daily change on staging, service key $key, RUN_COMMIT $rc, commit under test $s, 3 measured runs after the first run of the view (reported, no pass value; for the close and nip85.md; a run at the same cut is shown, not measured):"
echo "run   as_of  T           floor   assertions signed  bytes        deletions signed  bytes      stored assertions  note"
awk '{ printf "%-5s %-6s %-11s %-7s %-18s %-12s %-17s %-10s %-18s %s\n", $1, $2, $5, $6, $7, $8, $9, $10, $11, $12 }' "$RUN_LOG/nip85.tsv"
