#!/bin/sh
# v0.9 exit, row 3 of docs/EXIT.md#v0.9: the archive relay (docs/spec/api.md#archive-relay), on the stack
# bigbrotr-staging-2 (/work/staging-2) with collect stopped, so both reads see the same record (docs/EXIT.md, Runs: a
# row that stops collect runs on its own stack, never on /work/staging). Pass values, as the row gives them:
# - the relay returns the events HTTP returns on the 1,000 filters of crates/serve/tests/data/filters-1000.jsonl, by the
#   rule of docs/spec/api.md#relay-equals-http: for each filter (one NIP-01 filter object per line, `limit` at most
#   500), the events the relay sends up to EOSE equal, field by field and in order, the items of
#   POST /v1/events/query with the same filter, after the items whose event document (GET /v1/events/{id}) has a
#   `level` other than `full`, or marks.deleted, .vanished, .expired or .replaced true, are taken out; events signed by
#   a key of the installation (the pubkeys of its PostgreSQL own_events, the script's own SQL) are taken out of the
#   relay's answer, and of the HTTP items too, because the relay sends such an id once, from own_events; the relay's
#   CLOSED answers a filter that HTTP refuses (an error status), and also, with the prefix `unsupported:`, a filter
#   whose kinds are all stored lean or meta (the conformance rule of docs/spec/api.md#archive-relay): HTTP answers 200
#   and every one of its items has a level other than full, so no servable item is left; any other CLOSED fails;
# - a floor, so an empty record or a filter set that matches nothing proves nothing: more than 0 events compared and
#   more than 0 filters whose HTTP answer has servable items;
# - strfry syncs from the archive relay with NIP-77: after `strfry sync <relay> --filter <window> --dir down` from an
#   empty database (exit 0), strfry holds every id the relay returns by REQ for that filter; a CLOSED on a page of that
#   REQ walk fails the walk, so the ids compared are all the ids of the window.
# Before it changes anything: serve of bigbrotr-staging-2 runs the build of the commit under test (lib.sh same_build),
# and no long run uses the stack (docs/EXIT.md, Runs: no run folder of /work/staging-2 with RUN_START has a file
# written in the last 10 minutes; a run's start mode writes a sample every minute).
# Independent clients: websocat (the WebSocket client; it adds the `Authorization: Bearer` header of the ops token,
# docs/spec/api.md#access, which strfry cannot send), strfry 1.1.3 in Docker (dockurr/strfry, pinned by digest), python3
# (standard library) and tests/acceptance/oracle/oracle.py for the NIP-01 id and BIP-340 signature of the relay's events.
# The stack's serve address comes from `docker compose port serve 7070`, its ops token from secrets/serve_tokens. When
# collect runs on bigbrotr-staging-2, the script stops it and starts it again at the end. Nothing is written to the
# record; no event goes to any relay. The script prints counts and filter line numbers only, never the bytes of an event.
# Part 2 takes a window of past created_at with at least 1,000 events (widened from 1 h by COUNT), read from the relay by
# a REQ walk paged on `until`.
# Tools: docker compose, websocat, curl, jq, python3, git, gh.
set -eu
ACC_NAME=v0.9-relay
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need "docker compose" websocat curl jq python3 git gh
FILTERS=crates/serve/tests/data/filters-1000.jsonl
STRFRY=dockurr/strfry@sha256:599ab3500dbfbe6cb78c668e1892cd9802c192d066df4660e8e3175034a8344d
STACK=/work/staging-2
COMPOSE_PROJECT_NAME=bigbrotr-staging-2
export COMPOSE_PROJECT_NAME
dc() { docker compose -p bigbrotr-staging-2 --project-directory "$STACK" "$@"; }

test -s "$FILTERS" || acc_fail "$FILTERS does not exist yet (lane serve): no filter set, so not passed"
[ "$(grep -c . "$FILTERS")" = 1000 ] || acc_fail "$FILTERS does not hold 1,000 lines"
jq -e -s 'all(.[]; type == "object" and ((.limit // 100) | type == "number" and . <= 500))' "$FILTERS" > /dev/null \
  || acc_fail "$FILTERS: a line is not one NIP-01 filter object with a limit of at most 500"
