#!/bin/sh
# v1.0 exit, row 17 of docs/EXIT.md#v1.0: the smallest memory over 72 h, a run on the stack bigbrotr-staging-2
# (/work/staging-2, docs/EXIT.md "Runs") installed at `memory = "6GB"` with `--relays seeds:20`
# (docs/spec/flow.md#load-test). Its bigbrotr.toml is found in the folder of the Compose project (the label
# com.docker.compose.project.working_dir of its collect container). Two modes:
#   sh tests/acceptance/v1.0-smallmem.sh start   when the run starts, under tmux or systemd-run; for 72 h it writes
#                                                RUN_START (Unix ms) and RUN_COMMIT (the label
#                                                org.opencontainers.image.revision of the image of collect) into the
#                                                run folder /work/staging-2/run-smallmem, then every 60 s
#                                                "<unix s> <bytes>" of the collect cgroup memory to memory.tsv, and
#                                                every 10 minutes the open alerts to alerts.tsv
#   sh tests/acceptance/v1.0-smallmem.sh         the check, after the run
# The check prints the commit of the run (docs/EXIT.md#early-proofs). Pass values:
# - the stack is the smallest memory: its bigbrotr.toml has `[resources] memory = "6GB"` and a `[collect] relays`
#   list of 20 URLs (seeds:20);
# - oom_kill 0 in the cgroup of every service of the stack;
# - collector memory: mean of the last hour <= 1.1 x mean of hour 3 (start value; hours 1 and 2 are the warm-up),
#   over samples that cover the 72 h;
# - every invariant of doctor/1 is 0;
# - no InsertRejected in the alerts sampled during the run.
# Tools: docker compose, jq, python3.
set -eu
ACC_NAME=v1.0-smallmem
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need "docker compose" jq python3
P=bigbrotr-staging-2
RUN_LOG=/work/staging-2/run-smallmem
sbb() { docker compose -p "$P" exec -T collect bigbrotr "$@"; }
cid() { docker compose -p "$P" ps -q "$1"; }
cgroup() { echo "/sys/fs/cgroup/system.slice/docker-$1.scope"; }
label() { docker inspect --format "{{index .Config.Labels \"$1\"}}" "$(cid collect)"; }
fail() { acc_fail "$@"; }
[ -n "$(cid collect 2> /dev/null || true)" ] || fail "no collect service in the Compose project $P: the stack of the run is not up"

if [ "${1:-}" = start ]; then
  mkdir -p "$RUN_LOG"
  c=$(label org.opencontainers.image.revision || true); [ -n "$c" ] || fail "the image of collect on $P has no label org.opencontainers.image.revision"
  echo "$c" > "$RUN_LOG/RUN_COMMIT"
  python3 -c 'import time; print(int(time.time() * 1000))' > "$RUN_LOG/RUN_START"
  end=$(($(date +%s) + 72 * 3600)); n=0
  while [ "$(date +%s)" -lt "$end" ]; do
    t=$(date +%s)
    echo "$t $(cat "$(cgroup "$(cid collect)")/memory.current")" >> "$RUN_LOG/memory.tsv"
    if [ $((n % 10)) -eq 0 ]; then
      sbb status --json | jq -r --arg t "$t" '.alerts[]? | "\($t) \(.name)"' >> "$RUN_LOG/alerts.tsv" || true
    fi
    n=$((n + 1))
    sleep 60
  done
  exit 0
fi

test -s "$RUN_LOG/RUN_START" || fail "no $RUN_LOG/RUN_START: run the start mode when the run starts"
test -s "$RUN_LOG/memory.tsv" || fail "no memory samples in $RUN_LOG/memory.tsv: the start mode did not run"
test -s "$RUN_LOG/RUN_COMMIT" || fail "no $RUN_LOG/RUN_COMMIT: the start mode did not record the commit of the run"
echo "commit of the run: $(cat "$RUN_LOG/RUN_COMMIT")"
[ "$(label org.opencontainers.image.revision)" = "$(cat "$RUN_LOG/RUN_COMMIT")" ] \
  || echo "the collect service now runs commit $(label org.opencontainers.image.revision), not the commit of the run"

TOML="$(label com.docker.compose.project.working_dir)/bigbrotr.toml"
test -s "$TOML" || fail "no bigbrotr.toml at $TOML"
mem=$(awk '/^\[/ { r = ($0 ~ /^\[resources\]/) } r && /^[[:space:]]*memory[[:space:]]*=/ { sub(/^[^"]*"/, ""); sub(/".*/, ""); print; exit }' "$TOML")
[ "$mem" = 6GB ] || fail "$TOML sets [resources] memory = \"$mem\", not \"6GB\""
urls=$(awk '/^\[/ { c = ($0 ~ /^\[collect\]/) } c && /^[[:space:]]*relays[[:space:]]*=/ { on = 1 } on { n += gsub(/"wss?:\/\/[^"]*"/, "") } on && /\]/ { exit } END { print n + 0 }' "$TOML")
[ "$urls" -eq 20 ] || fail "the relays list of $TOML holds $urls URLs, not the 20 of seeds:20"

for id in $(docker compose -p "$P" ps -q); do
  n=$(sed -n 's/^oom_kill \([0-9]*\)$/\1/p' "$(cgroup "$id")/memory.events")
  test "${n:-x}" = 0 || fail "oom_kill of $(docker inspect --format '{{.Name}}' "$id") is ${n:-unknown}"
done

awk 'NR == 1 { t0 = $1 } { t[NR] = $1; m[NR] = $2 } END {
  last = t[NR]; if (last - t0 < 72 * 3600 - 120) { print "samples cover " int((last - t0) / 3600) " h, under 72"; exit 1 }
  for (i = 1; i <= NR; i++) { if (t[i] >= t0 + 7200 && t[i] < t0 + 10800) { a += m[i]; na++ } if (t[i] > last - 3600) { b += m[i]; nb++ } }
  if (!na || !nb) { print "no samples in hour 3 or in the last hour"; exit 1 }
  printf "collector memory: hour 3 %.0f MB, last hour %.0f MB, ratio %.2f\n", a / na / 1e6, b / nb / 1e6, (b / nb) / (a / na)
  exit (b / nb > 1.1 * a / na) }' "$RUN_LOG/memory.tsv" || fail "collector memory grew over 1.1 x, or the samples do not cover the run"

sbb doctor --json | jq -e '.format == "bigbrotr.doctor/1" and ([.invariants[]] | add) == 0' > /dev/null || fail "doctor: an invariant above 0"
! grep -q ' InsertRejected$' "$RUN_LOG/alerts.tsv" 2> /dev/null || fail "InsertRejected fired"
echo "v1.0-smallmem: 72 h at 6 GB: oom_kill 0, memory flat, invariants 0, no InsertRejected"
