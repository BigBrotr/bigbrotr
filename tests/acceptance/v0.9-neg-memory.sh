#!/bin/sh
# v0.9 exit, row 5 of docs/EXIT.md#v0.9: the NIP-77 server memory of the archive relay (docs/spec/api.md#archive-relay),
# on the stack bigbrotr-staging-2 (/work/staging-2) at memory = "6GB", collect stopped, with a record of more than the
# cap (docs/EXIT.md, Runs: a row that stops collect or changes the memory runs on its own stack). Pass values, as the
# row gives them:
# - the cap is read from the server: a NEG-OPEN over the whole record gets NEG-ERR with the text
#   `blocked: <n> records, limit <cap>; narrow the filter` (docs/spec/api.md#archive-relay), and n is above the cap;
# - the peak serve memory (`memory.peak` of the serve container's cgroup) of one session at the cap and of 16 at once
#   is measured and printed, for the close;
# - with 16 at once that peak is at most the serve share of 6GB, 269,676,144 B (docs/spec/config.md#shares), and the
#   oom_kill count of serve (memory.events) is 0.
# serve restarts before each of the two measures, so its cgroup is new and memory.peak and oom_kill count from that
# start. A session is "at the cap" when strfry counts N records with 0.95 x cap <= N <= cap: the window of past
# created_at is chosen by COUNT (NIP-45), and the server accepts it (no NEG-ERR).
# Independent clients: strfry 1.1.3 in Docker (dockurr/strfry, pinned by digest; one container per session, started
# before the measure) opens each session with `strfry sync <relay> --filter <window> --dir none` (it reconciles and
# transfers no event) from an empty database and counts its records ("Set reconcile complete. Have 0 need N"); websocat
# (the host binary, static, mounted read only) in the same container adds the `Authorization: Bearer` header of the ops
# token (docs/spec/api.md#access), which strfry cannot send; python3 sends NEG-OPEN and COUNT.
# The 8 connections per client address of docs/spec/security.md#limits: each strfry container is on the default network
# of bigbrotr-staging-2 with its own address and opens one connection, straight to serve (the client address is the TCP
# peer, docs/spec/security.md#public-mode), so 16 sessions come from 16 addresses. Each session logs the host uptime
# (/proc/uptime, the same clock in every container) before and after its sync, and all 16 start at one moment; the
# script requires one span of more than 1 s when all 16 were open (the latest start before the earliest end; a local
# connection opens in far less than 1 s).
# The memory limit holds: memory.max of the serve cgroup is a number of bytes at most the serve share.
# Before it changes anything: serve of bigbrotr-staging-2 runs the build of the commit under test (lib.sh same_build),
# and no long run uses the stack (docs/EXIT.md, Runs: no run folder of /work/staging-2 with RUN_START has a file
# written in the last 10 minutes; a run's start mode writes a sample every minute).
# When collect runs on bigbrotr-staging-2 the script stops it and starts it again at the end.
# Nothing is written to the record; no event goes to any relay.
# Tools: docker compose, websocat, curl, jq, python3, git, gh.
set -eu
ACC_NAME=v0.9-neg-memory
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need "docker compose" websocat curl jq python3 git gh
SHARE=269676144
STRFRY=dockurr/strfry@sha256:599ab3500dbfbe6cb78c668e1892cd9802c192d066df4660e8e3175034a8344d
STACK=/work/staging-2
WEBSOCAT=$(command -v websocat)
COMPOSE_PROJECT_NAME=bigbrotr-staging-2
export COMPOSE_PROJECT_NAME
dc() { docker compose -p bigbrotr-staging-2 --project-directory "$STACK" "$@"; }