test -s "$STACK/compose.yaml" || acc_fail "no stack in $STACK (project bigbrotr-staging-2, docs/EXIT.md#runs)"
same_build "$STACK" serve
for r in "$STACK"/*/RUN_START; do
  [ -f "$r" ] || continue
  [ -z "$(find "$(dirname "$r")" -type f -mmin -10 | head -n 1)" ] \
    || acc_fail "a long run uses bigbrotr-staging-2 ($(dirname "$r") was written in the last 10 minutes): this row never runs on the stack of a long run"
done
TOKEN=$(awk '$1 == "ops" { print $2 }' "$STACK/secrets/serve_tokens" 2> /dev/null)
[ -n "$TOKEN" ] || acc_fail "no ops token in $STACK/secrets/serve_tokens"
addr=$(dc port serve 7070 2> /dev/null | head -n 1)
[ -n "$addr" ] || acc_fail "serve of bigbrotr-staging-2 publishes no port 7070: not running"
SERVE=http://$addr
OWN_KEYS=$(pg "$STACK" "SELECT DISTINCT encode(pubkey, 'hex') FROM own_events" | tr '\n' ' ') \
  || acc_fail "own_events of bigbrotr-staging-2 cannot be read"
export TOKEN SERVE OWN_KEYS
relay=ws://$addr/relay
curl -fsS -H 'Accept: application/nostr+json' -H "Authorization: Bearer $TOKEN" "$SERVE/relay" 2> /dev/null \
  | jq -e '.supported_nips | index(77)' > /dev/null \
  || acc_fail "no archive relay with NIP-77 at $relay (its NIP-11 supported_nips): not built or not running"

dir=$(mktemp -d "${TMPDIR:-/tmp}/bb-$ACC_NAME.XXXXXX")
proxy=
restart=
cleanup() {
  [ -z "$proxy" ] || kill "$proxy" 2> /dev/null || true
  if [ -n "$restart" ]; then dc start collect > /dev/null 2>&1 || echo "$ACC_NAME: start collect of bigbrotr-staging-2 again by hand" >&2; fi
  rm -rf "$dir"
}
trap cleanup EXIT
if dc ps --status running --services | grep -qx collect; then
  restart=1; dc stop collect > /dev/null 2>&1 || acc_fail "cannot stop collect on bigbrotr-staging-2"
fi

# Part 1: the relay against HTTP, filter by filter.
python3 - "$FILTERS" "$relay" > "$dir/part1.txt" <<'EOF' || { cat "$dir/part1.txt" >&2; acc_fail "the relay does not return the events HTTP returns"; }
import hashlib, json, os, select, subprocess, sys, urllib.error, urllib.request
sys.path.insert(0, "tests/acceptance/oracle")
import oracle
path, relay = sys.argv[1], sys.argv[2]
serve, token = os.environ["SERVE"], os.environ["TOKEN"]
own = set(os.environ["OWN_KEYS"].split())
FIELDS = ("id", "pubkey", "created_at", "kind", "tags", "content", "sig")
ws = subprocess.Popen(["websocat", "-t", "-B", "2097152", relay, "-H", "Authorization: Bearer " + token],
                      stdin=subprocess.PIPE, stdout=subprocess.PIPE, bufsize=0)
buf = b""

def line(timeout=60):
    global buf
    while b"\n" not in buf:
        r, _, _ = select.select([ws.stdout], [], [], timeout)
        if not r:
            raise TimeoutError("no answer from the relay in %d s" % timeout)
        chunk = os.read(ws.stdout.fileno(), 1 << 20)
        if not chunk:
            raise ConnectionError("the relay closed the connection")
        buf += chunk
    l, buf = buf.split(b"\n", 1)
    return json.loads(l)

def req(sub, f):
    """The events before EOSE, or ('closed', reason)."""
    ws.stdin.write((json.dumps(["REQ", sub, f]) + "\n").encode())
    evs = []
    while True:
        m = line()
        if m[0] == "EVENT" and m[1] == sub:
            evs.append(m[2])
        elif m[0] == "EOSE" and m[1] == sub:
            ws.stdin.write((json.dumps(["CLOSE", sub]) + "\n").encode())
            return evs, None
        elif m[0] == "CLOSED" and m[1] == sub:
            return evs, m[2] if len(m) > 2 else ""

def http(method, url, body=None):
    rq = urllib.request.Request(serve + url, method=method, data=None if body is None else json.dumps(body).encode(),
                                headers={"Authorization": "Bearer " + token, "Content-Type": "application/json"})
    try:
        with urllib.request.urlopen(rq, timeout=120) as r:
            return r.status, json.load(r)
    except urllib.error.HTTPError as e:
        return e.code, None

def doc(i, cache={}):
    if i not in cache:
        s, d = http("GET", "/v1/events/" + i)
        cache[i] = d if s == 200 else None
    return cache[i]

def unservable(i):
    d = doc(i)
    if d is None:
        return None
    if d.get("level") != "full":
        return "level " + str(d.get("level"))
    marks = d.get("marks") or {}
    for k in ("deleted", "vanished", "expired", "replaced"):
        if marks.get(k):
            return k
    return False

def judge(n, f, stats):
    """None when the relay equals HTTP on filter f (docs/spec/api.md#relay-equals-http), else the reason."""
    evs, closed = req("f%d" % n, f)
    status, page = http("POST", "/v1/events/query", {"filter": f})
    if status >= 400:
        if closed is not None and not evs:
            stats["closed"] += 1
            return None
        return "HTTP refuses (%d) and the relay sent %d events%s" % (status, len(evs), "" if closed is None else " before CLOSED")
    evs = [e for e in evs if e.get("pubkey") not in own]
    items = [x for x in page["items"] if x.get("pubkey") not in own]
    stats["own"] += len(page["items"]) - len(items)
    if closed is not None:
        if closed.startswith("unsupported:") and not evs:
            why = [unservable(x["id"]) for x in items]
            if all(isinstance(w, str) and w.startswith("level ") for w in why):
                stats["unsupported"] += 1
                return None
        return "CLOSED (%s) while HTTP answers %d with servable items" % (closed.split(":")[0], status)
    want = []
    for x in items:
        why = unservable(x["id"])
        if why is None:
            return "HTTP item %s has no event document" % x["id"]
        if why is False:
            want.append(x)
        else:
            stats["taken_out"][why] = stats["taken_out"].get(why, 0) + 1
    if len(evs) != len(want):
        return "the relay sent %d events, HTTP has %d servable items" % (len(evs), len(want))
    for k, (e, x) in enumerate(zip(evs, want)):
        if any(e.get(f2) != x.get(f2) for f2 in FIELDS):
            return "event %d of the relay (%s) differs from servable HTTP item %d (%s)" % (k, e.get("id"), k, x.get("id"))
        ser = oracle.serial(e)
        if ser is None or hashlib.sha256(ser.encode()).hexdigest() != e["id"]:
            return "event %s: the id is not the sha256 of its serialization" % e["id"]
        if k == 0 and not oracle.valid(e):
            return "event %s: the signature does not verify" % e["id"]
    stats["events"] += len(evs)
    stats["servable"] += 1 if want else 0
    return None

stats = {"events": 0, "servable": 0, "closed": 0, "unsupported": 0, "own": 0, "taken_out": {}}
bad = []
for n, l in enumerate(open(path), 1):
    f = json.loads(l)
    why = judge(n, f, stats)
    if why is not None:
        bad.append((n, why))
ws.stdin.close(); ws.terminate()
print("%d filters: %d events equal on both surfaces in %d filters with servable items, %d filters CLOSED where HTTP"
      " refuses, %d CLOSED unsupported where no HTTP item is full, HTTP items taken out: %s, own events: %d"
      % (n, stats["events"], stats["servable"], stats["closed"], stats["unsupported"],
         json.dumps(stats["taken_out"], sort_keys=True), stats["own"]))
for n, why in bad[:20]:
    print("line %d: %s" % (n, why))
print("floor %d %d" % (stats["events"], stats["servable"]))
sys.exit(1 if bad else 0)
EOF
grep -v '^floor ' "$dir/part1.txt"
floor=$(sed -n 's/^floor //p' "$dir/part1.txt")
check "${floor% *}" ">" 0 "events compared between the relay and HTTP on the 1,000 filters"
check "${floor#* }" ">" 0 "filters whose HTTP answer has servable items"

# Part 2: strfry syncs a window from the archive relay with NIP-77.
proxy_port=$((20000 + $$ % 20000))
websocat -E -t -B 2097152 "ws-l:127.0.0.1:$proxy_port" "$relay" -H "Authorization: Bearer $TOKEN" > /dev/null 2>&1 &
proxy=$!
python3 - "$relay" > "$dir/walk.txt" <<'EOF' || { cat "$dir/walk.txt" >&2; acc_fail "the REQ walk of the window failed"; }
import json, os, select, subprocess, sys, time
relay, token = sys.argv[1], os.environ["TOKEN"]
ws = subprocess.Popen(["websocat", "-t", "-B", "2097152", relay, "-H", "Authorization: Bearer " + token],
                      stdin=subprocess.PIPE, stdout=subprocess.PIPE, bufsize=0)
buf = b""
def line(timeout=120):
    global buf
    while b"\n" not in buf:
        r, _, _ = select.select([ws.stdout], [], [], timeout)
        if not r:
            raise TimeoutError("no answer from the relay")
        chunk = os.read(ws.stdout.fileno(), 1 << 20)
        if not chunk:
            raise ConnectionError("the relay closed the connection")
        buf += chunk
    l, buf = buf.split(b"\n", 1)
    return json.loads(l)
def send(m):
    ws.stdin.write((json.dumps(m) + "\n").encode())
def count(f):
    send(["COUNT", "c", f])
    while True:
        m = line()
        if m[0] == "COUNT" and m[1] == "c":
            return m[2]["count"]
        if m[0] == "CLOSED" and m[1] == "c":
            raise RuntimeError("COUNT refused")
until = int(time.time()) - 7200
span = 3600
while count({"since": until - span, "until": until}) < 1000 and span < 30 * 86400:
    span *= 4
f = {"since": until - span, "until": until}
ids, u = set(), until
while True:
    send(["REQ", "w", dict(f, until=u, limit=500)])
    page = []
    while True:
        m = line()
        if m[0] == "EVENT" and m[1] == "w":
            page.append(m[2])
        elif m[0] == "EOSE" and m[1] == "w":
            break
        elif m[0] == "CLOSED" and m[1] == "w":
            print("the relay closed the walk at until %d after %d ids: %s" % (u, len(ids), m[2] if len(m) > 2 else ""))
            sys.exit(1)
    send(["CLOSE", "w"])
    new = {e["id"] for e in page} - ids
    if not new:
        break
    ids |= new
    low = min(e["created_at"] for e in page)
    if low == u and len(page) == 500:
        print("more than 500 events at created_at %d: the walk cannot go on" % u); sys.exit(1)
    u = low
ws.stdin.close(); ws.terminate()
print(json.dumps(f))
for i in sorted(ids):
    print(i)
EOF
window=$(head -n 1 "$dir/walk.txt")
tail -n +2 "$dir/walk.txt" > "$dir/walk.ids"
walked=$(grep -c . "$dir/walk.ids" || true)
[ "$walked" -ge 1000 ] || acc_fail "the window $window holds $walked events on the relay, under 1,000"
code=0
docker run --rm --network host -e WINDOW="$window" -e RELAY="ws://127.0.0.1:$proxy_port" --entrypoint sh "$STRFRY" -c '
  cp /etc/strfry.conf.default /etc/strfry.conf && mkdir -p strfry-db
  set -- --set events.maxEventSize=1048576 --set events.maxTagValSize=1048576 --set events.maxNumTags=100000 \
         --set events.rejectEventsOlderThanSeconds=4000000000 --set events.rejectEventsNewerThanSeconds=4000000000
  code=0; ./strfry "$@" sync "$RELAY" --filter "$WINDOW" --dir down > /tmp/sync.log 2>&1 || code=$?
  grep -o "Set reconcile complete. Have [0-9]* need [0-9]*" /tmp/sync.log | tail -n 1
  grep "Rejected event" /tmp/sync.log | sed -n -e "/reason: /!{s/.*/rejected (reason not logged)/p;d;}" -e "s/.*reason: /rejected /p"
  ./strfry "$@" scan "$WINDOW" 2> /dev/null | sed -n "s/.*\"id\":\"\([0-9a-f]\{64\}\)\".*/stored \1/p"
  exit $code' > "$dir/strfry.txt" || code=$?
[ "$code" = 0 ] || acc_fail "strfry sync from the archive relay exited $code"
need=$(sed -n 's/^Set reconcile complete. Have [0-9]* need \([0-9]*\)$/\1/p' "$dir/strfry.txt")
rejected=$(grep -c '^rejected ' "$dir/strfry.txt" || true)
sed -n 's/^stored //p' "$dir/strfry.txt" | sort -u > "$dir/stored.ids"
stored=$(grep -c . "$dir/stored.ids" || true)
lacks=$(comm -13 "$dir/stored.ids" "$dir/walk.ids" | grep -c . || true)
extra=$(comm -23 "$dir/stored.ids" "$dir/walk.ids" | grep -c . || true)
echo "$ACC_NAME: window $window: relay walk $walked events; strfry reconciled need ${need:-none}, stored $stored ($extra not in the walk), rejected $rejected"
[ "$lacks" = 0 ] || acc_fail "after the NIP-77 sync strfry lacks $lacks of the $walked ids the relay returns for the window"
echo "$ACC_NAME: the relay equals HTTP on 1,000 filters; strfry holds all $walked ids of the window after its NIP-77 sync"
