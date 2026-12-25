#!/bin/sh
# v0.9 exit, row 5 of docs/EXIT.md#v0.9: the NIP-77 server memory of the archive relay (docs/spec/api.md#archive-relay),
# on the stack bigbrotr-staging-2 (install folder /data/staging-2/current, docs/spec/deploy.md#staging) at
# memory = "3GB", collect stopped, with a record of more than the cap (docs/EXIT.md, Runs: a row that stops collect or
# changes the memory runs on its own stack). Pass values, as the row gives them:
# - the cap is read from the server: a NEG-OPEN over a bounded window of past created_at that holds more than the cap
#   gets NEG-ERR with the text `blocked: <n> records, limit <cap>; narrow the filter` (docs/spec/api.md#archive-relay),
#   and n is above the cap. The windows end an hour ago and start 1 h, 2 h, 4 h, ... before that; a window the server
#   accepts (NEG-MSG) is closed and widened. So the server never has to count the whole record (which can be outside
#   the request budget, docs/spec/api.md#budget);
# - serve's mem_limit is its part of memory (docs/spec/config.md#shares), so memory.max of the serve cgroup is a number
#   of bytes at most that part, and the oom_kill count of serve (memory.events) is 0 in each measure;
# - at memory = "3GB" and the default parts (serve 268,435,456 B): one session at the cap completes; two at the cap,
#   open together, complete; of 16 that start at one moment each completes at the cap or gets `rate-limited`, at least
#   one completes, and each refused one completes when it asks again after the others;
# - at memory = "4GB" with `serve = "850MB"` in [resources.memory_parts] (docs/spec/api.md#sync-memory: it holds 16
#   sessions at the cap; the least parts of the other services beside it need more than 3 GB): 16 at the cap, all open
#   together for at least 1 s, complete;
# - reported for the close, no pass value: the peak serve memory (`memory.peak` of the serve container's cgroup) of
#   each measure, and the `max` and `high` counts of memory.events (the times serve reached its limit). When `max` is
#   above 0 the peak is the limit, not a measure of the need, and the script says so.
# The script writes the two values of the second configuration into bigbrotr.toml of the stack, and puts the file back
# at its end.
# serve restarts before each measure, so its cgroup is new and memory.peak and memory.events count from
# that start. The window of past created_at is chosen by COUNT (NIP-45), an aid only: its `until` is an hour ago, and
# its `since` is the one with the largest count <= cap (a bisection to 1 s, so at most the records of one second are
# below the cap). "At the cap" is N in [0.99 x cap, cap]: the session is judged by strfry's own count N: N <= cap and
# the server accepts it (no NEG-ERR); N under 0.99 x cap fails. When the window at the cap holds less than 0.99 x cap
# because the next second holds more than 1% of the cap, the script fails with that message: no window is at the cap.
# Independent clients: strfry 1.1.3 in Docker (dockurr/strfry, pinned by digest; one container per session, started
# before the measure) opens each session with `strfry sync <relay> --filter <window> --dir none` (it reconciles and
# transfers no event) from an empty database and counts its records ("Set reconcile complete. Have 0 need N"); websocat
# (the host binary, static, mounted read only) in the same container adds the `Authorization: Bearer` header of the ops
# token (docs/spec/api.md#access), which strfry cannot send; python3 sends NEG-OPEN and COUNT.
# The 8 connections per client address of docs/spec/security.md#limits: each strfry container is on the default network
# of bigbrotr-staging-2 with its own address and opens one connection, straight to serve (the client address is the TCP
# peer, docs/spec/security.md#public-mode), so 16 sessions come from 16 addresses. The sessions of a measure start at one moment.
# "Open together" (for 16 at least 1 s) is judged from session activity, not from process times: the websocat of
# each container logs every NEG-OPEN, NEG-MSG and NEG-ERR it passes (websocat's log: overlay) with the host uptime
# (/proc/uptime, the same clock in every container); a session is open from the time its first NEG-MSG is received
# from serve (serve has loaded its set and answers) to the time its last NEG-MSG or NEG-ERR is received from serve, and
# the latest such start is at least 1 s before the earliest such end. A NEG-OPEN that waits unanswered does not count
# as open, so a serve that runs the sessions one after the other fails.
# Serve is reached from containers on the default network of bigbrotr-staging-2, never through a port serve publishes
# (up to three staging stacks run at once): the NIP-11, NEG-OPEN and COUNT of this host go through a TCP relay to
# serve:7070 (websocat in a container on that network, published on a free port of 127.0.0.1).
# Before it changes anything: serve of bigbrotr-staging-2 runs the build of the commit under test (lib.sh same_build),
# and no long run uses the stack (docs/EXIT.md, Runs: no run folder /data/staging-2/*/ with RUN_START has a file
# written in the last 10 minutes; a run's start mode writes a sample every minute).
# The script always stops collect on bigbrotr-staging-2 (also one that restarts in a loop), and starts it again at the
# end when it was running or restarting.
# Nothing is written to the record; no event goes to any relay.
# Tools: docker compose, websocat (a static binary: it is mounted into the containers), curl, jq, python3, git, gh.
set -eu
ACC_NAME=v0.9-neg-memory
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need "docker compose" websocat curl jq python3 git gh
SHARE=268435456
STRFRY=dockurr/strfry@sha256:599ab3500dbfbe6cb78c668e1892cd9802c192d066df4660e8e3175034a8344d
ROOT=/data/staging-2
STACK=$ROOT/current
WEBSOCAT=$(command -v websocat)
COMPOSE_PROJECT_NAME=bigbrotr-staging-2
export COMPOSE_PROJECT_NAME
dc() { (cd "$STACK" && docker compose "$@"); }