test -s "$STACK/compose.yaml" || acc_fail "no stack in $STACK (project bigbrotr-staging-2, docs/EXIT.md#runs)"
same_build "$STACK" serve
for r in "$STACK"/*/RUN_START; do
  [ -f "$r" ] || continue
  [ -z "$(find "$(dirname "$r")" -type f -mmin -10 | head -n 1)" ] \
    || acc_fail "a long run uses bigbrotr-staging-2 ($(dirname "$r") was written in the last 10 minutes): this row never runs on the stack of a long run"
done
sed -n '/^\[resources\]/,/^\[/p' "$STACK/bigbrotr.toml" | grep -Eq '^memory *= *"6GB"' \
  || acc_fail "$STACK/bigbrotr.toml does not set [resources] memory = \"6GB\""
TOKEN=$(awk '$1 == "ops" { print $2 }' "$STACK/secrets/serve_tokens" 2> /dev/null)
[ -n "$TOKEN" ] || acc_fail "no ops token in $STACK/secrets/serve_tokens"
export TOKEN
addr=$(dc port serve 7070 2> /dev/null | head -n 1)
[ -n "$addr" ] || acc_fail "serve of bigbrotr-staging-2 publishes no port 7070: not running"
relay=ws://$addr/relay
nip11() { curl -fsS -H 'Accept: application/nostr+json' -H "Authorization: Bearer $TOKEN" "http://$addr/relay" 2> /dev/null; }
nip11 | jq -e '.supported_nips | index(77)' > /dev/null \
  || acc_fail "no archive relay with NIP-77 at $relay (its NIP-11 supported_nips): not built or not running"

dir=$(mktemp -d "${TMPDIR:-/tmp}/bb-$ACC_NAME.XXXXXX")
restart=''
cleanup() {
  docker ps -q --filter "name=bbacc-neg-$$-" | xargs -r docker rm -f > /dev/null 2>&1 || true
  if [ -n "$restart" ]; then dc start collect > /dev/null 2>&1 || echo "$ACC_NAME: start collect of bigbrotr-staging-2 again by hand" >&2; fi
  rm -rf "$dir"
}
trap cleanup EXIT
if dc ps --status running --services | grep -qx collect; then
  restart=1; dc stop collect > /dev/null 2>&1 || acc_fail "cannot stop collect on bigbrotr-staging-2"
fi

# The cap, from the NEG-ERR answer to a NEG-OPEN over the whole record (an empty negentropy v1 message: one range to the
# end, an id list of 0 ids).
python3 - "$relay" > "$dir/cap" <<'EOF' || { cat "$dir/cap" >&2; acc_fail "no cap read from a NEG-ERR"; }
import atexit, json, os, re, select, subprocess, sys
relay = sys.argv[1]
ws = subprocess.Popen(["websocat", "-t", "-B", "2097152", relay, "-H", "Authorization: Bearer " + os.environ["TOKEN"]],
                      stdin=subprocess.PIPE, stdout=subprocess.PIPE, bufsize=0)
atexit.register(ws.kill)
ws.stdin.write((json.dumps(["NEG-OPEN", "n", {}, "6100000200"]) + "\n").encode())
buf = b""
while True:
    while b"\n" not in buf:
        r, _, _ = select.select([ws.stdout], [], [], 600)
        chunk = os.read(ws.stdout.fileno(), 1 << 20) if r else b""
        if not chunk:
            print("no answer to NEG-OPEN from the relay"); sys.exit(1)
        buf += chunk
    l, buf = buf.split(b"\n", 1)
    m = json.loads(l)
    if m[0] == "NEG-ERR" and m[1] == "n":
        g = re.fullmatch(r"blocked: (\d+) records, limit (\d+); narrow the filter", m[2] if len(m) > 2 else "")
        if not g:
            print("the NEG-ERR text is not 'blocked: <n> records, limit <cap>; narrow the filter': %r" % (m[2:],)); sys.exit(1)
        n, cap = int(g.group(1)), int(g.group(2))
        if n <= cap:
            print("NEG-ERR names %d records, not above its limit %d" % (n, cap)); sys.exit(1)
        print(cap, n); sys.exit(0)
    if m[0] == "NEG-MSG" and m[1] == "n":
        print("the server accepted a NEG-OPEN over the whole record: the record is not above the cap"); sys.exit(1)
EOF
read -r CAP whole < "$dir/cap"
echo "$ACC_NAME: NEG-ERR: the whole record is $whole records, the cap $CAP"

# A window of past created_at whose record count (COUNT) is in [0.95 x CAP, CAP].
python3 - "$relay" "$CAP" > "$dir/window" <<'EOF' || { cat "$dir/window" >&2; acc_fail "no window at the cap"; }
import atexit, json, os, select, subprocess, sys, time
relay, cap = sys.argv[1], int(sys.argv[2])
ws = subprocess.Popen(["websocat", "-t", "-B", "2097152", relay, "-H", "Authorization: Bearer " + os.environ["TOKEN"]],
                      stdin=subprocess.PIPE, stdout=subprocess.PIPE, bufsize=0)
atexit.register(ws.kill)
buf = b""
def count(f):
    global buf
    ws.stdin.write((json.dumps(["COUNT", "c", f]) + "\n").encode())
    while True:
        while b"\n" not in buf:
            r, _, _ = select.select([ws.stdout], [], [], 300)
            chunk = os.read(ws.stdout.fileno(), 1 << 20) if r else b""
            if not chunk:
                raise ConnectionError("no COUNT answer from the relay")
            buf += chunk
        l, buf = buf.split(b"\n", 1)
        m = json.loads(l)
        if m[0] == "COUNT" and m[1] == "c":
            return m[2]["count"]
        if m[0] == "CLOSED" and m[1] == "c":
            raise RuntimeError("COUNT refused: " + str(m[2:]))
until = int(time.time()) - 3600
span = 3600                  # widen the window until it holds 0.95 x cap records
while count({"since": until - span, "until": until}) < 0.95 * cap:
    if span >= until:
        print("the archive relay serves fewer than %d records in all: no session at the cap" % int(0.95 * cap)); sys.exit(1)
    span = min(2 * span, until)
lo, hi = until - span, until - span // 2   # since = lo holds at least 0.95 x cap records, since = hi fewer
for _ in range(64):
    n = count({"since": lo, "until": until})
    if n <= cap:
        print(json.dumps({"since": lo, "until": until})); sys.exit(0)
    mid = (lo + hi) // 2
    if mid == lo:
        break
    if count({"since": mid, "until": until}) >= 0.95 * cap:
        lo = mid
    else:
        hi = mid
print("no since gives a count in [0.95 x cap, cap] (one second holds too many records)"); sys.exit(1)
EOF
window=$(cat "$dir/window")

# The default network of bigbrotr-staging-2, where serve listens on serve:7070.
net=$(docker network ls -q --filter label=com.docker.compose.project=bigbrotr-staging-2 \
        --filter label=com.docker.compose.network=default | head -n 1)
[ -n "$net" ] || acc_fail "bigbrotr-staging-2 has no default network"
net=$(docker network inspect -f '{{.Name}}' "$net")

# 17 strfry containers with empty databases, each with its own address on that network and a websocat in front of
# serve, started before the measure, so the 16 sessions start within a moment.
for i in $(seq 0 16); do
  c="bbacc-neg-$$-$i"
  docker run -d --network "$net" --name "$c" -v "$WEBSOCAT:/usr/local/bin/websocat:ro" --entrypoint sh "$STRFRY" \
    -c 'cp /etc/strfry.conf.default /etc/strfry.conf && mkdir -p strfry-db && exec sleep infinity' > /dev/null \
    || acc_fail "cannot start the strfry container $i ($STRFRY)"
  docker exec -d -e TOKEN "$c" sh -c \
    'exec websocat -E -t -B 2097152 ws-l:127.0.0.1:7777 ws://serve:7070/relay -H "Authorization: Bearer $TOKEN"' \
    || acc_fail "cannot start websocat in the strfry container $i"
done
for i in $(seq 0 16); do
  j=0
  until docker exec "bbacc-neg-$$-$i" sh -c 'netstat -ltn | grep -q "127.0.0.1:7777 "'; do
    j=$((j + 1)); [ $j -le 30 ] || acc_fail "websocat does not listen in the strfry container $i"; sleep 1
  done
done
addrs=$(for i in $(seq 1 16); do docker inspect -f "{{(index .NetworkSettings.Networks \"$net\").IPAddress}}" "bbacc-neg-$$-$i"; done | sort -u | grep -c .)
check "$addrs" == 16 "client addresses of the 16 sessions"
# session N [T0]: one NIP-77 session from the empty strfry N, started when the host uptime reaches T0; prints
# "<records> <uptime at start> <uptime at end>".
session() {
  docker exec -e WINDOW="$window" -e T0="${2:-0}" "bbacc-neg-$$-$1" sh -c '
    while awk -v t="$T0" "{ exit !(\$1 < t) }" /proc/uptime; do sleep 0.05; done
    a=$(cut -d" " -f1 /proc/uptime)
    n=$(./strfry sync ws://127.0.0.1:7777 --filter "$WINDOW" --dir none 2>&1 \
          | grep -o "Set reconcile complete. Have [0-9]* need [0-9]*" | sed "s/.* need //")
    b=$(cut -d" " -f1 /proc/uptime)
    echo "${n:-none} $a $b"'
}
at_cap() { [ -n "$1" ] && [ "$1" != none ] && [ "$1" -le "$CAP" ] && [ $((100 * $1)) -ge $((95 * CAP)) ]; }
fresh_serve() {  # restart serve and wait for its relay; sets CG to the cgroup of the new container, STARTED to its start
  dc restart serve > /dev/null 2>&1 || acc_fail "cannot restart serve on bigbrotr-staging-2"
  i=0
  until nip11 > /dev/null; do i=$((i + 1)); [ "$i" -le 120 ] || acc_fail "serve did not answer 120 s after its restart"; sleep 1; done
  SID=$(dc ps -q serve)
  STARTED=$(docker inspect -f '{{.State.StartedAt}}' "$SID")
  CG=/sys/fs/cgroup/system.slice/docker-$(docker inspect -f '{{.Id}}' "$SID").scope
  [ -r "$CG/memory.peak" ] || acc_fail "no memory.peak in $CG (cgroup v2 with the systemd driver)"
  MAX=$(cat "$CG/memory.max")
  check "$MAX" "<=" "$SHARE" "memory.max of the serve cgroup (the limit of serve at 6GB), B"
}
# oom: the oom_kill count of serve since fresh_serve. A restart of serve (after an OOM kill of its process) makes a new
# cgroup with a new memory.events, so serve must be the same container with the same start time.
oom() {
  [ "$(docker inspect -f '{{.State.StartedAt}}' "$SID" 2> /dev/null)" = "$STARTED" ] \
    || acc_fail "serve restarted during the measure: its oom_kill count cannot be read"
  sed -n 's/^oom_kill \([0-9]*\)$/\1/p' "$CG/memory.events"
}

fresh_serve
s0=$(session 0) || s0=""
n=${s0%% *}
one=$(cat "$CG/memory.peak"); oom_one=$(oom) || exit 1
at_cap "$n" || acc_fail "the single session gave ${n:-no} records, not in [0.95 x $CAP, $CAP] (a NEG-ERR or a failed sync)"

fresh_serve
pids=
t0=$(awk '{ printf "%.2f", $1 + 5 }' /proc/uptime)
for i in $(seq 1 16); do session "$i" "$t0" > "$dir/n.$i" 2> /dev/null & pids="$pids $!"; done
# shellcheck disable=SC2086 # one PID per word
wait $pids || true
sixteen=$(cat "$CG/memory.peak"); oom_sixteen=$(oom) || exit 1
for i in $(seq 1 16); do
  read -r ni _ _ < "$dir/n.$i" || ni=""
  at_cap "$ni" || acc_fail "session $i of 16 gave ${ni:-no} records, not in [0.95 x $CAP, $CAP] (a NEG-ERR or a failed sync)"
done
overlap=$(cat "$dir"/n.* | awk 'NR == 1 || $2 > s { s = $2 } NR == 1 || $3 < e { e = $3 } END { printf "%.2f", e - s }')
echo "$ACC_NAME: all 16 sessions were open at once for $overlap s (latest start to earliest end)"
check "$overlap" ">" 1 "seconds when all 16 sessions were open at once"

mb() { awk -v b="$1" 'BEGIN { printf "%.0f MB", b / 1e6 }'; }
echo "$ACC_NAME: window $window: $n records per session (cap $CAP)"
echo "$ACC_NAME: serve memory.peak: one session $(mb "$one") ($one B); 16 sessions at once $(mb "$sixteen") ($sixteen B)"
echo "$ACC_NAME: serve share of 6GB: $SHARE B; serve memory.max: $MAX B; oom_kill of serve: $oom_one with one session, $oom_sixteen with 16"
check "$oom_one" == 0 "oom_kill of serve with one session"
check "$oom_sixteen" == 0 "oom_kill of serve with 16 sessions"
check "$sixteen" "<=" "$SHARE" "peak serve memory with 16 sessions at the cap $CAP, B"
echo "$ACC_NAME: 16 NIP-77 sessions at the cap $CAP fit the serve share of the smallest memory"
