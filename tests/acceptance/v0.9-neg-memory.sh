#!/bin/sh
# v0.9 exit, row 5 of docs/EXIT.md#v0.9: the NIP-77 server memory of the archive relay (docs/spec/api.md#archive-relay),
# on the staging stack (/work/staging, project bigbrotr-staging). Pass values, as the row gives them:
# - the memory of one session at 1,000,000 records and of 16 at once is measured and written in the close: the script
#   prints both, for the Close comment and for the `Open:` line of api.md#archive-relay;
# - 16 sessions fit the serve share of the smallest memory: the peak of the serve cgroup (`memory.current`, sampled every
#   0.2 s) while the 16 sessions run is at most the serve share at `memory = "6GB"` (docs/spec/config.md#shares:
#   (6 GB - 1 GiB census - 1 GiB maintain) x 7% = 269,676,144 B, the 0.27 GB of the table), and the oom_kill count of
#   serve does not grow. "Or the cap is lowered until they do" is the close's action: with a lowered cap, CAP names it
#   (default 1,000,000, the start value of api.md#archive-relay) and the script measures the sessions at that cap.
# Independent clients: strfry 1.1.3 in Docker (dockurr/strfry, pinned by digest; one container per session, each
# started before the measure) opens each NIP-77 session with
# `strfry sync <relay> --filter <window> --dir none` (it reconciles and transfers no event) from an empty database, and
# counts the records of the session itself ("Set reconcile complete. Have 0 need N"); websocat 1.14 adds the
# `Authorization: Bearer` header of the ops token (docs/spec/api.md#access), which strfry cannot send; python3 and
# websocat send COUNT (NIP-45) to choose the window. A session is "at the cap" when strfry counts N records with
# 0.95 x CAP <= N <= CAP: the window of past created_at is chosen by COUNT, and the server accepts it (no NEG-ERR).
# collect is stopped while the script runs, so the window does not grow past the cap, and started again at the end;
# nothing is written to the record. No event goes to any relay.
# Stopping collect breaks a long run on the same stack (docs/EXIT.md, Runs): while one runs, DC names another staging
# stack (its own Compose project) with the build under test.
set -eu
CAP=${CAP:-1000000}
SHARE=$(((6000000000 - 2 * 1073741824) * 7 / 100))
STRFRY=dockurr/strfry@sha256:599ab3500dbfbe6cb78c668e1892cd9802c192d066df4660e8e3175034a8344d
STAGING=${STAGING:-/work/staging/current}
SERVE=${SERVE:-http://127.0.0.1:7070}
DC=${DC:-docker compose -p bigbrotr-staging}
name=v0.9-neg-memory
fail() { echo "$name: $*" >&2; exit 1; }

grep -rqs 'NEG-OPEN' crates/serve/ || fail "crates/serve has no NIP-77 server (NEG-OPEN) yet (lane serve): not built, so not passed"
command -v websocat > /dev/null || fail "websocat is not installed (it adds the token header for strfry)"
TOKEN=${TOKEN:-$(awk '$1 == "ops" { print $2 }' "$STAGING/secrets/serve_tokens" 2> /dev/null)}
[ -n "$TOKEN" ] || fail "no ops token in $STAGING/secrets/serve_tokens (set STAGING or TOKEN)"
export TOKEN
relay=$(echo "$SERVE" | sed 's|^http|ws|')/relay
curl -fsS -H 'Accept: application/nostr+json' -H "Authorization: Bearer $TOKEN" "$SERVE/relay" 2> /dev/null \
  | jq -e '.supported_nips | index(77)' > /dev/null \
  || fail "no archive relay with NIP-77 at $relay (its NIP-11 supported_nips): not built or not running"
id=$($DC ps -q serve 2> /dev/null)
cg=/sys/fs/cgroup/system.slice/docker-$id.scope
{ [ -n "$id" ] && [ -r "$cg/memory.current" ]; } || fail "no serve container on the staging stack, or no cgroup $cg"

dir=$(mktemp -d "${TMPDIR:-/tmp}/bb-$name.XXXXXX")
proxy=''
sampler=''
cleanup() {
  for p in $proxy $sampler; do kill "$p" 2> /dev/null || true; done
  docker ps -q --filter "name=bbacc-neg-$$-" | xargs -r docker rm -f > /dev/null 2>&1 || true
  $DC start collect > /dev/null 2>&1 || echo "$name: start collect again by hand: $DC start collect" >&2
  rm -rf "$dir"
}
trap cleanup EXIT
$DC stop collect > /dev/null 2>&1 || fail "cannot stop collect on the staging stack"

# A window of past created_at whose record count (COUNT) is in [0.95 x CAP, CAP].
python3 - "$relay" "$CAP" > "$dir/window" <<'EOF' || { cat "$dir/window" >&2; fail "no window at the cap"; }
import json, os, select, subprocess, sys, time
relay, cap = sys.argv[1], int(sys.argv[2])
ws = subprocess.Popen(["websocat", "-t", "-B", "2097152", relay, "-H", "Authorization: Bearer " + os.environ["TOKEN"]],
                      stdin=subprocess.PIPE, stdout=subprocess.PIPE, bufsize=0)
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

proxy_port=$((20000 + $$ % 20000))
websocat -E -t -B 2097152 "ws-l:127.0.0.1:$proxy_port" "$relay" -H "Authorization: Bearer $TOKEN" > /dev/null 2>&1 &
proxy=$!
oom() { sed -n 's/^oom_kill \([0-9]*\)$/\1/p' "$cg/memory.events"; }
sample() { while :; do cat "$cg/memory.current"; sleep 0.2; done; }
# 17 strfry containers with empty databases, started before the measure, so the 16 sessions start within a moment.
for i in $(seq 0 16); do
  docker run -d --network host --name "bbacc-neg-$$-$i" --entrypoint sh "$STRFRY" \
    -c 'cp /etc/strfry.conf.default /etc/strfry.conf && mkdir -p strfry-db && exec sleep infinity' > /dev/null \
    || fail "cannot start the strfry container $i ($STRFRY)"
done
session() {  # session N: one NIP-77 session from the empty strfry N; prints the record count of the session
  docker exec -e WINDOW="$window" -e RELAY="ws://127.0.0.1:$proxy_port" "bbacc-neg-$$-$1" sh -c '
    ./strfry sync "$RELAY" --filter "$WINDOW" --dir none 2>&1 | grep -o "Set reconcile complete. Have [0-9]* need [0-9]*" \
      | sed "s/.* need //"'
}
peak() { sort -n "$1" | tail -n 1; }
at_cap() { [ -n "$1" ] && [ "$1" -le "$CAP" ] && [ $((100 * $1)) -ge $((95 * CAP)) ]; }

oom0=$(oom)
sample > "$dir/base" & sampler=$!; sleep 10; kill $sampler; sampler=
base=$(awk '{ s += $1 } END { printf "%d", s / NR }' "$dir/base")

sample > "$dir/one" & sampler=$!
n=$(session 0) || true
kill $sampler; sampler=
at_cap "$n" || fail "the single session gave ${n:-no} records, not in [0.95 x $CAP, $CAP] (a NEG-ERR or a failed sync)"
one=$(peak "$dir/one")

sample > "$dir/sixteen" & sampler=$!
pids=
for i in $(seq 1 16); do session "$i" > "$dir/n.$i" 2> /dev/null & pids="$pids $!"; done
# shellcheck disable=SC2086 # one PID per word
wait $pids || true
sleep 1; kill $sampler; sampler=
sixteen=$(peak "$dir/sixteen")
for i in $(seq 1 16); do
  at_cap "$(cat "$dir/n.$i")" || fail "session $i of 16 gave $(cat "$dir/n.$i") records, not in [0.95 x $CAP, $CAP] (a NEG-ERR or a failed sync)"
done
oom1=$(oom)

mb() { awk -v b="$1" 'BEGIN { printf "%.0f MB", b / 1e6 }'; }
echo "$name: window $window: $n records per session (cap $CAP)"
echo "$name: serve memory idle $(mb "$base"); one session: peak $(mb "$one"), +$(mb $((one - base))); 16 sessions: peak $(mb "$sixteen"), +$(mb $((sixteen - base)))"
echo "$name: serve share at memory = \"6GB\": $(mb "$SHARE") ($SHARE B); oom_kill of serve $oom0 -> $oom1"
[ "$oom1" = "$oom0" ] || fail "serve was killed for memory during the sessions"
[ "$sixteen" -le "$SHARE" ] || fail "16 sessions at $CAP records take serve to $(mb "$sixteen"), over the serve share $(mb "$SHARE"): lower the cap"
echo "$name: 16 NIP-77 sessions at $CAP records fit the serve share of the smallest memory"