test -s "$STACK/compose.yaml" || acc_fail "no stack in $STACK (project bigbrotr-staging-2, docs/spec/deploy.md#staging)"
same_build "$STACK" serve
for r in "$ROOT"/*/RUN_START; do
  [ -f "$r" ] || continue
  [ -z "$(find "$(dirname "$r")" -type f -mmin -10 | head -n 1)" ] \
    || acc_fail "a long run uses bigbrotr-staging-2 ($(dirname "$r") was written in the last 10 minutes): this row never runs on the stack of a long run"
done
sed -n '/^\[resources\]/,/^\[/p' "$STACK/bigbrotr.toml" | grep -Eq '^memory *= *"3GB"' \
  || acc_fail "$STACK/bigbrotr.toml does not set [resources] memory = \"3GB\""
! grep -Eq '^[^#]*memory_parts' "$STACK/bigbrotr.toml" \
  || acc_fail "$STACK/bigbrotr.toml sets a part of memory by hand: this row starts at the default parts"
TOKEN=$(awk '$1 == "ops" { print $2 }' "$STACK/secrets/serve_tokens" 2> /dev/null)
[ -n "$TOKEN" ] || acc_fail "no ops token in $STACK/secrets/serve_tokens"
export TOKEN

dir=$(mktemp -d "${TMPDIR:-/tmp}/bb-$ACC_NAME.XXXXXX")
restart=''
changed=''
cleanup() {
  docker ps -aq --filter "name=bbacc-neg-$$-" | xargs -r docker rm -f > /dev/null 2>&1 || true
  if [ -n "$changed" ]; then
    cat "$dir/bigbrotr.toml" > "$STACK/bigbrotr.toml"
    (up "$STACK" serve) || { cp "$dir/bigbrotr.toml" "$ROOT/bigbrotr.toml.before-$ACC_NAME"
      echo "$ACC_NAME: start serve of bigbrotr-staging-2 by hand; its configuration is back, a copy is in $ROOT" >&2; }
  fi
  if [ -n "$restart" ]; then dc start collect > /dev/null 2>&1 || echo "$ACC_NAME: start collect of bigbrotr-staging-2 again by hand" >&2; fi
  rm -rf "$dir"
}
trap cleanup EXIT
trap 'exit 1' INT TERM HUP   # dash runs the EXIT trap only on exit
# The default network of bigbrotr-staging-2, where serve listens on serve:7070, and a TCP relay to it on that network.
net=$(docker network ls -q --filter label=com.docker.compose.project=bigbrotr-staging-2 \
        --filter label=com.docker.compose.network=default | head -n 1)
[ -n "$net" ] || acc_fail "bigbrotr-staging-2 has no default network"
net=$(docker network inspect -f '{{.Name}}' "$net")
docker run -d --rm --network "$net" --name "bbacc-neg-$$-px" -p 127.0.0.1::7070 -v "$WEBSOCAT:/usr/local/bin/websocat:ro" \
  --entrypoint websocat "$STRFRY" -b tcp-l:0.0.0.0:7070 tcp:serve:7070 > /dev/null \
  || acc_fail "cannot start the TCP relay to serve on the network $net"
addr=$(docker port "bbacc-neg-$$-px" 7070 | head -n 1)
[ -n "$addr" ] || acc_fail "the TCP relay to serve has no port on 127.0.0.1"
relay=ws://$addr/relay
nip11() { curl -fsS -H 'Accept: application/nostr+json' -H "Authorization: Bearer $TOKEN" "http://$addr/relay" 2> /dev/null; }
i=0
until nip11 | jq -e '.supported_nips | index(77)' > /dev/null; do
  i=$((i + 1))
  [ "$i" -le 10 ] || acc_fail "no archive relay with NIP-77 at ws://serve:7070/relay of bigbrotr-staging-2 (its NIP-11 supported_nips): not built or not running"
  sleep 1
done

if dc ps --status running --status restarting --services | grep -qx collect; then restart=1; fi
dc stop collect > /dev/null 2>&1 || acc_fail "cannot stop collect on bigbrotr-staging-2"

# All windows end at UNTIL, an hour ago.
UNTIL=$(($(date +%s) - 3600))
# The cap, from the NEG-ERR answer to a NEG-OPEN over a bounded window that holds more than the cap: {since, UNTIL}
# with since 1 h, 2 h, 4 h, ... before UNTIL (down to 0); a window the server accepts gets NEG-CLOSE and is widened.
# Each NEG-OPEN is an empty negentropy v1 message: one range to the end, an id list of 0 ids.
python3 - "$relay" "$UNTIL" > "$dir/cap" <<'EOF' || { cat "$dir/cap" >&2; acc_fail "no cap read from a NEG-ERR"; }
import atexit, json, os, re, select, subprocess, sys
relay, until = sys.argv[1], int(sys.argv[2])
ws = subprocess.Popen(["websocat", "-t", "-B", "2097152", relay, "-H", "Authorization: Bearer " + os.environ["TOKEN"]],
                      stdin=subprocess.PIPE, stdout=subprocess.PIPE, bufsize=0)
atexit.register(ws.kill)
buf = b""
def answer(sub):
    """The first message of subscription `sub` from the relay."""
    global buf
    while True:
        while b"\n" not in buf:
            r, _, _ = select.select([ws.stdout], [], [], 600)
            chunk = os.read(ws.stdout.fileno(), 1 << 20) if r else b""
            if not chunk:
                print("no answer to NEG-OPEN %s from the relay" % sub); sys.exit(1)
            buf += chunk
        l, buf = buf.split(b"\n", 1)
        m = json.loads(l)
        if isinstance(m, list) and len(m) > 1 and m[1] == sub:
            return m
def send(m):
    ws.stdin.write((json.dumps(m) + "\n").encode())
span, k = 3600, 0
while True:
    lo, k = max(0, until - span), k + 1
    f, sub = {"since": lo, "until": until}, "n%d" % k
    send(["NEG-OPEN", sub, f, "6100000200"])
    m = answer(sub)
    if m[0] == "NEG-MSG":
        send(["NEG-CLOSE", sub])
        if lo == 0:
            print("the server accepted a NEG-OPEN over every created_at up to %d: the record is not above the cap" % until)
            sys.exit(1)
        span *= 2
        continue
    if m[0] != "NEG-ERR":
        print("NEG-OPEN %s got %r, not NEG-MSG or NEG-ERR" % (json.dumps(f), m)); sys.exit(1)
    g = re.fullmatch(r"blocked: (\d+) records, limit (\d+); narrow the filter", m[2] if len(m) > 2 else "")
    if not g:
        print("the NEG-ERR text for %s is not 'blocked: <n> records, limit <cap>; narrow the filter': %r"
              % (json.dumps(f), m[2:])); sys.exit(1)
    n, cap = int(g.group(1)), int(g.group(2))
    if n <= cap:
        print("NEG-ERR names %d records, not above its limit %d" % (n, cap)); sys.exit(1)
    print(cap, n, json.dumps(f)); sys.exit(0)
EOF
read -r CAP above capwin < "$dir/cap"
echo "$ACC_NAME: NEG-ERR: the window $capwin holds $above records, the cap $CAP"

# A window of past created_at with the largest record count (COUNT) <= CAP, by a bisection of `since` to 1 s.
python3 - "$relay" "$CAP" "$UNTIL" > "$dir/window" <<'EOF' || { cat "$dir/window" >&2; acc_fail "no window at the cap"; }
import atexit, json, os, select, subprocess, sys
relay, cap, until = sys.argv[1], int(sys.argv[2]), int(sys.argv[3])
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
hi, n_hi = until, count({"since": until, "until": until})   # the count falls as `since` grows
if n_hi > cap:
    print("the second %d alone holds %d records, above the cap %d: no window at the cap" % (until, n_hi, cap)); sys.exit(1)
span = 3600                   # widen the window until it holds more than cap records
while True:
    lo = max(0, until - span)
    n_lo = count({"since": lo, "until": until})
    if n_lo > cap:
        break
    hi, n_hi = lo, n_lo
    if lo == 0:
        print("the archive relay serves %d records up to %d, not above the cap %d: no session at the cap"
              % (n_lo, until, cap)); sys.exit(1)
    span *= 2
while hi - lo > 1:            # since = lo holds more than cap records, since = hi at most cap
    mid = (lo + hi) // 2
    n = count({"since": mid, "until": until})
    if n > cap:
        lo, n_lo = mid, n
    else:
        hi, n_hi = mid, n
if 100 * n_hi < 99 * cap:     # "at the cap" is at least 0.99 x cap
    print("the window since %d holds %d records, under 0.99 x the cap %d, and the second %d holds %d records (more than"
          " 1%% of the cap): no window at the cap" % (hi, n_hi, cap, lo, n_lo - n_hi)); sys.exit(1)
print(json.dumps({"since": hi, "until": until}))
print(n_hi)
EOF
window=$(head -n 1 "$dir/window")
wcount=$(sed -n 2p "$dir/window")

# 16 strfry containers with empty databases, each with its own address on that network and a websocat in front of
# serve, started before the measure, so the 16 sessions start within a moment. The websocat logs each NEG-OPEN,
# NEG-MSG and NEG-ERR it passes as "<uptime> READ|WRIT <type>" (READ from serve, WRIT to serve) to /tmp/neg.log.
# With the log: overlay websocat needs --no-line, else it waits for a newline that a WebSocket message never has.
# shellcheck disable=SC2016 # an awk program, run in the container
NEGLOG='{ h = substr($0, 1, 40) } h ~ /^(READ|WRITE) [0-9]+ .*NEG-(OPEN|MSG|ERR)/ { getline t < "/proc/uptime"
  close("/proc/uptime"); split(t, u, " "); match(h, /NEG-(OPEN|MSG|ERR)/)
  print u[1], substr(h, 1, 4), substr(h, RSTART, RLENGTH); fflush() }'
for i in $(seq 1 16); do
  c="bbacc-neg-$$-$i"
  docker run -d --network "$net" --name "$c" -v "$WEBSOCAT:/usr/local/bin/websocat:ro" --entrypoint sh "$STRFRY" \
    -c 'cp /etc/strfry.conf.default /etc/strfry.conf && mkdir -p strfry-db && exec sleep infinity' > /dev/null \
    || acc_fail "cannot start the strfry container $i ($STRFRY)"
  docker exec -d -e TOKEN -e NEGLOG="$NEGLOG" "$c" sh -c \
    'websocat -E -t --no-line -B 4194304 ws-l:127.0.0.1:7777 log:ws://serve:7070/relay -H "Authorization: Bearer $TOKEN" 2>&1 > /dev/null \
       | awk "$NEGLOG" >> /tmp/neg.log' \
    || acc_fail "cannot start websocat in the strfry container $i"
done
for i in $(seq 1 16); do
  j=0
  until docker exec "bbacc-neg-$$-$i" sh -c 'netstat -ltn | grep -q "127.0.0.1:7777 "'; do
    j=$((j + 1)); [ $j -le 30 ] || acc_fail "websocat does not listen in the strfry container $i"; sleep 1
  done
done
addrs=$(for i in $(seq 1 16); do docker inspect -f "{{(index .NetworkSettings.Networks \"$net\").IPAddress}}" "bbacc-neg-$$-$i"; done | sort -u | grep -c .)
check "$addrs" == 16 "client addresses of the 16 sessions"
# session N [T0]: one NIP-77 session from the empty strfry N, started when the host uptime reaches T0; prints
# "<records> <uptime of its first NEG-MSG from serve> <uptime of its last NEG-MSG or NEG-ERR from serve>" ("none" for
# a missing value; "rate-limited" in place of the records when serve refused it so). A container serves one session
# after the other.
session() {
  docker exec -e WINDOW="$window" -e T0="${2:-0}" "bbacc-neg-$$-$1" sh -c '
    : > /tmp/neg.log
    while awk -v t="$T0" "{ exit !(\$1 < t) }" /proc/uptime; do sleep 0.05; done
    ./strfry sync ws://127.0.0.1:7777 --filter "$WINDOW" --dir none > /tmp/sync.log 2>&1
    n=$(grep -o "Set reconcile complete. Have [0-9]* need [0-9]*" /tmp/sync.log | sed "s/.* need //")
    [ -n "$n" ] || ! grep -q "NEG-ERR.*\"rate-limited: the sessions of this relay leave room for" /tmp/sync.log || n=rate-limited
    sleep 1
    a=$(awk "\$2 == \"READ\" && \$3 == \"NEG-MSG\" { print \$1; exit }" /tmp/neg.log)
    b=$(awk "\$2 == \"READ\" && \$3 != \"NEG-OPEN\" { b = \$1 } END { print b }" /tmp/neg.log)
    echo "${n:-none} ${a:-none} ${b:-none}"'
}
at_cap() { case "$1" in '' | *[!0-9]*) return 1 ;; esac; [ "$1" -le "$CAP" ] && [ $((100 * $1)) -ge $((99 * CAP)) ]; }
# fresh_serve: restart serve and wait for its relay; sets SID to the Id of the serve container, STARTED to the raw
# StartedAt of its start and CG to the cgroup of that start. `docker restart` sets RestartCount to 0, so RestartCount 0
# here says that STARTED is the start that this restart made: no OOM kill and restart by the policy came before the
# mark (docs/EXIT.md#runs: from each start of serve that the row makes).
fresh_serve() {
  dc restart serve > /dev/null 2>&1 || acc_fail "cannot restart serve on bigbrotr-staging-2"
  i=0
  until nip11 > /dev/null; do i=$((i + 1)); [ "$i" -le 120 ] || acc_fail "serve did not answer 120 s after its restart"; sleep 1; done
  SID=$(docker inspect -f '{{.Id}}' "$(dc ps -q serve)") || acc_fail "cannot inspect serve on bigbrotr-staging-2"
  m=$(docker inspect -f '{{.State.StartedAt}} {{.State.Status}} {{.RestartCount}}' "$SID")
  STARTED=${m%% *}
  [ "${m#* }" = "running 0" ] || acc_fail "serve is not running in the start of its restart ('$m'): it was killed and started again"
  CG=/sys/fs/cgroup/system.slice/docker-$SID.scope
  [ -r "$CG/memory.peak" ] || acc_fail "no memory.peak in $CG (cgroup v2 with the systemd driver)"
  MAX=$(cat "$CG/memory.max")
  check "$MAX" "<=" "$SHARE" "memory.max of the serve cgroup (the limit of serve), B"
}
# events: the max and high counts of serve's memory.events since fresh_serve, as "max <n> high <n>".
events() { awk '$1 == "max" || $1 == "high" { printf "%s%s %s", (n++ ? " " : ""), $1, $2 }' "$CG/memory.events"; }
# oom: the oom_kill count of serve since fresh_serve (docs/EXIT.md#runs). An OOM kill of the main process stops serve
# or the restart policy starts it again with a new StartedAt and a new cgroup that reads 0, so: first the counter of
# the cgroup of that start (a file that cannot be read fails), then the same container Id, the same raw StartedAt and
# State.Status running. In this order: until Docker sees a kill it can still answer running with the old StartedAt,
# but then the cgroup reads oom_kill 1 or is gone.
oom() {
  k=$(sed -n 's/^oom_kill \([0-9]*\)$/\1/p' "$CG/memory.events" 2> /dev/null)
  [ -n "$k" ] || acc_fail "the cgroup of serve cannot be read: serve stopped or restarted during the measure"
  m=$(docker inspect -f '{{.Id}} {{.State.StartedAt}} {{.State.Status}}' "$(dc ps -a -q serve)" 2> /dev/null) || m=""
  [ "$m" = "$SID $STARTED running" ] \
    || acc_fail "serve is not the running start of the measure ('$SID $STARTED running' at the start, '$m' now): it was killed or restarted"
  echo "$k"
}

mb() { awk -v b="$1" 'BEGIN { printf "%.0f MB", b / 1e6 }'; }
limited() { case " $1 " in *" max 0 "*) ;; *) echo " (serve reached its limit: this peak is memory.max, not a measure of the need)" ;; esac; }
# measure K: K sessions that start at one moment on a serve just started; their lines go to $dir/n.1 to $dir/n.K, and
# the peak and the counts of memory.events are printed. An OOM kill of serve fails.
measure() {
  fresh_serve
  pids=
  t0=$(awk '{ printf "%.2f", $1 + 5 }' /proc/uptime)
  for i in $(seq 1 "$1"); do session "$i" "$t0" > "$dir/n.$i" 2> /dev/null & pids="$pids $!"; done
  # shellcheck disable=SC2086 # one PID per word
  wait $pids || true
  peak=$(cat "$CG/memory.peak"); killed=$(oom) || exit 1; ev=$(events)
  echo "$ACC_NAME: serve part $SHARE B, memory.max $MAX B, $1 session(s) at once: memory.peak $(mb "$peak") ($peak B), memory.events $ev$(limited "$ev"), oom_kill $killed"
  check "$killed" == 0 "oom_kill of serve with $1 session(s) at once"
  check "$peak" "<=" "$SHARE" "serve memory.peak with $1 session(s) at once, B"
}
# together K SECONDS: the K sessions of the measure completed at the cap, and were open at once for at least SECONDS.
together() {
  for i in $(seq 1 "$1"); do
    read -r ni ai bi < "$dir/n.$i" || ni=""
    at_cap "$ni" || acc_fail "session $i of $1 gave ${ni:-no} records, not in [0.99 x $CAP, $CAP] (a NEG-ERR or a failed sync)"
    check "${ai:-none}" ">" 0 "uptime of the first NEG-MSG from serve in session $i of $1, s"
    check "${bi:-none}" ">=" "$ai" "uptime of the last NEG-MSG or NEG-ERR from serve in session $i of $1, s"
  done
  overlap=$(for i in $(seq 1 "$1"); do cat "$dir/n.$i"; done \
    | awk 'NR == 1 || $2 > s { s = $2 } NR == 1 || $3 < e { e = $3 } END { printf "%.2f", e - s }')
  echo "$ACC_NAME: the $1 session(s) were open at once for $overlap s (latest first NEG-MSG from serve to earliest last NEG-MSG or NEG-ERR from serve)"
  check "$overlap" ">=" "$2" "seconds when all $1 session(s) were open at once"
}

echo "$ACC_NAME: window $window: $wcount records by COUNT (cap $CAP)"
measure 1
together 1 0
measure 2
together 2 0

measure 16
complete=0
refused=
for i in $(seq 1 16); do
  read -r ni ai bi < "$dir/n.$i" || ni=""
  if [ "$ni" = rate-limited ]; then refused="$refused $i"; continue; fi
  at_cap "$ni" || acc_fail "session $i of 16 gave ${ni:-no} records: neither at the cap $CAP nor refused with rate-limited"
  complete=$((complete + 1))
done
check "$complete" ">=" 1 "sessions of 16 at one moment that completed"
for i in $refused; do
  s=$(session "$i") || s=""
  at_cap "${s%% *}" || acc_fail "session $i was refused beside the others and gave ${s%% *} records when it asked again alone"
done
k=$(oom) || exit 1
check "$k" == 0 "oom_kill of serve with the refused sessions that asked again"
echo "$ACC_NAME: of 16 sessions at one moment $complete completed; the others were refused with rate-limited and completed when they asked again"

cp "$STACK/bigbrotr.toml" "$dir/bigbrotr.toml"
changed=1
sed -i '/^\[resources\]/,/^\[/s/^memory *= *"3GB"/memory = "4GB"/' "$STACK/bigbrotr.toml"
printf '\n[resources.memory_parts]\nserve = "850MB"\n' >> "$STACK/bigbrotr.toml"
up "$STACK" serve
SHARE=850000000
measure 16
together 16 1
echo "$ACC_NAME: NIP-77 sessions at the cap $CAP stay in the part of serve: 1, 2 and 16 at once at 3GB, 16 open together with serve = \"850MB\""
