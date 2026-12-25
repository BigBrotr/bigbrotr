#!/bin/sh
# v1.0 exit, row 17 of docs/EXIT.md#v1.0: the smallest memory over 72 h, a run on the stack bigbrotr-staging-2
# (/data/staging-2, docs/EXIT.md "Runs") installed at `memory = "3GB"` with `--relays seeds:20`
# (docs/spec/flow.md#load-test). Its bigbrotr.toml is found in the folder of the Compose project (the label
# com.docker.compose.project.working_dir of its collect container). Two modes:
#   sh tests/acceptance/v1.0-smallmem.sh start   when the run starts, under tmux or systemd-run; it writes RUN_COMMIT
#                                                (the label org.opencontainers.image.revision of the image of collect),
#                                                RUN_START (Unix ms) and the container Id and raw StartedAt of every
#                                                running service of the stack (run_marks) into the run folder /data/staging-2/run-smallmem, then
#                                                for 72 h, each minute from RUN_START, "<unix s> <bytes>" of the collect
#                                                cgroup memory to memory.tsv (memory.current read from the host,
#                                                /sys/fs/cgroup/system.slice/docker-<id>.scope/, as no_oom does: the
#                                                image has no shell and no cat; the container id is looked up at each
#                                                sample)
#   sh tests/acceptance/v1.0-smallmem.sh         the check, after the run
# lib.sh reads the engines through the install folder of the stack (ch, pg: its secrets/ch_admin). The check prints the
# commit of the run (docs/EXIT.md#early-proofs). Pass values (the words of docs/EXIT.md "Runs"):
# - the run: RUN_COMMIT is an ancestor of the commit under test and the record path is the same (run_commit);
# - the stack is the smallest memory: its bigbrotr.toml has `[resources] memory = "3GB"` and a `[collect] relays`
#   list that is seeds:20: the first 20 URL lines on clearnet of config/seeds.txt of RUN_COMMIT (the build that ran, whose init
#   wrote the list; docs/spec/config.md#which-relays), in their order, compared lower case with no trailing slash;
# - oom_kill 0 for every service that ran at RUN_START (no_oom: oom_kill 0 in the cgroup memory.events, then the same
#   container Id and raw StartedAt as at RUN_START, and running);
#   RestartCount is no mark: Docker sets it to 0 on `docker restart`, on a stop and start and on a daemon restart, and
#   the cgroup of a start after an OOM kill of the main process reads 0 again; the run does not read `docker events`
#   either (the daemon keeps only its last 256 events). The marks of docs/EXIT.md#runs see every OOM kill;
# - collector memory: mean of the last hour <= 1.1 x mean of hour 3 (start value; hours 1 and 2 are the warm-up),
#   over samples that cover the 72 h;
# - every invariant of doctor/1 is 0, from `doctor --full --json` (it sweeps every partition again; plain doctor reads
#   the stored day results, docs/spec/cli.md#doctor);
# - no InsertRejected (no_insert_rejected: system.query_log and alert_state).
# Tools: docker compose, jq, python3, git.
set -eu
ACC_NAME=v1.0-smallmem
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need "docker compose" jq python3 git
P=bigbrotr-staging-2
RUN_LOG=/data/staging-2/run-smallmem
fail() { acc_fail "$@"; }
# stack_dir: the install folder of the project $P; `docker compose` in it must reach the same project.
stack_dir() {
  c=$(docker compose -p "$P" ps -q collect 2> /dev/null | head -n 1)
  [ -n "$c" ] || acc_fail "no collect service in the Compose project $P: the stack of the run is not up"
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

if [ "${1:-}" = start ]; then
  DIR=$(stack_dir) || exit 1
  mkdir -p "$RUN_LOG"
  rm -f "$RUN_LOG/memory.tsv"
  c=$(docker inspect -f '{{index .Config.Labels "org.opencontainers.image.revision"}}' "$(cid collect)")
  echo "$c" | grep -qxE '[0-9a-f]{40}' || fail "the image of collect on $P has no label org.opencontainers.image.revision"
  echo "$c" > "$RUN_LOG/RUN_COMMIT"
  python3 -c 'import time; print(int(time.time() * 1000))' > "$RUN_LOG/RUN_START"
  # shellcheck disable=SC2046 # the service names are words
  run_marks "$RUN_LOG" "$DIR" $(cd "$DIR" && docker compose ps --services --status running)
  t0=$(($(cat "$RUN_LOG/RUN_START") / 1000)); end=$((t0 + 72 * 3600))
  while [ "$(date +%s)" -lt "$end" ]; do
    t=$(date +%s)
    echo "$t $(mem_now)" >> "$RUN_LOG/memory.tsv"
    now=$(date +%s); sleep $((60 - (now - t0) % 60))
  done
  exit 0
fi

test -s "$RUN_LOG/RUN_START" || fail "no $RUN_LOG/RUN_START: run the start mode when the run starts"
DIR=$(stack_dir) || exit 1
for f in RUN_COMMIT restarts memory.tsv; do
  test -s "$RUN_LOG/$f" || fail "no $RUN_LOG/$f: the start mode did not run"
done
echo "commit of the run: $(cat "$RUN_LOG/RUN_COMMIT")"
run_commit "$RUN_LOG"

TOML="$DIR/bigbrotr.toml"
test -s "$TOML" || fail "no bigbrotr.toml at $TOML"
mem=$(awk '/^\[/ { r = ($0 ~ /^\[resources\]/) } r && /^[[:space:]]*memory[[:space:]]*=/ { sub(/^[^"]*"/, ""); sub(/".*/, ""); print; exit }' "$TOML")
[ "$mem" = 3GB ] || fail "$TOML sets [resources] memory = \"$mem\", not \"3GB\""
rc=$(cat "$RUN_LOG/RUN_COMMIT")
want=$(git show "$rc:config/seeds.txt" 2> /dev/null | grep -oE '^wss?://[^[:space:]#]+' | grep -v '\.onion' | head -n 20 | tr '[:upper:]' '[:lower:]' | sed 's:/*$::') || true
[ "$(echo "$want" | grep -c . || true)" = 20 ] || fail "config/seeds.txt of RUN_COMMIT $rc has no 20 URL lines on clearnet"
got=$(python3 -c 'import sys, tomllib
r = tomllib.load(open(sys.argv[1], "rb")).get("collect", {}).get("relays", "discovered")
if not isinstance(r, list): sys.exit("[collect] relays is %r, not a list of URLs" % (r,))
print("\n".join(str(u).strip().lower().rstrip("/") for u in r))' "$TOML") || fail "the [collect] relays of $TOML is not a list of URLs"
if [ "$got" != "$want" ]; then
  d=$(printf '%s\n' "$got" | grep -nvxF -e "$want" | head -n 1)
  fail "the [collect] relays of $TOML ($(echo "$got" | grep -c . || true) URLs) is not seeds:20, the first 20 URL lines on clearnet of config/seeds.txt of $rc in order${d:+; first other URL: $d}"
fi
echo "setup: memory \"3GB\", [collect] relays = the first 20 URLs on clearnet of config/seeds.txt of $rc (seeds:20)"

no_oom "$RUN_LOG" "$DIR"
echo "oom_kill 0 for: $(cut -d' ' -f1 "$RUN_LOG/restarts" | tr '\n' ' ')"

awk '$2 ~ /^[0-9]+$/ { n++; t[n] = $1; m[n] = $2; if (n == 1) t0 = $1 } END {
  last = t[n]; if (last - t0 < 72 * 3600 - 120) { print "samples cover " int((last - t0) / 3600) " h, under 72"; exit 1 }
  for (i = 1; i <= n; i++) { if (t[i] >= t0 + 7200 && t[i] < t0 + 10800) { a += m[i]; na++ } if (t[i] > last - 3600) { b += m[i]; nb++ } }
  if (!na || !nb) { print "no samples in hour 3 or in the last hour"; exit 1 }
  printf "collector memory: hour 3 %.0f MB, last hour %.0f MB, ratio %.2f\n", a / na / 1e6, b / nb / 1e6, (b / nb) / (a / na)
  exit (b / nb > 1.1 * a / na) }' "$RUN_LOG/memory.tsv" || fail "collector memory grew over 1.1 x, or the samples do not cover the run"

bb "$DIR" doctor --full --json | jq -e '.format == "bigbrotr.doctor/1" and ([.invariants[]] | add) == 0' > /dev/null || fail "doctor: an invariant above 0"
no_insert_rejected "$RUN_LOG" "$DIR"
echo "v1.0-smallmem: 72 h at 3 GB: oom_kill 0, memory flat, invariants 0, no InsertRejected"
